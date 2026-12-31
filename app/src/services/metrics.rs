//! Post metrics: the likes, comments, shares and views of published targets, read from the
//! platforms that give them with the scopes an account has (`supported`; the root post of a
//! thread only), one latest row per target in `post_metrics`, no history. Threads needs
//! `threads_manage_insights`, which Meta has not approved on Cloud yet. LinkedIn, TikTok and X
//! are read only once the admin ticked that the network approved the app for it, or (X) that its
//! price is fine; of LinkedIn's accounts only Pages have the permission. X bills each post it returns and LinkedIn counts four calls a post against a
//! small daily limit, so both are read once a UTC day for a week (`SPARSE`), and X stops at a
//! month's limit for the whole install (`x_left`, `x_spend`).
//!
//! `tick` (every 15 minutes) reads the due targets, 500 a pass (`GO_ON`: further passes),
//! grouped by account and batched as each platform allows. A batch is claimed first (`claim`, one statement, which is also the
//! once-a-minute limit of `POST /posts/{id}/metrics/refresh`), so two instances never read one
//! target twice and no connection is held while a platform is asked. A failed batch keeps the
//! old numbers, stores `error` and waits twice as long per failed try, at most a day; a post the
//! platform does not show is `gone` and asked for again a week later, `GONE_TRIES` times. A
//! reconnect of the account clears both (`reset`), so a lost permission heals itself.
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use crate::database::{
    ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement, TransactionTrait, Value,
};
use serde_json::Value as Json;
use tokio::time::Instant;
use uuid::Uuid;

use crate::{models::SocialAccount, state::AppState};

use crate::services::connectors::{
    bluesky::PostError, linkedin::MEMBER_STATS_SCOPE, meta::Uncounted,
};

use crate::services::publish;

/// The platforms whose counts are read now, in alphabetical order. LinkedIn, TikTok and X need an
/// approval or money, so each is never called until its tick in the admin console is on.
pub fn supported(app: &AppState) -> Vec<&'static str> {
    let c = &app.connectors;
    [
        ("bluesky", true),
        ("facebook", true),
        ("instagram", true),
        ("linkedin", c.linkedin.community_api()),
        ("mastodon", true),
        ("pinterest", true),
        ("threads", true),
        ("tiktok", c.tiktok.video_list()),
        ("x", c.x.post_stats()),
        ("youtube", true),
    ]
    .into_iter()
    .filter_map(|(platform, on)| on.then_some(platform))
    .collect()
}
/// `supported`, for a caller: a token's is for somebody else's product (the API and MCP), and
/// LinkedIn's Marketing API terms keep its numbers inside the app that was approved for them.
pub fn supported_for(app: &AppState, token: bool) -> Vec<&'static str> {
    let mut read = supported(app);
    read.retain(|p| !(token && matches!(*p, "linkedin" | "youtube")));
    read
}

/// Deletes the numbers of a LinkedIn or YouTube account about to be disconnected: both want what
/// was read for a customer gone soon after they leave. The other networks' stay with the posts.
pub async fn forget(db: &impl ConnectionTrait, account: Uuid) -> Result<(), DbErr> {
    let stmt = sql(
        "DELETE FROM post_metrics WHERE platform IN ('linkedin', 'youtube') \
         AND target_id IN (SELECT id FROM post_targets WHERE social_account_id = $1)",
        vec![account.into()],
    );
    db.execute_raw(stmt).await.map(|_| ())
}

/// Empties the YouTube numbers that could not be confirmed for 30 days, as YouTube asks: the
/// channel's token is dead, the video is gone, or every read failed. The rows stay, so a channel
/// connected again is read again.
pub async fn forget_unconfirmed(db: &impl ConnectionTrait) -> Result<(), DbErr> {
    let text = format!(
        "UPDATE post_metrics SET likes = NULL, comments = NULL, shares = NULL, views = NULL \
         WHERE platform = 'youtube' AND COALESCE(likes, comments, shares, views) IS NOT NULL \
         AND (fetched_at < now() - interval '30 days' OR attempts >= 30 \
           OR (error = 'gone' AND attempts >= {GONE_TRIES}))"
    );
    db.execute_raw(sql(&text, vec![])).await.map(|_| ())
}

