//! Posts of the current team: every member writes them. One post per platform (Bluesky,
//! Threads, LinkedIn, Facebook, Instagram, YouTube, X and TikTok today); a post goes to every account of its platform in its social set. Only `draft` and
//! `scheduled` posts change; saving with `scheduled_at` makes one `scheduled`, else `draft`.
//! Posts of a deleted set are hidden (and held back) until the set is restored. Every route
//! takes an API token too (`Actor`); a set token only sees and writes its set's posts. Token
//! writes take an optional `Idempotency-Key` header (see `idempotency`). `POST /post-groups`
//! creates one post per platform in one go, tied by a `group_id`; `POST /posts/{id}/retry` and
//! `POST /post-groups/{group_id}/retry` publish the targets that failed again, and
//! `POST /post-groups/{group_id}/takedown` takes the whole group down.
use std::collections::{HashMap, HashSet};

use crate::database::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, DbErr, Statement,
    TransactionTrait,
};
use crate::services::team_turn::{team_turn, TeamBusy};
use axum::{
    body::{to_bytes, Bytes},
    extract::{rejection::QueryRejection, FromRequestParts, Path, Query},
    http::{request::Parts, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, FixedOffset, SecondsFormat, Utc};
use socialreins_core::post;
use uuid::Uuid;

use crate::http::extract::State;
use crate::http::handlers::api_tokens::{validate_only, Actor};
use crate::http::handlers::auth::{internal, Body};
use crate::http::handlers::idempotency::IDEMPOTENCY;
use crate::http::handlers::labels::{self, labels_of};
use crate::http::handlers::library;
use crate::http::handlers::lists::{self, lists_of};
use crate::http::handlers::queue;
use crate::http::handlers::waitlist::error;
use crate::http::requests::api_tokens::ValidateOnly;
use crate::http::requests::posts::ThreadPart;
use crate::http::requests::posts::{
    rule_problems, status_for, stored_accounts, stored_alt, stored_comment, stored_cover,
    stored_instagram, stored_pinterest, stored_thread, stored_tiktok, stored_utm, stored_youtube,
    when, Creating, Decision, EventQuery, OnInvalid, PostGroupInput, PostInput, PostQuery, PostRef,
};
use crate::http::resources::labels::Label;
use crate::http::resources::lists::ListRef;
use crate::http::resources::posts::Problem;
use crate::http::resources::posts::{
    CreatedGroup, DecidedPosts, GroupRetry, GroupTakedown, Metrics, PlatformReport, Post,
    PostAccount, PostEvent, PostEventPage, PostGroup, PostRetry, SkippedTarget, TakedownResult,
    Target, Validation,
};
use crate::http::resources::waitlist::Error;
use crate::models::{chrono_of, db_err, timestamp_of, PostMetric};
use crate::models::{Membership, Post as PostRow, PostTarget, SocialAccount, SocialSet};
use crate::services::connectors::{pinterest, tiktok};
use crate::services::media::Probed;
use crate::services::metrics;
use crate::services::publish;
use crate::services::repeat::{never_repeats, Repeat};
use crate::state::AppState;

/// The `{id}` of a post route: the post's `id` (a UUID) or its `number` (plain digits). A
/// number that names no post becomes the nil UUID, so the handler answers its usual `404`; the
/// handler also looks the post up in the caller's team, so another team's number is a `404`.
pub struct PostId(pub Uuid);

pub(crate) const ID_PARAM: &str = "The post's `id` (UUID) or its `number`.";

impl<S: Send + Sync> FromRequestParts<S> for PostId {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Response> {
        let app = &crate::http::extract::app_of()
            .await
            .map_err(axum::response::IntoResponse::into_response)?;
        let Path(raw) = Path::<String>::from_request_parts(parts, app)
            .await
            .map_err(IntoResponse::into_response)?;
        let r = if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
            PostRef::Number(raw.parse().unwrap_or(0))
        } else {
            PostRef::Id(Uuid::parse_str(&raw).map_err(|_| not_found())?)
        };
        r.resolve(&app.db)
            .await
            .map(Self)
            .map_err(|e| internal(e, "post number lookup"))
    }
}

impl PostRef {
    /// The post's id; the nil UUID for a number that names no post (the caller's team check
    /// then answers `404`).
    pub async fn resolve(self, db: &impl ConnectionTrait) -> Result<Uuid, DbErr> {
        let n = match self {
            Self::Id(id) => return Ok(id),
            Self::Number(n) => n,
            Self::Text(t) => t.trim().parse().unwrap_or(0),
        };
        let row = db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT id FROM posts WHERE number = $1",
                [n.into()],
            ))
            .await?;
        Ok(row
            .map(|r| r.try_get("", "id"))
            .transpose()?
            .unwrap_or_default())
    }
}

/// Most posts a team has that still need something done (a draft, a scheduled or queued post, a
/// failed one a person can retry or delete), counted once per post: a post group of five
/// platforms is one. Published and taken-down posts are history and do not count (what a team
/// publishes in a day is limited by `PUBLISHES_PER_DAY`, so history grows slowly). At the cap a
/// repeat rule makes no copy. Also the most posts one list call returns.
pub(crate) const MAX_POSTS: u64 = 2000;

/// The statuses of a post that count against `MAX_POSTS`.
const LIVE_STATUSES: &str = "'draft', 'scheduled', 'queued', 'failed'";

/// How many posts of `team` count against `MAX_POSTS`, a group counting once; `besides` is a
/// group to leave out (the one being created, whose other posts are already stored).
pub(crate) async fn live_posts(
    db: &impl ConnectionTrait,
    team: Uuid,
    besides: Option<Uuid>,
) -> Result<u64, DbErr> {
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "SELECT count(DISTINCT COALESCE(group_id, id)) AS n FROM posts WHERE team_id = $1 \
             AND status IN ({LIVE_STATUSES}) \
             AND COALESCE(group_id, id) <> COALESCE($2::uuid, '00000000-0000-0000-0000-000000000000')"
        ),
        [team.into(), besides.into()],
    );
    let n: i64 = match db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "n")?,
        None => 0,
    };
    Ok(n as u64)
}

/// Most posts of a team that carry a repeat rule.
const MAX_REPEATS: u64 = 200;
const APPROVALS: [&str; 3] = ["pending", "approved", "rejected"];
const MAX_NOTE_CHARS: usize = 500;
const STATUSES: [&str; 6] = [
    "draft",
    "scheduled",
    "queued",
    "published",
    "failed",
    "deleted",
];

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

fn editable(status: &str) -> bool {
    status == "draft" || status == "scheduled"
}

async fn targets_of(
    db: &impl ConnectionTrait,
    posts: &[Uuid],
) -> Result<HashMap<Uuid, Vec<Target>>, DbErr> {
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT * FROM post_targets WHERE post_id = ANY($1) ORDER BY created_at, id",
            [posts.to_vec().into()],
        ))
        .await?
        .iter()
        .map(PostTarget::from_result)
        .collect::<Result<Vec<_>, _>>()?;
    let mut metrics: HashMap<Uuid, PostMetric> = PostMetric::query()
        .filter(PostMetric::post_id.is_in(posts.to_vec()))
        .get()
        .await
        .map_err(|e| DbErr::Custom(e.to_string()))?
        .into_iter()
        .map(|m| (m.target_id, m))
        .collect();
    let mut map: HashMap<Uuid, Vec<Target>> = HashMap::new();
    for t in rows {
        let row = metrics.remove(&t.id);
        // Only what the user can act on: the other errors are tried again by themselves.
        let stats_error = row
            .as_ref()
            .and_then(|m| m.error.clone())
            .filter(|e| t.status == "published" && matches!(e.as_str(), "denied" | "reconnect"));
        let read = row.filter(|m| {
            [m.likes, m.comments, m.shares, m.views]
                .iter()
                .any(Option::is_some)
        });
        map.entry(t.post_id).or_default().push(Target {
            id: t.id,
            social_account_id: t.social_account_id,
            retry_at: t.retry_at.filter(|_| t.status == "pending").map(chrono_of),
            status: t.status,
            remote_id: t.remote_id,
            remote_url: t.remote_url,
            error: t.error,
            published_at: t.published_at.map(chrono_of),
            parts: serde_json::from_value(t.parts).unwrap_or_default(),
            comment_status: t.comment_status,
            comment_id: t.comment_id,
            comment_error: t.comment_error,
            cover_error: t.cover_error,
            alt_error: t.alt_error,
            visibility_note: t.visibility_note,
            share: t.share,
            retried: t.retried,
            metrics: read.map(|m| Metrics {
                likes: m.likes,
                comments: m.comments,
                shares: m.shares,
                views: m.views,
                fetched_at: crate::models::chrono_of(m.fetched_at),
            }),
            stats_error,
        });
    }
    Ok(map)
}

fn post_json(
    p: PostRow,
    targets: Vec<Target>,
    accounts: Vec<PostAccount>,
    lists: Vec<ListRef>,
    labels: Vec<Label>,
    client_review: Option<crate::http::resources::review::ClientReview>,
    clicks: Option<i64>,
) -> Post {
    Post {
        id: p.id,
        number: p.number,
        // `posts_json` fills it: only the caller knows the team's code.
        url: String::new(),
        social_set_id: p.social_set_id,
        platform: p.platform,
        body: p.body,
        media: serde_json::from_value(p.media).unwrap_or_default(),
        media_alt: p
            .media_alt
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        thread: serde_json::from_value(p.thread).unwrap_or_default(),
        first_comment: p.first_comment,
        cover: p.cover,
        tiktok: p.tiktok.and_then(|v| serde_json::from_value(v).ok()),
        youtube: p.youtube.and_then(|v| serde_json::from_value(v).ok()),
        pinterest: p.pinterest.and_then(|v| serde_json::from_value(v).ok()),
        instagram: p.instagram.and_then(|v| serde_json::from_value(v).ok()),
        utm: crate::services::utm::Template::stored(p.utm.as_ref()),
        short_links: p.short_links.unwrap_or(false),
        clicks,
        status: p.status,
        scheduled_at: p.scheduled_at.map(chrono_of),
        published_at: p.published_at.map(chrono_of),
        error: p.error,
        created_by: p.created_by,
        group_id: p.group_id,
        approval: p.approval,
        approval_note: p.approval_note,
        approval_by: p.approval_by,
        approval_at: p.approval_at.map(chrono_of),
        repeat: p.repeat.and_then(|v| serde_json::from_value(v).ok()),
        account_ids: p.account_ids.and_then(|v| serde_json::from_value(v).ok()),
        created_at: chrono_of(p.created_at),
        updated_at: chrono_of(p.updated_at),
        targets,
        accounts,
        lists,
        labels,
        client_review,
        media_warnings: Vec::new(),
    }
}

/// Whether a post that is not over names a file at a source (Google Drive), in its media, a
/// thread part or its cover.
fn names_remote(p: &Post) -> bool {
    let open = matches!(p.status.as_str(), "draft" | "scheduled" | "queued");
    open && crate::services::team_drive::any_remote(media_urls(p))
}

/// Every media URL of a post: its own, its thread parts' and its cover.
fn media_urls(p: &Post) -> impl Iterator<Item = &str> {
    p.media
        .iter()
        .chain(p.thread.iter().flat_map(|t| t.media.iter()))
        .chain(p.cover.iter())
        .map(String::as_str)
}

/// The accounts of each post in `rows`: its targets' once fanned out, else the accounts of its
/// platform in its set, as `publish` would fan it out now (none for a post that ended without).
async fn accounts_of(
    db: &impl ConnectionTrait,
    team: Uuid,
    rows: &[PostRow],
    targets: &HashMap<Uuid, Vec<Target>>,
) -> Result<HashMap<Uuid, Vec<PostAccount>>, DbErr> {
    let planned = |p: &PostRow| {
        !p.fanned_out && matches!(p.status.as_str(), "draft" | "scheduled" | "queued")
    };
    let sets: HashSet<Uuid> = rows
        .iter()
        .filter(|p| planned(p))
        .map(|p| p.social_set_id)
        .collect();
    let mut members = if sets.is_empty() {
        Vec::new()
    } else {
        Membership::accounts_of(db, &sets.into_iter().collect::<Vec<_>>()).await?
    };
    members.sort_by_key(|m| m.1);
    let ids: HashSet<Uuid> = members
        .iter()
        .map(|m| m.1)
        .chain(
            targets
                .values()
                .flatten()
                .filter_map(|t| t.social_account_id),
        )
        .collect();
    let found = if ids.is_empty() {
        Vec::new()
    } else {
        SocialAccount::query()
            .filter(SocialAccount::id.is_in(ids.into_iter().collect::<Vec<_>>()))
            .filter(SocialAccount::team_id.eq(team))
            .get()
            .await
            .map_err(db_err)?
    };
    let by_id: HashMap<Uuid, SocialAccount> = found.into_iter().map(|s| (s.id, s)).collect();
    let entry = |platform: &str, id: Option<Uuid>, target_id, status: &str| {
        let s = id.and_then(|i| by_id.get(&i));
        PostAccount {
            social_account_id: id,
            provider: s.map_or(platform, |s| s.provider.as_str()).to_owned(),
            handle: s.and_then(|s| s.handle.clone()),
            display_name: s.and_then(|s| s.display_name.clone()),
            target_id,
            status: status.to_owned(),
        }
    };
    let mut map = HashMap::new();
    for p in rows {
        let list: Vec<PostAccount> = if p.fanned_out {
            targets
                .get(&p.id)
                .into_iter()
                .flatten()
                .map(|t| entry(&p.platform, t.social_account_id, Some(t.id), &t.status))
                .collect()
        } else if planned(p) {
            let chosen: Option<Vec<Uuid>> = p
                .account_ids
                .clone()
                .and_then(|v| serde_json::from_value(v).ok());
            members
                .iter()
                .filter(|m| m.0 == p.social_set_id)
                .filter(|m| chosen.as_ref().is_none_or(|c| c.contains(&m.1)))
                .filter(|m| by_id.get(&m.1).is_some_and(|s| s.provider == p.platform))
                .map(|m| entry(&p.platform, Some(m.1), None, "pending"))
                .collect()
        } else {
            Vec::new()
        };
        map.insert(p.id, list);
    }
    Ok(map)
}

/// The JSON of `rows`, in order, with their targets and lists batched.
pub(crate) async fn posts_json(
    db: &impl ConnectionTrait,
    a: &Actor,
    rows: Vec<PostRow>,
) -> Result<Vec<Post>, DbErr> {
    let ids: Vec<Uuid> = rows.iter().map(|p| p.id).collect();
    let mut targets = targets_of(db, &ids).await?;
    let mut accounts = accounts_of(db, a.team.id, &rows, &targets).await?;
    let mut in_lists = lists_of(db, a, &ids).await?;
    let mut labelled = labels_of(db, &ids).await?;
    let mut reviewed = crate::http::handlers::review::reviews_of(db, &ids).await?;
    let clicked = crate::services::short_links::clicks_of(db, &ids).await?;
    let mut posts: Vec<Post> = rows
        .into_iter()
        .map(|p| {
            let mut t = targets.remove(&p.id).unwrap_or_default();
            // `metrics::supported_for`: LinkedIn's and YouTube's numbers are not for a token.
            if a.token.is_some() && matches!(p.platform.as_str(), "linkedin" | "youtube") {
                t.iter_mut().for_each(|t| {
                    t.metrics = None;
                    t.stats_error = None;
                });
            }
            let c = accounts.remove(&p.id).unwrap_or_default();
            let l = in_lists.remove(&p.id).unwrap_or_default();
            let b = labelled.remove(&p.id).unwrap_or_default();
            let r = reviewed.remove(&p.id);
            let n = clicked.get(&p.id).copied();
            let mut post = post_json(p, t, c, l, b, r, n);
            post.url = format!("{}/t/{}/posts/{}", a.web_url, a.team.code, post.number);
            post
        })
        .collect();
    // One read of the team's connection, and only when a post names a file at a source.
    if posts.iter().any(names_remote) {
        let found = crate::services::team_drive::Warnings::of_team(db, a.team.id).await?;
        for p in posts.iter_mut().filter(|p| names_remote(p)) {
            p.media_warnings = found.for_urls(media_urls(p));
        }
    }
    Ok(posts)
}

