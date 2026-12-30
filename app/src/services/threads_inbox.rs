//! Threads in the inbox: replies to the account's posts (kind `comment`) and posts that tag it
//! (kind `mention`), read into `inbox_items` like Bluesky's, so filters, inboxes, contacts and
//! automations work on them unchanged. Threads has no direct messages and no like call for apps.
//!
//! Reading is by polling, since Threads webhooks reach only an approved app (`webhook` turns a
//! delivery into an early poll of the accounts it names, nothing more):
//! - a fast pass every 5 minutes reads the account's mentions, the last 2 days of its posts and the
//!   replies under those that have any;
//! - an hourly pass reads the whole 7 days again (the gap recovery), and probes that
//!   `threads_read_replies` was granted;
//! - a slow pass every 6 hours reads up to 5 conversations of posts that still hold an unanswered
//!   reply from the last 30 days (`inbox::older_roots`, resumed after `older_cursor`, leaving out
//!   the posts the pass above just read), right after it, for the replies the account wrote there,
//!   and up to 10 of the posts published from here 7 to 90 days ago, in turns, for a first reply
//!   to an older post;
//! - a new connection (`threads_synced_at` null) reads the 7 days once and stores everything as
//!   already automated, and so does any item older than a day when it is first read, so no
//!   automation answers old ones.
//!
//! Each account's read has a time limit (`READ_BUDGET`) and a few accounts run a minute, so
//! many accounts fit; what a read did not reach waits for the next pass. A reply is kept when it
//! is directly under one of the account's posts or one of its replies and is not the account's
//! own. An account that connected before the inbox scopes gets `meta.replies_denied` the first
//! time Threads refuses a read (the web asks it to reconnect) and is left alone until then.
//! Sends (a public reply) go through `inbox::send`, once, and a reply or a hide is never retried.
use std::{
    collections::HashSet,
    sync::LazyLock,
    time::{Duration as Wait, Instant},
};

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value as Param};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde_json::Value;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{
    models::{InboxItem, SocialAccount},
    state::AppState,
};

use crate::services::automations;

use crate::services::connectors::{
    bluesky::{Author, InboxError, PostError},
    threads::RATE_LIMITED,
    UNSENT,
};

use crate::services::inbox::{self, Attachment, Fresh};

/// An account is read again this long after its last read. A tick claims `READ_CHUNK` accounts at
/// a time, oldest read first, reads `READ_SLOTS` at once and claims the next chunk until nothing
/// is due or `TICK_BUDGET` is spent, so the rate follows what is due and how fast Threads
/// answers, not a fixed number a minute (it was 6, which fit 30 accounts in 5 minutes).
const FAST_EVERY_MINUTES: i64 = 5;
/// Taken off that wait when a tick looks for what is due: an account is stamped a moment after
/// its tick began, so at the full 5 minutes it is still too young and would wait for the sixth.
const TICK_SLACK_SECONDS: i64 = 30;
const READ_CHUNK: i64 = 16;
const READ_SLOTS: usize = 8;
/// No new chunk is claimed after this; the next tick carries on (a claimed account is stamped,
/// so a chunk is read in this tick or left for 5 minutes, never lost).
const TICK_BUDGET: Wait = Wait::from_secs(45);
/// Accounts read at once across the process.
static SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(READ_SLOTS));
/// The hourly pass reads the whole window and probes the permission.
const FULL_EVERY_MINUTES: i64 = 60;
/// A fast pass reads this many days of posts; a full or first pass `inbox::FIRST_DAYS`.
const FAST_DAYS: i64 = 2;
/// The slow pass over older posts runs this often, reads at most `OLDER_POSTS` of them a round,
/// `OLDER_PAGES` pages each, and never takes longer than `OLDER_BUDGET`: it runs after the fast
/// pass and its own budget, so a book of old posts never holds up a new reply.
const OLDER_EVERY_MINUTES: i32 = 360;
const OLDER_POSTS: i64 = 5;
/// Posts published from here that a round reads as well, in turns, however old their last reply:
/// Threads tells nothing of a new reply under an old post.
const OLDER_OWN: i64 = 10;
const OLDER_OWN_DAYS: i32 = 90;
const OLDER_PAGES: usize = 2;
const OLDER_BUDGET: Wait = Wait::from_secs(20);
/// Longest one account's read takes; what it did not reach waits for the next pass.
const READ_BUDGET: Wait = Wait::from_secs(25);
/// Pages one list is followed for, and the most posts whose replies one pass reads.
const PAGES: usize = 3;
const MAX_POSTS: usize = 40;
/// The newest posts every pass reads first; the rest take turns, `TURN_STEP` further a pass
/// (`in_turn`), so an account with more busy posts than one pass reads misses none of them.
const NEWEST: usize = 10;
const TURN_STEP: usize = 7;
/// Items older than this when first read are stored as already automated.
const AUTOMATE_WITHIN_HOURS: i64 = 24;
/// After Threads rate limits an account's read, it is left alone this long.
const RETRY_MINUTES: i32 = 5;
/// After Threads refuses the token, this long.
const PAUSE_MINUTES: i32 = 60;
/// Posts walked up for the context above an item.
const CONTEXT_LEVELS: usize = 6;

