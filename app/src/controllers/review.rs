//! Client review links (decision 0032 in ArchBoss): a team member picks some drafts or scheduled
//! posts and shares a link with a client who has no account. The client opens the page, sees the
//! posts as they will go out, and answers each with "approved" or "changes" and a comment.
//!
//! The link is a 256 bit random token kept only as its SHA-256 (`review_links.token_hash`). Its
//! posts are named when it is made (`review_items`) and never change. Everything a visitor can do
//! is one `INSERT` of an answer into `review_decisions`: nothing here writes to `posts`, so a link
//! cannot publish, edit, approve for the team or move a post. An answer carries a fingerprint of
//! the post as the client saw it (`FINGERPRINT`); once the post is edited the fingerprint no longer
//! matches and the answer stops counting (the page asks again, the team's `client_review` is gone).
//! A client's answer is advice, not the team's approval (`posts.approval` is untouched): a member
//! can make a link, so letting it approve would let a member release a post their team holds back
//! for an owner or admin.
use std::collections::HashMap;

use axum::{
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, QueryResult, Statement, TransactionTrait};
use serde::{Deserialize, Serialize};
use socialreins_core::{team::name_up_to, token};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    api_tokens::{refuses_set_token, Actor},
    auth::{internal, Body},
    idempotency::IDEMPOTENCY,
    library::lock,
    posts::ThreadPart,
    waitlist::{error, Error},
};
use crate::{rate_limit::ClientIp, state::AppState};

/// Most posts one link names.
const MAX_POSTS: usize = 50;
/// Links a team keeps open (not revoked, not expired) at once.
const MAX_OPEN_LINKS: i64 = 50;
const MAX_NAME: usize = 60;
const MAX_COMMENT: usize = 1000;
/// Answers one post keeps from one link; a client who keeps changing their mind stops here.
const MAX_ANSWERS_PER_POST: i64 = 20;
const DEFAULT_DAYS: i64 = 14;
const MAX_DAYS: i64 = 90;
/// The answers of `POST /public/review/{token}/posts/{item}/decision` are small; this covers 1000
/// characters of any script in a JSON body.
const MAX_BODY_BYTES: usize = 8 * 1024;

/// What a client sees of a post, hashed: the same expression on every query, so "the post as the
/// client saw it" means one thing. It leaves out the approval, the status and every label, which
/// change without the post's words, media or time changing. `p` is the posts row.
/// `p.instagram` is added only when set, and `p.short_links` only when on (it changes the links
/// the post goes out with), so posts without them keep the fingerprint they had.
const FINGERPRINT: &str = "md5((jsonb_build_array(p.platform, p.body, p.media, p.media_alt, \
    p.thread, p.first_comment, p.cover, extract(epoch from p.scheduled_at), p.tiktok, p.youtube, \
    p.pinterest, p.account_ids, p.utm) || CASE WHEN p.instagram IS NULL THEN '[]'::jsonb \
    ELSE jsonb_build_array(p.instagram) END || CASE WHEN p.short_links IS TRUE \
    THEN '[\"short_links\"]'::jsonb ELSE '[]'::jsonb END)::text)";

/// The post is still up for review: not published, failed, queued or deleted, and its set is live.
const OPEN: &str = "(p.status IN ('draft', 'scheduled') AND p.social_set_id IN \
    (SELECT id FROM social_sets WHERE deleted_at IS NULL))";

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// A refusal for a visitor: never cached, never leaks a referrer.
fn private(mut res: Response) -> Response {
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    res
}

/// The team's view of a link.
#[derive(Serialize, ToSchema)]
pub struct ReviewLink {
    pub id: Uuid,
    pub name: String,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    pub expires_at: DateTime<FixedOffset>,
    pub revoked_at: Option<DateTime<FixedOffset>>,
    /// `open`, `expired` or `revoked`.
    pub status: String,
    /// Posts the link names.
    pub posts: i64,
    /// Posts the client approved as they stand now.
    pub approved: i64,
    /// Posts the client asked changes for, as they stand now.
    pub changes: i64,
}