pub(crate) async fn one_json(
    db: &impl ConnectionTrait,
    a: &Actor,
    p: PostRow,
) -> Result<Post, DbErr> {
    let mut one = posts_json(db, a, vec![p]).await?;
    Ok(one.remove(0))
}

/// Posts a set token may touch: its set's. Re-checked in writes, so a concurrent move of the
/// post to another set cannot widen the token's reach. `NULL` for no limit, so a statement binds
/// it as `$n::uuid IS NULL OR social_set_id = $n`.
fn scope_of(a: &Actor) -> crate::database::Value {
    a.set_id().into()
}

/// The caller's post `id`, unless its set is deleted or outside a set token's set.
pub(crate) async fn find(
    db: &impl ConnectionTrait,
    a: &Actor,
    id: Uuid,
) -> Result<Option<PostRow>, DbErr> {
    db.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT * FROM posts WHERE id = $1 AND team_id = $2 \
         AND social_set_id IN (SELECT id FROM social_sets WHERE deleted_at IS NULL) \
         AND ($3::uuid IS NULL OR social_set_id = $3)",
        [id.into(), a.team.id.into(), scope_of(a)],
    ))
    .await?
    .map(|r| PostRow::from_result(&r))
    .transpose()
}

/// The `422` of a problem: `{"error", "platform"}` and what the check knew of `field`, `part`,
/// `limit`, `actual` and `detail`.
fn refusal(platform: &str, p: &Problem) -> Response {
    let mut v = serde_json::json!(p);
    if let Some(o) = v.as_object_mut() {
        if let Some(code) = o.remove("code") {
            o.insert("error".into(), code);
        }
        o.insert("platform".into(), platform.into());
    }
    (StatusCode::UNPROCESSABLE_ENTITY, Json(v)).into_response()
}

/// A refusal as a problem: its `error` as the `code`, with what else it says.
async fn as_problem(res: Response) -> Problem {
    let body = to_bytes(res.into_body(), usize::MAX).await.ok();
    body.and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| Problem {
            code: "internal".into(),
            ..Default::default()
        })
}

/// Checks a post body for saving: platform rules, then a live set of the team the caller may
/// write to. Answers that set's id.
async fn checked(
    a: &Actor,
    input: &PostInput,
    base: &str,
) -> Result<Result<Uuid, Response>, DbErr> {
    if let Some(p) = rule_problems(input, base).first() {
        return Ok(Err(refusal(&input.platform, p)));
    }
    let set = match set_for(a, input.social_set_id).await? {
        Ok(set) => set,
        Err(res) => return Ok(Err(res)),
    };
    let mut problem = account_problem(a.team.id, set, input).await?;
    if problem.is_none() {
        problem = mention_problem(a, input).await?;
    }
    Ok(match problem {
        Some(p) => Err(refusal(&input.platform, &p)),
        None => Ok(set),
    })
}

/// What `preflight` looks at of a post, from a request or a saved row.
struct Draft<'a> {
    platform: &'a str,
    body: &'a str,
    media: &'a [String],
    thread: &'a [ThreadPart],
    cover: Option<&'a str>,
    tiktok: Option<&'a tiktok::Options>,
    pinterest: Option<&'a pinterest::Options>,
}

impl<'a> From<&'a PostInput> for Draft<'a> {
    fn from(i: &'a PostInput) -> Self {
        Self {
            platform: &i.platform,
            body: &i.body,
            media: &i.media,
            thread: &i.thread,
            cover: post::cover(i.cover.as_deref()),
            tiktok: i.tiktok.as_ref(),
            pinterest: i.pinterest.as_ref(),
        }
    }
}

/// Longest the TikTok creator info call may take when a post is saved.
const CREATOR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Every URL `preflight` probes for a post: its media, its thread's and its cover.
fn draft_urls(d: &Draft<'_>) -> Vec<String> {
    d.media
        .iter()
        .chain(d.thread.iter().flat_map(|p| &p.media))
        .cloned()
        .chain(d.cover.map(str::to_owned))
        .collect()
}

/// What the probes of a post's files found: the facts of each that answered, and the files of a
/// source (Google Drive) that cannot be posted at all, with why.
#[derive(Default)]
struct Probes {
    found: HashMap<String, Probed>,
    refused: HashMap<String, String>,
}

/// `Media::probe_all` of `urls` and `Media::probe_remote` for the team's files at a source, none
/// when there are none.
async fn probe(app: &AppState, team: Uuid, urls: &[String]) -> Probes {
    if urls.is_empty() {
        return Probes::default();
    }
    let (mut found, remote) = tokio::join!(
        app.media.probe_all(urls),
        app.media.probe_remote(team, urls)
    );
    found.extend(remote.found);
    Probes {
        found,
        refused: remote.refused,
    }
}

/// Every problem in what the probes found of the post's media and cover, by its platform's
/// rules: the post's media, each thread part's, then the cover. `cap` is the configured
/// video cap (`Media::max_bytes`), so a video over it is refused here, not at publish.
fn media_problems(d: &Draft<'_>, probes: &Probes, cap: u64) -> Vec<Problem> {
    let (probed, refused) = (&probes.found, &probes.refused);
    // A file at a source that cannot be read at all is refused first, with the source's words.
    let unreadable = |urls: &[String], field: &str, part: Option<usize>| {
        urls.iter()
            .filter_map(|u| refused.get(u))
            .map(|detail| Problem {
                code: "media_source_unreadable".into(),
                field: Some(field.into()),
                part,
                detail: Some(detail.clone()),
                ..Default::default()
            })
            .collect::<Vec<_>>()
    };
    let mut refusals = unreadable(d.media, "media", None);
    for (i, p) in d.thread.iter().enumerate() {
        refusals.extend(unreadable(&p.media, "thread", Some(i + 1)));
    }
    refusals.extend(unreadable(
        &d.cover.map(str::to_owned).into_iter().collect::<Vec<_>>(),
        "cover",
        None,
    ));
    let fact = |u: &str| {
        probed.get(u).map(|p| post::MediaFact {
            content_type: p.content_type,
            size: p.size,
            animated: p.animated,
        })
    };
    let facts = |m: &[String]| m.iter().map(|u| fact(u)).collect::<Vec<_>>();
    let mut found = post::check_media_facts_within(d.platform, &facts(d.media), cap);
    for (i, p) in d.thread.iter().enumerate() {
        let part = post::check_media_facts_within(d.platform, &facts(&p.media), cap);
        found.extend(part.into_iter().map(|x| post::Problem {
            part: Some(i + 1),
            ..x
        }));
    }
    if let Some(cover) = d.cover {
        let video = d.media.first().and_then(|u| fact(u));
        found.extend(post::check_cover_facts(d.platform, fact(cover), video));
    }
    refusals.extend(found.into_iter().map(Problem::from));
    refusals
}

/// The TikTok level `preflight` checks: a TikTok post's chosen one.
fn tiktok_level<'a>(d: &Draft<'a>) -> Option<&'a str> {
    d.tiktok
        .and_then(|t| t.privacy_level.as_deref())
        .filter(|_| d.platform == "tiktok")
}

/// The checks that need a call out, so they run outside any transaction, after the request's
/// own rules passed: each media file and the cover, probed for type and size
/// (`Media::probe_all`), and a TikTok post's privacy level against what the TikTok accounts of
/// `set` are offered now (only the accounts in `only` when given: a retry's failed ones). Only a
/// definite violation answers (`refusal`); a probe or TikTok call that gets no answer passes,
/// and publishing checks again.
async fn preflight(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    d: Draft<'_>,
    only: Option<&[Uuid]>,
) -> Result<Option<Response>, DbErr> {
    let probed = probe(app, a.team.id, &draft_urls(&d)).await;
    if let Some(p) = media_problems(&d, &probed, app.media.max_bytes as u64).first() {
        return Ok(Some(refusal(d.platform, p)));
    }
    if let Some(p) = x_off(a, set, &d, only).await? {
        return Ok(Some(refusal("x", &p)));
    }
    if let Some(p) = x_short(a, set, &d, only).await? {
        return Ok(Some(refusal("x", &p)));
    }
    if let Some(p) = pinterest_board(a, set, &d, only).await? {
        return Ok(Some(refusal("pinterest", &p)));
    }
    Ok(match tiktok_level(&d) {
        Some(level) => tiktok_offered(app, a, set, level, only)
            .await?
            .map(|p| refusal("tiktok", &p)),
        None => None,
    })
}

/// The problem when a TikTok account of `set` (of `only`, when given) is not offered `level` right
/// now, naming the first. One level goes to every account of the set and the editor offers only
/// the levels all of them have, so one account without it already makes the post fail there.
/// An account that cannot post at all (a daily limit), or whose creator info does not come in
/// time, passes. The calls run at once, each detached, so a token renewal cut off by the time
/// limit still saves the new refresh token.
async fn tiktok_offered(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    level: &str,
    only: Option<&[Uuid]>,
) -> Result<Option<Problem>, DbErr> {
    let accounts = set_accounts(a, set, "tiktok", only).await?;
    let asked: Vec<_> = accounts
        .iter()
        .map(|account| {
            let (app, account) = (app.clone(), account.clone());
            crate::http::task::spawn(async move {
                let token = crate::http::handlers::tiktok::fresh_token(&app, &account).await?;
                app.connectors.tiktok.creator_info(&token).await
            })
        })
        .collect();
    let until = tokio::time::Instant::now() + CREATOR_TIMEOUT;
    for (account, call) in accounts.iter().zip(asked) {
        let Ok(Ok(Ok(creator))) = tokio::time::timeout_at(until, call).await else {
            continue;
        };
        let offered = &creator.privacy_level_options;
        if creator.can_post && !offered.iter().any(|o| o == level) {
            let name = account
                .handle
                .as_deref()
                .map(|h| format!("@{h}"))
                .or_else(|| account.display_name.clone())
                .unwrap_or_else(|| "the TikTok account".into());
            let detail = format!(
                "TikTok does not offer {level} to {name}. It offers {}.",
                offered.join(", ")
            );
            return Ok(Some(Problem {
                detail: Some(detail),
                social_account_id: Some(account.id),
                privacy_level_options: Some(offered.clone()),
                ..post::Problem::from(post::Invalid::TikTokPrivacyNotOffered).into()
            }));
        }
    }
    Ok(None)
}

/// The team's `provider` accounts in `set` (of `only`, when given), by id.
async fn set_accounts(
    a: &Actor,
    set: Uuid,
    provider: &str,
    only: Option<&[Uuid]>,
) -> Result<Vec<SocialAccount>, DbErr> {
    let mut sel = SocialAccount::query()
        .filter(SocialAccount::team_id.eq(a.team.id))
        .filter(SocialAccount::provider.eq(provider))
        .filter(SocialAccount::in_set(set));
    if let Some(ids) = only {
        sel = sel.filter(SocialAccount::id.is_in(ids.to_vec()));
    }
    sel.order_by(SocialAccount::id.asc())
        .get()
        .await
        .map_err(db_err)
}

/// The problem when an X post goes to an account with posting switched off: a named one, or,
/// with none named, every account of the set.
async fn x_off(
    a: &Actor,
    set: Uuid,
    d: &Draft<'_>,
    only: Option<&[Uuid]>,
) -> Result<Option<Problem>, DbErr> {
    if d.platform != "x" {
        return Ok(None);
    }
    let accounts = set_accounts(a, set, "x", only).await?;
    let off = |acc: &&SocialAccount| !crate::http::handlers::x::x_posts(&acc.meta);
    let named = only.is_some_and(|ids| !ids.is_empty());
    if !named && !accounts.iter().all(|acc| off(&acc)) {
        return Ok(None);
    }
    Ok(accounts.iter().find(off).map(|acc| Problem {
        code: "x_posting_off".into(),
        field: Some("account_ids".into()),
        social_account_id: Some(acc.id),
        detail: Some(publish::X_POSTING_OFF.into()),
        ..Default::default()
    }))
}

/// The problem when an X post's text, or a thread part's, is over `X_MAX_WEIGHT` and an X account
/// of `set` (of `only`, when given) has no long posts (`x::x_long_posts`: the user's plan setting, else what X
/// reported at connect or at the next token renewal), naming the first such account; or `set` has none.
async fn x_short(
    a: &Actor,
    set: Uuid,
    d: &Draft<'_>,
    only: Option<&[Uuid]>,
) -> Result<Option<Problem>, DbErr> {
    if d.platform != "x" {
        return Ok(None);
    }
    let bodies = std::iter::once(d.body).chain(d.thread.iter().map(|p| p.body.as_str()));
    let Some(over) = post::check_x_short(bodies) else {
        return Ok(None);
    };
    let accounts = set_accounts(a, set, "x", only).await?;
    // Without an X account nothing says long posts are allowed, so 280 holds.
    if accounts.is_empty() {
        return Ok(Some(over.into()));
    }
    let short = accounts
        .iter()
        .find(|acc| !crate::http::handlers::x::x_long_posts(&acc.meta));
    Ok(short.map(|acc| {
        let name = acc
            .handle
            .as_deref()
            .map_or("the X account".into(), |h| format!("@{h}"));
        let detail = over
            .detail
            .clone()
            .map(|d| format!("{d} {name} has no X Premium, which allows long posts."));
        Problem {
            detail,
            social_account_id: Some(acc.id),
            ..over.into()
        }
    }))
}

/// The problem when a Pinterest post names no board and a Pinterest account of `set` (of `only`,
/// when given) has no default board, naming the first such account. No call: the default is kept
/// on the account.
async fn pinterest_board(
    a: &Actor,
    set: Uuid,
    d: &Draft<'_>,
    only: Option<&[Uuid]>,
) -> Result<Option<Problem>, DbErr> {
    let named = d
        .pinterest
        .and_then(|p| p.board_id.as_deref())
        .is_some_and(|b| !b.trim().is_empty());
    if d.platform != "pinterest" || named {
        return Ok(None);
    }
    let accounts = set_accounts(a, set, "pinterest", only).await?;
    let missing = accounts
        .iter()
        .find(|acc| acc.meta["default_board_id"].as_str().is_none());
    Ok(missing.map(|acc| {
        let name = acc
            .handle
            .as_deref()
            .map_or("the Pinterest account".into(), |h| format!("@{h}"));
        Problem {
            detail: Some(format!(
                "Choose a board for this pin, or set a default board for {name} under Connections."
            )),
            social_account_id: Some(acc.id),
            ..post::Problem::from(post::Invalid::PinterestBoardRequired).into()
        }
    }))
}

/// `checked`, then `preflight`: the full check of a post before a write.
async fn checked_fully(
    app: &AppState,
    a: &Actor,
    input: &PostInput,
) -> Result<Result<Uuid, Response>, DbErr> {
    let set = match checked(a, input, &app.site.short_link_base).await? {
        Ok(set) => set,
        Err(res) => return Ok(Err(res)),
    };
    if let Some(p) = upload_problem(app, &app.db, a, input).await? {
        return Ok(Err(refusal(&input.platform, &p)));
    }
    let only = input.chosen();
    Ok(match preflight(app, a, set, input.into(), only).await? {
        Some(res) => Err(res),
        None => Ok(set),
    })
}