/// Read once a UTC day, from an hour after publishing to a week: a read costs money (X) or a
/// share of a small daily limit (LinkedIn).
const SPARSE: &str = "p.platform IN ('x', 'linkedin')";
/// What LinkedIn gives of a member's own post, one a call: likes, comments, shares, views.
const LINKEDIN_KINDS: [&str; 4] = ["REACTION", "COMMENT", "RESHARE", "IMPRESSION"];
/// The first day of this UTC month, which a row of `x_stats_usage` is for.
const MONTH: &str = "date_trunc('month', now() AT TIME ZONE 'UTC')::date";
pub const EVERY_SECS: u64 = 15 * 60;
const LOCK: i64 = 0x004d_4554_5249_4353;
/// No batch starts after this much of a round; what is left stays due.
const ROUND: Duration = Duration::from_secs(5 * 60);
/// Targets one pass of a round takes, the longest unread first.
const PER_PASS: usize = 500;
/// The networks a round goes on with after a full first pass. Their limits are per account
/// (Meta counts a call with a Page's token against that Page alone), so more accounts are more
/// room. The others have a limit or a price for the whole install or per address, and keep to
/// what fits in the first pass.
const GO_ON: &str = "p.platform IN ('facebook', 'instagram', 'threads')";
/// `GO_ON` once Meta's app is over its limit: Threads is an app of its own.
const GO_ON_WITHOUT_META: &str = "p.platform = 'threads'";
/// A later pass leaves an account at this many reads in `SHARE_MINUTES`, so the later passes add
/// at most 960 calls a day to an account (a Reel takes two): a fifth of the least Meta allows one
/// that anybody saw (4,800 for each person who engaged with a Page, or each impression, in 24
/// hours). The inbox and publishing share that limit.
const SHARE: i64 = 5;
/// Shorter than from the end of one round (`ROUND`) to the start of the next, so a round's reads
/// do not count against the next.
const SHARE_MINUTES: i64 = 10;
/// Accounts read at once.
const AT_ONCE: usize = 8;
const FACEBOOK_FIELDS: &str =
    "reactions.summary(total_count).limit(0),comments.summary(total_count).limit(0),shares";
/// What a video node (a Reel) has of them: no reactions and no shares.
const FACEBOOK_VIDEO_FIELDS: &str =
    "likes.summary(total_count).limit(0),comments.summary(total_count).limit(0)";
const INSTAGRAM_FIELDS: &str = "like_count,comments_count";
/// Times a `gone` post is asked for again, a week apart.
const GONE_TRIES: i32 = 4;

/// When the tick reads a target again: never read, or last tried over an hour ago (12 hours once
/// the post is two days old), doubled per failed try up to a day; a `gone` one a week after its
/// last try, `GONE_TRIES` times. Not after 30 days, but YouTube's numbers are confirmed every 25
/// days for as long as they are kept (`forget_unconfirmed`). A `SPARSE` platform has its own rule.
fn due_now() -> String {
    format!(
        "CASE WHEN {SPARSE} THEN t.published_at > now() - interval '7 days' \
           AND t.published_at <= now() - interval '1 hour' \
           AND (m.target_id IS NULL OR m.fetched_at < \
             date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') \
         WHEN p.platform = 'youtube' AND t.published_at <= now() - interval '30 days' \
           THEN (m.error = 'gone' AND m.attempts <= {GONE_TRIES} \
             AND m.fetched_at <= now() - interval '7 days') \
           OR (m.error IS DISTINCT FROM 'gone' AND m.fetched_at <= now() - \
             CASE WHEN m.attempts > 0 THEN interval '1 day' ELSE interval '25 days' END) \
         ELSE t.published_at > now() - interval '30 days' AND (m.target_id IS NULL \
         OR (m.error = 'gone' AND m.attempts <= {GONE_TRIES} \
           AND m.fetched_at <= now() - interval '7 days') \
         OR (m.error IS DISTINCT FROM 'gone' AND m.fetched_at <= now() - LEAST( \
           (CASE WHEN t.published_at > now() - interval '48 hours' THEN interval '1 hour' \
             ELSE interval '12 hours' END) * power(2, LEAST(m.attempts, 10)), \
           interval '24 hours'))) END"
    )
}

/// What a platform counts on one post; `None` is a number it does not give (or hides).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub likes: Option<i64>,
    pub comments: Option<i64>,
    pub shares: Option<i64>,
    pub views: Option<i64>,
}

/// A published target whose counts can be read.
pub struct Due {
    target: Uuid,
    account: Uuid,
    /// Of Facebook or Instagram, which share one app's limit.
    meta: bool,
    remote_id: String,
    /// Published over an hour ago, so a platform that does not know it has lost it.
    old: bool,
    /// Tried within the last minute.
    pub recent: bool,
}

fn sql(text: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, text, values)
}