/// A link just made: the one time its token is given.
#[derive(Serialize, ToSchema)]
pub struct NewReviewLink {
    pub link: ReviewLink,
    /// 64 hex characters. The link is `<web app>/r/<token>`. Shown once; only its hash is kept.
    pub token: String,
}

/// One post of a link, with the client's answer as the post stands now.
#[derive(Serialize, ToSchema)]
pub struct ReviewPost {
    pub post_id: Uuid,
    pub number: i64,
    pub platform: String,
    /// The first 200 characters of the post.
    pub body: String,
    pub status: String,
    pub scheduled_at: Option<DateTime<FixedOffset>>,
    /// `approved` or `changes`; `null` while the client has not answered, or answered an earlier
    /// version of the post.
    pub decision: Option<String>,
    pub comment: Option<String>,
    pub decided_at: Option<DateTime<FixedOffset>>,
    /// The client answered, but the post was edited since.
    pub stale: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ReviewLinkDetail {
    #[serde(flatten)]
    pub link: ReviewLink,
    pub items: Vec<ReviewPost>,
}

/// The client's answer on a post, when it still matches the post. On every `Post`.
#[derive(Clone, Serialize, ToSchema)]
pub struct ClientReview {
    /// `approved` or `changes`.
    pub decision: String,
    pub comment: Option<String>,
    pub at: DateTime<FixedOffset>,
}

#[derive(Deserialize, ToSchema)]
pub struct NewLinkInput {
    /// What the client sees as the page's title: 1 to 60 characters.
    #[serde(default)]
    pub name: String,
    /// 1 to 50 drafts or scheduled posts of the team.
    #[serde(default)]
    pub post_ids: Vec<Uuid>,
    /// 1 to 90, default 14.
    pub expires_in_days: Option<i64>,
}

fn link_of(r: &QueryResult) -> Result<ReviewLink, DbErr> {
    let revoked_at: Option<DateTime<FixedOffset>> = r.try_get("", "revoked_at")?;
    let expires_at: DateTime<FixedOffset> = r.try_get("", "expires_at")?;
    let status = if revoked_at.is_some() {
        "revoked"
    } else if expires_at <= Utc::now() {
        "expired"
    } else {
        "open"
    };
    Ok(ReviewLink {
        id: r.try_get("", "id")?,
        name: r.try_get("", "name")?,
        created_by: r.try_get("", "created_by")?,
        created_at: r.try_get("", "created_at")?,
        expires_at,
        revoked_at,
        status: status.to_owned(),
        posts: r.try_get("", "posts")?,
        approved: r.try_get("", "approved")?,
        changes: r.try_get("", "changes")?,
    })
}

/// The newest answer of each item, joined to its post: the one that counts is the latest, and only
/// while its fingerprint still matches the post.
const LATEST: &str = "LEFT JOIN LATERAL (SELECT d.decision, d.comment, d.created_at, d.seen \
    FROM review_decisions d WHERE d.item_id = i.id ORDER BY d.created_at DESC, d.id DESC LIMIT 1) \
    d ON true";

/// A link with its counts, for `team` (`id` none: every link, newest first, at most 100).
async fn links_of(
    db: &impl ConnectionTrait,
    team: Uuid,
    id: Option<Uuid>,
) -> Result<Vec<ReviewLink>, DbErr> {
    let sql = format!(
        "SELECT l.id, l.name, l.created_by, l.created_at, l.expires_at, l.revoked_at, \
         count(i.id) AS posts, \
         count(*) FILTER (WHERE d.decision = 'approved' AND d.seen = {FINGERPRINT}) AS approved, \
         count(*) FILTER (WHERE d.decision = 'changes' AND d.seen = {FINGERPRINT}) AS changes \
         FROM review_links l LEFT JOIN review_items i ON i.link_id = l.id \
         LEFT JOIN posts p ON p.id = i.post_id {LATEST} \
         WHERE l.team_id = $1 AND ($2::uuid IS NULL OR l.id = $2) \
         GROUP BY l.id ORDER BY l.created_at DESC, l.id LIMIT 100"
    );
    let rows = db
        .query_all_raw(stmt(&sql, vec![team.into(), id.into()]))
        .await?;
    rows.iter().map(link_of).collect()
}

/// The client's current answer for each of `posts`, newest over every link, only while it matches
/// the post as it stands. One query.
pub(crate) async fn reviews_of(
    db: &impl ConnectionTrait,
    posts: &[Uuid],
) -> Result<HashMap<Uuid, ClientReview>, DbErr> {
    let mut map = HashMap::new();
    if posts.is_empty() {
        return Ok(map);
    }
    let sql = format!(
        "SELECT DISTINCT ON (d.post_id) d.post_id, d.decision, d.comment, d.created_at \
         FROM review_decisions d JOIN posts p ON p.id = d.post_id \
         WHERE d.post_id = ANY($1) AND d.seen = {FINGERPRINT} \
         ORDER BY d.post_id, d.created_at DESC, d.id DESC"
    );
    for r in db
        .query_all_raw(stmt(&sql, vec![posts.to_vec().into()]))
        .await?
    {
        map.insert(
            r.try_get("", "post_id")?,
            ClientReview {
                decision: r.try_get("", "decision")?,
                comment: r.try_get("", "comment")?,
                at: r.try_get("", "created_at")?,
            },
        );
    }
    Ok(map)
}

/// Makes a link. Any member (a read-only or set-scoped token is refused). `422 invalid_link`
/// names the bad `field`, `invalid_posts` is a post that is not a draft or scheduled post of the
/// team, `too_many_links` is 50 open links, `429` is 30 new links an hour. The answer carries the
/// token, once.
#[utoipa::path(post, path = "/review-links", tag = "review",
    security(("session" = []), ("api_token" = [])), request_body = NewLinkInput,
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = NewReviewLink), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
async fn create(
    State(app): State<AppState>,
    a: Actor,
    Body(input): Body<NewLinkInput>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let invalid = |field: &str| {
        let body = serde_json::json!({"error": "invalid_link", "field": field});
        (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
    };
    let Some(name) = name_up_to(&input.name, MAX_NAME) else {
        return invalid("name");
    };
    let days = input.expires_in_days.unwrap_or(DEFAULT_DAYS);
    if !(1..=MAX_DAYS).contains(&days) {
        return invalid("expires_in_days");
    }
    let mut ids = input.post_ids;
    ids.sort();
    ids.dedup();
    if ids.is_empty() || ids.len() > MAX_POSTS {
        return invalid("post_ids");
    }
    if !app.review_make_limiter.hit(&app.db, a.key()).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let team = a.team.id;
    let secret = token::new();
    let id = Uuid::now_v7();
    let made = async {
        let txn = app.db.begin().await?;
        lock(&txn, "review_links", team).await?;
        let open: i64 = txn
            .query_one_raw(stmt(
                "SELECT count(*) AS n FROM review_links WHERE team_id = $1 \
                 AND revoked_at IS NULL AND expires_at > now()",
                vec![team.into()],
            ))
            .await?
            .map(|r| r.try_get("", "n"))
            .transpose()?
            .unwrap_or(0);
        if open >= MAX_OPEN_LINKS {
            return Ok(Err(reply(
                StatusCode::UNPROCESSABLE_ENTITY,
                "too_many_links",
            )));
        }
        // Only this team's drafts and scheduled posts in live sets; another team's id is missing.
        let found = txn
            .query_one_raw(stmt(
                "SELECT count(*) AS n FROM posts p WHERE p.team_id = $1 AND p.id = ANY($2) AND \
                 p.status IN ('draft', 'scheduled') AND p.social_set_id IN \
                 (SELECT id FROM social_sets WHERE deleted_at IS NULL AND team_id = $1)",
                vec![team.into(), ids.clone().into()],
            ))
            .await?
            .map(|r| r.try_get::<i64>("", "n"))
            .transpose()?
            .unwrap_or(0);
        if found != ids.len() as i64 {
            return Ok(Err(invalid("post_ids")));
        }
        let expires = Utc::now() + Duration::days(days);
        txn.execute_raw(stmt(
            "INSERT INTO review_links (id, team_id, token_hash, name, created_by, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6)",
            vec![
                id.into(),
                team.into(),
                token::hash(&secret).into(),
                name.into(),
                a.user_id.into(),
                expires.fixed_offset().into(),
            ],
        ))
        .await?;
        txn.execute_raw(stmt(
            "INSERT INTO review_items (id, link_id, post_id) \
             SELECT gen_random_uuid(), $1, p FROM unnest($2::uuid[]) AS p",
            vec![id.into(), ids.into()],
        ))
        .await?;
        let link = links_of(&txn, team, Some(id)).await?.pop();
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(link))
    };
    match made.await {
        Ok(Ok(Some(link))) => {
            let body = NewReviewLink {
                link,
                token: secret,
            };
            (StatusCode::CREATED, private(Json(body).into_response())).into_response()
        }
        Ok(Ok(None)) => internal("link vanished", "review link make"),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "review link make"),
    }
}