/// The live set of the team a write names (a set token's own when absent), if the caller may
/// write to it.
async fn set_for(a: &Actor, social_set_id: Option<Uuid>) -> Result<Result<Uuid, Response>, DbErr> {
    let invalid_set = || reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_set");
    // Another set than a set token's own answers like a missing one.
    let id = match (a.set_id(), social_set_id) {
        (Some(own), None) => own,
        (Some(own), Some(id)) if id == own => own,
        (None, Some(id)) => id,
        _ => return Ok(Err(invalid_set())),
    };
    let set = crate::models::SocialSet::live(a.team.id, id)
        .await
        .map_err(db_err)?;
    Ok(match set {
        Some(_) => Ok(id),
        None => Err(invalid_set()),
    })
}

/// An edit that sends no alt texts keeps those stored for the same links: the post's, then each
/// thread part's that sent none, by link, so adding, removing or reordering images keeps each
/// text with its image.
fn keep_alts(input: &mut PostInput, found: &PostRow) {
    let stored =
        |media: &serde_json::Value, alt: &Option<serde_json::Value>| -> Vec<(String, String)> {
            let media: Vec<String> = serde_json::from_value(media.clone()).unwrap_or_default();
            let alt: Vec<String> = alt
                .clone()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            media.into_iter().zip(alt).collect()
        };
    let mut known = stored(&found.media, &found.media_alt);
    let parts: Vec<ThreadPart> = serde_json::from_value(found.thread.clone()).unwrap_or_default();
    for p in parts {
        known.extend(p.media.into_iter().zip(p.media_alt));
    }
    let carry = |media: &[String]| -> Vec<String> {
        let alt = |u: &String| {
            let hit = known.iter().find(|(k, a)| k == u && !a.is_empty());
            hit.map(|(_, a)| a.clone()).unwrap_or_default()
        };
        media.iter().map(alt).collect()
    };
    if input.media_alt.is_none() {
        input.media_alt = Some(carry(&input.media));
    }
    for p in input.thread.iter_mut().filter(|p| p.media_alt.is_empty()) {
        p.media_alt = carry(&p.media);
    }
}

/// The problem with a post's `account_ids`: one that is not the team's account of the post's
/// platform in `set`.
async fn account_problem(
    team: Uuid,
    set: Uuid,
    input: &PostInput,
) -> Result<Option<Problem>, DbErr> {
    let Some(ids) = input.chosen() else {
        return Ok(None);
    };
    let found = accounts_in(team, set).await?;
    let fits = |id: &Uuid| found.iter().any(|(p, a)| a == id && *p == input.platform);
    let bad = ids.iter().find(|id| !fits(id));
    if bad.is_some() {
        let detail = format!("Pick {} accounts of this set only.", input.platform);
        return Ok(Some(Problem {
            code: "invalid_accounts".into(),
            field: Some("account_ids".into()),
            social_account_id: bad.copied(),
            detail: Some(detail),
            ..Default::default()
        }));
    }
    Ok(None)
}

/// The problem with the post the text mentions: a number that is no post the caller sees.
/// Whether it is published matters only when this one goes out.
async fn mention_problem(a: &Actor, input: &PostInput) -> Result<Option<Problem>, DbErr> {
    let Some(&number) = post::mentions(&input.body).first() else {
        return Ok(None);
    };
    let mut found = PostRow::query()
        .filter(PostRow::team_id.eq(a.team.id))
        .filter(PostRow::number.eq(number));
    if let Some(set) = a.set_id() {
        found = found.filter(PostRow::social_set_id.eq(set));
    }
    Ok(match found.first().await.map_err(db_err)? {
        Some(_) => None,
        None => Some(Problem {
            code: "mention_unknown".into(),
            field: Some("body".into()),
            detail: Some(format!("There is no post #{number} to mention.")),
            ..Default::default()
        }),
    })
}

/// The problem when an edit of `found` mentions that post itself, or a copy of it in its group.
async fn own_mention(found: &PostRow, input: &PostInput) -> Result<Option<Problem>, DbErr> {
    let Some(&number) = post::mentions(&input.body).first() else {
        return Ok(None);
    };
    let same = PostRow::query()
        .filter(PostRow::team_id.eq(found.team_id))
        .filter(PostRow::number.eq(number))
        .first()
        .await
        .map_err(db_err)?;
    let own = same.is_some_and(|p| {
        p.id == found.id || found.group_id.is_some() && p.group_id == found.group_id
    });
    Ok(own.then(|| Problem {
        code: "mention_self".into(),
        field: Some("body".into()),
        detail: Some("A post cannot mention itself.".into()),
        ..Default::default()
    }))
}

/// The problem when a media link of the post (its own, a thread part's or the cover) is brain's
/// link to an upload that is not the team's: another team's, or one deleted since.
async fn upload_problem(
    app: &AppState,
    db: &impl ConnectionTrait,
    a: &Actor,
    input: &PostInput,
) -> Result<Option<Problem>, DbErr> {
    let urls: Vec<&str> = input
        .media
        .iter()
        .chain(input.thread.iter().flat_map(|p| &p.media))
        .map(String::as_str)
        .chain(input.cover.as_deref())
        .collect();
    let bad = crate::http::handlers::uploads::foreign(app, db, a.team.id, &urls).await?;
    Ok(bad.map(|url| Problem {
        code: "invalid_upload".into(),
        field: Some(if input.cover.as_deref() == Some(url.as_str()) {
            "cover".into()
        } else {
            "media".into()
        }),
        detail: Some(
            "A file was uploaded by another team or is no longer kept. Upload it again.".into(),
        ),
        ..Default::default()
    }))
}

/// What a save by `a` leaves as the post's approval, with who gave it and when: nothing unless
/// the team requires approval and the post is `scheduled`; then `approved` for an owner, an admin
/// or a token (which acts as an admin), `pending` for a member.
/// YouTube asks that a person approve each action there, so an API token (which is what an
/// assistant or a script holds) cannot approve, send, repeat, retry or take down a YouTube post,
/// and what it schedules waits for a member, whatever the team requires.
fn needs_person(a: &Actor, platform: &str) -> bool {
    a.token.is_some() && platform == "youtube"
}

pub(crate) fn person_only() -> Response {
    reply(StatusCode::FORBIDDEN, "youtube_needs_person")
}

fn approval_for(
    a: &Actor,
    scheduled: bool,
    platform: &str,
) -> (
    Option<&'static str>,
    Option<Uuid>,
    Option<DateTime<FixedOffset>>,
) {
    if scheduled && needs_person(a, platform) {
        (Some("pending"), None, None)
    } else if !a.team.require_approval || !scheduled {
        (None, None, None)
    } else if a.role.manages() {
        (Some("approved"), a.user_id, Some(Utc::now().fixed_offset()))
    } else {
        (Some("pending"), None, None)
    }
}

/// The set a query for `set` narrows to: none when it is absent or the team's default set,
/// which holds every account and so stands for every set.
pub(crate) async fn narrowed(a: &Actor, set: Option<Uuid>) -> Result<Option<Uuid>, DbErr> {
    let Some(set) = set else {
        return Ok(None);
    };
    let default = SocialSet::query()
        .filter(SocialSet::id.eq(set))
        .filter(SocialSet::team_id.eq(a.team.id))
        .filter(SocialSet::is_default.eq(true))
        .count()
        .await
        .map_err(db_err)?
        > 0;
    Ok((!default).then_some(set))
}

/// The current team's posts, by `scheduled_at` (unscheduled last), at most 2000 (`limit`; `order`
/// `desc` reverses it). For a calendar, pass `from` and `to`.
#[utoipa::path(get, path = "/posts", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(PostQuery),
    responses((status = 200, body = [Post]), (status = 401, body = Error),
        (status = 422, body = Error)))]
pub async fn list(
    State(app): State<AppState>,
    a: Actor,
    q: Result<Query<PostQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    list_posts(&app, &a, q).await
}

/// Whether the filters of a list of posts are ones it knows.
fn listable(q: &PostQuery) -> bool {
    q.status.as_deref().is_none_or(|s| STATUSES.contains(&s))
        && q.approval.as_deref().is_none_or(|s| APPROVALS.contains(&s))
        && q.limit.is_none_or(|n| (1..=MAX_POSTS).contains(&n))
        && q.order
            .as_deref()
            .is_none_or(|o| ["asc", "desc"].contains(&o))
}

/// The posts `q` names that the caller may see, in no order yet.
async fn matching(a: &Actor, q: &PostQuery) -> Result<laravel::db::Builder<PostRow>, DbErr> {
    let mut sel = PostRow::query()
        .filter(PostRow::team_id.eq(a.team.id))
        .filter(PostRow::in_live_set());
    if let Some(set) = a.set_id() {
        sel = sel.filter(PostRow::social_set_id.eq(set));
    }
    // The default set holds every account, so it lists every set's posts.
    if let Some(set) = narrowed(a, q.social_set_id).await? {
        sel = sel.filter(PostRow::social_set_id.eq(set));
    }
    if let Some(status) = &q.status {
        sel = sel.filter(PostRow::status.eq(status.as_str()));
    }
    if let Some(from) = q.from {
        sel = sel.filter(PostRow::scheduled_at.ge(timestamp_of(from)));
    }
    if let Some(to) = q.to {
        sel = sel.filter(PostRow::scheduled_at.lt(timestamp_of(to)));
    }
    if let Some(group) = q.group_id {
        sel = sel.filter(PostRow::group_id.eq(group));
    }
    if let Some(approval) = &q.approval {
        sel = sel.filter(PostRow::approval.eq(approval.as_str()));
    }
    if let Some(label) = q.label_id {
        sel = sel.filter(laravel::db::raw!(
            "EXISTS (SELECT 1 FROM post_labels pl WHERE pl.post_id = posts.id AND pl.label_id = {label})"
        ));
    }
    if let Some(repeats) = q.repeat {
        sel = sel.filter(if repeats {
            PostRow::repeat.is_not_null()
        } else {
            PostRow::repeat.is_null()
        });
    }
    Ok(sel)
}

fn newest_first(q: &PostQuery) -> bool {
    q.order.as_deref() == Some("desc")
}

/// `sel` by `scheduled_at`, unscheduled last either way.
fn ordered(sel: laravel::db::Builder<PostRow>, desc: bool) -> laravel::db::Builder<PostRow> {
    if desc {
        // `desc` puts the unscheduled first in Postgres; the newest are wanted first.
        sel.order_by(laravel::db::raw!("posts.scheduled_at IS NULL").asc())
            .order_by(PostRow::scheduled_at.desc())
            .order_by(PostRow::created_at.desc())
            .order_by(PostRow::id.desc())
    } else {
        sel.order_by(PostRow::scheduled_at.asc())
            .order_by(PostRow::created_at.asc())
            .order_by(PostRow::id.asc())
    }
}

/// The body of `GET /posts`.
pub async fn list_posts(app: &AppState, a: &Actor, q: PostQuery) -> Response {
    if !listable(&q) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let found = async {
        let rows = ordered(matching(a, &q).await?, newest_first(&q))
            .limit(q.limit.unwrap_or(MAX_POSTS))
            .get()
            .await
            .map_err(db_err)?;
        posts_json(&app.db, a, rows).await
    };
    match found.await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "post list"),
    }
}

/// Where a page of posts ended: the last post's times and id, not a count of posts, so the next
/// page misses none when an earlier post is published or deleted meanwhile.
type PostPlace = (Option<DateTime<FixedOffset>>, DateTime<FixedOffset>, Uuid);

/// The cursor of a page that ended with `p`.
pub(crate) fn post_cursor(p: &Post) -> String {
    let at = |t: DateTime<FixedOffset>| t.to_rfc3339_opts(SecondsFormat::Micros, true);
    let due = p.scheduled_at.map(at).unwrap_or_default();
    URL_SAFE_NO_PAD.encode(format!("{due}|{}|{}", at(p.created_at), p.id))
}

fn post_after(cursor: &str) -> Option<PostPlace> {
    let raw = String::from_utf8(URL_SAFE_NO_PAD.decode(cursor).ok()?).ok()?;
    let (due, rest) = raw.split_once('|')?;
    let (made, id) = rest.split_once('|')?;
    let at = |t: &str| DateTime::parse_from_rfc3339(t).ok();
    let due = match due {
        "" => None,
        t => Some(at(t)?),
    };
    Some((due, at(made)?, id.parse().ok()?))
}

/// `sel` from the post after `place`, in the order of `ordered`.
fn beyond(
    sel: laravel::db::Builder<PostRow>,
    (due, made, id): PostPlace,
    desc: bool,
) -> laravel::db::Builder<PostRow> {
    let made = made.to_rfc3339();
    match (due.map(|t| t.to_rfc3339()), desc) {
        (Some(due), false) => sel.filter(laravel::db::raw!(
            "(posts.scheduled_at IS NULL OR (posts.scheduled_at, posts.created_at, posts.id) > \
             ({due}::text::timestamptz, {made}::text::timestamptz, {id}::uuid))"
        )),
        (Some(due), true) => sel.filter(laravel::db::raw!(
            "(posts.scheduled_at IS NULL OR (posts.scheduled_at, posts.created_at, posts.id) < \
             ({due}::text::timestamptz, {made}::text::timestamptz, {id}::uuid))"
        )),
        (None, false) => sel.filter(laravel::db::raw!(
            "(posts.scheduled_at IS NULL AND (posts.created_at, posts.id) > \
             ({made}::text::timestamptz, {id}::uuid))"
        )),
        (None, true) => sel.filter(laravel::db::raw!(
            "(posts.scheduled_at IS NULL AND (posts.created_at, posts.id) < \
             ({made}::text::timestamptz, {id}::uuid))"
        )),
    }
}

/// At most `limit` posts of `q` after `cursor`, and whether more follow, for the MCP
/// `list-posts` tool. The `Err` response is the `422` of a query it cannot read, or a `500`.
pub(crate) async fn posts_page(
    app: &AppState,
    a: &Actor,
    q: &PostQuery,
    cursor: Option<&str>,
    limit: usize,
) -> Result<(Vec<Post>, bool), Response> {
    let place = cursor.map(post_after);
    if !listable(q) || limit == 0 || place.is_some_and(|p| p.is_none()) {
        return Err(reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"));
    }
    let desc = newest_first(q);
    let found = async {
        let mut sel = matching(a, q).await?;
        if let Some(place) = place.flatten() {
            sel = beyond(sel, place, desc);
        }
        let mut rows = ordered(sel, desc)
            .limit(limit as u64 + 1)
            .get()
            .await
            .map_err(db_err)?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        Ok::<_, DbErr>((posts_json(&app.db, a, rows).await?, more))
    };
    found.await.map_err(|e| internal(e, "post page"))
}

/// How many posts `q` names in all.
pub(crate) async fn count_posts(a: &Actor, q: &PostQuery) -> Result<u64, Response> {
    let found = async { matching(a, q).await?.count().await.map_err(db_err) };
    found.await.map_err(|e: DbErr| internal(e, "post count"))
}

/// One post with its targets.
#[utoipa::path(get, path = "/posts/{id}", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn show(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    get_post(&app, &a, id).await
}

/// The body of `GET /posts/{id}`, shared with the MCP `get-post` tool.
pub async fn get_post(app: &AppState, a: &Actor, id: Uuid) -> Response {
    let found = async {
        match find(&app.db, a, id).await? {
            Some(p) => one_json(&app.db, a, p).await.map(Some),
            None => Ok(None),
        }
    };
    match found.await {
        Ok(Some(p)) => Json(p).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "post read"),
    }
}