/// How many more X posts may be read this month.
async fn x_left(db: &impl ConnectionTrait, limit: i64) -> Result<i64, DbErr> {
    let text = format!("SELECT reads FROM x_stats_usage WHERE month = {MONTH}");
    let spent: i64 = match db.query_one_raw(sql(&text, vec![])).await? {
        Some(r) => r.try_get("", "reads")?,
        None => 0,
    };
    Ok((limit - spent).max(0))
}

/// Counts `n` X posts against the month before they are asked for, whatever X then answers.
/// `false`, and nothing counted, when they would pass `limit`: two instances cannot spend the
/// same reads.
async fn x_spend(db: &impl ConnectionTrait, n: i64, limit: i64) -> Result<bool, DbErr> {
    let text = format!(
        "INSERT INTO x_stats_usage (month, reads) SELECT {MONTH}, $1::bigint \
         WHERE $1::bigint <= $2::bigint \
         ON CONFLICT (month) DO UPDATE SET reads = x_stats_usage.reads + excluded.reads \
           WHERE x_stats_usage.reads + excluded.reads <= $2::bigint"
    );
    let done = db
        .execute_raw(sql(&text, vec![n.into(), limit.into()]))
        .await?;
    Ok(done.rows_affected() == 1)
}

/// The published targets of supported platforms that match `cond`, the longest unread first, at
/// most `PER_PASS`. An account that needs a reconnect is left out, as is a disconnected one, and
/// X once its month is spent. TikTok's id of a video is in its link (`remote_id` is the publish
/// id), which only a public video has. LinkedIn gives a Page's numbers, and a profile's only with
/// `MEMBER_STATS_SCOPE`. `turns` is a condition on `turn`, a target's place among those of its
/// `account` that match.
async fn due(
    app: &AppState,
    db: &impl ConnectionTrait,
    (cond, turns): (&str, &str),
    values: Vec<Value>,
) -> Result<Vec<Due>, DbErr> {
    let mut platforms = supported(app);
    if platforms.contains(&"x") && x_left(db, app.connectors.x.stats_reads).await? == 0 {
        platforms.retain(|p| *p != "x");
    }
    let platforms: Vec<String> = platforms.iter().map(|p| format!("'{p}'")).collect();
    let platforms = platforms.join(", ");
    let video = "substring(t.remote_url from '/video/([0-9]+)$')";
    let text = format!(
        "SELECT * FROM (SELECT t.id AS target, t.social_account_id AS account, m.fetched_at, \
           row_number() OVER (PARTITION BY t.social_account_id \
             ORDER BY m.fetched_at ASC NULLS FIRST, t.id) AS turn, \
           CASE WHEN p.platform = 'tiktok' THEN {video} ELSE t.remote_id END AS remote_id, \
           p.platform IN ('facebook', 'instagram') AS meta, \
           t.published_at <= now() - interval '1 hour' AS old, \
           COALESCE(m.fetched_at > now() - interval '1 minute', false) AS recent \
         FROM post_targets t \
         JOIN posts p ON p.id = t.post_id \
         JOIN social_accounts a ON a.id = t.social_account_id \
         LEFT JOIN post_metrics m ON m.target_id = t.id \
         WHERE t.status = 'published' AND t.remote_id IS NOT NULL AND t.published_at IS NOT NULL \
           AND t.share IS DISTINCT FROM 'repost' \
           AND p.platform IN ({platforms}) \
           AND (p.platform <> 'tiktok' OR {video} IS NOT NULL) \
           AND (p.platform <> 'linkedin' OR a.meta->>'organization' IS NOT NULL \
             OR a.meta->'scopes' @> '[\"{MEMBER_STATS_SCOPE}\"]') \
           AND COALESCE(a.meta->>'reconnect', 'false') <> 'true' AND {cond}) d \
         WHERE {turns} ORDER BY fetched_at ASC NULLS FIRST, target LIMIT {PER_PASS}"
    );
    let rows = db.query_all_raw(sql(&text, values)).await?;
    rows.iter()
        .map(|r| {
            Ok(Due {
                target: r.try_get("", "target")?,
                account: r.try_get("", "account")?,
                meta: r.try_get("", "meta")?,
                remote_id: r.try_get("", "remote_id")?,
                old: r.try_get("", "old")?,
                recent: r.try_get("", "recent")?,
            })
        })
        .collect()
}

/// The targets of post `id` a refresh may read, whatever their age.
pub async fn of_post(app: &AppState, id: Uuid) -> Result<Vec<Due>, DbErr> {
    due(app, &app.db, ("p.id = $1", "true"), vec![id.into()]).await
}