/// The team's links, newest first (at most 100), with how many posts each names and how the
/// client has answered. Any member.
#[utoipa::path(get, path = "/review-links", tag = "review",
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = Vec<ReviewLink>), (status = 401, body = Error),
        (status = 403, body = Error)))]
async fn index(State(app): State<AppState>, a: Actor) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    match links_of(&app.db, a.team.id, None).await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "review link list"),
    }
}

/// One link and, for each of its posts, the client's answer as the post stands now. `404` for
/// another team's link.
#[utoipa::path(get, path = "/review-links/{id}", tag = "review",
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = ReviewLinkDetail), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error)))]
async fn show(State(app): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let found = async {
        let Some(link) = links_of(&app.db, a.team.id, Some(id)).await?.pop() else {
            return Ok(None);
        };
        let sql = format!(
            "SELECT p.id, p.number, p.platform, left(p.body, 200) AS body, p.status, \
             p.scheduled_at, d.decision, d.comment, d.created_at AS decided_at, \
             (d.seen IS NOT NULL AND d.seen = {FINGERPRINT}) AS current \
             FROM review_items i JOIN posts p ON p.id = i.post_id {LATEST} \
             WHERE i.link_id = $1 ORDER BY p.scheduled_at NULLS LAST, p.created_at, p.id"
        );
        let mut items = Vec::new();
        for r in app.db.query_all_raw(stmt(&sql, vec![id.into()])).await? {
            let current: bool = r.try_get("", "current")?;
            let decision: Option<String> = r.try_get("", "decision")?;
            let answered = decision.is_some();
            items.push(ReviewPost {
                post_id: r.try_get("", "id")?,
                number: r.try_get("", "number")?,
                platform: r.try_get("", "platform")?,
                body: r.try_get("", "body")?,
                status: r.try_get("", "status")?,
                scheduled_at: r.try_get("", "scheduled_at")?,
                decision: decision.filter(|_| current),
                comment: r
                    .try_get::<Option<String>>("", "comment")?
                    .filter(|_| current),
                decided_at: r
                    .try_get::<Option<DateTime<FixedOffset>>>("", "decided_at")?
                    .filter(|_| current),
                stale: answered && !current,
            });
        }
        Ok::<_, DbErr>(Some(ReviewLinkDetail { link, items }))
    };
    match found.await {
        Ok(Some(d)) => Json(d).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "review link read"),
    }
}