/// What the checks of a create found of one post, by phase: its own rules, what the probes say
/// of its media and cover, and (TikTok) what the account is offered.
struct Check {
    input: PostInput,
    rules: Vec<Problem>,
    probes: Vec<Problem>,
    account: Option<Problem>,
}

impl Check {
    fn ok(&self) -> bool {
        self.rules.is_empty() && self.probes.is_empty() && self.account.is_none()
    }

    /// This post's entry of a report; `accounts` are the set's, as `accounts_in` lists them.
    fn report(&self, accounts: &[(String, Uuid)]) -> PlatformReport {
        let problems: Vec<Problem> = self
            .rules
            .iter()
            .chain(&self.probes)
            .chain(&self.account)
            .cloned()
            .collect();
        PlatformReport {
            platform: self.input.platform.clone(),
            account_ids: accounts
                .iter()
                .filter(|(provider, _)| *provider == self.input.platform)
                .map(|(_, id)| *id)
                .filter(|id| self.input.chosen().is_none_or(|c| c.contains(id)))
                .collect(),
            ok: problems.is_empty(),
            problems,
        }
    }
}

/// Runs every check of a create on `inputs` (the posts of one group, or one post), all of `set`:
/// each post's rules, then every media URL and cover probed once for all, then the TikTok level
/// asked once. A create that refuses stops after the first phase that found a problem, so it
/// calls out for nothing it will not save; with `all` every phase runs for every post (a
/// validate-only report, `on_invalid: "skip"`), where a later phase leaves out what an earlier
/// one already settled: no probe for a platform brain does not know, for a post with too many
/// media items or thread parts, or of a URL that is not `https`, no cover facts for a cover its
/// rules refused, no TikTok call for refused settings.
async fn examine(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    inputs: Vec<PostInput>,
    all: bool,
) -> Result<Vec<Check>, DbErr> {
    let mut checks: Vec<Check> = inputs
        .into_iter()
        .map(|input| Check {
            rules: rule_problems(&input, &app.site.short_link_base),
            probes: Vec::new(),
            account: None,
            input,
        })
        .collect();
    for c in &mut checks {
        c.rules
            .extend(account_problem(a.team.id, set, &c.input).await?);
        c.rules.extend(mention_problem(a, &c.input).await?);
        c.rules
            .extend(upload_problem(app, &app.db, a, &c.input).await?);
    }
    let failed = |checks: &[Check]| checks.iter().any(|c| !c.ok());
    if !all && failed(&checks) {
        return Ok(checks);
    }
    let has = |c: &Check, field: &str| c.rules.iter().any(|p| p.field.as_deref() == Some(field));
    // A post over its platform's media or part count is refused whatever its files are, so
    // none of them is fetched for it.
    let unprobed = |c: &Check| {
        let over = |p: &Problem| matches!(p.code.as_str(), "too_many_images" | "too_many_parts");
        has(c, "platform") || c.rules.iter().any(over)
    };
    let mut urls: Vec<String> = checks
        .iter()
        .filter(|c| !unprobed(c))
        .flat_map(|c| draft_urls(&Draft::from(&c.input)))
        .filter(|u| post::https_url(u))
        .collect();
    urls.sort();
    urls.dedup();
    let probed = probe(app, a.team.id, &urls).await;
    for c in &mut checks {
        if unprobed(c) {
            continue;
        }
        let cover = has(c, "cover");
        let mut found = media_problems(&Draft::from(&c.input), &probed, app.media.max_bytes as u64);
        found.retain(|p| !(cover && p.field.as_deref() == Some("cover")));
        c.probes = found;
    }
    if !all && failed(&checks) {
        return Ok(checks);
    }
    for c in &mut checks {
        let level = tiktok_level(&Draft::from(&c.input)).map(str::to_owned);
        let only = c.input.chosen().map(<[Uuid]>::to_vec);
        if let Some(level) = level.filter(|_| !has(c, "tiktok")) {
            c.account = tiktok_offered(app, a, set, &level, only.as_deref()).await?;
        }
        if c.account.is_none() {
            let d = Draft::from(&c.input);
            c.account = x_off(a, set, &d, only.as_deref()).await?;
        }
        if c.account.is_none() && !has(c, "body") && !has(c, "thread") {
            let d = Draft::from(&c.input);
            c.account = x_short(a, set, &d, only.as_deref()).await?;
        }
        if c.account.is_none() && !has(c, "pinterest") {
            let d = Draft::from(&c.input);
            c.account = pinterest_board(a, set, &d, only.as_deref()).await?;
        }
    }
    Ok(checks)
}

/// The `422` a create answers for what `examine` found: the first problem of the first phase
/// that has one, posts in order.
fn first_refusal(checks: &[Check]) -> Option<Response> {
    let of = |pick: fn(&Check) -> Option<&Problem>| {
        checks
            .iter()
            .find_map(|c| pick(c).map(|p| refusal(&c.input.platform, p)))
    };
    of(|c| c.rules.first())
        .or_else(|| of(|c| c.probes.first()))
        .or_else(|| of(|c| c.account.as_ref()))
}

/// The provider and id of the team's accounts in `set`.
pub(crate) async fn accounts_in(team: Uuid, set: Uuid) -> Result<Vec<(String, Uuid)>, DbErr> {
    Ok(SocialAccount::query()
        .filter(SocialAccount::team_id.eq(team))
        .filter(SocialAccount::in_set(set))
        .order_by(SocialAccount::id.asc())
        .get()
        .await
        .map_err(db_err)?
        .into_iter()
        .map(|a| (a.provider, a.id))
        .collect())
}

/// `insert` for each of `inputs`, in order; a group's refusal names its platform. The caller
/// commits.
async fn insert_all(
    app: &AppState,
    txn: &DatabaseTransaction,
    a: &Actor,
    inputs: &[&PostInput],
    group: Option<Uuid>,
) -> Result<Result<Vec<PostRow>, Response>, DbErr> {
    let mut rows = Vec::with_capacity(inputs.len());
    for one in inputs {
        match insert(app, txn, a, one, group).await? {
            Ok(p) => rows.push(p),
            Err(res) if group.is_some() => return Ok(Err(naming(res, &one.platform).await)),
            Err(res) => return Ok(Err(res)),
        }
    }
    Ok(Ok(rows))
}

/// The validate-only answer for what `examine` found (with `all`). Every post goes through
/// `store` in a transaction that is rolled back, so the post cap and the list are checked by
/// the create's own code and nothing is kept; the first such problem is reported, as a create
/// answers it. A post that failed its checks is stored blank (`stand_in`), so the cap and the
/// list are reported for it too. No team row lock: nothing here is kept to race for the cap.
async fn report(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    checks: &[Check],
    group: Option<Uuid>,
    mut problems: Vec<Problem>,
) -> Result<Response, DbErr> {
    let txn = app.db.begin().await?;
    for c in checks {
        let blank = (!c.ok()).then(|| stand_in(&c.input));
        let input = blank.as_ref().unwrap_or(&c.input);
        if let Err(res) = store(&txn, a, set, input, group).await? {
            problems.push(as_problem(res).await);
            break;
        }
    }
    txn.rollback().await?;
    let accounts = accounts_in(a.team.id, set).await?;
    let platforms: Vec<PlatformReport> = checks.iter().map(|c| c.report(&accounts)).collect();
    Ok(validation(platforms, problems))
}

/// `200` with the validate-only report.
fn validation(platforms: Vec<PlatformReport>, problems: Vec<Problem>) -> Response {
    let ok = problems.is_empty() && platforms.iter().all(|p| p.ok);
    Json(Validation {
        ok,
        platforms,
        problems,
    })
    .into_response()
}

/// `422` for `queue: true` next to `scheduled_at`.
fn queue_with_time() -> Response {
    reply(StatusCode::UNPROCESSABLE_ENTITY, "queue_with_scheduled_at")
}

/// `422` for `queue: true` on a set whose queue has no slot.
fn queue_empty() -> Response {
    reply(StatusCode::UNPROCESSABLE_ENTITY, "queue_empty")
}

/// `422` for `validate_only` in the body of a create.
fn flag_in_body() -> Response {
    let body = serde_json::json!({
        "error": "validate_only_in_body",
        "field": "validate_only",
        "detail": "validate_only is a query parameter: send it as ?validate_only=true, not in the body.",
    });
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

/// Creates a post; `scheduled` with `scheduled_at` (a past time means now), else `draft`. At
/// most 2000 per team. A `422` says what is wrong: `{"error", "platform", "field"}` and, where
/// the check knows them, `part` (the 1-based thread part), `limit`, `actual` and `detail`.
///
/// With `?validate_only=true` no post, media or idempotency record is created (a connected
/// TikTok account's token may be renewed): the same checks run through the same code and
/// the answer is `200` with a `Validation` naming every problem, not only the first. A
/// read-only token may call it, and an `Idempotency-Key` is ignored. The flag is read from the
/// query only: `validate_only` in the body is `422 validate_only_in_body` and creates nothing.
#[utoipa::path(post, path = "/posts", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body = PostInput,
    params(ValidateOnly, ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = Post), (status = 200, body = Validation),
        (status = 401, body = Error), (status = 403, body = Error), (status = 409, body = Error),
        (status = 422, body = Problem)))]
pub async fn create(
    State(app): State<AppState>,
    a: Actor,
    uri: Uri,
    Body(body): Body<Creating<PostInput>>,
) -> Response {
    match validate_only(&uri) {
        Some(_) if body.validate_only => flag_in_body(),
        Some(only) => create_post(&app, &a, body.input, only).await,
        None => reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"),
    }
}

/// The body of `POST /posts`, shared with the MCP `create-post` tool. With `validate_only`
/// nothing is created and the answer is the report.
pub async fn create_post(
    app: &AppState,
    a: &Actor,
    mut input: PostInput,
    validate_only: bool,
) -> Response {
    // Settled now: a new post takes the team's switch unless it says otherwise.
    input.short_links = Some(input.short_links.unwrap_or(a.team.short_links));
    let made = async {
        let queued = input.queue;
        let queue_slot = input.queue_slot;
        if queued && input.scheduled_at.is_some() {
            return Ok(queue_with_time());
        }
        // A post's own rules answer before its set does, as they always did.
        let rules = rule_problems(&input, &app.site.short_link_base);
        if let (false, Some(p)) = (validate_only, rules.first()) {
            return Ok(refusal(&input.platform, p));
        }
        let set = match set_for(a, input.social_set_id).await? {
            Ok(set) => set,
            // Without a set there is no account to ask and no file worth probing.
            Err(res) if validate_only => {
                let (probes, account) = (Vec::new(), None);
                let check = Check {
                    input,
                    rules,
                    probes,
                    account,
                };
                return Ok(validation(
                    vec![check.report(&[])],
                    vec![as_problem(res).await],
                ));
            }
            Err(res) => return Ok(res),
        };
        if queued && !queue::has_slots(set, queue_slot).await? {
            return Ok(queue_empty());
        }
        let mut checks = examine(app, a, set, vec![input], validate_only).await?;
        if validate_only {
            return report(app, a, set, &checks, None, Vec::new()).await;
        }
        if let Some(res) = first_refusal(&checks) {
            return Ok(res);
        }
        let turn = team_turn(a.team.id).await?;
        let txn = app.db.begin().await?;
        if queued {
            let Some(at) = queue::pick(&txn, set, queue_slot).await? else {
                return Ok(queue_empty());
            };
            checks[0].input.scheduled_at = Some(at.fixed_offset());
        }
        let inputs: Vec<&PostInput> = checks.iter().map(|c| &c.input).collect();
        let group = match inputs[0].with_post {
            Some(beside) => match join(&txn, a, set, beside, &inputs[0].platform).await? {
                Ok(group) => Some(group),
                Err(res) => return Ok(res),
            },
            None => None,
        };
        let mut rows = match insert_all(app, &txn, a, &inputs, group).await? {
            Ok(rows) => rows,
            Err(res) => return Ok(res),
        };
        if let Some(beside) = inputs[0].with_post {
            if rows[0].status == "scheduled" && !never_repeats(&rows[0].platform) {
                let rule = Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "UPDATE posts p SET repeat = b.repeat FROM posts b \
                     WHERE p.id = $1 AND b.id = $2 AND b.repeat IS NOT NULL RETURNING p.repeat",
                    [rows[0].id.into(), beside.into()],
                );
                if let Some(r) = txn.query_one_raw(rule).await? {
                    rows[0].repeat = r.try_get("", "repeat")?;
                }
            }
        }
        txn.commit().await?;
        drop(turn);
        let mut one = posts_json(&app.db, a, rows).await?;
        Ok::<_, DbErr>((StatusCode::CREATED, Json(one.remove(0))).into_response())
    };
    made.await.unwrap_or_else(|e| internal(e, "post insert"))
}

/// The group a new `platform` post joins beside `post` (`with_post`), held until `txn` ends. A
/// post that stood alone gets a group of its own here.
async fn join(
    txn: &DatabaseTransaction,
    a: &Actor,
    set: Uuid,
    post: Uuid,
    platform: &str,
) -> Result<Result<Uuid, Response>, DbErr> {
    let sql = |text: &str, values: Vec<crate::database::Value>| {
        Statement::from_sql_and_values(DbBackend::Postgres, text, values)
    };
    let refuse = |code: &str| Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, code)));
    let found = txn
        .query_one_raw(sql(
            "SELECT group_id FROM posts WHERE id = $1 AND team_id = $2 AND social_set_id = $3 \
             AND status IN ('draft', 'scheduled') FOR UPDATE",
            vec![post.into(), a.team.id.into(), set.into()],
        ))
        .await?;
    let Some(found) = found else {
        return refuse("invalid_with_post");
    };
    let group = found
        .try_get::<Option<Uuid>>("", "group_id")?
        .unwrap_or_else(Uuid::now_v7);
    txn.execute_raw(sql(
        "UPDATE posts SET group_id = $2 WHERE id = $1 AND group_id IS NULL",
        vec![post.into(), group.into()],
    ))
    .await?;
    // Two at once for one group wait here, so the second sees the first's platform.
    txn.query_all_raw(sql(
        "SELECT id FROM posts WHERE group_id = $1 ORDER BY id FOR UPDATE",
        vec![group.into()],
    ))
    .await?;
    let taken = txn
        .query_one_raw(sql(
            "SELECT 1 AS one FROM posts WHERE group_id = $1 AND platform = $2 \
             AND status <> 'deleted' LIMIT 1",
            vec![group.into(), platform.into()],
        ))
        .await?;
    if taken.is_some() {
        return refuse("platform_in_group");
    }
    Ok(Ok(group))
}

/// Checks and inserts one new post in `txn`, then puts it in its list. Every create runs this:
/// `POST /posts` and each post of a group. The caller commits.
async fn insert(
    app: &AppState,
    txn: &DatabaseTransaction,
    a: &Actor,
    input: &PostInput,
    group_id: Option<Uuid>,
) -> Result<Result<PostRow, Response>, DbErr> {
    let set = match checked(a, input, &app.site.short_link_base).await? {
        Ok(set) => set,
        Err(res) => return Ok(Err(res)),
    };
    // Again in the transaction, holding the uploads until it commits.
    if let Some(p) = upload_problem(app, txn, a, input).await? {
        return Ok(Err(refusal(&input.platform, &p)));
    }
    // The team row lock keeps concurrent creates under the cap.
    txn.execute_raw(crate::database::Statement::from_sql_and_values(
        crate::database::DbBackend::Postgres,
        "SELECT 1 FROM teams WHERE id = $1 FOR UPDATE",
        [a.team.id.into()],
    ))
    .await?;
    store(txn, a, set, input, group_id).await
}