/// What is due for a later pass of a round: of the `GO_ON` networks, at most `SHARE` an account,
/// and none of the accounts in `skip`.
async fn due_later(
    app: &AppState,
    skip: &HashSet<Uuid>,
    meta_limited: bool,
) -> Result<Vec<Due>, DbErr> {
    let networks = if meta_limited {
        GO_ON_WITHOUT_META
    } else {
        GO_ON
    };
    let cond = format!(
        "{} AND {networks} AND t.social_account_id <> ALL($1)",
        due_now()
    );
    let turns = format!(
        "turn <= {SHARE} AND turn + (SELECT count(*) FROM post_targets s \
           JOIN post_metrics r ON r.target_id = s.id WHERE s.social_account_id = d.account \
           AND r.fetched_at > now() - interval '{SHARE_MINUTES} minutes') <= {SHARE}"
    );
    let skip: Vec<Uuid> = skip.iter().copied().collect();
    due(app, &app.db, (&cond, &turns), vec![skip.into()]).await
}

/// What is due of the networks a later pass does not take, without the accounts in `skip`.
async fn due_others(app: &AppState, skip: &HashSet<Uuid>) -> Result<Vec<Due>, DbErr> {
    let cond = format!(
        "{} AND NOT ({GO_ON}) AND t.social_account_id <> ALL($1)",
        due_now()
    );
    let skip: Vec<Uuid> = skip.iter().copied().collect();
    due(app, &app.db, (&cond, "true"), vec![skip.into()]).await
}

/// Marks `batch` as tried now and returns the targets this call got: one tried within the last
/// minute (by another instance, or a refresh) is left to that try.
async fn claim(db: &DatabaseConnection, batch: &[Due]) -> Result<HashSet<Uuid>, DbErr> {
    // The ids are UUIDs read from the database, so they are safe to write into the statement.
    let ids: Vec<String> = batch.iter().map(|d| format!("'{}'", d.target)).collect();
    let text = format!(
        "INSERT INTO post_metrics (target_id, post_id, team_id, platform, fetched_at) \
         SELECT t.id, p.id, p.team_id, p.platform, now() FROM post_targets t \
         JOIN posts p ON p.id = t.post_id WHERE t.id IN ({}) \
         ON CONFLICT (target_id) DO UPDATE SET fetched_at = now() \
           WHERE post_metrics.fetched_at <= now() - interval '1 minute' \
         RETURNING target_id",
        ids.join(", ")
    );
    let rows = db.query_all_raw(sql(&text, vec![])).await?;
    rows.iter().map(|r| r.try_get("", "target_id")).collect()
}

/// Forgets the errors of an account's targets, `gone` included, so the next round reads them
/// again: called when the account is connected again, which is what mends a lost permission.
pub async fn reset(db: &impl ConnectionTrait, account: Uuid) -> Result<(), DbErr> {
    let stmt = sql(
        "UPDATE post_metrics SET error = NULL, attempts = 0 WHERE error IS NOT NULL \
         AND target_id IN (SELECT id FROM post_targets WHERE social_account_id = $1)",
        vec![account.into()],
    );
    db.execute_raw(stmt).await.map(|_| ())
}

fn why(e: PostError) -> String {
    match e {
        PostError::Reconnect => "reconnect".into(),
        PostError::Denied => "denied".into(),
        PostError::Failed(msg) => msg,
    }
}

/// A count as a platform writes it: a number, or (YouTube) a string of digits.
fn num(v: &Json) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

/// One post's counts, or why the platform would not give them for it alone.
type Read = Result<Counts, String>;

/// Meta's answer for `ids`, by id, one call each (Graph v26 has no `/?ids=`); a post that is not
/// there is left out. One that is refused is asked once more with `video` (the fields a video
/// node has, for a Reel); what is still refused is that post's error only. `Err` is a failure of
/// the account (token, rate limit, Meta down), where asking again would not help; `limited` is set
/// when it is the whole app's.
async fn meta_counts(
    app: &AppState,
    token: &str,
    ids: &[&str],
    (fields, video): (&str, Option<&str>),
    counts: fn(&Json) -> Counts,
    limited: &AtomicBool,
) -> Result<HashMap<String, Read>, String> {
    let mut found = HashMap::new();
    for id in ids {
        let mut got = app.connectors.meta.counts(token, id, fields).await;
        if let (Err(Uncounted::Refused(_)), Some(video)) = (&got, video) {
            got = app.connectors.meta.counts(token, id, video).await;
        }
        match got {
            Ok(one) if one.is_object() => {
                found.insert((*id).to_owned(), Ok(counts(&one)));
            }
            Ok(_) | Err(Uncounted::Missing) => {}
            Err(Uncounted::Refused(msg)) => {
                found.insert((*id).to_owned(), Err(msg));
            }
            Err(Uncounted::AppLimited(e)) => {
                limited.store(true, Ordering::Relaxed);
                return Err(why(e));
            }
            Err(Uncounted::Failed(e)) => return Err(why(e)),
        }
    }
    Ok(found)
}