/// Revokes a link at once: its address answers `404` from now on. The answers already given are
/// kept. Any member; revoking twice is `204` both times; `404` for another team's link.
#[utoipa::path(delete, path = "/review-links/{id}", tag = "review",
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn revoke(State(app): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let sql = "UPDATE review_links SET revoked_at = COALESCE(revoked_at, now()) \
               WHERE id = $1 AND team_id = $2 RETURNING id";
    match app
        .db
        .query_one_raw(stmt(sql, vec![id.into(), a.team.id.into()]))
        .await
    {
        Ok(Some(_)) => StatusCode::NO_CONTENT.into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "review link revoke"),
    }
}

/// A token as made: 64 lower-case hex characters. Anything else is not looked up.
fn token_ok(t: &str) -> bool {
    t.len() == 64
        && t.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The open link behind `secret`: not revoked, not expired. The stored hash is compared again in
/// constant time, so the lookup is only a way to find the row.
async fn open_link(
    db: &impl ConnectionTrait,
    secret: &str,
) -> Result<Option<(Uuid, String, DateTime<FixedOffset>)>, DbErr> {
    if !token_ok(secret) {
        return Ok(None);
    }
    let want = token::hash(secret);
    let row = db
        .query_one_raw(stmt(
            "SELECT id, name, expires_at, token_hash FROM review_links \
             WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > now()",
            vec![want.clone().into()],
        ))
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let got: String = row.try_get("", "token_hash")?;
    if !token::same(&got, &want) {
        return Ok(None);
    }
    Ok(Some((
        row.try_get("", "id")?,
        row.try_get("", "name")?,
        row.try_get("", "expires_at")?,
    )))
}

/// What the client sees of one post. Nothing else of the post, its team or its accounts leaves.
#[derive(Serialize, ToSchema)]
pub struct PublicReviewPost {
    /// This link's own id for the post, not the post's.
    pub id: Uuid,
    /// `false` once the post was published, taken down or deleted: nothing else is sent for it.
    pub open: bool,
    pub platform: Option<String>,
    pub body: Option<String>,
    pub media: Vec<String>,
    pub media_alt: Vec<String>,
    pub thread: Vec<ThreadPart>,
    pub first_comment: Option<String>,
    pub scheduled_at: Option<DateTime<FixedOffset>>,
    /// Which version of the post this is: sent back with an answer.
    pub version: Option<String>,
    /// `approved` or `changes`, when the client answered this version.
    pub decision: Option<String>,
    pub comment: Option<String>,
    pub decided_at: Option<DateTime<FixedOffset>>,
    /// The client answered an earlier version, which was edited since.
    pub changed: bool,
}

#[derive(Serialize, ToSchema)]
pub struct PublicReview {
    pub name: String,
    pub expires_at: DateTime<FixedOffset>,
    pub posts: Vec<PublicReviewPost>,
}

/// Public: the posts of a link. `404` for any token that is unknown, malformed, revoked or
/// expired (the same answer for all). Never cached, no referrer, not indexed. `429` past 60 reads
/// a minute for an address or 600 an hour for the link.
#[utoipa::path(get, path = "/public/review/{token}", tag = "review",
    params(("token" = String, Path)),
    responses((status = 200, body = PublicReview,
            headers(("Cache-Control" = String, description = "`no-store`"))),
        (status = 404, body = Error), (status = 429, body = Error)))]