fn sql(sql: &str, values: Vec<Param>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

fn text(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

fn id(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// A time as Threads writes it (`2026-11-25T10:00:00+0000`).
fn time(v: &Value) -> Option<DateTime<FixedOffset>> {
    let s = v.as_str()?;
    DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%z")
        .or_else(|_| DateTime::parse_from_rfc3339(s))
        .ok()
}

fn https(v: &Value, key: &str) -> Option<String> {
    text(v, key).filter(|u| u.starts_with("https://"))
}

fn attachments(v: &Value) -> Vec<Attachment> {
    let mut out = Vec::new();
    let url = text(v, "media_url");
    let preview = text(v, "thumbnail_url");
    match v["media_type"].as_str() {
        Some("IMAGE") => out.extend(Attachment::new("image", url.as_deref(), None)),
        Some("VIDEO") => out.extend(Attachment::new("video", url.as_deref(), preview.as_deref())),
        Some("AUDIO") => out.extend(Attachment::new("audio", url.as_deref(), None)),
        _ => {}
    }
    out.extend(Attachment::new("gif", text(v, "gif_url").as_deref(), None));
    out
}

/// A reply or a mention as an item. A reply is a `comment`, a post that tags the account a
/// `mention`. Threads names no id for an author, only a username (and none for a private
/// profile), so the username is the contact's key; a private author is its own contact.
fn fresh(v: &Value, kind: &'static str) -> Option<Fresh> {
    let remote_id = id(&v["id"])?;
    let user = text(v, "username");
    Some(Fresh {
        kind,
        parent: id(&v["replied_to"]["id"]),
        root: (id(&v["root_post"]["id"]), None),
        author: Author {
            did: user
                .clone()
                .unwrap_or_else(|| format!("private:{remote_id}")),
            handle: user,
            display_name: None,
            avatar: https(v, "profile_picture_url"),
        },
        text: text(v, "text").unwrap_or_default(),
        at: time(&v["timestamp"])?,
        permalink: https(v, "permalink"),
        attachments: attachments(v),
        remote_id,
        remote_cid: None,
        convo_id: None,
        story: None,
        button_payload: None,
    })
}

/// The replies of one conversation page worth an item: directly under the root post or under
/// one of the account's own replies (`is_reply_owned_by_me`), and not the account's own.
fn replies_to_us(root: &str, all: &[Value]) -> Vec<Value> {
    let ours: HashSet<String> = std::iter::once(root.to_owned())
        .chain(
            all.iter()
                .filter(|r| r["is_reply_owned_by_me"] == true)
                .filter_map(|r| id(&r["id"])),
        )
        .collect();
    all.iter()
        .filter(|r| r["is_reply_owned_by_me"] != true)
        .filter(|r| id(&r["replied_to"]["id"]).is_some_and(|p| ours.contains(&p)))
        .cloned()
        .collect()
}

/// What a pass found, before it is stored.
#[derive(Default)]
struct Found {
    items: Vec<Fresh>,
    /// The account's own replies, written on Threads: they answer the reply they are under.
    own: Vec<Fresh>,
}

/// Which of `ids` the account already holds.
async fn known(
    db: &impl ConnectionTrait,
    account: Uuid,
    ids: &[String],
) -> Result<HashSet<String>, DbErr> {
    let stmt = sql(
        "SELECT remote_id FROM inbox_items WHERE social_account_id = $1 \
         AND remote_id = ANY($2)",
        vec![account.into(), ids.to_vec().into()],
    );
    let rows = db.query_all_raw(stmt).await?;
    rows.iter().map(|r| r.try_get("", "remote_id")).collect()
}

/// What stops a read: the account's token is dead or a permission is missing (the account is
/// marked, and the pass ends), or a rate limit (it waits). Anything else is logged and the pass
/// goes on with what it has.
async fn failed(
    app: &AppState,
    account: &SocialAccount,
    section: &str,
    e: &InboxError,
) -> Result<bool, DbErr> {
    let stmt = match e {
        InboxError::ThreadsReconnect => sql(
            "UPDATE social_accounts SET inbox_error_at = now() WHERE id = $1",
            vec![account.id.into()],
        ),
        InboxError::RateLimited => sql(
            "UPDATE social_accounts SET inbox_retry_at = now() + make_interval(mins => $2) \
             WHERE id = $1",
            vec![account.id.into(), RETRY_MINUTES.into()],
        ),
        // Only the probe says the permission is missing: one post's refusal says nothing of the rest.
        InboxError::ThreadsDenied if section == "probe" => sql(
            "UPDATE social_accounts SET meta = meta || '{\"replies_denied\": true}'::jsonb \
             WHERE id = $1",
            vec![account.id.into()],
        ),
        InboxError::ThreadsDenied if section == "mentions" => sql(
            "UPDATE social_accounts SET meta = meta || '{\"mentions_denied\": true}'::jsonb \
             WHERE id = $1",
            vec![account.id.into()],
        ),
        _ => {
            tracing::warn!(code = e.code(), account = %account.id, section, "threads read failed");
            return Ok(false);
        }
    };
    app.db.execute_raw(stmt).await?;
    if *e == InboxError::ThreadsReconnect {
        crate::jobs::expiry::flag_reconnect(&app.db, account.id).await;
    }
    // A missing mentions permission leaves the replies readable.
    Ok(*e != InboxError::ThreadsDenied || section == "probe")
}

fn denied(account: &SocialAccount, key: &str) -> bool {
    account.meta[key].as_bool() == Some(true)
}

/// The account's replies and mentions of the last days, stored; the new items an automation may
/// still answer (younger than a day, and not the first read of the account), and the posts whose
/// conversations this pass read. `first`: the account was never read. `full`: read the whole
/// window, not the last 2 days.
pub async fn read(
    app: &AppState,
    account: &SocialAccount,
    (first, full): (bool, bool),
) -> Result<(Vec<InboxItem>, Vec<String>), DbErr> {
    let Some(token) = inbox::secret(app, account) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let deadline = Instant::now() + READ_BUDGET;
    let days = if first || full {
        inbox::FIRST_DAYS
    } else {
        FAST_DAYS
    };
    let floor = Utc::now() - Duration::days(days);
    let user = account.external_id.as_str();
    let mut found = Found::default();
    let t = &app.connectors.threads;

    // A username can change and the loop guard finds our accounts by it, so it is read again on
    // the hourly pass (a failed read keeps the old one).
    if first || full {
        let named = app
            .connectors
            .threads
            .me(&token)
            .await
            .ok()
            .and_then(|p| p.username);
        if let Some(name) = named.filter(|n| Some(n) != account.handle.as_ref()) {
            let stmt = sql(
                "UPDATE social_accounts SET handle = $2 WHERE id = $1",
                vec![account.id.into(), name.into()],
            );
            app.db.execute_raw(stmt).await?;
        }
    }
    if (first || full) && !denied(account, "replies_denied") {
        if let Err(e) = t.probe_replies(user, &token).await {
            if failed(app, account, "probe", &e).await? {
                return Ok((Vec::new(), Vec::new()));
            }
        }
    }
    // Mentions first: they are few, and the replies of many posts must not use up their time.
    if !denied(account, "mentions_denied") {
        let mut after: Option<String> = None;
        for _ in 0..PAGES {
            if Instant::now() >= deadline {
                break;
            }
            match t
                .mentions(user, &token, floor.timestamp(), after.as_deref())
                .await
            {
                Ok(page) => {
                    for m in page["data"].as_array().into_iter().flatten() {
                        // The account's own posts that tag itself are not for the inbox.
                        if m["is_reply_owned_by_me"] != true
                            && text(m, "username") != account.handle
                        {
                            found.items.extend(fresh(m, "mention"));
                        }
                    }
                    after = text(&page["paging"]["cursors"], "after")
                        .filter(|_| page["paging"]["next"].is_string());
                }
                Err(e) => {
                    if failed(app, account, "mentions", &e).await? {
                        return Ok((Vec::new(), Vec::new()));
                    }
                    break;
                }
            }
            if after.is_none() {
                break;
            }
        }
    }
    // The posts that have replies, newest first.
    let mut posts: Vec<String> = Vec::new();
    let since = floor.format("%Y-%m-%d").to_string();
    let mut after: Option<String> = None;
    for _ in 0..PAGES {
        if Instant::now() >= deadline {
            break;
        }
        let page = match t.my_posts(user, &token, &since, after.as_deref()).await {
            Ok(p) => p,
            Err(e) => {
                if failed(app, account, "posts", &e).await? {
                    return Ok((Vec::new(), Vec::new()));
                }
                break;
            }
        };
        for p in page["data"].as_array().into_iter().flatten() {
            let young = time(&p["timestamp"]).is_some_and(|at| at >= floor);
            if let (true, true, Some(i)) = (young, p["has_replies"] == true, id(&p["id"])) {
                posts.push(i);
            }
        }
        after = text(&page["paging"]["cursors"], "after")
            .filter(|_| page["paging"]["next"].is_string());
        if after.is_none() {
            break;
        }
    }
    let every = if first || full {
        FULL_EVERY_MINUTES
    } else {
        FAST_EVERY_MINUTES
    };
    let turn = Utc::now().timestamp() / (every * 60);
    let posts = in_turn(posts, usize::try_from(turn).unwrap_or(0));
    // What this pass read, so the slow pass after it never reads one of them again. A post it had
    // no time for is not one of them.
    let mut read: Vec<String> = Vec::new();
    if !denied(account, "replies_denied") {
        for post in &posts {
            if Instant::now() >= deadline {
                tracing::warn!(account = %account.id, "threads read out of time");
                break;
            }
            read.push(post.clone());
            let mut all: Vec<Value> = Vec::new();
            let mut after: Option<String> = None;
            for _ in 0..PAGES {
                if Instant::now() >= deadline {
                    tracing::warn!(account = %account.id, "threads read out of time");
                    break;
                }
                match t.conversation(&token, post, after.as_deref()).await {
                    Ok(page) => {
                        all.extend(page["data"].as_array().cloned().unwrap_or_default());
                        after = text(&page["paging"]["cursors"], "after")
                            .filter(|_| page["paging"]["next"].is_string());
                    }
                    Err(e) => {
                        if failed(app, account, "replies", &e).await? {
                            let items = store(app, account, found, first).await?;
                            return Ok((items, read));
                        }
                        break;
                    }
                }
                if after.is_none() {
                    break;
                }
            }
            found.items.extend(
                replies_to_us(post, &all)
                    .iter()
                    .filter_map(|r| fresh(r, "comment")),
            );
            found.own.extend(
                all.iter()
                    .filter(|r| r["is_reply_owned_by_me"] == true)
                    .filter_map(|r| fresh(r, "comment")),
            );
        }
    }
    let items = store(app, account, found, first).await?;
    Ok((items, read))
}

/// The posts one pass reads, of `posts` newest first: the `NEWEST` first, then the others from
/// where this `turn` starts, `MAX_POSTS` in all.
fn in_turn(mut posts: Vec<String>, turn: usize) -> Vec<String> {
    if posts.len() > NEWEST {
        let rest = &mut posts[NEWEST..];
        let start = (turn % rest.len()) * TURN_STEP % rest.len();
        rest.rotate_left(start);
    }
    posts.truncate(MAX_POSTS);
    posts
}

/// This round's `OLDER_OWN` of the posts published from here to `account` between the days the
/// full pass reads and `OLDER_OWN_DAYS` ago. The turn comes from the clock, one part a round, so
/// nothing is stored. Newest first: a post that joins moves the others to a later part, so none
/// is passed over.
async fn own_older(db: &impl ConnectionTrait, account: Uuid) -> Result<Vec<String>, DbErr> {
    let rows = db
        .query_all_raw(sql(
            "WITH own AS (SELECT remote_id, \
               (row_number() OVER (ORDER BY published_at DESC, id) - 1) / $2 AS part, \
               (count(*) OVER () + $2 - 1) / $2 AS parts \
             FROM post_targets WHERE social_account_id = $1 AND status = 'published' \
             AND remote_id IS NOT NULL \
             AND published_at < now() - make_interval(days => $3) \
             AND published_at > now() - make_interval(days => $4)) \
             SELECT remote_id AS id FROM own \
             WHERE part = floor(extract(epoch FROM now()) / ($5::int * 60))::bigint % parts",
            vec![
                account.into(),
                OLDER_OWN.into(),
                (inbox::FIRST_DAYS as i32).into(),
                OLDER_OWN_DAYS.into(),
                OLDER_EVERY_MINUTES.into(),
            ],
        ))
        .await?;
    rows.iter().map(|r| r.try_get("", "id")).collect()
}

/// The slow pass: every `OLDER_EVERY_MINUTES`, the conversations of a few posts that still hold
/// an unanswered reply from the last `inbox::ANSWERED_DAYS` days, for the replies the account
/// wrote on Threads there and any reply the fast pass never reached, then some of the account's
/// own older posts (`own_older`). `skip` are the posts the
/// fast pass read this round, never read twice. A saved cursor (`older_cursor`) resumes the next
/// round, `OLDER_POSTS` bounds one round and `OLDER_BUDGET` its time. It runs after the fast pass
/// has stored and handed its items on, so it never delays it. The new items an automation may
/// answer, as the fast pass gives them.
pub async fn older(
    app: &AppState,
    account: &SocialAccount,
    skip: &[String],
) -> Result<Vec<InboxItem>, DbErr> {
    if denied(account, "replies_denied") {
        return Ok(Vec::new());
    }
    if !inbox::older_due(&app.db, account.id, OLDER_EVERY_MINUTES).await? {
        return Ok(Vec::new());
    }
    let Some(token) = inbox::secret(app, account) else {
        return Ok(Vec::new());
    };
    let cursor = inbox::older_cursor(&app.db, account.id).await?;
    let (mut posts, next) =
        inbox::older_roots(&app.db, account.id, (OLDER_POSTS, skip), cursor.as_deref()).await?;
    inbox::keep_older(&app.db, account.id, next.as_deref()).await?;
    for post in own_older(&app.db, account.id).await? {
        if !posts.contains(&post) && !skip.contains(&post) {
            posts.push(post);
        }
    }
    let deadline = Instant::now() + OLDER_BUDGET;
    let mut found = Found::default();
    for post in posts {
        if Instant::now() >= deadline {
            tracing::warn!(account = %account.id, "threads older read out of time");
            break;
        }
        let mut all: Vec<Value> = Vec::new();
        let mut after: Option<String> = None;
        let mut stop = false;
        for _ in 0..OLDER_PAGES {
            match app
                .connectors
                .threads
                .conversation(&token, &post, after.as_deref())
                .await
            {
                Ok(page) => {
                    all.extend(page["data"].as_array().cloned().unwrap_or_default());
                    after = text(&page["paging"]["cursors"], "after")
                        .filter(|_| page["paging"]["next"].is_string());
                }
                // One post gone or refused leaves the others to read; a dead token ends the pass.
                Err(e) => {
                    stop = failed(app, account, "older", &e).await?;
                    break;
                }
            }
            if after.is_none() {
                break;
            }
        }
        found.items.extend(
            replies_to_us(&post, &all)
                .iter()
                .filter_map(|r| fresh(r, "comment")),
        );
        found.own.extend(
            all.iter()
                .filter(|r| r["is_reply_owned_by_me"] == true)
                .filter_map(|r| fresh(r, "comment")),
        );
        if stop {
            break;
        }
    }
    store(app, account, found, false).await
}

/// Stores what a pass found, oldest first, and gives back the new items an automation may
/// answer. A reply that is also a mention is a `comment` (replies are read first).
async fn store(
    app: &AppState,
    account: &SocialAccount,
    found: Found,
    first: bool,
) -> Result<Vec<InboxItem>, DbErr> {
    let mut items = found.items.clone();
    // Oldest first; of one post read twice, the reply (a `comment`) goes before its mention.
    items.sort_by_key(|f| (f.at, f.kind != "comment"));
    let mut seen = HashSet::new();
    items.retain(|f| seen.insert(f.remote_id.clone()));
    let ids: Vec<String> = items.iter().map(|f| f.remote_id.clone()).collect();
    let held = known(&app.db, account.id, &ids).await?;
    let old = Utc::now() - Duration::hours(AUTOMATE_WITHIN_HOURS);
    let mut fresh = Vec::new();
    for f in items.into_iter().filter(|f| !held.contains(&f.remote_id)) {
        let stale = first || f.at < old || f.at < crate::models::chrono_of(account.created_at);
        if let Some(item) =
            inbox::store_with(&app.db, account, f, (false, stale), app.billing.on()).await?
        {
            if !stale {
                fresh.push(item);
            }
        }
    }
    // Before automations run on the new ones: a reply the account wrote on Threads answers it.
    for reply in &found.own {
        inbox::answered_elsewhere(&app.db, account.id, reply).await?;
    }
    // The text of the posts these replies sit under, once each. A failure costs the caption, not
    // the reply.
    if let Err(e) = captions(app, account).await {
        tracing::warn!(error = %e, account = %account.id, "threads post captions not read");
    }
    Ok(fresh)
}

/// Reads the text of the posts the account's replies sit under, once each (`inbox_posts`), so the
/// Comments page shows what a reply answers without calling Threads. A thread gives its `text`,
/// picture, link and time by its id. At most `inbox::CAPTIONS_A_ROUND` posts a pass; a read that
/// fails is recorded and tried again later. Our own posts with media are read as well, for the
/// picture Threads shows for them.
pub async fn captions(app: &AppState, account: &SocialAccount) -> Result<usize, DbErr> {
    let Some(token) = inbox::secret(app, account) else {
        return Ok(0);
    };
    let posts = inbox::captions_due(&app.db, account.id, true).await?;
    let mut read = 0;
    for post in posts {
        match app.connectors.threads.post(&token, &post).await {
            Ok(v) => {
                inbox::keep_caption(&app.db, account.id, &post, &caption(&v)).await?;
                read += 1;
            }
            // A dead token fails every post: the account is flagged, and the captions wait for a
            // reconnect.
            Err(InboxError::ThreadsReconnect) => return Ok(read),
            Err(e) => {
                tracing::warn!(code = e.code(), account = %account.id, post = %post, "post caption read failed");
                inbox::caption_failed(&app.db, account.id, &post, e.code()).await?;
            }
        }
    }
    // Threads' picture links are signed and die in days: brain keeps its own copy of each, and a
    // post whose link is already dead is read again for a fresh one (`pictures::posts`).
    let token = token.as_str();
    let again = |post: String| async move {
        match app.connectors.threads.post(token, &post).await {
            Ok(v) => crate::services::pictures::Read::Post(caption(&v)),
            Err(InboxError::ThreadsReconnect | InboxError::RateLimited) => {
                crate::services::pictures::Read::Stop
            }
            Err(_) => crate::services::pictures::Read::Failed,
        }
    };
    if let Err(e) = crate::services::pictures::posts(app, account.id, again).await {
        tracing::warn!(error = %e, account = %account.id, "threads post pictures not kept");
    }
    Ok(read)
}

/// A thread as Threads gives it: text, still picture (never a video's own file, `inbox::still`),
/// link and time.
fn caption(v: &Value) -> inbox::Caption {
    inbox::Caption {
        text: text(v, "text").unwrap_or_default(),
        media_url: inbox::still(v),
        url: https(v, "permalink"),
        posted_at: time(&v["timestamp"]),
    }
}

/// Runs the automations of the items a pass found, in the background, so a reply goes out after
/// about 30 seconds without holding up the next account (nor this slot).
pub(crate) fn hand_on(app: &AppState, account: &SocialAccount, items: Vec<InboxItem>) {
    let (app, account) = (app.clone(), account.clone());
    crate::http::task::spawn(async move {
        for item in items {
            if let Err(e) = automations::run(&app, &account, &item).await {
                tracing::error!(error = %e, item = %item.id, "automations failed");
            }
        }
    });
}

/// One tick: rounds of due accounts, oldest read first, until none is due or `TICK_BUDGET` is
/// spent. A round claims at most `READ_CHUNK` accounts (never read, or not for 5 minutes) that
/// are not known to need a reconnect or the replies permission, by stamping them so a second
/// instance skips them and a crash costs one interval, and reads them `READ_SLOTS` at a time. An
/// account whose token was refused in the last hour, or that was rate limited in the last
/// minutes, waits.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    app.within(tick_in_scope(app)).await
}

async fn tick_in_scope(app: &AppState) -> Result<(), DbErr> {
    let deadline = Instant::now() + TICK_BUDGET;
    while round(app).await? == READ_CHUNK as usize && Instant::now() < deadline {}
    Ok(())
}

/// One chunk: claims it and reads it, returning how many accounts it claimed.
async fn round(app: &AppState) -> Result<usize, DbErr> {
    let claim = sql(
        "WITH due AS (SELECT id, threads_synced_at IS NULL AS first, \
           (threads_full_at IS NULL OR threads_full_at < now() - make_interval(mins => $2)) \
             AS full \
         FROM social_accounts WHERE provider = 'threads' \
         AND (threads_synced_at IS NULL OR threads_synced_at < now() - make_interval(secs => $1)) \
         AND (inbox_error_at IS NULL OR inbox_error_at < now() - make_interval(mins => $3)) \
         AND (inbox_retry_at IS NULL OR inbox_retry_at < now()) \
         AND COALESCE(meta->>'reconnect', 'false') <> 'true' \
         AND COALESCE(meta->>'replies_denied', 'false') <> 'true' \
         ORDER BY threads_synced_at NULLS FIRST LIMIT $4 FOR UPDATE SKIP LOCKED) \
         UPDATE social_accounts a SET threads_synced_at = now(), \
           threads_full_at = CASE WHEN due.full THEN now() ELSE a.threads_full_at END \
         FROM due WHERE a.id = due.id RETURNING a.id, due.first, due.full",
        vec![
            ((FAST_EVERY_MINUTES * 60 - TICK_SLACK_SECONDS) as f64).into(),
            (FULL_EVERY_MINUTES as i32).into(),
            PAUSE_MINUTES.into(),
            READ_CHUNK.into(),
        ],
    );
    let rows = app.db.query_all_raw(claim).await?;
    let claimed = rows.len();
    let mut reads = Vec::new();
    for row in rows {
        let id: Uuid = row.try_get("", "id")?;
        let (first, full): (bool, bool) = (row.try_get("", "first")?, row.try_get("", "full")?);
        let app = app.clone();
        reads.push(crate::http::task::spawn(async move {
            let Ok(_slot) = SLOTS.acquire().await else {
                return;
            };
            let account = match SocialAccount::find(id).await.map_err(crate::models::db_err) {
                Ok(Some(a)) => a,
                Ok(None) => return,
                Err(e) => return tracing::error!(error = %e, account = %id, "threads read failed"),
            };
            match read(&app, &account, (first, full)).await {
                // A reply goes out after about 30 seconds, so the sends do not hold up the next
                // account (nor this slot).
                Ok((items, read)) => {
                    hand_on(&app, &account, items);
                    // The slow pass over older posts only after the fast one is stored and handed
                    // on, so a book of old posts never holds up a new reply.
                    match older(&app, &account, &read).await {
                        Ok(late) => hand_on(&app, &account, late),
                        Err(e) => {
                            tracing::warn!(error = %e, account = %id, "threads older read failed")
                        }
                    }
                }
                Err(e) => tracing::error!(error = %e, account = %id, "threads read failed"),
            }
        }));
    }
    for r in reads {
        let _ = r.await;
    }
    Ok(claimed)
}

/// A delivery of the Threads webhook names these users (a mention's `target_id`, the owner of
/// the post a reply is under): their accounts are read at the next tick instead of waiting for
/// their turn. Throttled to one early read in 30 seconds an account.
pub async fn hint(app: &AppState, users: &[String]) -> Result<u64, DbErr> {
    if users.is_empty() {
        return Ok(0);
    }
    let stmt = sql(
        "UPDATE social_accounts SET threads_synced_at = now() - make_interval(mins => $2) \
         WHERE provider = 'threads' AND external_id = ANY($1) AND threads_synced_at IS NOT NULL \
         AND threads_synced_at < now() - interval '30 seconds'",
        vec![users.to_vec().into(), (FAST_EVERY_MINUTES as i32).into()],
    );
    app.db.execute_raw(stmt).await.map(|r| r.rows_affected())
}

/// The users a webhook delivery names. The envelope is read loosely (the docs show `target_id`
/// and `values[].value`, Meta's others `entry[].changes[].value`): anything unrecognised names
/// nobody, and a delivery only ever causes a read, never a stored item.
pub fn users_in(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut take = |v: &Value| out.extend(id(v));
    let mut walk = |notice: &Value| {
        take(&notice["target_id"]);
        // Meta's docs show `values` both as a list and as one object.
        let values = &notice["values"];
        let one = values.is_object().then_some(values);
        for v in values.as_array().into_iter().flatten().chain(one) {
            take(&v["value"]["root_post"]["owner_id"]);
        }
    };
    walk(body);
    for e in body["entry"].as_array().into_iter().flatten() {
        take(&e["id"]);
        for c in e["changes"].as_array().into_iter().flatten() {
            take(&c["value"]["root_post"]["owner_id"]);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// A public reply under `item` as `account`, once; the id of the reply.
pub async fn send(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    text: &str,
) -> Result<String, InboxError> {
    if !matches!(item.kind.as_str(), "comment" | "mention") {
        return Err(InboxError::Invalid("not_repliable"));
    }
    let Some(token) = inbox::secret(app, account) else {
        return Err(InboxError::ThreadsReconnect);
    };
    // A post that tagged us may limit who can reply to it: one for its own author only takes no
    // reply from us, which is told before anything is sent. The other limits (followers, accounts
    // the author follows) cannot be judged from here, so Threads has the last word on them.
    if item.kind == "mention"
        && app
            .connectors
            .threads
            .reply_audience(&token, &item.remote_id)
            .await
            .as_deref()
            == Some("PARENT_POST_AUTHOR_ONLY")
    {
        return Err(InboxError::Invalid("threads_replies_closed"));
    }
    // A reply is a post made with `reply_to_id`, so it waits like a post does.
    let made = app
        .connectors
        .threads
        .publish_post(
            &account.external_id,
            &token,
            text,
            &[],
            Some(&item.remote_id),
        )
        .await;
    made.map(|(id, _)| id).map_err(reply_error)
}

/// What a failed reply means to a person. Without the "Nothing was posted." mark the reply may
/// be up, so it is `ThreadsUnsure` (the job ends `unsure` and nobody retries it blindly).
fn reply_error(e: PostError) -> InboxError {
    match e {
        PostError::Reconnect => InboxError::ThreadsReconnect,
        PostError::Denied => InboxError::ThreadsDenied,
        PostError::Failed(why) if why.contains(RATE_LIMITED) => InboxError::RateLimited,
        PostError::Failed(why) if !why.contains(UNSENT) => {
            InboxError::ThreadsUnsure(crate::services::connectors::without_doubt(&why))
        }
        PostError::Failed(why) => InboxError::Threads(why),
    }
}

/// Hides or shows again the reply of `item`, which Threads allows for a reply directly under a
/// post of the account (`manage_reply`). Every other action is refused before any call: apps
/// cannot like, repost, follow, mute or block on Threads. The id of nothing: `Ok(None)`.
pub async fn perform(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    hide: Option<bool>,
) -> Result<Option<String>, InboxError> {
    let Some(hide) = hide else {
        return Err(InboxError::Invalid("threads_no_action"));
    };
    if item.kind != "comment" || Some(&item.author_id) == account.handle.as_ref() {
        return Err(InboxError::Invalid("not_our_thread"));
    }
    // Only a reply directly under the post: its parent is the thread's root.
    if item.parent_remote_id.is_none() || item.parent_remote_id != item.root_remote_id {
        return Err(InboxError::Invalid("threads_nested"));
    }
    let Some(token) = inbox::secret(app, account) else {
        return Err(InboxError::ThreadsReconnect);
    };
    let done = app
        .connectors
        .threads
        .manage_reply(&token, &item.remote_id, hide)
        .await;
    if done == Err(InboxError::ThreadsReconnect) {
        crate::jobs::expiry::flag_reconnect(&app.db, account.id).await;
    }
    done.map(|()| None)
}

/// One post above an item.
pub struct Above {
    pub id: String,
    pub author: Author,
    pub text: String,
    pub at: DateTime<FixedOffset>,
    pub permalink: Option<String>,
    pub attachments: Vec<Attachment>,
}

/// The posts above `item`, oldest first: the post it answers, then that post's parent, up to
/// `CONTEXT_LEVELS`; `true` when the chain was cut. A mention that is no reply has none.
pub async fn above(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
) -> Result<(Vec<Above>, bool), InboxError> {
    let Some(token) = inbox::secret(app, account) else {
        return Err(InboxError::ThreadsReconnect);
    };
    let mut chain = Vec::new();
    let mut next = item.parent_remote_id.clone();
    let mut cut = false;
    while let Some(post) = next.take() {
        if chain.len() >= CONTEXT_LEVELS {
            cut = true;
            break;
        }
        let v = match app.connectors.threads.post(&token, &post).await {
            Ok(v) => v,
            // The rest of the chain stays out; what was read is shown.
            Err(InboxError::Threads(_)) if !chain.is_empty() => {
                cut = true;
                break;
            }
            Err(InboxError::Threads(_)) => return Err(InboxError::PostGone),
            Err(e) => return Err(e),
        };
        let Some(f) = fresh(&v, "comment") else { break };
        next = f.parent.clone().filter(|_| v["is_reply"] == true);
        // Our own post: the account's name, not a missing one.
        let own = v["is_reply_owned_by_me"] == true || f.author.handle == account.handle;
        let mut author = f.author;
        if own {
            author.did = account.external_id.clone();
            author.handle = account.handle.clone();
        }
        chain.push(Above {
            id: f.remote_id,
            author,
            text: f.text,
            at: f.at,
            permalink: f.permalink,
            attachments: f.attachments,
        });
    }
    chain.reverse();
    Ok((chain, cut))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_busy_post_gets_its_turn_and_the_newest_are_always_read() {
        let posts = |n: usize| (0..n).map(|i| i.to_string()).collect::<Vec<_>>();
        assert_eq!(in_turn(posts(3), 5), posts(3));
        assert_eq!(in_turn(vec![], 5), posts(0));
        for n in [11, 24, 41, 80, 150] {
            let mut seen = std::collections::HashSet::new();
            for turn in 1000..1000 + n {
                let got = in_turn(posts(n), turn);
                assert_eq!(got.len(), n.min(MAX_POSTS));
                assert_eq!(got[..NEWEST], posts(n)[..NEWEST]);
                // Only the first few of the rest: a pass may run out of time there.
                seen.extend(got.into_iter().take(NEWEST + TURN_STEP));
            }
            assert_eq!(seen.len(), n, "{n} posts");
        }
    }

    fn reply(id: &str, to: &str, mine: bool) -> Value {
        json!({"id": id, "text": "t", "username": if mine { "us" } else { "ann" },
            "timestamp": "2026-11-25T10:00:00+0000", "is_reply": true,
            "is_reply_owned_by_me": mine, "replied_to": {"id": to}, "root_post": {"id": "100"}})
    }

    #[test]
    fn a_failed_reply_that_may_have_been_posted_is_unsure_and_one_that_was_not_is_not() {
        let failed = |why: &str| PostError::Failed(why.into());
        // No "Nothing was posted." mark: Threads may hold the reply.
        let maybe = reply_error(failed("Publish: An unknown error has occurred."));
        assert_eq!(
            maybe,
            InboxError::ThreadsUnsure("Publish: An unknown error has occurred.".into())
        );
        assert_eq!(maybe.code(), "threads_unsure");
        assert!(maybe
            .message()
            .contains("check Threads before trying again"));
        // With the mark nothing went out.
        let unsent = failed(&format!("Publish: Threads could not be reached. {UNSENT}"));
        assert!(matches!(reply_error(unsent), InboxError::Threads(_)));
        // A rate limit, a dead token and a missing permission keep their own answers.
        let limited = failed(&format!("Publish: {RATE_LIMITED} {UNSENT}"));
        assert_eq!(reply_error(limited), InboxError::RateLimited);
        assert_eq!(
            reply_error(PostError::Reconnect),
            InboxError::ThreadsReconnect
        );
        assert_eq!(reply_error(PostError::Denied), InboxError::ThreadsDenied);
    }

    #[test]
    fn only_replies_to_us_are_kept() {
        let all = vec![
            reply("1", "100", false),
            reply("2", "100", true),
            reply("3", "2", false),
            reply("4", "1", false),
        ];
        let kept: Vec<String> = replies_to_us("100", &all)
            .iter()
            .filter_map(|r| id(&r["id"]))
            .collect();
        // 1 is under our post, 3 under our reply 2; 2 is ours and 4 answers someone else.
        assert_eq!(kept, ["1", "3"]);
    }

    #[test]
    fn a_reply_becomes_an_item_with_its_context() {
        let mut v = reply("7", "100", false);
        v["media_type"] = "IMAGE".into();
        v["media_url"] = "https://cdn.example/a.jpg".into();
        v["permalink"] = "https://www.threads.com/@ann/post/abc".into();
        let f = fresh(&v, "comment").unwrap();
        assert_eq!(f.kind, "comment");
        assert_eq!(f.remote_id, "7");
        assert_eq!(f.parent.as_deref(), Some("100"));
        assert_eq!(f.root.0.as_deref(), Some("100"));
        assert_eq!(f.author.did, "ann");
        assert_eq!(f.attachments.len(), 1);
        assert_eq!(f.at.timestamp(), 1_795_600_800);
        // No username (a private profile): its own contact, never a shared one.
        let mut anon = reply("8", "100", false);
        anon["username"] = Value::Null;
        assert_eq!(fresh(&anon, "comment").unwrap().author.did, "private:8");
        // No time, no item.
        let mut none = reply("9", "100", false);
        none["timestamp"] = Value::Null;
        assert!(fresh(&none, "comment").is_none());
    }

    #[test]
    fn a_webhook_names_the_users_it_is_about() {
        let reply = json!({"target_id": "555", "values": [{"field": "replies",
            "value": {"id": "9", "root_post": {"id": "1", "owner_id": "42"}}}]});
        assert_eq!(users_in(&reply), ["42", "555"]);
        let single = json!({"target_id": "555", "values": {"field": "replies",
            "value": {"id": "9", "root_post": {"id": "1", "owner_id": "42"}}}});
        assert_eq!(users_in(&single), ["42", "555"]);
        let mention =
            json!({"target_id": "42", "values": [{"field": "mentions", "value": {"id": "3"}}]});
        assert_eq!(users_in(&mention), ["42"]);
        let meta = json!({"entry": [{"id": "42", "changes": [{"value":
            {"root_post": {"owner_id": "43"}}}]}]});
        assert_eq!(users_in(&meta), ["42", "43"]);
        assert!(users_in(&json!({"hello": 1})).is_empty());
    }
}