/// Threads' insight metrics for one post: a `data` list of `name` and `values[0].value`.
/// Shares are reposts, quotes and shares together.
fn threads_counts(v: &Json) -> Counts {
    let value = |name: &str| -> Option<i64> {
        v["data"]
            .as_array()?
            .iter()
            .find(|m| m["name"].as_str() == Some(name))
            .and_then(|m| m["values"].as_array())
            .and_then(|values| values.first())
            .and_then(|first| num(&first["value"]))
    };
    let reposts = value("reposts");
    let quotes = value("quotes");
    let shares = value("shares");
    Counts {
        likes: value("likes"),
        comments: value("replies"),
        shares: match (reposts, quotes, shares) {
            (None, None, None) => None,
            (r, q, s) => Some(r.unwrap_or(0) + q.unwrap_or(0) + s.unwrap_or(0)),
        },
        views: value("views"),
    }
}

/// X's counts: shares are reposts and quotes together. X is renaming `retweet_count` to
/// `repost_count`, so either is read.
fn x_counts(m: &Json) -> Counts {
    let reposts = num(&m["repost_count"]).or_else(|| num(&m["retweet_count"]));
    Counts {
        likes: num(&m["like_count"]),
        comments: num(&m["reply_count"]),
        shares: reposts.map(|n| n + num(&m["quote_count"]).unwrap_or(0)),
        views: num(&m["impression_count"]),
    }
}

/// LinkedIn's counts. A Page's posts come in one call; a member's own take one a number, and a
/// refusal of one post's numbers is that post's error.
async fn linkedin_counts(
    app: &AppState,
    account: &SocialAccount,
    token: &str,
    ids: &[&str],
) -> Result<HashMap<String, Read>, String> {
    let linkedin = &app.connectors.linkedin;
    // LinkedIn may leave out a post nobody saw yet, so one that is missing is asked for again,
    // never called gone.
    let missing = || Err("not_found".to_owned());
    let mut found: HashMap<String, Read> =
        ids.iter().map(|id| ((*id).to_owned(), missing())).collect();
    if let Some(page) = crate::services::linkedin_inbox::organization(&account.meta) {
        let all = linkedin
            .page_statistics(token, page, ids)
            .await
            .map_err(why)?;
        // A like of an advert that is taken back counts below zero.
        let count = |v: &Json| num(v).map(|n| n.max(0));
        for (id, s) in all {
            let counts = Counts {
                likes: count(&s["likeCount"]),
                comments: count(&s["commentCount"]),
                shares: count(&s["shareCount"]),
                views: count(&s["impressionCount"]),
            };
            found.insert(id, Ok(counts));
        }
        return Ok(found);
    }
    for id in ids {
        let mut got = [None; LINKEDIN_KINDS.len()];
        let mut refused = None;
        for (slot, kind) in got.iter_mut().zip(LINKEDIN_KINDS) {
            match linkedin.member_statistic(token, id, kind).await {
                Ok(n) => *slot = n,
                Err(PostError::Failed(msg)) => {
                    refused = Some(msg);
                    break;
                }
                Err(e) => return Err(why(e)),
            }
        }
        let [likes, comments, shares, views] = got;
        let read = match refused {
            Some(msg) => Err(msg),
            None if got == [None; LINKEDIN_KINDS.len()] => missing(),
            None => Ok(Counts {
                likes,
                comments,
                shares,
                views,
            }),
        };
        found.insert((*id).to_owned(), read);
    }
    Ok(found)
}