/// `input` with nothing of the post itself, for `report`: a row the table takes whatever was
/// wrong with the post, with the time, list and position the cap and list checks read.
fn stand_in(input: &PostInput) -> PostInput {
    PostInput {
        social_set_id: input.social_set_id,
        platform: "bluesky".into(),
        account_ids: None,
        body: String::new(),
        media: Vec::new(),
        media_alt: None,
        thread: Vec::new(),
        first_comment: None,
        cover: None,
        tiktok: None,
        youtube: None,
        pinterest: None,
        instagram: None,
        utm: None,
        short_links: None,
        scheduled_at: input.scheduled_at,
        queue: false,
        queue_slot: None,
        list_id: input.list_id,
        position: input.position,
        label_ids: input.label_ids.clone(),
        with_post: None,
    }
}

/// The part of `insert` after its checks: the post cap, the row in `set`, then its list.
async fn store(
    txn: &DatabaseTransaction,
    a: &Actor,
    set: Uuid,
    input: &PostInput,
    group_id: Option<Uuid>,
) -> Result<Result<PostRow, Response>, DbErr> {
    if live_posts(txn, a.team.id, group_id).await? >= MAX_POSTS {
        return Ok(Err(reply(StatusCode::CONFLICT, "too_many_posts")));
    }
    let (approval, approval_by, approval_at) =
        approval_for(a, input.scheduled_at.is_some(), &input.platform);
    let now = timestamp_of(Utc::now());
    let row = PostRow {
        id: Uuid::now_v7(),
        team_id: a.team.id,
        social_set_id: set,
        platform: input.platform.clone(),
        body: input.body.clone(),
        media: serde_json::json!(input.media),
        media_alt: stored_alt(input),
        thread: stored_thread(input),
        first_comment: stored_comment(input),
        cover: stored_cover(input),
        tiktok: stored_tiktok(input),
        youtube: stored_youtube(input),
        pinterest: stored_pinterest(input),
        instagram: stored_instagram(input),
        utm: stored_utm(input, a.team.utm.as_ref(), None),
        short_links: Some(input.short_links.unwrap_or(a.team.short_links)),
        account_ids: stored_accounts(input),
        status: status_for(input).into(),
        scheduled_at: when(input).map(timestamp_of),
        created_by: a.user_id,
        group_id,
        approval: approval.map(Into::into),
        approval_by,
        approval_at: approval_at.map(timestamp_of),
        created_at: now,
        updated_at: now,
        ..PostRow::default()
    };
    let p = row.insert_on(txn).await?;
    // A member's scheduled post waits for an owner or admin: tell them once (post_mail).
    if p.approval.as_deref() == Some("pending") {
        crate::mail::post_mail::queue_awaiting(txn, p.id).await?;
    }
    if let Some(list) = input.list_id {
        if let Err(res) = lists::place(txn, a, list, &p, input.position).await? {
            return Ok(Err(res));
        }
    }
    if let Some(ids) = &input.label_ids {
        if let Err(res) = labels::attach(txn, a, p.id, ids).await? {
            return Ok(Err(res));
        }
    }
    Ok(Ok(p))
}

/// Creates one post per platform of a set in one transaction, tied by a new `group_id`; each is
/// checked as in `POST /posts`. Any failure creates nothing and answers that post's error with
/// its `platform`, e.g. `422 {"error":"too_long","platform":"bluesky","field":"body","limit":300,
/// "actual":412,"detail":"..."}`. With `on_invalid: "skip"` an invalid platform is left out
/// instead and listed in `skipped`, unless every platform is invalid.
///
/// With `?validate_only=true` no post, group, media or idempotency record is created (a
/// connected TikTok account's token may be renewed): the same checks run through the same code and
/// the answer is `200` with a `Validation` naming every problem of every platform. A read-only
/// token may call it, and an `Idempotency-Key` is ignored. The flag is read from the query only:
/// `validate_only` in the body is `422 validate_only_in_body` and creates nothing.
#[utoipa::path(post, path = "/post-groups", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body = PostGroupInput,
    params(ValidateOnly, ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = CreatedGroup), (status = 200, body = Validation),
        (status = 401, body = Error), (status = 403, body = Error), (status = 404, body = Error),
        (status = 409, body = Error), (status = 422, body = Problem)))]
pub async fn create_group(
    State(app): State<AppState>,
    a: Actor,
    uri: Uri,
    Body(body): Body<Creating<PostGroupInput>>,
) -> Response {
    match validate_only(&uri) {
        Some(_) if body.validate_only => flag_in_body(),
        Some(only) => create_post_group(&app, &a, body.input, only).await,
        None => reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"),
    }
}

/// The body of `POST /post-groups`, shared with the MCP `create-post-group` tool. With
/// `validate_only` nothing is created and the answer is the report.
pub async fn create_post_group(
    app: &AppState,
    a: &Actor,
    input: PostGroupInput,
    validate_only: bool,
) -> Response {
    create_group_guarded(app, a, input, validate_only, None).await
}

/// `create_post_group` with a `guard` statement run first in the group's transaction: when it
/// changes no row nothing is created and the answer is `409 guard_failed`. A feed marks its item
/// seen this way, so the group and the mark are saved together or not at all (`feeds::check`).
pub(crate) async fn create_group_guarded(
    app: &AppState,
    a: &Actor,
    input: PostGroupInput,
    validate_only: bool,
    guard: Option<Statement>,
) -> Response {
    let made = async {
        // Without the set or a platform there is nothing to check a post against, so these two
        // end a validate-only report too.
        let stop = |res: Response| async move {
            if validate_only {
                validation(Vec::new(), vec![as_problem(res).await])
            } else {
                res
            }
        };
        if input.queue && input.scheduled_at.is_some() {
            return Ok(queue_with_time());
        }
        let set = match set_for(a, input.social_set_id).await? {
            Ok(set) => set,
            Err(res) => return Ok(stop(res).await),
        };
        if input.queue && !queue::has_slots(set, input.queue_slot).await? {
            return Ok(queue_empty());
        }
        let chosen = match input.account_ids.as_ref().filter(|ids| !ids.is_empty()) {
            Some(ids) => {
                let found = accounts_in(a.team.id, set).await?;
                let of = |id: &Uuid| {
                    found
                        .iter()
                        .find(|(_, a)| a == id)
                        .map(|(p, a)| (p.clone(), *a))
                };
                let Some(chosen) = ids.iter().map(of).collect::<Option<Vec<_>>>() else {
                    let res = reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_accounts");
                    return Ok(stop(res).await);
                };
                Some(chosen)
            }
            None => None,
        };
        let mut platforms = match (&input.platforms, &chosen) {
            (Some(p), _) => p.clone(),
            (None, Some(c)) => c.iter().map(|(p, _)| p.clone()).collect(),
            // Only platforms brain publishes to, so an account connected early breaks nothing.
            (None, None) => connected_platforms(a.team.id, set)
                .await?
                .into_iter()
                .filter(|p| publish::publisher(app, p).is_some())
                .collect(),
        };
        let mut seen = HashSet::new();
        platforms.retain(|p| seen.insert(p.clone()));
        if platforms.is_empty() {
            return Ok(stop(reply(StatusCode::UNPROCESSABLE_ENTITY, "no_accounts")).await);
        }
        let mut problems = Vec::new();
        if input.overrides.keys().any(|p| !platforms.contains(p)) {
            if !validate_only {
                return Ok(reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_override"));
            }
            // No `field`, as the create's own `422` has none.
            problems.push(Problem {
                code: "invalid_override".into(),
                ..Default::default()
            });
        }
        let inputs = platforms
            .into_iter()
            .map(|platform| {
                let o = input.overrides.get(&platform);
                PostInput {
                    social_set_id: Some(set),
                    body: o
                        .and_then(|o| o.body.clone())
                        .unwrap_or_else(|| input.body.clone()),
                    media: o
                        .and_then(|o| o.media.clone())
                        .unwrap_or_else(|| input.media.clone()),
                    // An override with its own media has its own alt texts, never the group's.
                    media_alt: match o.and_then(|o| o.media.as_ref().map(|_| &o.media_alt)) {
                        Some(own) => own.clone(),
                        None => o
                            .and_then(|o| o.media_alt.clone())
                            .or_else(|| input.media_alt.clone()),
                    },
                    thread: o
                        .and_then(|o| o.thread.clone())
                        .unwrap_or_else(|| input.thread.clone()),
                    first_comment: o
                        .and_then(|o| o.first_comment.clone())
                        .or_else(|| input.first_comment.clone()),
                    cover: o
                        .and_then(|o| o.cover.clone())
                        .or_else(|| input.cover.clone()),
                    tiktok: o
                        .and_then(|o| o.tiktok.clone())
                        .or_else(|| input.tiktok.clone().filter(|_| platform == "tiktok")),
                    youtube: o
                        .and_then(|o| o.youtube.clone())
                        .or_else(|| input.youtube.clone().filter(|_| platform == "youtube")),
                    pinterest: o
                        .and_then(|o| o.pinterest.clone())
                        .or_else(|| input.pinterest.clone().filter(|_| platform == "pinterest")),
                    instagram: o
                        .and_then(|o| o.instagram.clone())
                        .or_else(|| input.instagram.clone().filter(|_| platform == "instagram")),
                    utm: o.and_then(|o| o.utm.clone()).or_else(|| input.utm.clone()),
                    // Settled now, like a single post's: its own, the group's, else the team's.
                    short_links: Some(
                        o.and_then(|o| o.short_links)
                            .or(input.short_links)
                            .unwrap_or(a.team.short_links),
                    ),
                    // A platform none of the chosen accounts is on goes to every account of it.
                    account_ids: chosen.as_ref().and_then(|c| {
                        let mine: Vec<Uuid> = c
                            .iter()
                            .filter(|(p, _)| *p == platform)
                            .map(|(_, id)| *id)
                            .collect();
                        (!mine.is_empty()).then_some(Some(mine))
                    }),
                    platform,
                    scheduled_at: input.scheduled_at,
                    queue: false,
                    queue_slot: None,
                    list_id: input.list_id,
                    position: input.position,
                    label_ids: input.label_ids.clone(),
                    with_post: None,
                }
            })
            .collect();
        // Every post passes its own rules before anything is called, and every call is made
        // before anything is written, outside the transaction.
        let skip = input.on_invalid == OnInvalid::Skip;
        let mut checks = examine(app, a, set, inputs, validate_only || skip).await?;
        // The posts that are created follow each other in the list, whatever is left out.
        for (i, c) in (0i32..).zip(checks.iter_mut().filter(|c| c.ok())) {
            c.input.position = c.input.position.map(|p| p.saturating_add(i));
        }
        let group = Uuid::now_v7();
        if validate_only {
            return report(app, a, set, &checks, Some(group), problems).await;
        }
        if checks.iter().all(|c| !c.ok()) || !skip {
            if let Some(res) = first_refusal(&checks) {
                return Ok(res);
            }
        }
        let turn = team_turn(a.team.id).await?;
        let txn = app.db.begin().await?;
        if let Some(guard) = guard {
            if txn.execute_raw(guard).await?.rows_affected() == 0 {
                return Ok(reply(StatusCode::CONFLICT, "guard_failed"));
            }
        }
        if input.queue {
            let Some(at) = queue::pick(&txn, set, input.queue_slot).await? else {
                return Ok(queue_empty());
            };
            for c in &mut checks {
                c.input.scheduled_at = Some(at.fixed_offset());
            }
        }
        let valid: Vec<&PostInput> = checks.iter().filter(|c| c.ok()).map(|c| &c.input).collect();
        let rows = match insert_all(app, &txn, a, &valid, Some(group)).await? {
            Ok(rows) => rows,
            Err(res) => return Ok(res),
        };
        txn.commit().await?;
        drop(turn);
        let skipped = if valid.len() < checks.len() {
            let accounts = accounts_in(a.team.id, set).await?;
            let left_out = checks.iter().filter(|c| !c.ok());
            left_out.map(|c| c.report(&accounts)).collect()
        } else {
            Vec::new()
        };
        let group = group_json(&app.db, a, group, rows).await?;
        let body = CreatedGroup { group, skipped };
        Ok::<_, DbErr>((StatusCode::CREATED, Json(body)).into_response())
    };
    made.await.unwrap_or_else(|e| {
        let busy = matches!(&e, DbErr::Query(e) if e.is::<TeamBusy>());
        let mut res = internal(e, "post group insert");
        if busy {
            // For a feed (`feeds::post_item`); who called the API gets the same answer as ever.
            res.extensions_mut().insert(TeamBusy);
        }
        res
    })
}

/// The group's posts with their targets, and how many targets it will have in all.
async fn group_json(
    db: &impl ConnectionTrait,
    a: &Actor,
    group_id: Uuid,
    rows: Vec<PostRow>,
) -> Result<PostGroup, DbErr> {
    let posts = posts_json(db, a, rows).await?;
    let mut expected_targets = 0;
    for p in &posts {
        expected_targets += if p.targets.is_empty() {
            let mut sel = SocialAccount::query()
                .filter(SocialAccount::team_id.eq(a.team.id))
                .filter(SocialAccount::provider.eq(p.platform.as_str()))
                .filter(SocialAccount::in_set(p.social_set_id));
            if let Some(ids) = &p.account_ids {
                sel = sel.filter(SocialAccount::id.is_in(ids.to_vec()));
            }
            sel.count().await.map_err(db_err)?
        } else {
            p.targets.len() as u64
        };
    }
    Ok(PostGroup {
        group_id,
        posts,
        expected_targets,
    })
}

/// The live posts of a group the caller may see, in creation order.
async fn group_rows(
    db: &impl ConnectionTrait,
    a: &Actor,
    group_id: Uuid,
) -> Result<Vec<PostRow>, DbErr> {
    PostRow::select_on(
        db,
        "SELECT * FROM posts WHERE group_id = $1 AND team_id = $2 \
         AND social_set_id IN (SELECT id FROM social_sets WHERE deleted_at IS NULL) \
         AND ($3::uuid IS NULL OR social_set_id = $3) ORDER BY created_at, id",
        vec![group_id.into(), a.team.id.into(), scope_of(a)],
    )
    .await
}

/// One post group: its posts with their targets, and `expected_targets`, so a client can tell
/// when every target has reported. `404` for a group of another team, outside a set token's
/// set, or in a deleted set.
#[utoipa::path(get, path = "/post-groups/{group_id}", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("group_id" = Uuid, Path)),
    responses((status = 200, body = PostGroup), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn show_group(
    State(app): State<AppState>,
    a: Actor,
    Path(group_id): Path<Uuid>,
) -> Response {
    let found = async {
        let rows = group_rows(&app.db, &a, group_id).await?;
        if rows.is_empty() {
            return Ok(None);
        }
        group_json(&app.db, &a, group_id, rows).await.map(Some)
    };
    match found.await {
        Ok(Some(g)) => Json(g).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "post group read"),
    }
}

/// The platforms of the team's accounts in `set`, by name.
async fn connected_platforms(team: Uuid, set: Uuid) -> Result<Vec<String>, DbErr> {
    let mut platforms: Vec<String> = SocialAccount::query()
        .filter(SocialAccount::team_id.eq(team))
        .filter(SocialAccount::in_set(set))
        .get()
        .await
        .map_err(db_err)?
        .into_iter()
        .map(|a| a.provider)
        .collect();
    platforms.sort();
    platforms.dedup();
    Ok(platforms)
}

/// An error answer with `"platform"` added to its JSON body.
async fn naming(res: Response, platform: &str) -> Response {
    let status = res.status();
    let body = to_bytes(res.into_body(), usize::MAX).await.ok();
    let mut v: serde_json::Value = body
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({"error": "internal"}));
    v["platform"] = platform.into();
    (status, Json(v)).into_response()
}