async fn public(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(secret): Path<String>,
) -> Response {
    if !app.review_read_limiter.allow(&app.db, ip).await {
        return private(reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let found = async {
        let Some((link, name, expires_at)) = open_link(&app.db, &secret).await? else {
            return Ok(Err(StatusCode::NOT_FOUND));
        };
        if !app.review_link_read_limiter.hit(&app.db, link).await {
            return Ok(Err(StatusCode::TOO_MANY_REQUESTS));
        }
        let sql = format!(
            "SELECT i.id, {OPEN} AS open, p.platform, p.body, p.media, p.media_alt, p.thread, \
             p.first_comment, p.scheduled_at, {FINGERPRINT} AS version, d.decision, d.comment, \
             d.created_at AS decided_at, d.seen \
             FROM review_items i JOIN posts p ON p.id = i.post_id {LATEST} \
             WHERE i.link_id = $1 ORDER BY p.scheduled_at NULLS LAST, p.created_at, p.id"
        );
        let mut posts = Vec::new();
        for r in app.db.query_all_raw(stmt(&sql, vec![link.into()])).await? {
            let id: Uuid = r.try_get("", "id")?;
            let open: bool = r.try_get("", "open")?;
            let version: String = r.try_get("", "version")?;
            let seen: Option<String> = r.try_get("", "seen")?;
            let current = seen.as_deref() == Some(version.as_str());
            if !open {
                posts.push(PublicReviewPost {
                    id,
                    open: false,
                    platform: None,
                    body: None,
                    media: vec![],
                    media_alt: vec![],
                    thread: vec![],
                    first_comment: None,
                    scheduled_at: None,
                    version: None,
                    decision: None,
                    comment: None,
                    decided_at: None,
                    changed: false,
                });
                continue;
            }
            let json = |c: &str| -> Result<serde_json::Value, DbErr> {
                Ok(r.try_get::<Option<serde_json::Value>>("", c)?
                    .unwrap_or(serde_json::Value::Null))
            };
            posts.push(PublicReviewPost {
                id,
                open: true,
                platform: Some(r.try_get("", "platform")?),
                body: Some(r.try_get("", "body")?),
                media: serde_json::from_value(json("media")?).unwrap_or_default(),
                media_alt: serde_json::from_value(json("media_alt")?).unwrap_or_default(),
                thread: serde_json::from_value(json("thread")?).unwrap_or_default(),
                first_comment: r.try_get("", "first_comment")?,
                scheduled_at: r.try_get("", "scheduled_at")?,
                version: Some(version),
                decision: r
                    .try_get::<Option<String>>("", "decision")?
                    .filter(|_| current),
                comment: r
                    .try_get::<Option<String>>("", "comment")?
                    .filter(|_| current),
                decided_at: r
                    .try_get::<Option<DateTime<FixedOffset>>>("", "decided_at")?
                    .filter(|_| current),
                changed: seen.is_some() && !current,
            });
        }
        Ok::<_, DbErr>(Ok(PublicReview {
            name,
            expires_at,
            posts,
        }))
    };
    private(match found.await {
        Ok(Ok(page)) => Json(page).into_response(),
        Ok(Err(status)) => reply(
            status,
            if status == StatusCode::NOT_FOUND {
                "not_found"
            } else {
                "rate_limited"
            },
        ),
        Err(e) => internal(e, "review read"),
    })
}

#[derive(Deserialize, ToSchema)]
pub struct DecisionInput {
    /// `approved` or `changes`.
    #[serde(default)]
    pub decision: String,
    /// The `version` of the post the client was looking at.
    #[serde(default)]
    pub version: String,
    /// At most 1000 characters; required for `changes`.
    pub comment: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct Decided {
    pub decision: String,
    pub comment: Option<String>,
    pub decided_at: DateTime<FixedOffset>,
}

/// A comment as saved: trimmed, empty is none, no control characters but a line break or a tab.
fn comment_of(raw: Option<String>) -> Result<Option<String>, &'static str> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let text = raw.trim();
    if text.chars().count() > MAX_COMMENT
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
    {
        return Err("invalid_comment");
    }
    Ok((!text.is_empty()).then(|| text.replace("\r\n", "\n")))
}

/// Public: the client's answer on one post of a link (`item` is the `id` the page gave it). It is
/// recorded only while the post is still open and `version` is the post as it stands, else `409
/// changed` (the page loads it again). `404` for anything that is not an open link's own post. At
/// most 20 answers a post (`429 too_many_answers`), 20 a minute for an address and 60 an hour for
/// the link. Nothing is written but the answer.
#[utoipa::path(post, path = "/public/review/{token}/posts/{item}/decision", tag = "review",
    params(("token" = String, Path), ("item" = Uuid, Path)), request_body = DecisionInput,
    responses((status = 200, body = Decided), (status = 404, body = Error),
        (status = 409, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
async fn decide(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    Path((secret, item)): Path<(String, Uuid)>,
    Body(input): Body<DecisionInput>,
) -> Response {
    private(decide_in(&app, ip, &secret, item, input).await)
}

async fn decide_in(
    app: &AppState,
    ip: Option<std::net::IpAddr>,
    secret: &str,
    item: Uuid,
    input: DecisionInput,
) -> Response {
    if !app.review_decide_limiter.allow(&app.db, ip).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let link = match open_link(&app.db, secret).await {
        Ok(Some((link, _, _))) => link,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "review decide"),
    };
    if !app.review_link_decide_limiter.hit(&app.db, link).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    if !matches!(input.decision.as_str(), "approved" | "changes") {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_decision");
    }
    let version_ok = input.version.len() == 32
        && input
            .version
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !version_ok {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_version");
    }
    let comment = match comment_of(input.comment) {
        Ok(c) => c,
        Err(code) => return reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    };
    if input.decision == "changes" && comment.is_none() {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "comment_required");
    }
    // The post must be this link's own and still open, and the version the one the client saw.
    // The answers are counted in the same statement, so one post cannot be flooded.
    let sql = format!(
        "WITH target AS (SELECT i.id AS item_id, p.id AS post_id, {OPEN} AS open, \
           {FINGERPRINT} AS version, \
           (SELECT count(*) FROM review_decisions d WHERE d.item_id = i.id) AS answers \
         FROM review_items i JOIN posts p ON p.id = i.post_id \
         WHERE i.id = $1 AND i.link_id = $2), \
         made AS (INSERT INTO review_decisions (id, link_id, item_id, post_id, decision, comment, seen) \
           SELECT $3, $2, item_id, post_id, $4, $5, version FROM target \
           WHERE open AND version = $6 AND answers < $7 \
           RETURNING created_at) \
         SELECT (SELECT created_at FROM made) AS created_at, t.open, t.version, t.answers \
         FROM target t"
    );
    let values = vec![
        item.into(),
        link.into(),
        Uuid::now_v7().into(),
        input.decision.clone().into(),
        comment.clone().into(),
        input.version.clone().into(),
        MAX_ANSWERS_PER_POST.into(),
    ];
    let row = match app.db.query_one_raw(stmt(&sql, values)).await {
        Ok(row) => row,
        Err(e) => return internal(e, "review decide"),
    };
    let Some(row) = row else {
        return reply(StatusCode::NOT_FOUND, "not_found");
    };
    let read = || -> Result<_, DbErr> {
        Ok((
            row.try_get::<Option<DateTime<FixedOffset>>>("", "created_at")?,
            row.try_get::<bool>("", "open")?,
            row.try_get::<String>("", "version")?,
            row.try_get::<i64>("", "answers")?,
        ))
    };
    let (at, open, version, answers) = match read() {
        Ok(v) => v,
        Err(e) => return internal(e, "review decide"),
    };
    if let Some(at) = at {
        // The link and the time are the record; no address, agent or token is kept.
        tracing::info!(link = %link, item = %item, decision = %input.decision, "review answer");
        let body = Decided {
            decision: input.decision,
            comment,
            decided_at: at,
        };
        return Json(body).into_response();
    }
    if !open {
        reply(StatusCode::NOT_FOUND, "not_found")
    } else if version != input.version {
        reply(StatusCode::CONFLICT, "changed")
    } else if answers >= MAX_ANSWERS_PER_POST {
        reply(StatusCode::TOO_MANY_REQUESTS, "too_many_answers")
    } else {
        reply(StatusCode::CONFLICT, "changed")
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(index, create))
        .routes(routes!(show, revoke))
        .routes(routes!(public))
        .routes(routes!(decide))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{v1, Route};
    vec![
        Route::get("/v1/public/review/{token}", v1(MAX_BODY_BYTES), public),
        Route::get("/v1/review-links", v1(MAX_BODY_BYTES), index),
        Route::get("/v1/review-links/{id}", v1(MAX_BODY_BYTES), show),
        Route::post("/v1/review-links", v1(MAX_BODY_BYTES), create),
        Route::delete("/v1/review-links/{id}", v1(MAX_BODY_BYTES), revoke),
        Route::post(
            "/v1/public/review/{token}/posts/{item}/decision",
            v1(MAX_BODY_BYTES),
            decide,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::{comment_of, token_ok};

    #[test]
    fn a_token_is_64_lower_case_hex() {
        assert!(token_ok(&"a1".repeat(32)));
        assert!(!token_ok(&"A1".repeat(32)));
        assert!(!token_ok(&"a1".repeat(31)));
        assert!(!token_ok(&format!("{}g", "a".repeat(63))));
        assert!(!token_ok(""));
    }

    #[test]
    fn a_comment_is_trimmed_and_plain() {
        assert_eq!(comment_of(None), Ok(None));
        assert_eq!(comment_of(Some("  ".into())), Ok(None));
        assert_eq!(
            comment_of(Some(" Fix the date\r\nplease ".into())),
            Ok(Some("Fix the date\nplease".into()))
        );
        assert!(comment_of(Some("a\u{0}b".into())).is_err());
        assert!(comment_of(Some("x".repeat(1001))).is_err());
        assert!(comment_of(Some("x".repeat(1000))).is_ok());
    }
}