/// The counts of the posts `ids` of one account, by remote id; a post the platform no longer
/// has is left out.
async fn fetch(
    app: &AppState,
    account: &SocialAccount,
    token: &str,
    ids: &[&str],
    limited: &AtomicBool,
) -> Result<HashMap<String, Read>, String> {
    match account.provider.as_str() {
        "bluesky" => {
            let creds = publish::creds(account, token);
            let posts = app.connectors.bluesky.posts(&creds, ids).await;
            let posts = posts.map_err(|e| e.code().to_owned())?;
            let counts = |p: &Json| Counts {
                likes: num(&p["likeCount"]),
                comments: num(&p["replyCount"]),
                shares: Some(
                    num(&p["repostCount"]).unwrap_or(0) + num(&p["quoteCount"]).unwrap_or(0),
                ),
                views: None,
            };
            Ok(posts
                .iter()
                .filter_map(|p| Some((p["uri"].as_str()?.to_owned(), Ok(counts(p)))))
                .collect())
        }
        "threads" => {
            let mut found = HashMap::new();
            for id in ids {
                match app.connectors.threads.insights(token, id).await {
                    Ok(v) => {
                        found.insert((*id).to_owned(), Ok(threads_counts(&v)));
                    }
                    Err(e @ (PostError::Reconnect | PostError::Denied)) => {
                        return Err(why(e));
                    }
                    Err(PostError::Failed(msg)) => {
                        found.insert((*id).to_owned(), Err(msg));
                    }
                }
            }
            Ok(found)
        }
        "mastodon" => {
            let Some(host) = account.meta["host"].as_str() else {
                return Err("no_server".into());
            };
            let mut found = HashMap::new();
            for id in ids {
                // What fails here fails for the account (a dead token, a limit, a server that is
                // down), so the rest of the batch is not asked for.
                let status = app.connectors.mastodon.read_status(host, token, id).await;
                if let Some(s) = status.map_err(why)? {
                    let quotes = num(&s["quotes_count"]).unwrap_or(0);
                    let counts = Counts {
                        likes: num(&s["favourites_count"]),
                        comments: num(&s["replies_count"]),
                        // Servers count quotes from Mastodon 4.5.
                        shares: num(&s["reblogs_count"]).map(|n| n + quotes),
                        views: None,
                    };
                    found.insert((*id).to_owned(), Ok(counts));
                }
            }
            Ok(found)
        }
        "youtube" => {
            let videos = app
                .connectors
                .youtube
                .statistics(token, ids)
                .await
                .map_err(why)?;
            let counts = |s: &Json| Counts {
                likes: num(&s["likeCount"]),
                comments: num(&s["commentCount"]),
                shares: None,
                views: num(&s["viewCount"]),
            };
            Ok(videos
                .iter()
                .filter_map(|v| Some((v["id"].as_str()?.to_owned(), Ok(counts(&v["statistics"])))))
                .collect())
        }
        "facebook" => {
            let fields = (FACEBOOK_FIELDS, Some(FACEBOOK_VIDEO_FIELDS));
            let counts = |p: &Json| {
                let post = p["reactions"].is_object();
                let likes = if post { &p["reactions"] } else { &p["likes"] };
                Counts {
                    likes: num(&likes["summary"]["total_count"]),
                    comments: num(&p["comments"]["summary"]["total_count"]),
                    // Graph leaves `shares` out of a post nobody shared; a video has none.
                    shares: post.then(|| num(&p["shares"]["count"]).unwrap_or(0)),
                    views: None,
                }
            };
            meta_counts(app, token, ids, fields, counts, limited).await
        }
        "instagram" => {
            let counts = |m: &Json| Counts {
                // Left out when the account hides its like counts.
                likes: num(&m["like_count"]),
                comments: num(&m["comments_count"]),
                shares: None,
                views: None,
            };
            meta_counts(app, token, ids, (INSTAGRAM_FIELDS, None), counts, limited).await
        }
        "x" => {
            let posts = app.connectors.x.statistics(token, ids).await.map_err(why)?;
            Ok(posts
                .into_iter()
                .map(|(id, m)| (id, Ok(x_counts(&m))))
                .collect())
        }
        "tiktok" => {
            let videos = app.connectors.tiktok.statistics(token, ids).await;
            let counts = |v: &Json| Counts {
                likes: num(&v["like_count"]),
                comments: num(&v["comment_count"]),
                shares: num(&v["share_count"]),
                views: num(&v["view_count"]),
            };
            Ok(videos
                .map_err(why)?
                .iter()
                .filter_map(|v| Some((v["id"].as_str()?.to_owned(), Ok(counts(v)))))
                .collect())
        }
        "pinterest" => {
            let mut found = HashMap::new();
            for id in ids {
                // As for Mastodon: what fails here fails for the account.
                let pin = app.connectors.pinterest.metrics(token, id).await;
                if let Some(m) = pin.map_err(why)? {
                    let counts = Counts {
                        likes: num(&m["reaction"]),
                        comments: num(&m["comment"]),
                        shares: num(&m["save"]),
                        views: num(&m["impression"]),
                    };
                    found.insert((*id).to_owned(), Ok(counts));
                }
            }
            Ok(found)
        }
        "linkedin" => linkedin_counts(app, account, token, ids).await,
        _ => Err("unsupported".into()),
    }
}