/// Replaces a `draft` or `scheduled` post's set, platform, body, media, thread, first comment, cover and time; anything else
/// is `409 not_editable`. Its repeat rule stays, unless the post becomes a draft or a TikTok post. While the team requires approval, a member's edit of a scheduled post
/// puts it back to `approval: "pending"` and a manager's or a token's leaves it `approved`.
#[utoipa::path(put, path = "/posts/{id}", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body = PostInput,
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
pub async fn update(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    Body(input): Body<PostInput>,
) -> Response {
    update_post(&app, &a, id, input).await
}

/// The body of `PUT /posts/{id}`, shared with the MCP `update-post` tool.
pub async fn update_post(app: &AppState, a: &Actor, id: Uuid, mut input: PostInput) -> Response {
    if input.queue {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "queue_not_supported");
    }
    let saved = async {
        let Some(found) = find(&app.db, a, id).await? else {
            return Ok(Err(not_found()));
        };
        if !editable(&found.status) {
            return Ok(Err(reply(StatusCode::CONFLICT, "not_editable")));
        }
        // Absent keeps the stored list as it is, gone accounts included (publishing gives each a
        // failed target); only `null` or `[]` resets to every one. The checks see the accounts of
        // the list still in the set, or every account when none is.
        keep_alts(&mut input, &found);
        // An edit that does not say keeps the post's setting; a post from before the setting
        // stays without short links, whatever the team's switch says now.
        input.short_links = Some(input.short_links.or(found.short_links).unwrap_or(false));
        let kept = input
            .account_ids
            .is_none()
            .then(|| found.account_ids.clone());
        if kept.is_some() {
            let stored: Option<Vec<Uuid>> = found
                .account_ids
                .clone()
                .and_then(|v| serde_json::from_value(v).ok());
            let set = input.social_set_id.unwrap_or(found.social_set_id);
            let live = accounts_in(a.team.id, set).await?;
            let fits = |id: &Uuid| live.iter().any(|(p, l)| l == id && *p == input.platform);
            input.account_ids = Some(stored.map(|ids| ids.into_iter().filter(fits).collect()));
        }
        if let Some(p) = own_mention(&found, &input).await? {
            return Ok(Err(refusal(&input.platform, &p)));
        }
        let set = match checked_fully(app, a, &input).await? {
            Ok(set) => set,
            Err(res) => return Ok(Err(res)),
        };
        // An edit is a new version: a member's goes back to `pending`, a manager's is approved.
        let (approval, approval_by, approval_at) =
            approval_for(a, input.scheduled_at.is_some(), &input.platform);
        let txn = app.db.begin().await?;
        // Again in the transaction, holding the uploads until it commits.
        if let Some(p) = upload_problem(app, &txn, a, &input).await? {
            return Ok(Err(refusal(&input.platform, &p)));
        }
        // One conditional statement, so a tick claiming the post cannot interleave.
        // Only a scheduled post that is not TikTok's or YouTube's repeats.
        let drop_rule = input.scheduled_at.is_none() || never_repeats(&input.platform);
        let update = format!(
            "UPDATE posts SET {}social_set_id = $1, platform = $2, body = $3, media = $4, \
             media_alt = $5, thread = $6, first_comment = $7, cover = $8, tiktok = $9, \
             youtube = $10, pinterest = $11, instagram = $12, utm = $13, short_links = $14, \
             account_ids = $15, status = $16, scheduled_at = $17, approval = $18, \
             approval_note = NULL, approval_by = $19, approval_at = $20, updated_at = $21 \
             WHERE id = $22 AND status IN ('draft', 'scheduled') \
             AND ($23::uuid IS NULL OR social_set_id = $23)",
            if drop_rule { "repeat = NULL, " } else { "" }
        );
        let done = txn
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                update,
                [
                    set.into(),
                    input.platform.clone().into(),
                    input.body.clone().into(),
                    serde_json::json!(input.media).into(),
                    stored_alt(&input).into(),
                    stored_thread(&input).into(),
                    stored_comment(&input).into(),
                    stored_cover(&input).into(),
                    stored_tiktok(&input).into(),
                    stored_youtube(&input).into(),
                    stored_pinterest(&input).into(),
                    stored_instagram(&input).into(),
                    stored_utm(&input, a.team.utm.as_ref(), found.utm.as_ref()).into(),
                    input.short_links.into(),
                    kept.unwrap_or_else(|| stored_accounts(&input)).into(),
                    status_for(&input).into(),
                    when(&input).into(),
                    approval.into(),
                    approval_by.into(),
                    approval_at.into(),
                    Utc::now().fixed_offset().into(),
                    id.into(),
                    scope_of(a),
                ],
            ))
            .await?;
        if done.rows_affected() == 0 {
            return Ok(Err(reply(StatusCode::CONFLICT, "not_editable")));
        }
        // An edit that leaves it waiting for approval tells the owners and admins once.
        if approval == Some("pending") {
            crate::mail::post_mail::queue_awaiting(&txn, id).await?;
        } else if found.approval.as_deref() == Some("pending") {
            crate::mail::post_mail::request_over(&txn, &[id]).await?;
        }
        // A post moved to another set leaves the lists tied to its old set.
        let leave = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM post_list_items i USING post_lists l WHERE i.list_id = l.id \
             AND i.post_id = $1 AND l.social_set_id IS NOT NULL AND l.social_set_id <> $2",
            [id.into(), set.into()],
        );
        txn.execute_raw(leave).await?;
        if let Some(list) = input.list_id {
            let Some(p) = find(&txn, a, id).await? else {
                return Ok(Err(not_found()));
            };
            if let Err(res) = lists::place(&txn, a, list, &p, input.position).await? {
                return Ok(Err(res));
            }
        }
        if let Some(ids) = &input.label_ids {
            if let Err(res) = labels::attach(&txn, a, id, ids).await? {
                return Ok(Err(res));
            }
        }
        txn.commit().await?;
        match find(&app.db, a, id).await? {
            Some(p) => one_json(&app.db, a, p).await.map(Ok),
            None => Ok(Err(not_found())),
        }
    };
    match saved.await {
        Ok(Ok(p)) => Json(p).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "post update"),
    }
}

/// Publishes a `draft` or `scheduled` post now: `scheduled_at` becomes now and the post is
/// claimed (`queued`) and sent in the background. `202` with the queued post; poll it for the
/// result. At most 10 publish or take-down calls a minute per user; with scheduled posts, at
/// most 100 published a day per team (`429 publish_quota`). While the team requires approval, a
/// member publishes only an `approved` post: anything else is `403 approval_required`, as is a
/// `rejected` post for anyone, whatever the team requires. A manager's or a token's publish of a
/// `pending` post approves it. A post with a repeat rule yields its next copy here, as when the
/// scheduler takes it: the copy keeps the time of day the post was scheduled at.
#[utoipa::path(post, path = "/posts/{id}/publish", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 202, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 429, body = Error)))]
pub async fn publish_now(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    if !app.limiters.post.hit(&app.db, a.key()).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    if let Some(res) = crate::http::handlers::billing::needs_plan(&app, a.team.id).await {
        return res;
    }
    let claimed = async {
        let Some(post) = find(&app.db, &a, id).await? else {
            return Ok(Err(not_found()));
        };
        if needs_person(&a, &post.platform) {
            return Ok(Err(person_only()));
        }
        // A rejection outlives the switch and binds managers too: approve or edit it first.
        let held = a.team.require_approval && !a.role.manages();
        let approval = post.approval.as_deref();
        if approval == Some("rejected") || (held && approval != Some("approved")) {
            return Ok(Err(reply(StatusCode::FORBIDDEN, "approval_required")));
        }
        // A manager publishing a `pending` post approves it.
        let manages = a.role.manages();
        // The claim and its hit of the daily cap (shared with scheduled publishes) commit
        // together. `quota_reserved = $2` keeps a stale read from skipping the reserve. A client's
        // answer to the post as it is stays its answer, though its time changes.
        let claim = Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "WITH answers AS ({}) \
             UPDATE posts p SET status = 'queued', quota_reserved = true, \
             scheduled_at = now(), updated_at = now(), \
             approval = CASE WHEN $5 AND p.approval = 'pending' THEN 'approved' \
                        ELSE p.approval END, \
             approval_by = CASE WHEN $5 AND p.approval = 'pending' THEN $6 \
                           ELSE p.approval_by END, \
             approval_at = CASE WHEN $5 AND p.approval = 'pending' THEN now() \
                           ELSE p.approval_at END \
             WHERE p.id = $1 AND p.status IN ('draft', 'scheduled') AND p.quota_reserved = $2 \
             AND ($3::uuid IS NULL OR p.social_set_id = $3) \
             AND p.approval IS DISTINCT FROM 'rejected' \
             AND (NOT $4 OR p.approval = 'approved') \
             AND EXISTS (SELECT 1 FROM social_sets s \
                         WHERE s.id = p.social_set_id AND s.deleted_at IS NULL)",
                crate::http::handlers::review::keep_answers()
            ),
            [
                id.into(),
                post.quota_reserved.into(),
                a.set_id().into(),
                held.into(),
                manages.into(),
                a.user_id.into(),
            ],
        );
        // The claim sets `scheduled_at` to now; a repeat rule counts from the time it had.
        let repeats = post.scheduled_at.map(|at| (id, chrono_of(at)));
        let reserved =
            publish::reserve_and(&app.db, a.team.id, post.quota_reserved, claim, repeats).await?;
        match reserved {
            publish::Quota::Reserved => {}
            publish::Quota::Over => {
                return Ok(Err(reply(StatusCode::TOO_MANY_REQUESTS, "publish_quota")))
            }
            publish::Quota::Lost => return Ok(Err(reply(StatusCode::CONFLICT, "not_editable"))),
        }
        match find(&app.db, &a, id).await? {
            Some(p) => one_json(&app.db, &a, p).await.map(Ok),
            None => Ok(Err(not_found())),
        }
    };
    match claimed.await {
        Ok(Ok(p)) => {
            let app = app.clone();
            crate::http::task::spawn(async move {
                if let Err(e) = publish::publish_post(&app, id).await {
                    tracing::error!(error = %e, post = %id, "publish now failed");
                }
            });
            (StatusCode::ACCEPTED, Json(p)).into_response()
        }
        Ok(Err(res)) => res,
        Err(e) => internal(e, "post publish"),
    }
}

/// The body of `PUT` (`rule`) and `DELETE /posts/{id}/repeat`, shared with the MCP
/// `set-post-repeat` and `clear-post-repeat` tools.
pub async fn set_repeat(app: &AppState, a: &Actor, id: Uuid, rule: Option<Repeat>) -> Response {
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    if let Some(field) = rule.as_ref().and_then(Repeat::invalid) {
        let body = serde_json::json!({"error": "invalid_repeat", "field": field});
        return (unprocessable, Json(body)).into_response();
    }
    // `day` is brain's own note on a copy, never a caller's.
    let rule = rule.map(|r| Repeat {
        day: None,
        time: None,
        ..r
    });
    let saved = async {
        let Some(found) = find(&app.db, a, id).await? else {
            return Ok(not_found());
        };
        if needs_person(a, &found.platform) {
            return Ok(person_only());
        }
        if found.status != "scheduled" {
            return Ok(reply(StatusCode::CONFLICT, "not_scheduled"));
        }
        if rule.is_some() && never_repeats(&found.platform) {
            return Ok(reply(unprocessable, "repeat_not_supported"));
        }
        // The post and the other scheduled posts of its group: one edit, by this actor. A
        // rejected post stays rejected, and clearing a rule asks and approves nothing.
        let (approval, approval_by, approval_at) = approval_for(a, true, &found.platform);
        let ruled = rule.is_some();
        let mut values: Vec<crate::database::Value> = vec![
            Utc::now().fixed_offset().into(),
            id.into(),
            found.group_id.into(),
            a.team.id.into(),
            scope_of(a),
        ];
        let (change, only) = match rule {
            Some(rule) => {
                values.extend([
                    rule.stored().into(),
                    approval.into(),
                    approval_by.into(),
                    approval_at.into(),
                ]);
                (
                    "repeat = $6, \
                     approval = CASE WHEN approval = 'rejected' THEN approval ELSE $7 END, \
                     approval_note = CASE WHEN approval = 'rejected' THEN approval_note END, \
                     approval_by = CASE WHEN approval = 'rejected' THEN approval_by ELSE $8 END, \
                     approval_at = CASE WHEN approval = 'rejected' THEN approval_at ELSE $9 END",
                    " AND platform NOT IN ('tiktok', 'youtube')",
                )
            }
            None => ("repeat = NULL", ""),
        };
        let txn = app.db.begin().await?;
        library::lock(&txn, "repeats", a.team.id).await?;
        let changed = txn
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                format!(
                    "UPDATE posts SET {change}, updated_at = $1 \
                     WHERE (id = $2 OR group_id = $3) AND team_id = $4 \
                     AND social_set_id IN (SELECT id FROM social_sets WHERE deleted_at IS NULL) \
                     AND status = 'scheduled' AND ($5::uuid IS NULL OR social_set_id = $5){only} \
                     RETURNING id"
                ),
                values,
            ))
            .await?
            .iter()
            .map(|r| r.try_get("", "id"))
            .collect::<Result<Vec<Uuid>, DbErr>>()?;
        // None: a tick took the post meanwhile.
        if changed.is_empty() {
            return Ok(reply(StatusCode::CONFLICT, "not_scheduled"));
        }
        let repeating: i64 = txn
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT count(*) AS n FROM posts WHERE team_id = $1 AND repeat IS NOT NULL",
                [a.team.id.into()],
            ))
            .await?
            .map(|r| r.try_get("", "n"))
            .transpose()?
            .unwrap_or(0);
        let repeating = repeating as u64;
        // Dropping the transaction undoes the change.
        if repeating > MAX_REPEATS {
            return Ok(reply(unprocessable, "too_many_repeats"));
        }
        // As a save does: ask for the posts that wait now, or end the request this one answered.
        if ruled && approval == Some("pending") {
            for post in changed {
                crate::mail::post_mail::queue_awaiting(&txn, post).await?;
            }
        } else if ruled {
            crate::mail::post_mail::request_over(&txn, &changed).await?;
        }
        txn.commit().await?;
        match find(&app.db, a, id).await? {
            Some(p) => Ok(Json(one_json(&app.db, a, p).await?).into_response()),
            None => Ok(not_found()),
        }
    };
    saved
        .await
        .unwrap_or_else(|e: DbErr| internal(e, "post repeat"))
}

/// Makes a `scheduled` post repeat: when it is taken to publish (by the scheduler or publish now),
/// the next copy is scheduled `interval` days, weeks or months later (a month keeps the day of the
/// month, or uses the month's last day; every step keeps the time of day in the set's queue time
/// zone, UTC without one; a time already past is skipped), carrying the rule with `remaining` one
/// lower, and this post's rule is cleared. A post with `remaining: 1` yields its last copy, which
/// has no rule, so `remaining: N` makes N copies in all. No copy is made once the next time is
/// after `until`. The copy has the post's set, platform, content and `approval`, is in no list and
/// has no public page; copies of one group share a new `group_id`.
///
/// The rule is set on every other `scheduled` post of the post's group too. Any member may set it;
/// it counts as an edit, so a member's puts the posts back to `approval: "pending"` while the team
/// requires approval, but a `rejected` post stays rejected. `409 not_scheduled` for a post that is
/// not `scheduled`, `422 repeat_not_supported` for a TikTok post (TikTok needs a person to confirm
/// every post), `422 {"error":"invalid_repeat","field"}` for a value out of range, `422
/// too_many_repeats` over 200 posts with a rule per team.
#[utoipa::path(put, path = "/posts/{id}/repeat", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body = Repeat,
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
pub async fn put_repeat(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    Body(rule): Body<Repeat>,
) -> Response {
    set_repeat(&app, &a, id, Some(rule)).await
}

/// Clears the repeat rule of a `scheduled` post and of the other `scheduled` posts of its
/// group. Their `approval` stays as it is. `409 not_scheduled` for any other post.
#[utoipa::path(delete, path = "/posts/{id}/repeat", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error)))]
pub async fn delete_repeat(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    set_repeat(&app, &a, id, None).await
}

/// Deletes a post. `draft`, `scheduled` or `failed` (nothing of it is on any network): removed
/// (`204`). `published`: taken down from every account and kept as `deleted` (`200`); when an
/// account cannot take it down, `422 {"error":"takedown_failed","message"}` says what to do, and
/// a retry only tries what is still up. `queued`: `409 not_deletable`.
#[utoipa::path(delete, path = "/posts/{id}", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 204), (status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn destroy(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    delete_post(&app, &a, id).await
}

/// Takes a `published` post down and frees its media once it is gone. `Ok(Err(message))` says
/// what stayed up and what to do about it; a retry only tries what is still up.
async fn take_down(app: &AppState, post: &PostRow) -> Result<Result<(), String>, DbErr> {
    let problems = publish::takedown(app, post).await?;
    if !problems.is_empty() {
        return Ok(Err(problems.join(" ")));
    }
    app.media.release_post(&app.db, post.id).await;
    Ok(Ok(()))
}

/// Takes down every `published` post of a group, one after another, and answers `200` with
/// what happened to each platform in `results`, failures included: one platform that cannot
/// be taken down (TikTok has no delete call) does not stop the others. A post already taken
/// down is not called again, and a target that came down stays down, so calling this again
/// only tries what is still up. At most 10 publish, retry or take-down calls a minute per user;
/// the whole group counts as one.
#[utoipa::path(post, path = "/post-groups/{group_id}/takedown", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("group_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = GroupTakedown), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 429, body = Error)))]
pub async fn takedown_group(
    State(app): State<AppState>,
    a: Actor,
    Path(group_id): Path<Uuid>,
) -> Response {
    takedown_post_group(&app, &a, group_id).await
}

/// The body of `POST /post-groups/{group_id}/takedown`, shared with the MCP
/// `takedown-post-group` tool.
pub async fn takedown_post_group(app: &AppState, a: &Actor, group_id: Uuid) -> Response {
    let done = async {
        let found = group_rows(&app.db, a, group_id).await?;
        if found.is_empty() {
            return Ok(not_found());
        }
        let published = found.iter().any(|p| p.status == "published");
        if published && !app.limiters.post.hit(&app.db, a.key()).await {
            return Ok(reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        let mut results = Vec::new();
        for p in &found {
            let (state, message) = match p.status.as_str() {
                "published" if needs_person(a, &p.platform) => (
                    "failed",
                    Some("A person has to take a YouTube video down in SocialReins.".to_owned()),
                ),
                "published" => match take_down(app, p).await? {
                    Ok(()) => ("taken_down", None),
                    Err(message) => ("failed", Some(message)),
                },
                "deleted" => ("already_gone", None),
                _ => ("not_published", None),
            };
            results.push(TakedownResult {
                post_id: p.id,
                platform: p.platform.clone(),
                state: state.into(),
                message,
            });
        }
        let rows = group_rows(&app.db, a, group_id).await?;
        let group = group_json(&app.db, a, group_id, rows).await?;
        Ok::<_, DbErr>(Json(GroupTakedown { group, results }).into_response())
    };
    done.await
        .unwrap_or_else(|e| internal(e, "post group takedown"))
}

/// The body of `DELETE /posts/{id}`, shared with the MCP `delete-post` tool.
pub async fn delete_post(app: &AppState, a: &Actor, id: Uuid) -> Response {
    let found = match find(&app.db, a, id).await {
        Ok(Some(p)) => p,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "post read"),
    };
    match found.status.as_str() {
        "draft" | "scheduled" | "failed" => {
            // A failed post some of whose targets are up (a retry after a partial send) stays:
            // deleting it would lose what to take down.
            let gone = app
                .db
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "DELETE FROM posts WHERE id = $1 AND status IN ('draft', 'scheduled', 'failed') \
                     AND (posts.status <> 'failed' OR NOT EXISTS (SELECT 1 FROM post_targets t \
                     WHERE t.post_id = posts.id AND t.remote_id IS NOT NULL)) \
                     AND ($2::uuid IS NULL OR social_set_id = $2)",
                    [id.into(), scope_of(a)],
                ))
                .await;
            match gone {
                Ok(r) if r.rows_affected() == 1 => {
                    app.media.release_post(&app.db, id).await;
                    StatusCode::NO_CONTENT.into_response()
                }
                Ok(_) => reply(StatusCode::CONFLICT, "not_deletable"),
                Err(e) => internal(e, "post delete"),
            }
        }
        "published" | "deleted" => {
            if found.status == "published" {
                if needs_person(a, &found.platform) {
                    return person_only();
                }
                if !app.limiters.post.hit(&app.db, a.key()).await {
                    return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
                }
                match take_down(app, &found).await {
                    Ok(Ok(())) => {}
                    // 422, never 502: a proxy may swap a 502 body for its own page.
                    Ok(Err(message)) => {
                        let body = serde_json::json!({
                            "error": "takedown_failed",
                            "message": message,
                        });
                        return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response();
                    }
                    Err(e) => return internal(e, "post takedown"),
                }
            }
            match find(&app.db, a, id).await {
                Ok(Some(p)) => match one_json(&app.db, a, p).await {
                    Ok(p) => Json(p).into_response(),
                    Err(e) => internal(e, "post read"),
                },
                Ok(None) => not_found(),
                Err(e) => internal(e, "post read"),
            }
        }
        _ => reply(StatusCode::CONFLICT, "not_deletable"),
    }
}

/// `preflight` of a saved post before a retry sends it again: a post that can only fail again
/// (a file over the limit, a TikTok level no longer offered) answers `422` and stays as it is.
async fn preflight_saved(
    app: &AppState,
    a: &Actor,
    p: &PostRow,
) -> Result<Option<Response>, DbErr> {
    // Only a settled post with retryable targets goes out again, to those targets' accounts; the
    // rest answer as `requeue` says (`publish_in_progress`, `nothing_to_retry`), unchanged.
    let targets = PostTarget::query()
        .filter(PostTarget::post_id.eq(p.id))
        .get()
        .await
        .map_err(db_err)?;
    let busy = targets
        .iter()
        .any(|t| t.status == "pending" || t.status == "publishing");
    let again: Vec<Uuid> = targets
        .iter()
        .filter(|t| publish::retryable(t, p))
        .filter_map(|t| t.social_account_id)
        .collect();
    if busy || again.is_empty() || !matches!(p.status.as_str(), "published" | "failed") {
        return Ok(None);
    }
    let media: Vec<String> = serde_json::from_value(p.media.clone()).unwrap_or_default();
    let thread: Vec<ThreadPart> = serde_json::from_value(p.thread.clone()).unwrap_or_default();
    let tiktok: Option<tiktok::Options> = p
        .tiktok
        .clone()
        .and_then(|v| serde_json::from_value(v).ok());
    let pinterest: Option<pinterest::Options> = p
        .pinterest
        .clone()
        .and_then(|v| serde_json::from_value(v).ok());
    let d = Draft {
        platform: &p.platform,
        body: &p.body,
        media: &media,
        thread: &thread,
        cover: p.cover.as_deref(),
        tiktok: tiktok.as_ref(),
        pinterest: pinterest.as_ref(),
    };
    preflight(app, a, p.social_set_id, d, Some(&again)).await
}

/// Re-queues the retryable targets of the posts `ids` in one transaction and returns the posts
/// to publish. Retryable: `failed` targets of `published` or `failed` posts (never a
/// `published` one), those cut off midway through a thread continuing after the parts already out.
/// Nothing changes unless every post is settled: `409 publish_in_progress` while a post is
/// `queued` or a target is `pending` or `publishing`, `409 nothing_to_retry` without a
/// retryable target.
async fn requeue(
    app: &AppState,
    a: &Actor,
    ids: &[Uuid],
) -> Result<Result<(Vec<Uuid>, Vec<SkippedTarget>), Response>, DbErr> {
    let txn = app.db.begin().await?;
    // The rows are locked, so two retries (or a retry and a settle) cannot interleave.
    let rows = PostRow::select_on(
        &txn,
        "SELECT * FROM posts WHERE id = ANY($1) AND team_id = $2 \
         AND social_set_id IN (SELECT id FROM social_sets WHERE deleted_at IS NULL) \
         AND ($3::uuid IS NULL OR social_set_id = $3) ORDER BY id FOR UPDATE",
        vec![ids.to_vec().into(), a.team.id.into(), scope_of(a)],
    )
    .await?;
    if rows.len() != ids.len() {
        return Ok(Err(not_found()));
    }
    let targets = PostTarget::select_on(
        &txn,
        "SELECT * FROM post_targets WHERE post_id = ANY($1)",
        vec![ids.to_vec().into()],
    )
    .await?;
    let busy = rows.iter().any(|p| p.status == "queued")
        || targets
            .iter()
            .any(|t| t.status == "pending" || t.status == "publishing");
    if busy {
        return Ok(Err(reply(StatusCode::CONFLICT, "publish_in_progress")));
    }
    let mut again = Vec::new();
    let mut posts = Vec::new();
    let mut skipped = Vec::new();
    for t in &targets {
        let post = rows.iter().find(|p| p.id == t.post_id);
        if let Some(p) = post.filter(|p| p.status == "published" || p.status == "failed") {
            if publish::retryable(t, p) {
                again.push(t.id);
                posts.push(p.id);
            } else if publish::resendable(t, p) {
                skipped.push(SkippedTarget {
                    target_id: t.id,
                    post_id: p.id,
                    social_account_id: t.social_account_id,
                    reason: "outcome_unknown".into(),
                    error: t.error.clone(),
                });
            }
        }
    }
    posts.sort();
    posts.dedup();
    if again.is_empty() && skipped.is_empty() {
        return Ok(Err(reply(StatusCode::CONFLICT, "nothing_to_retry")));
    }
    if again.is_empty() {
        let body = serde_json::json!({
            "error": "outcome_unknown",
            "message": "Every failed target may already have posted. Check each account on the \
                        platform; nothing was sent again.",
            "targets": skipped,
        });
        return Ok(Err((StatusCode::CONFLICT, Json(body)).into_response()));
    }
    let now = Utc::now().fixed_offset();
    // A stale time of the automatic retry would show "Retrying at" for a time gone, and make
    // `begin` start a second run of the post at once.
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE post_targets SET status = 'pending', error = NULL, retry_at = NULL, \
         updated_at = $1 WHERE id = ANY($2)",
        [now.into(), again.clone().into()],
    ))
    .await?;
    crate::services::webhooks::next_try(&txn, &again).await?;
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE posts SET status = 'queued', updated_at = $1 WHERE id = ANY($2)",
        [now.into(), posts.clone().into()],
    ))
    .await?;
    txn.commit().await?;
    Ok(Ok((posts, skipped)))
}

/// Sends the posts `ids` (queued by `requeue`) in the background, each target once.
fn publish_in_background(app: &AppState, ids: Vec<Uuid>) {
    for id in ids {
        let app = app.clone();
        crate::http::task::spawn(async move {
            if let Err(e) = publish::publish_post(&app, id).await {
                tracing::error!(error = %e, post = %id, "retry failed");
            }
        });
    }
}

/// Publishes a `published` or `failed` post's `failed` targets again; `202` with the queued
/// post, poll it for the result. A `published` target is never sent again, and no target is
/// added for an account that joined the set since the first publish. A target that failed
/// midway through a thread goes on after the parts already out; any other starts over, with the
/// first comment and cover as the post says. A failure that may already have posted (a
/// timeout, a run cut off, a platform that never said it was done) is not sent again: it is
/// listed in `skipped_targets`, and when nothing else failed the answer is `409
/// outcome_unknown` with those `targets` and a message to check the account on the platform.
/// `409 publish_in_progress` while the post is `queued` or a target is `pending` or
/// `publishing`, `409 nothing_to_retry` when no target failed. At most 10 publish, retry or
/// take-down calls a minute per user. A retry does not count against the daily publish cap
/// again. Webhooks: a retry fires `post.target.publishing` again, then `post.target.published` or
/// `post.target.failed`, each with a new delivery id.
#[utoipa::path(post, path = "/posts/{id}/retry", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 202, body = PostRetry), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 429, body = Error)))]
pub async fn retry_post(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    if !app.limiters.post.hit(&app.db, a.key()).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    if let Some(res) = crate::http::handlers::billing::needs_plan(&app, a.team.id).await {
        return res;
    }
    let done = async {
        let Some(found) = find(&app.db, &a, id).await? else {
            return Ok(not_found());
        };
        if needs_person(&a, &found.platform) {
            return Ok(person_only());
        }
        if let Some(res) = preflight_saved(&app, &a, &found).await? {
            return Ok(res);
        }
        let (queued, skipped_targets) = match requeue(&app, &a, &[id]).await? {
            Ok(q) => q,
            Err(res) => return Ok(res),
        };
        let Some(p) = find(&app.db, &a, id).await? else {
            return Ok(not_found());
        };
        let p = one_json(&app.db, &a, p).await?;
        publish_in_background(&app, queued);
        let body = PostRetry {
            post: p,
            skipped_targets,
        };
        Ok::<_, DbErr>((StatusCode::ACCEPTED, Json(body)).into_response())
    };
    done.await.unwrap_or_else(|e| internal(e, "post retry"))
}