/// Saves what a read of `batch` gave: the counts, `gone` for a post the platform does not show
/// (`not_found` while it is under an hour old, since a platform can be slow to show a new
/// post), or the error, of the post or of the whole read, with one more failed try. `attempts`
/// of a `gone` row counts the times it was found gone.
async fn record(
    db: &DatabaseConnection,
    batch: &[&Due],
    got: &Result<HashMap<String, Read>, String>,
) -> Result<(), DbErr> {
    let failed = |d: &Due, error: &str| {
        sql(
            "UPDATE post_metrics SET error = $2, attempts = attempts + 1, fetched_at = now() \
             WHERE target_id = $1",
            vec![d.target.into(), error.into()],
        )
    };
    for d in batch {
        let stmt = match got.as_ref().map(|all| all.get(&d.remote_id)) {
            Ok(Some(Ok(c))) => sql(
                "UPDATE post_metrics SET likes = $2, comments = $3, shares = $4, views = $5, \
                 fetched_at = now(), error = NULL, attempts = 0 WHERE target_id = $1",
                vec![
                    d.target.into(),
                    c.likes.into(),
                    c.comments.into(),
                    c.shares.into(),
                    c.views.into(),
                ],
            ),
            Ok(None) if d.old => sql(
                "UPDATE post_metrics SET fetched_at = now(), error = 'gone', attempts = \
                 CASE WHEN error = 'gone' THEN attempts + 1 ELSE 1 END WHERE target_id = $1",
                vec![d.target.into()],
            ),
            Ok(None) => failed(d, "not_found"),
            Ok(Some(Err(e))) | Err(e) => failed(d, e),
        };
        db.execute_raw(stmt).await?;
    }
    Ok(())
}

/// Reads the targets of one account, a batch at a time (25 for Bluesky, 20 for TikTok, 50 for the
/// others). An
/// account whose token cannot be had (it needs a reconnect, or its renewal failed) is skipped:
/// its targets are claimed all the same, so they wait their turn again (an hour, or 12) and do
/// not fill the front of every round while the account is out. Whether the network answered for
/// the account. Once `limited` is set, nothing more of Facebook or Instagram is claimed or asked
/// for: what is left comes first in the next round.
async fn read_account(
    app: &AppState,
    account: Uuid,
    rows: Vec<Due>,
    until: Instant,
    limited: &AtomicBool,
) -> Result<bool, DbErr> {
    let Some(account) = SocialAccount::find(account)
        .await
        .map_err(crate::models::db_err)?
    else {
        return Ok(false);
    };
    let meta = matches!(account.provider.as_str(), "facebook" | "instagram");
    let stopped = || meta && limited.load(Ordering::Relaxed);
    if stopped() {
        return Ok(false);
    }
    // Posting off: the account is not read either, as X charges for it.
    if account.provider == "x" && !crate::http::handlers::x::x_posts(&account.meta) {
        return claim(&app.db, &rows).await.map(|_| false);
    }
    let Ok(token) = publish::credential(app, &account).await else {
        return claim(&app.db, &rows).await.map(|_| false);
    };
    let size = match account.provider.as_str() {
        "bluesky" => 25,
        "tiktok" => crate::services::connectors::tiktok::STATS_BATCH,
        _ => 50,
    };
    let x_limit = (account.provider == "x").then_some(app.connectors.x.stats_reads);
    let mut answered = true;
    for batch in rows.chunks(size) {
        if Instant::now() >= until || stopped() {
            break;
        }
        // What is left of X's month; a target past it stays unclaimed.
        let batch = match x_limit {
            Some(limit) => {
                let left = usize::try_from(x_left(&app.db, limit).await?).unwrap_or(usize::MAX);
                &batch[..left.min(batch.len())]
            }
            None => batch,
        };
        if batch.is_empty() {
            break;
        }
        let mine = claim(&app.db, batch).await?;
        let batch: Vec<&Due> = batch.iter().filter(|d| mine.contains(&d.target)).collect();
        if batch.is_empty() {
            continue;
        }
        if let Some(limit) = x_limit {
            let n = i64::try_from(batch.len()).unwrap_or(i64::MAX);
            if !x_spend(&app.db, n, limit).await? {
                break;
            }
        }
        let ids: Vec<&str> = batch.iter().map(|d| d.remote_id.as_str()).collect();
        let got = fetch(app, &account, &token, &ids, limited).await;
        if let Err(e) = &got {
            tracing::warn!(error = %e, account = %account.id, "metrics read failed");
            answered = false;
        }
        record(&app.db, &batch, &got).await?;
    }
    Ok(answered)
}

/// The accounts being read, `AT_ONCE` at a time.
#[derive(Default)]
struct Reads {
    running: tokio::task::JoinSet<Option<Uuid>>,
    /// The accounts a later pass leaves alone: being read now, or not answered this round.
    skip: HashSet<Uuid>,
    /// Meta said its whole app, which Facebook and Instagram share, is over its limit.
    meta_limited: Arc<AtomicBool>,
}

impl Reads {
    /// Starts the reads of `rows`, each account as a place is free; no batch starts after `until`.
    async fn start(&mut self, app: &AppState, rows: Vec<Due>, until: Instant) {
        let mut by_account: HashMap<Uuid, Vec<Due>> = HashMap::new();
        for d in rows {
            by_account.entry(d.account).or_default().push(d);
        }
        for (account, rows) in by_account {
            if self.running.len() >= AT_ONCE {
                self.ended().await;
            }
            self.skip.insert(account);
            let app = app.clone();
            let limited = self.meta_limited.clone();
            self.running.spawn(crate::http::task::keep(async move {
                // A task of its own has no application context, which the models need.
                let done = app.within(read_account(&app, account, rows, until, &limited));
                match done.await {
                    Ok(answered) => answered.then_some(account),
                    Err(e) => {
                        tracing::warn!(error = %e, account = %account, "metrics not saved");
                        None
                    }
                }
            }));
        }
    }

    /// Waits for one read to end; `false` when none is running. A read that panicked ends its own
    /// task only.
    async fn ended(&mut self) -> bool {
        let Some(done) = self.running.join_next().await else {
            return false;
        };
        if let Ok(Some(account)) = done {
            self.skip.remove(&account);
        }
        true
    }
}

/// Reads and stores the counts of `rows`, `AT_ONCE` accounts at a time; no batch starts after
/// `until`.
pub async fn read(app: &AppState, rows: Vec<Due>, until: Instant) {
    let mut reads = Reads::default();
    reads.start(app, rows, until).await;
    while reads.ended().await {}
}

/// One round: passes of the due targets, `PER_PASS` each, until a pass is not full or `ROUND` is
/// spent. The first pass takes every network, the later ones `due_later`. A pass starts while the
/// last accounts of the one before are still read, so an account that hangs holds one place and
/// not the round. Skips while another instance holds the lock.
///
/// Meta's app-wide limit ends the reads of Facebook and Instagram. Their posts stay due and would
/// fill the first pass of every round while it lasts, so the other networks then get the places
/// Meta had in it: never more than one pass a round, as without the limit.
///
/// The lock is transaction-level, as in the other ticks, and covers only the first read of what
/// is due: each batch is claimed before its platform is asked, so no connection waits on one.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    app.within(tick_in_scope(app)).await
}

async fn tick_in_scope(app: &AppState) -> Result<(), DbErr> {
    let lock = app.db.begin().await?;
    let row = lock
        .query_one_raw(sql(
            "SELECT pg_try_advisory_xact_lock($1) AS ok",
            vec![LOCK.into()],
        ))
        .await?;
    let locked: bool = match row {
        Some(r) => r.try_get("", "ok")?,
        None => false,
    };
    if !locked {
        return Ok(());
    }
    let mut rows = due(app, &lock, (&due_now(), "true"), vec![]).await?;
    lock.commit().await?;
    let until = Instant::now() + ROUND;
    let mut reads = Reads::default();
    // Only a full first pass can have left another network out.
    let metas = match rows.len() {
        PER_PASS => rows.iter().filter(|d| d.meta).count(),
        _ => 0,
    };
    let done = loop {
        let full = rows.len() == PER_PASS;
        reads.start(app, rows, until).await;
        if !full || Instant::now() >= until {
            break Ok(());
        }
        rows = match due_later(app, &reads.skip, reads.meta_limited.load(Ordering::Relaxed)).await {
            Ok(rows) => rows,
            Err(e) => break Err(e),
        };
    };
    while reads.ended().await {}
    done?;
    if metas > 0 && reads.meta_limited.load(Ordering::Relaxed) && Instant::now() < until {
        let mut rows = due_others(app, &reads.skip).await?;
        rows.truncate(metas);
        reads.start(app, rows, until).await;
        while reads.ended().await {}
    }
    Ok(())
}