/// How long a cover retry waits for the image and the platform before it answers with the post as
/// it is.
const COVER_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Sets the cover again on a live video that went up without it (a target's `cover_error`), on
/// YouTube and Facebook, and returns the post: `cover_error` is `null` where it worked, else the
/// new reason. The video itself is never sent again. `409 nothing_to_retry` when no cover is
/// missing, `409 publish_in_progress` while the post is `queued`. One of the 10 publish, retry or
/// take-down calls a minute per user.
#[utoipa::path(post, path = "/posts/{id}/cover/retry", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 429, body = Error)))]
pub async fn retry_cover(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    if !app.limiters.post.hit(&app.db, a.key()).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    if let Some(res) = crate::http::handlers::billing::needs_plan(&app, a.team.id).await {
        return res;
    }
    let done = async {
        let Some(found) = find(&app.db, &a, id).await? else {
            return Ok(not_found());
        };
        if needs_person(&a, &found.platform) {
            return Ok(person_only());
        }
        if found.status == "queued" {
            return Ok(reply(StatusCode::CONFLICT, "publish_in_progress"));
        }
        let tried = publish::retry_cover(&app, &found);
        // Cut off at the wait: the old reason stays, and trying again is harmless.
        if let Ok(tried) = tokio::time::timeout(COVER_WAIT, tried).await {
            if !tried? {
                return Ok(reply(StatusCode::CONFLICT, "nothing_to_retry"));
            }
        }
        let p = one_json(&app.db, &a, found).await?;
        Ok::<_, DbErr>(Json(p).into_response())
    };
    done.await.unwrap_or_else(|e| internal(e, "cover retry"))
}

/// `POST /posts/{id}/retry` for every post of a group at once: all or nothing, so `409
/// publish_in_progress` when any post of the group is still going out. Posts with nothing to
/// retry stay as they are; `409 nothing_to_retry` when none has a failed target, `409
/// outcome_unknown` when the only failures may already have posted. `202` with the group and
/// the `skipped_targets`.
#[utoipa::path(post, path = "/post-groups/{group_id}/retry", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("group_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 202, body = GroupRetry), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 429, body = Error)))]
pub async fn retry_group(
    State(app): State<AppState>,
    a: Actor,
    Path(group_id): Path<Uuid>,
) -> Response {
    if !app.limiters.post.hit(&app.db, a.key()).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    if let Some(res) = crate::http::handlers::billing::needs_plan(&app, a.team.id).await {
        return res;
    }
    let done = async {
        let found = group_rows(&app.db, &a, group_id).await?;
        if found.is_empty() {
            return Ok(not_found());
        }
        if found.iter().any(|p| needs_person(&a, &p.platform)) {
            return Ok(person_only());
        }
        for p in &found {
            if let Some(res) = preflight_saved(&app, &a, p).await? {
                return Ok(res);
            }
        }
        let ids: Vec<Uuid> = found.iter().map(|p| p.id).collect();
        let (queued, skipped_targets) = match requeue(&app, &a, &ids).await? {
            Ok(q) => q,
            Err(res) => return Ok(res),
        };
        let rows = group_rows(&app.db, &a, group_id).await?;
        let group = group_json(&app.db, &a, group_id, rows).await?;
        publish_in_background(&app, queued);
        let body = GroupRetry {
            group,
            skipped_targets,
        };
        Ok::<_, DbErr>((StatusCode::ACCEPTED, Json(body)).into_response())
    };
    done.await
        .unwrap_or_else(|e| internal(e, "post group retry"))
}

/// The note of an approve or reject body: no body at all, or `{"note"}`. `Err` is the `422`'s
/// code.
fn decision(body: &[u8]) -> Result<Option<String>, &'static str> {
    if body.is_empty() {
        return Ok(None);
    }
    serde_json::from_slice::<Decision>(body)
        .map(|d| d.note)
        .map_err(|_| "invalid_body")
}

/// A note as saved: trimmed, blank is none. `Err` is the `422`'s code, over the limit.
fn stored_note(note: Option<String>) -> Result<Option<String>, &'static str> {
    let note = note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.chars().count() > MAX_NOTE_CHARS) {
        return Err("invalid_note");
    }
    Ok(note.map(str::to_owned))
}

/// Approves or rejects the caller's posts matching `which` that are `scheduled` and have an
/// approval, in one statement, and returns them in creation order. The notice to each post's
/// author is queued in the same transaction, once per decision.
/// The posts a decision is about: one post, or every post of a group.
enum Which {
    Post(Uuid),
    Group(Uuid),
}

async fn decide(
    db: &DatabaseConnection,
    a: &Actor,
    which: Which,
    approve: bool,
    note: Option<String>,
) -> Result<Vec<PostRow>, DbErr> {
    let now = Utc::now().fixed_offset();
    let to = if approve { "approved" } else { "rejected" };
    let txn = db.begin().await?;
    let (column, id) = match which {
        Which::Post(id) => ("id", id),
        Which::Group(id) => ("group_id", id),
    };
    let mut rows = PostRow::select_on(
        &txn,
        &format!(
            "UPDATE posts SET approval = $1, approval_note = $2, approval_by = $3, \
             approval_at = $4, updated_at = $4 WHERE {column} = $5 AND team_id = $6 \
             AND social_set_id IN (SELECT id FROM social_sets WHERE deleted_at IS NULL) \
             AND ($7::uuid IS NULL OR social_set_id = $7) AND status = 'scheduled' \
             AND approval IS NOT NULL AND ($8 OR platform <> 'youtube') RETURNING *"
        ),
        vec![
            to.into(),
            note.into(),
            a.user_id.into(),
            now.into(),
            id.into(),
            a.team.id.into(),
            scope_of(a),
            // A token holds a YouTube post back, but cannot let it out.
            (!approve || a.token.is_none()).into(),
        ],
    )
    .await?;
    rows.sort_by_key(|p| (chrono_of(p.created_at), p.id));
    for p in &rows {
        crate::mail::post_mail::queue_decision(
            &txn,
            p.id,
            approve,
            p.approval_note.as_deref(),
            p.approval_by,
        )
        .await?;
    }
    txn.commit().await?;
    Ok(rows)
}

/// The body of the approve and reject routes of one post, shared with the MCP `approve-post`
/// and `reject-post` tools.
pub async fn decide_post(
    app: &AppState,
    a: &Actor,
    id: Uuid,
    approve: bool,
    note: Option<String>,
) -> Response {
    let note = match stored_note(note) {
        Ok(note) => note,
        Err(code) => return reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    };
    if !a.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let done = async {
        let Some(post) = find(&app.db, a, id).await? else {
            return Ok(not_found());
        };
        if approve && needs_person(a, &post.platform) {
            return Ok(person_only());
        }
        let mut rows = decide(&app.db, a, Which::Post(id), approve, note).await?;
        let Some(p) = rows.pop() else {
            return Ok(reply(StatusCode::CONFLICT, "not_awaiting_approval"));
        };
        Ok::<_, DbErr>(Json(one_json(&app.db, a, p).await?).into_response())
    };
    done.await.unwrap_or_else(|e| internal(e, "post approval"))
}

async fn decide_group(
    app: &AppState,
    a: &Actor,
    group_id: Uuid,
    approve: bool,
    body: &[u8],
) -> Response {
    let note = match decision(body).and_then(stored_note) {
        Ok(note) => note,
        Err(code) => return reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    };
    if !a.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let done = async {
        let found = group_rows(&app.db, a, group_id).await?;
        if found.is_empty() {
            return Ok(not_found());
        }
        let rows = decide(&app.db, a, Which::Group(group_id), approve, note).await?;
        if rows.is_empty() {
            if approve && found.iter().any(|p| needs_person(a, &p.platform)) {
                return Ok(person_only());
            }
            return Ok(reply(StatusCode::CONFLICT, "not_awaiting_approval"));
        }
        let posts = posts_json(&app.db, a, rows).await?;
        Ok::<_, DbErr>(Json(DecidedPosts { posts }).into_response())
    };
    done.await
        .unwrap_or_else(|e| internal(e, "post group approval"))
}

/// Approves a `scheduled` post that is `pending`, `rejected` or already `approved`, with an
/// optional `{"note"}` (trimmed, at most 500 characters, else `422 invalid_note`); it goes out
/// on the next tick, even when its time has passed by up to an hour (a later one has gone back to
/// `draft`). Owners and admins only (`403 forbidden`); an API token acts as an admin, with
/// `approval_by` null. Any other post is `409 not_awaiting_approval`.
#[utoipa::path(post, path = "/posts/{id}/approve", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body(content = Option<Decision>),
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
pub async fn approve(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    body: Bytes,
) -> Response {
    match decision(&body) {
        Ok(note) => decide_post(&app, &a, id, true, note).await,
        Err(code) => reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    }
}

/// Rejects a post, as `POST /posts/{id}/approve` approves one: it stays `scheduled` and is held
/// back while the team requires approval, until it is approved.
#[utoipa::path(post, path = "/posts/{id}/reject", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body(content = Option<Decision>),
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
pub async fn reject(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    body: Bytes,
) -> Response {
    match decision(&body) {
        Ok(note) => decide_post(&app, &a, id, false, note).await,
        Err(code) => reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    }
}

/// `POST /posts/{id}/approve` for every `scheduled` post of a group that has an approval, all
/// at once: `200 {"posts"}` with the posts it approved, `409 not_awaiting_approval` when there
/// is none.
#[utoipa::path(post, path = "/post-groups/{group_id}/approve", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body(content = Option<Decision>),
    params(("group_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = DecidedPosts), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
pub async fn approve_group(
    State(app): State<AppState>,
    a: Actor,
    Path(group_id): Path<Uuid>,
    body: Bytes,
) -> Response {
    decide_group(&app, &a, group_id, true, &body).await
}

/// `POST /posts/{id}/reject` for every `scheduled` post of a group that has an approval.
#[utoipa::path(post, path = "/post-groups/{group_id}/reject", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body(content = Option<Decision>),
    params(("group_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = DecidedPosts), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
pub async fn reject_group(
    State(app): State<AppState>,
    a: Actor,
    Path(group_id): Path<Uuid>,
    body: Bytes,
) -> Response {
    decide_group(&app, &a, group_id, false, &body).await
}

/// How long a refresh waits for the platforms before it answers with what it has.
const REFRESH_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Reads the post's metrics from its platforms now and returns the post. At most once a minute
/// per post: `429 refreshed_recently`. A post with nothing to read (not published, a platform
/// without metrics, an account that needs a reconnect) comes back as it is.
#[utoipa::path(post, path = "/posts/{id}/metrics/refresh", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 429, body = Error)))]
pub async fn refresh_metrics(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
) -> Response {
    let done = async {
        let Some(post) = find(&app.db, &a, id).await? else {
            return Ok(not_found());
        };
        if needs_person(&a, &post.platform) {
            return Ok(person_only());
        }
        let rows = metrics::of_post(&app, id).await?;
        if !rows.is_empty() && rows.iter().all(|d| d.recent) {
            return Ok(reply(StatusCode::TOO_MANY_REQUESTS, "refreshed_recently"));
        }
        let until = tokio::time::Instant::now() + REFRESH_WAIT;
        // Cut off at the wait: what was not read by then is read by the next round.
        let _ = tokio::time::timeout_at(until, metrics::read(&app, rows, until)).await;
        one_json(&app.db, &a, post)
            .await
            .map(|p| Json(p).into_response())
    };
    match done.await {
        Ok(res) => res,
        Err::<_, DbErr>(e) => internal(e, "metrics refresh"),
    }
}

/// Events one page of a post's timeline holds at most.
const MAX_EVENTS: u64 = 200;
/// Events a page holds when `limit` is not given.
const EVENT_PAGE: u64 = 50;

/// The cursor of a page that ended at this time and id (the media library pages by it too).
pub(crate) fn event_cursor(at: DateTime<FixedOffset>, id: Uuid) -> String {
    let at = at.to_rfc3339_opts(SecondsFormat::Micros, true);
    URL_SAFE_NO_PAD.encode(format!("{at}|{id}"))
}

pub(crate) fn event_after(cursor: &str) -> Option<(DateTime<FixedOffset>, Uuid)> {
    let raw = String::from_utf8(URL_SAFE_NO_PAD.decode(cursor).ok()?).ok()?;
    let (at, id) = raw.split_once('|')?;
    Some((DateTime::parse_from_rfc3339(at).ok()?, id.parse().ok()?))
}

/// A post's real timeline: what the publisher did, newest first, a page at a time. Any member
/// of the team reads it (a token within its set, like the post it names); another team's post
/// is a `404`.
#[utoipa::path(get, path = "/posts/{id}/events", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), EventQuery),
    responses((status = 200, body = PostEventPage), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn events(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    q: Result<Query<EventQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let limit = q.limit.unwrap_or(EVENT_PAGE);
    let cursor = q.cursor.as_deref().map(event_after);
    let cursor_ok = cursor.is_none_or(|c| c.is_some());
    if !(1..=MAX_EVENTS).contains(&limit) || !cursor_ok {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let found = async {
        if find(&app.db, &a, id).await?.is_none() {
            return Ok::<Option<PostEventPage>, DbErr>(None);
        }
        let mut values = vec![id.into()];
        let mut sql = String::from(
            "SELECT id, kind, detail, target_id, created_at FROM post_events \
             WHERE post_id = $1",
        );
        if let Some((at, after)) = cursor.flatten() {
            values.push(at.into());
            values.push(after.into());
            let n = values.len();
            sql += &format!(" AND (created_at, id) < (${}, ${n})", n - 1);
        }
        values.push(((limit + 1) as i64).into());
        sql += &format!(" ORDER BY created_at DESC, id DESC LIMIT ${}", values.len());
        let stmt = Statement::from_sql_and_values(DbBackend::Postgres, &sql, values);
        let mut rows = app.db.query_all_raw(stmt).await?;
        let more = rows.len() as u64 > limit;
        rows.truncate(limit as usize);
        let events = rows
            .iter()
            .map(|r| {
                Ok(PostEvent {
                    id: r.try_get("", "id")?,
                    kind: r.try_get("", "kind")?,
                    detail: r.try_get("", "detail")?,
                    target_id: r.try_get("", "target_id")?,
                    created_at: r.try_get("", "created_at")?,
                })
            })
            .collect::<Result<Vec<_>, DbErr>>()?;
        let next_cursor = more
            .then(|| events.last().map(|e| event_cursor(e.created_at, e.id)))
            .flatten();
        Ok(Some(PostEventPage {
            events,
            next_cursor,
        }))
    };
    match found.await {
        Ok(Some(page)) => Json(page).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "post events"),
    }
}

/// The documented routes of `/posts`, merged into `/openapi.json` where they sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    refresh_metrics,
    events,
    list,
    create,
    show,
    update,
    destroy,
    publish_now,
    retry_post,
    retry_cover,
    approve,
    reject,
    put_repeat,
    delete_repeat
))]
pub struct Doc;

/// `/post-groups`, apart so it can take a larger body than the rest of `/v1`.
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    create_group,
    show_group,
    retry_group,
    takedown_group,
    approve_group,
    reject_group
))]
pub struct GroupsDoc;

#[cfg(test)]
mod tests {
    use super::*;

    fn draft<'a>(
        media: &'a [String],
        thread: &'a [ThreadPart],
        cover: Option<&'a str>,
    ) -> Draft<'a> {
        Draft {
            platform: "youtube",
            body: "",
            media,
            thread,
            cover,
            tiktok: None,
            pinterest: None,
        }
    }

    #[test]
    fn a_file_at_a_source_that_cannot_be_read_is_refused_first_with_the_sources_words() {
        let bad = "https://b.example/media/remote/drive/c/f".to_owned();
        let why = "Google Drive would not give this video in parts.".to_owned();
        let mut probes = Probes::default();
        probes.refused.insert(bad.clone(), why.clone());
        let media = [bad.clone()];
        let found = media_problems(&draft(&media, &[], None), &probes, 1 << 30);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].code, "media_source_unreadable");
        assert_eq!(found[0].field.as_deref(), Some("media"));
        assert_eq!(found[0].detail.as_deref(), Some(why.as_str()));
        // In a thread part and as a cover it says where.
        let part = ThreadPart {
            body: "more".into(),
            media: vec![bad.clone()],
            media_alt: Vec::new(),
        };
        let found = media_problems(&draft(&[], &[part], Some(&bad)), &probes, 1 << 30);
        let at: Vec<_> = found.iter().map(|p| (p.field.as_deref(), p.part)).collect();
        assert_eq!(at, [(Some("thread"), Some(1)), (Some("cover"), None)]);
        // A file that is fine, or not named, has no problem of its own.
        let ok = ["https://a.example/1.mp4".to_owned()];
        assert!(media_problems(&draft(&ok, &[], None), &probes, 1 << 30)
            .iter()
            .all(|p| p.code != "media_source_unreadable"));
    }
}
