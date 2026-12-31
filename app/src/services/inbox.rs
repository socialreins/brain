//! The inbox: comments, mentions and DMs of every connected account. Bluesky has no webhooks,
//! so a per-minute tick reads each account's notifications and DMs from its saved cursors and
//! stores new items (Meta posts into the same table from its webhook, `meta_inbox`). New items then run
//! the team's automations (`automations::run` picks the trigger from the item's kind). Replies, by people or automations, go out through `send`, at most
//! once: nothing here retries a send.
use std::{
    collections::{HashMap, VecDeque},
    sync::{LazyLock, Mutex, PoisonError},
    time::Instant,
};

use crate::database::{
    ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement, TransactionTrait, Value,
};
use chrono::{DateTime, Duration, FixedOffset, Timelike, Utc};
use laravel::model::create;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use unicode_segmentation::UnicodeSegmentation;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    models::{chrono_of, db_err, InboxItem, InboxReply, SocialAccount},
    state::AppState,
};

use crate::services::automations;

use crate::services::connectors::bluesky::{
    Author, Creds, InboxError, Message, Notification, Picture,
};

use crate::services::meta_inbox;

/// A first read (or one after a long pause) goes back at most this far.
pub const FIRST_DAYS: i64 = 7;
/// Kinds an inbox filter takes. `follow` items are left out of item lists unless asked for.
pub const KINDS: [&str; 3] = ["comment", "mention", "dm"];
/// Kinds that need no answer: stored `done`, left out of item lists and counts unless asked for
/// (`kind=activity` lists them all).
pub const ACTIVITY: [&str; 3] = ["follow", "like", "repost"];
/// The condition on `inbox_items i` that leaves activity out.
pub const NOT_ACTIVITY: &str = " AND i.kind NOT IN ('follow', 'like', 'repost')";
pub const PLATFORMS: [&str; 9] = [
    "facebook",
    "instagram",
    "threads",
    "linkedin",
    "bluesky",
    "x",
    "tiktok",
    "youtube",
    "mastodon",
];
/// Accounts read at once across the process.
static ACCOUNT_SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(16));
/// An account is read again this many seconds after its last read (well under the tick, since a
/// late chunk of a tick is stamped up to 45 s into it and must still be due at the next one). A round claims `READ_CHUNK` accounts, oldest read first, and the
/// next chunk follows until none is due or `TICK_BUDGET` is spent: a round that is too long for a
/// minute reads the accounts that waited longest first, so no account is starved and the lock
/// that held a database connection for the whole round is gone.
const READ_EVERY_SECONDS: i32 = 40;
const READ_CHUNK: i64 = 48;
const TICK_BUDGET: std::time::Duration = std::time::Duration::from_secs(45);
/// After the platform refuses the stored password, ingest leaves the account alone this long,
/// so a revoked password is not tried every minute.
const PAUSE_MINUTES: i64 = 60;
/// After the platform rate limits an account's read, the tick leaves it alone this long.
const RETRY_MINUTES: i64 = 5;
/// How long an account whose read failed with an outage (unreachable, 5xx) is left alone.
const OUTAGE_MINUTES: i64 = 3;
/// Longest item text kept.
const MAX_TEXT_CHARS: usize = 10_000;
/// Bluesky chat limits a message to 1000 graphemes and 10000 bytes.
pub const DM_MAX_GRAPHEMES: usize = 1000;
const DM_MAX_BYTES: usize = 10_000;

/// Most attachments kept on one item.
pub const MAX_ATTACHMENTS: usize = 10;
/// Longest attachment link kept.
const MAX_URL_CHARS: usize = 2048;

/// A photo, video, sticker, file or link an item carries, as the platform linked it. Meta's
/// CDN links expire after a while, so a client shows them while they load and falls back to
/// the kind's label.
#[derive(Serialize, Deserialize, ToSchema, Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// `image`, `video`, `sticker`, `gif`, `audio`, `file`, `link` or `story_mention` (Instagram:
    /// the DM is someone mentioning the account in their story; the file is the story).
    pub kind: String,
    /// The file itself, or the page a `link` points to.
    pub url: String,
    /// A still to show for it (a video's thumbnail), when the platform gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
}

/// `url` when it is an https link of a sane length; nothing else is stored or shown.
fn https(url: Option<&str>) -> Option<String> {
    let url = url?.trim();
    let parsed = reqwest::Url::parse(url).ok()?;
    let ok = parsed.scheme() == "https" && parsed.host_str().is_some();
    // The cap is on what is stored: percent-encoding can make the normalised form longer.
    let stored = parsed.to_string();
    (ok && stored.chars().count() <= MAX_URL_CHARS).then_some(stored)
}

impl Attachment {
    /// An attachment of `kind`, or `None` when `url` is not https. A preview that is not https
    /// is dropped.
    pub fn new(kind: &str, url: Option<&str>, preview: Option<&str>) -> Option<Self> {
        Some(Self {
            kind: kind.to_owned(),
            url: https(url)?,
            preview_url: https(preview),
        })
    }
}

/// The body of an item that carries only files (a photo, sticker or video and no words), so the
/// list, the reader and the counts show it like any other item.
pub const ATTACHMENT_ONLY: &str = "[attachment]";

/// Whether `text` is only `ATTACHMENT_ONLY`: nothing the person wrote, so nothing to read a
/// keyword in and nothing to hand an AI as their message.
pub fn attachment_only(text: &str) -> bool {
    text.trim() == ATTACHMENT_ONLY
}

/// Platforms whose accounts have an inbox.
pub const INBOX_PLATFORMS: [&str; 7] = [
    "bluesky",
    "facebook",
    "instagram",
    "mastodon",
    "threads",
    "x",
    "youtube",
];
/// Most accounts one inbox holds.
pub const MAX_INBOX_ACCOUNTS: usize = 100;

/// What narrows an inbox beyond its accounts (`inbox_accounts`). Empty lists mean "any".
#[derive(Serialize, Deserialize, ToSchema, Default, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Filters {
    /// `comment`, `mention`, `dm`.
    #[serde(default)]
    pub kinds: Vec<String>,
    /// Any of these, case-insensitive, in the text; at most 20 of 1 to 100 characters.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Only items nobody replied to yet.
    #[serde(default)]
    pub unanswered: bool,
    /// Also list new followers (`follow` items) in this inbox outside Activity. They stay done
    /// and only appear under Done, since there is no reply to send.
    #[serde(default)]
    pub follows: bool,
}

/// Trimmed, deduplicated keywords, or `None` when one is empty, too long, or there are too many.
pub fn keywords(raw: &[String]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for k in raw {
        let k = k.trim();
        if k.is_empty() || k.chars().count() > 100 || k.chars().any(char::is_control) {
            return None;
        }
        if !out.iter().any(|o| o.to_lowercase() == k.to_lowercase()) {
            out.push(k.to_owned());
        }
    }
    (out.len() <= 20).then_some(out)
}

impl Filters {
    /// The filters, normalized, or the error code.
    pub fn checked(mut self) -> Result<Self, &'static str> {
        let known =
            |list: &[String], allowed: &[&str]| list.iter().all(|k| allowed.contains(&k.as_str()));
        if !known(&self.kinds, &KINDS) {
            return Err("invalid_filters");
        }
        self.keywords = keywords(&self.keywords).ok_or("invalid_filters")?;
        self.kinds.sort();
        self.kinds.dedup();
        Ok(self)
    }
}

/// Most tags one contact holds.
pub const MAX_TAGS: usize = 20;

/// A contact tag, trimmed and lowercased: 1 to 30 characters, no commas, control characters or
/// characters that do not show (zero-width and text direction marks), so two tags that look the
/// same are the same.
pub fn tag(raw: &str) -> Option<String> {
    let t = raw.trim().to_lowercase();
    let hidden = |c: char| matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}');
    let ok = (1..=30).contains(&t.chars().count())
        && !t.chars().any(|c| c == ',' || c.is_control() || hidden(c));
    ok.then_some(t)
}

/// Adds `tag` (one `tag` gave) to a contact: `None` when it was added, else why not
/// (`already_tagged`, `tag_limit`, or `no_contact` when the contact was deleted). The contact's row lock keeps adds at once under the cap.
pub async fn add_tag(
    db: &DatabaseConnection,
    contact: Uuid,
    tag: &str,
) -> Result<Option<&'static str>, DbErr> {
    let txn = db.begin().await?;
    let lock = sql(
        "SELECT 1 FROM contacts WHERE id = $1 FOR UPDATE",
        vec![contact.into()],
    );
    if txn.query_one_raw(lock).await?.is_none() {
        return Ok(Some("no_contact"));
    }
    let values: Vec<Value> = vec![contact.into(), tag.into(), (MAX_TAGS as i64).into()];
    let add = sql(
        "INSERT INTO contact_tags (contact_id, tag) SELECT c.id, $2 FROM contacts c \
         WHERE c.id = $1 AND (SELECT count(*) FROM contact_tags WHERE contact_id = $1) < $3 \
         ON CONFLICT DO NOTHING",
        values.clone(),
    );
    let added = txn.execute_raw(add).await?.rows_affected() == 1;
    let has = sql(
        "SELECT 1 FROM contact_tags WHERE contact_id = $1 AND tag = $2",
        values[..2].to_vec(),
    );
    let has = txn.query_one_raw(has).await?.is_some();
    txn.commit().await?;
    Ok(match (added, has) {
        (true, _) => None,
        (false, true) => Some("already_tagged"),
        (false, false) => Some("tag_limit"),
    })
}

/// `text` for a LIKE pattern, with `\`, `%` and `_` matching themselves.
pub fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// `$n` placeholders for `items`, appended to `values`.
pub(crate) fn placeholders(
    values: &mut Vec<Value>,
    items: impl IntoIterator<Item = Value>,
) -> String {
    let mut out = Vec::new();
    for v in items {
        values.push(v);
        out.push(format!("${}", values.len()));
    }
    out.join(", ")
}

/// An inbox as SQL conditions on `inbox_items i`, each starting with ` AND `, with their values
/// appended to `values` (numbered after those already there). `accounts_of` is a custom inbox's
/// id, whose accounts (`inbox_accounts`) hold its items; `None` for "All", which holds every one.
pub fn filter_sql(accounts_of: Option<Uuid>, f: &Filters, values: &mut Vec<Value>) -> String {
    let mut sql = String::new();
    if let Some(inbox) = accounts_of {
        let p = placeholders(values, [inbox.into()]);
        sql += &format!(
            " AND EXISTS (SELECT 1 FROM inbox_accounts ia WHERE ia.inbox_id = {p} \
             AND ia.social_account_id = i.social_account_id)"
        );
    }
    if !f.kinds.is_empty() {
        let p = placeholders(values, f.kinds.iter().map(|k| k.clone().into()));
        sql += &format!(" AND i.kind IN ({p})");
    }
    if !f.keywords.is_empty() {
        let any: Vec<String> = f
            .keywords
            .iter()
            .map(|k| {
                let p = placeholders(values, [format!("%{}%", escape_like(k)).into()]);
                format!("i.text ILIKE {p}")
            })
            .collect();
        sql += &format!(" AND ({})", any.join(" OR "));
    }
    if f.unanswered {
        sql += " AND i.replied_at IS NULL";
    }
    sql
}

/// Accounts and set ids from a filter or condition: every account is the team's, and the set
/// a live set of the team.
pub async fn owned(team_id: Uuid, set: Option<Uuid>, accounts: &[Uuid]) -> Result<bool, DbErr> {
    if let Some(set) = set {
        let live = crate::models::SocialSet::live(team_id, set)
            .await
            .map_err(crate::models::db_err)?;
        if live.is_none() {
            return Ok(false);
        }
    }
    if accounts.is_empty() {
        return Ok(true);
    }
    let found = SocialAccount::query()
        .filter(SocialAccount::team_id.eq(team_id))
        .filter(SocialAccount::id.is_in(accounts.iter().copied()))
        .get()
        .await
        .map_err(crate::models::db_err)?;
    Ok(found.len() == accounts.len())
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

pub(crate) fn pds(account: &SocialAccount) -> &str {
    account.meta["pds"].as_str().unwrap_or_default()
}

pub(crate) fn secret(app: &AppState, account: &SocialAccount) -> Option<String> {
    app.cipher
        .decrypt(&account.access_token)
        .and_then(|b| String::from_utf8(b).ok())
}

/// One ingest tick: rounds of the Bluesky accounts that are due (not paused, not read in the last
/// `READ_EVERY_SECONDS`), oldest read first, until none is due or `TICK_BUDGET` is spent. A round
/// claims its accounts by stamping `inbox_read_at`, so a second instance skips them and a crash
/// costs one interval, then reads them 16 at a time. The automations on what was new run beside
/// the rounds (`hand_on`), so an account with many answers to send holds up nobody's read.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    app.within(tick_in_scope(app)).await
}

async fn tick_in_scope(app: &AppState) -> Result<(), DbErr> {
    if let Err(e) = automations::recover_stuck(&app.db).await {
        tracing::warn!(error = %e, "stuck automation run recovery failed");
    }
    let deadline = Instant::now() + TICK_BUDGET;
    while round(app).await? == READ_CHUNK as usize && Instant::now() < deadline {}
    Ok(())
}

/// One chunk: claims it and reads it, returning how many accounts it claimed.
async fn round(app: &AppState) -> Result<usize, DbErr> {
    let claimed = app
        .db
        .query_all_raw(sql(
            "UPDATE social_accounts SET inbox_read_at = now() WHERE id IN ( \
               SELECT id FROM social_accounts WHERE provider = 'bluesky' \
               AND (inbox_error_at IS NULL OR inbox_error_at < now() - make_interval(mins => $1)) \
               AND (inbox_retry_at IS NULL OR inbox_retry_at < now()) \
               AND (inbox_read_at IS NULL OR inbox_read_at < now() - make_interval(secs => $2)) \
               ORDER BY inbox_read_at NULLS FIRST LIMIT $3 FOR UPDATE SKIP LOCKED) \
             RETURNING id",
            vec![
                (PAUSE_MINUTES as i32).into(),
                READ_EVERY_SECONDS.into(),
                READ_CHUNK.into(),
            ],
        ))
        .await?;
    let ids: Vec<Uuid> = claimed
        .iter()
        .filter_map(|r| r.try_get("", "id").ok())
        .collect();
    let accounts = SocialAccount::query()
        .filter(SocialAccount::id.is_in(ids.clone()))
        .get()
        .await
        .map_err(crate::models::db_err)?;
    let reads: Vec<_> = accounts
        .into_iter()
        .map(|a| {
            let app = app.clone();
            crate::http::task::spawn(async move {
                let id = a.id;
                match store_new(&app, a).await {
                    Ok(Some((account, fresh))) => hand_on(&app, account, fresh),
                    Ok(None) => {}
                    Err(e) => tracing::error!(error = %e, account = %id, "inbox ingest failed"),
                }
            })
        })
        .collect();
    for read in reads {
        let _ = read.await;
    }
    Ok(ids.len())
}

/// What one read of an account found, for its automations.
type Batch = (SocialAccount, Vec<InboxItem>);

/// The batches that wait behind the one at work, for each account that has work: they run one
/// after another, in the order they were read. Memory only: after a restart the sweep of
/// `automations` takes the items nobody finished.
static BATCHES: LazyLock<Mutex<HashMap<Uuid, VecDeque<Batch>>>> = LazyLock::new(Mutex::default);
/// Accounts whose automations run at once, as many as when a round waited for its chunk.
static ANSWERING: Semaphore = Semaphore::const_new(READ_CHUNK as usize);

/// Runs the automations over `fresh` in the background, after what the account still has to do.
fn hand_on(app: &AppState, account: SocialAccount, fresh: Vec<InboxItem>) {
    if fresh.is_empty() {
        return;
    }
    let id = account.id;
    let batch = (account, fresh);
    {
        let mut batches = BATCHES.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(waiting) = batches.get_mut(&id) {
            waiting.push_back(batch);
            return;
        }
        batches.insert(id, VecDeque::from([batch]));
    }
    let app = app.clone();
    crate::http::task::spawn(async move {
        while let Some((account, fresh)) = next_batch(id) {
            let _place = ANSWERING.acquire().await;
            let app = app.clone();
            // Its own task: a panic costs this batch, not the ones behind it.
            let run = async move { run_fresh(&app, &account, &fresh).await };
            let _ = crate::http::task::spawn(run).await;
        }
    });
}

/// The account's next batch; its row goes with the last one, so the next read starts anew.
fn next_batch(id: Uuid) -> Option<Batch> {
    let mut batches = BATCHES.lock().unwrap_or_else(PoisonError::into_inner);
    let next = batches.get_mut(&id)?.pop_front();
    if next.is_none() {
        batches.remove(&id);
    }
    next
}

/// Automations over one account's new items, oldest first. An item whose run fails keeps no
/// `automated_at`, so the sweep tries it again; the others still run.
async fn run_fresh(app: &AppState, account: &SocialAccount, fresh: &[InboxItem]) {
    for item in fresh {
        if let Err(e) = automations::run(app, account, item).await {
            tracing::error!(error = %e, item = %item.id, "automations failed");
        }
    }
}

/// Reads one account's new notifications (follows included) and DMs, stores them, moves its
/// cursors and runs automations on the new items.
pub async fn ingest(app: &AppState, account: SocialAccount) -> Result<(), DbErr> {
    if let Some((account, fresh)) = store_new(app, account).await? {
        run_fresh(app, &account, &fresh).await;
    }
    Ok(())
}

/// What a failed read means for the account. A refused password pauses it for an hour and flags
/// it for reconnecting; a rate limit leaves it alone for `RETRY_MINUTES`, an outage of Bluesky for `OUTAGE_MINUTES`. True when the round
/// should end there.
async fn read_failed(
    db: &DatabaseConnection,
    account: &SocialAccount,
    e: &InboxError,
) -> Result<bool, DbErr> {
    let stmt = match e {
        InboxError::Reconnect => sql(
            "UPDATE social_accounts SET inbox_error_at = now() WHERE id = $1",
            vec![account.id.into()],
        ),
        InboxError::RateLimited => sql(
            "UPDATE social_accounts SET inbox_retry_at = now() + make_interval(mins => $2) \
             WHERE id = $1",
            vec![account.id.into(), (RETRY_MINUTES as i32).into()],
        ),
        // Bluesky down or unreachable: leave the account alone for a few minutes instead of
        // asking again, twice, every round of an outage.
        InboxError::Unreachable
        | InboxError::Refused {
            status: 500..=599, ..
        } => sql(
            "UPDATE social_accounts SET inbox_retry_at = now() + make_interval(mins => $2) \
             WHERE id = $1",
            vec![account.id.into(), (OUTAGE_MINUTES as i32).into()],
        ),
        _ => return Ok(false),
    };
    db.execute_raw(stmt).await?;
    if *e == InboxError::Reconnect {
        crate::jobs::expiry::flag_reconnect(db, account.id).await;
    }
    Ok(true)
}

/// What one of the account's like notifications means to the inbox (`liked_reply_answers`). A like
/// that answers nothing is ordinary (an account's posts are liked all day), so it is said at debug;
/// a failed write is logged and the read carries on.
async fn like_answers(app: &AppState, account: &SocialAccount, n: &Notification) {
    let Some(liked) = n.parent_uri.as_deref() else {
        tracing::debug!(account = %account.id, "a like points at no post");
        return;
    };
    match liked_reply_answers(&app.db, account, &n.author.did, liked, n.indexed_at).await {
        Ok(true) => {
            tracing::debug!(account = %account.id, post = liked, "a like answered a comment")
        }
        Ok(false) => {
            tracing::debug!(account = %account.id, post = liked, "a like answers no reply of ours")
        }
        Err(e) => tracing::error!(error = %e, account = %account.id, "like answer not stored"),
    }
}

/// The storing half of `ingest`: the account as it now is and its new items, or `None` when
/// nothing was read (no slot, no secret, a refused token).
async fn store_new(
    app: &AppState,
    account: SocialAccount,
) -> Result<Option<(SocialAccount, Vec<InboxItem>)>, DbErr> {
    let Ok(_slot) = ACCOUNT_SLOTS.acquire().await else {
        return Ok(None);
    };
    let db = &app.db;
    let Some(secret) = secret(app, &account) else {
        return Ok(None);
    };
    let c = Creds {
        pds: pds(&account),
        did: &account.external_id,
        password: &secret,
    };
    let floor = (Utc::now() - Duration::days(FIRST_DAYS)).fixed_offset();
    let started = Instant::now();
    let budget = app.connectors.bluesky.inbox_budget;
    let Some(row) = db
        .query_one_raw(sql(
            "SELECT notifications_cursor, notifications_pending_at, messages_resume_at \
             FROM social_accounts WHERE id = $1",
            vec![account.id.into()],
        ))
        .await?
    else {
        return Ok(None);
    };
    let cursor: Option<String> = row.try_get("", "notifications_cursor")?;
    let pending: Option<DateTime<FixedOffset>> = row.try_get("", "notifications_pending_at")?;
    let resume: Option<DateTime<FixedOffset>> = row.try_get("", "messages_resume_at")?;
    let since = account
        .notifications_seen_at
        .map(chrono_of)
        .unwrap_or(floor)
        .max(floor);
    let mut fresh = Vec::new();
    // Notifications get half the time, so DMs are read even behind a long backlog.
    let read = app
        .connectors
        .bluesky
        .notifications(&c, since, cursor.as_deref(), started + budget / 2)
        .await;
    match read {
        Ok(read) => {
            // Newest first, and the newest of a round that stops early is kept for its end.
            let newest = read.found.iter().map(|n| n.indexed_at).max().max(pending);
            // Oldest first, so automations see comments in the order they came.
            for n in read.found.iter().rev() {
                if n.author.did == account.external_id {
                    continue;
                }
                // A like on a reply we sent answers the comment it answers, when the team asks for
                // that; anything else a like points at changes nothing.
                if n.kind == "like" {
                    like_answers(app, &account, n).await;
                }
                if let Some(item) = store_notification(db, &account, n, app.billing.on()).await? {
                    fresh.push(item);
                }
            }
            let stmt = match read.next {
                Some(next) => sql(
                    "UPDATE social_accounts SET notifications_cursor = $2, \
                     notifications_pending_at = $3 WHERE id = $1",
                    vec![account.id.into(), next.into(), newest.into()],
                ),
                None => sql(
                    "UPDATE social_accounts SET notifications_seen_at = COALESCE($2, \
                     notifications_seen_at), notifications_cursor = NULL, \
                     notifications_pending_at = NULL WHERE id = $1",
                    vec![account.id.into(), newest.into()],
                ),
            };
            db.execute_raw(stmt).await?;
            if let Some(e) = read.stopped {
                // What the earlier pages gave is stored and the cursor sits on the failed page.
                tracing::warn!(code = e.code(), account = %account.id, "notifications stopped, progress kept");
                if read_failed(db, &account, &e).await? {
                    return Ok(Some((account, fresh)));
                }
            }
        }
        Err(InboxError::Refused { status: 400, .. }) if cursor.is_some() => {
            // The saved page is gone: read from the newest again. What was stored stays, and
            // storing it twice adds nothing.
            tracing::warn!(account = %account.id, "notifications cursor refused, starting over");
            let stmt = sql(
                "UPDATE social_accounts SET notifications_cursor = NULL, \
                 notifications_pending_at = NULL WHERE id = $1",
                vec![account.id.into()],
            );
            db.execute_raw(stmt).await?;
        }
        Err(e) => {
            tracing::warn!(code = e.code(), account = %account.id, "notifications failed");
            if read_failed(db, &account, &e).await? {
                return Ok(Some((account, fresh)));
            }
        }
    }
    let msince = account
        .messages_seen_at
        .map(chrono_of)
        .unwrap_or(floor)
        .max(floor);
    let dm_access = match app
        .connectors
        .bluesky
        .messages(&c, msince, resume, started + budget)
        .await
    {
        Ok(read) => {
            for m in read.found.iter().rev() {
                if let Some(item) = store_message(db, &account, m, app.billing.on()).await? {
                    fresh.push(item);
                }
            }
            let stmt = match read.resume {
                Some(t) => sql(
                    "UPDATE social_accounts SET messages_resume_at = $2 WHERE id = $1",
                    vec![account.id.into(), t.into()],
                ),
                None => sql(
                    "UPDATE social_accounts SET messages_seen_at = COALESCE($2, \
                     messages_seen_at), messages_resume_at = NULL WHERE id = $1",
                    vec![account.id.into(), read.newest.into()],
                ),
            };
            db.execute_raw(stmt).await?;
            if let Some(e) = read.stopped {
                tracing::warn!(code = e.code(), account = %account.id, "messages stopped, progress kept");
                read_failed(db, &account, &e).await?;
            }
            true
        }
        // An outage (5xx) keeps what was known; only a refusal means no access.
        Err(
            InboxError::NoDmAccess
            | InboxError::Refused {
                status: 400..=403, ..
            },
        ) => false,
        Err(e) => {
            tracing::warn!(code = e.code(), account = %account.id, "messages failed");
            read_failed(db, &account, &e).await?;
            account.dm_access
        }
    };
    remember_posts(app, &c, &account, &fresh).await?;
    own_replies(app, &c, &account).await?;
    let account = if dm_access == account.dm_access {
        account
    } else {
        let stmt = sql(
            "UPDATE social_accounts SET dm_access = $2 WHERE id = $1",
            vec![account.id.into(), dm_access.into()],
        );
        db.execute_raw(stmt).await?;
        SocialAccount {
            dm_access,
            ..account
        }
    };
    Ok(Some((account, fresh)))
}

/// `reply` is one the account wrote itself, on the network, outside SocialReins. When it answers a
/// comment or mention the inbox holds (`reply.parent`), it is kept with that item's replies
/// (`elsewhere`) and the item is answered from the reply's time on, so it leaves Unanswered, any
/// AI draft goes, and no automation answers it (`automations::run`). A parent the inbox does not
/// hold, a reply sent from here (it comes back this way too) or one this item already has changes
/// nothing. The item is also marked done: answered is not open work, and a comment written under
/// it after the reply is its own open, unanswered item. One written on the network is
/// checked per item: a Facebook reply first kept under its top comment may later be found to
/// answer a reply there (`meta_inbox::facebook_answered`). A comment by another connected account
/// of the team answers its parent the same way (`store_with`).
/// Whether it was new.
pub async fn answered_elsewhere(
    db: &impl ConnectionTrait,
    account: Uuid,
    reply: &Fresh,
) -> Result<bool, DbErr> {
    let Some(parent) = reply.parent.as_deref() else {
        return Ok(false);
    };
    if reply.remote_id.is_empty() || parent == reply.remote_id {
        return Ok(false);
    }
    let stmt = sql(
        "WITH p AS (SELECT id FROM inbox_items WHERE social_account_id = $1 AND remote_id = $2 \
         AND kind IN ('comment', 'mention')), \
         ins AS (INSERT INTO inbox_replies (id, inbox_item_id, kind, text, remote_id, created_at, \
         elsewhere) SELECT $3, p.id, 'public', $4, $5, $6, true FROM p WHERE NOT EXISTS \
         (SELECT 1 FROM inbox_replies r JOIN inbox_items i ON i.id = r.inbox_item_id \
         WHERE i.social_account_id = $1 AND r.remote_id = $5 \
         AND (NOT r.elsewhere OR r.inbox_item_id = p.id)) RETURNING inbox_item_id) \
         UPDATE inbox_items i SET replied_at = GREATEST(COALESCE(i.replied_at, $6), $6), \
         ai_draft = NULL, state = 'done' FROM ins WHERE i.id = ins.inbox_item_id",
        vec![
            account.into(),
            parent.into(),
            Uuid::now_v7().into(),
            clip(&reply.text).into(),
            reply.remote_id.clone().into(),
            reply.at.into(),
        ],
    );
    Ok(db.execute_raw(stmt).await?.rows_affected() > 0)
}

/// `sent` is a message the account itself wrote in a DM conversation on the network, outside
/// SocialReins (`convo_id` is the person it went to). It is kept as a reply written elsewhere
/// under the latest message that person sent before it, and every message of theirs up to then
/// that nobody answered is answered from its time on, so the conversation leaves Unanswered. A
/// conversation the inbox does not hold, or a message this account already has (one sent from
/// here comes back this way too) changes nothing. Whether it was new.
pub async fn sent_elsewhere(
    db: &impl ConnectionTrait,
    account: Uuid,
    sent: &Fresh,
) -> Result<bool, DbErr> {
    let Some(convo) = sent.convo_id.as_deref() else {
        return Ok(false);
    };
    if sent.remote_id.is_empty() {
        return Ok(false);
    }
    let stmt = sql(
        "WITH t AS (SELECT id FROM inbox_items WHERE social_account_id = $1 AND kind = 'dm' \
         AND convo_id = $2 AND received_at <= $6 ORDER BY received_at DESC LIMIT 1) \
         INSERT INTO inbox_replies (id, inbox_item_id, kind, text, remote_id, created_at, \
         elsewhere) SELECT $3, t.id, 'dm', $4, $5, $6, true FROM t WHERE NOT EXISTS \
         (SELECT 1 FROM inbox_replies r JOIN inbox_items i ON i.id = r.inbox_item_id \
         WHERE i.social_account_id = $1 AND r.remote_id = $5)",
        vec![
            account.into(),
            convo.into(),
            Uuid::now_v7().into(),
            clip(&sent.text).into(),
            sent.remote_id.clone().into(),
            sent.at.into(),
        ],
    );
    let new = db.execute_raw(stmt).await?.rows_affected() > 0;
    if new {
        let stmt = sql(
            "UPDATE inbox_items SET replied_at = $3, ai_draft = NULL, state = 'done' \
             WHERE social_account_id = $1 AND kind = 'dm' AND convo_id = $2 \
             AND received_at <= $3 AND replied_at IS NULL",
            vec![account.into(), convo.into(), sent.at.into()],
        );
        db.execute_raw(stmt).await?;
    }
    Ok(new)
}

/// A like (or reaction) a person left on a reply we sent answers the comment that reply answers,
/// for a team that turned `teams.likes_answer` on: the item leaves Unanswered, its AI draft goes
/// and no automation answers it, as a reply written on the network does (`answered_elsewhere`).
/// The liked post is matched against the replies the inbox keeps for the account, so a like on one
/// of our own posts, on someone else's reply, by the account itself, or on a reply the inbox has
/// not read changes nothing. Whether it answered one.
pub async fn liked_reply_answers(
    db: &impl ConnectionTrait,
    account: &SocialAccount,
    from: &str,
    liked: &str,
    at: DateTime<FixedOffset>,
) -> Result<bool, DbErr> {
    // Bluesky never notifies an account of its own activity; a read of it that came anyway is
    // not someone answering us.
    if from == account.external_id {
        return Ok(false);
    }
    let stmt = sql(
        "WITH hit AS (SELECT i.id FROM inbox_replies r JOIN inbox_items i ON i.id = r.inbox_item_id \
         JOIN teams t ON t.id = i.team_id WHERE i.social_account_id = $1 AND r.remote_id = $2 \
         AND r.kind = 'public' AND i.kind IN ('comment', 'mention') AND t.likes_answer LIMIT 1), \
         u AS (UPDATE inbox_items i SET replied_at = GREATEST(COALESCE(i.replied_at, $3), $3), \
         ai_draft = NULL FROM hit WHERE i.id = hit.id RETURNING i.id) \
         SELECT count(*) AS n FROM u",
        vec![account.id.into(), liked.into(), at.into()],
    );
    let row = db.query_one_raw(stmt).await?;
    Ok(row
        .map(|r| r.try_get::<i64>("", "n"))
        .transpose()?
        .is_some_and(|n| n > 0))
}

/// Whether someone answered `item` on the network itself (`answered_elsewhere`), or a like on our
/// reply did it for a team with `teams.likes_answer` on (`liked_reply_answers`).
pub async fn answered_by_hand(db: &impl ConnectionTrait, item: Uuid) -> Result<bool, DbErr> {
    let stmt = sql(
        "SELECT EXISTS (SELECT 1 FROM inbox_items i JOIN teams t ON t.id = i.team_id \
         WHERE i.id = $1 AND (EXISTS (SELECT 1 FROM inbox_replies r \
           WHERE r.inbox_item_id = i.id AND r.elsewhere) \
           OR (t.likes_answer AND i.replied_at IS NOT NULL))) AS ok",
        vec![item.into()],
    );
    match db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "ok"),
        None => Ok(false),
    }
}

/// How far back a reply written on the network is looked for: comments unanswered for up to
/// this many days (the Meta read uses the same window).
pub const ANSWERED_DAYS: i32 = 30;
/// Pages of the account's own Bluesky feed read in a deep round (one page otherwise).
const OWN_PAGES: usize = 5;

/// Reads the account's own latest replies on Bluesky (`getAuthorFeed`) when it holds an
/// unanswered comment or mention from the last `ANSWERED_DAYS`, and marks each one they answer as
/// answered (`answered_elsewhere`). Bluesky never notifies an account of its own posts, so this is
/// how a reply written in the Bluesky app is seen. A round reads one page (the newest 50); a round
/// in the first minute of an hour reads back to the oldest waiting comment, `OWN_PAGES` at most.
/// shortcut: the hour decides the deep round, not a stored cursor; store one if an account's own
/// feed ever outruns 250 posts in `ANSWERED_DAYS`. A failed read waits for the next round.
async fn own_replies(app: &AppState, c: &Creds<'_>, account: &SocialAccount) -> Result<(), DbErr> {
    let oldest: Option<DateTime<FixedOffset>> = app
        .db
        .query_one_raw(sql(
            "SELECT min(received_at) AS t FROM inbox_items WHERE social_account_id = $1 \
             AND kind IN ('comment', 'mention') AND replied_at IS NULL \
             AND received_at > now() - make_interval(days => $2)",
            vec![account.id.into(), ANSWERED_DAYS.into()],
        ))
        .await?
        .map(|r| r.try_get("", "t"))
        .transpose()?
        .flatten();
    let Some(oldest) = oldest else {
        return Ok(());
    };
    let pages = if Utc::now().minute() == 0 {
        OWN_PAGES
    } else {
        1
    };
    let mut cursor: Option<String> = None;
    for _ in 0..pages {
        let (feed, next) = match app.connectors.bluesky.own_posts(c, cursor.as_deref()).await {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(code = e.code(), account = %account.id, "own replies read failed");
                return Ok(());
            }
        };
        let mut reached = feed.is_empty();
        for entry in feed {
            let at = entry["post"]["record"]["createdAt"].as_str();
            let at = at.and_then(|t| DateTime::parse_from_rfc3339(t).ok());
            reached |= at.is_some_and(|t| t < oldest);
            // A repost in the feed is someone else's post: only the account's own replies count.
            if entry["reason"].is_object()
                || entry["post"]["author"]["did"] != account.external_id.as_str()
            {
                continue;
            }
            if let Some(reply) = own_reply(&entry["post"]) {
                answered_elsewhere(&app.db, account.id, &reply).await?;
            }
        }
        match next {
            Some(next) if !reached => cursor = Some(next),
            _ => break,
        }
    }
    Ok(())
}

/// One of the account's own Bluesky posts that is a reply, as the reply it is.
fn own_reply(post: &serde_json::Value) -> Option<Fresh> {
    let parent = post["record"]["reply"]["parent"]["uri"].as_str()?;
    Some(Fresh {
        kind: "comment",
        remote_id: post["uri"].as_str()?.to_owned(),
        remote_cid: post["cid"].as_str().map(str::to_owned),
        parent: Some(parent.to_owned()),
        root: (
            post["record"]["reply"]["root"]["uri"]
                .as_str()
                .map(str::to_owned),
            None,
        ),
        convo_id: None,
        author: Author {
            did: post["author"]["did"].as_str()?.to_owned(),
            handle: None,
            display_name: None,
            avatar: None,
        },
        text: post["record"]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        at: DateTime::parse_from_rfc3339(post["record"]["createdAt"].as_str()?).ok()?,
        permalink: None,
        story: None,
        button_payload: None,
        attachments: Vec::new(),
    })
}

/// The posts (a Facebook post, an Instagram media, a Threads thread, a YouTube video) that still
/// hold an unanswered comment from the last `ANSWERED_DAYS` days, at most `limit` a round,
/// resuming after `cursor` (the last root a round read). The cursor that comes back is where this
/// round ended, NULL when it reached the end, so the round after starts over and every such post
/// comes round again. One read a post a round: `skip` are the posts the caller's normal pass read
/// this round, and they are left out before the limit, so they cost the round nothing.
pub(crate) async fn older_roots(
    db: &impl ConnectionTrait,
    account: Uuid,
    (limit, skip): (i64, &[String]),
    cursor: Option<&str>,
) -> Result<(Vec<String>, Option<String>), DbErr> {
    let mut roots = roots_between(db, account, limit, cursor, skip).await?;
    // A cursor past the end starts the next round at the beginning, so a pass never idles.
    if roots.is_empty() && cursor.is_some() {
        roots = roots_between(db, account, limit, None, skip).await?;
    }
    let next = if roots.len() as i64 >= limit {
        roots.last().cloned()
    } else {
        None
    };
    Ok((roots, next))
}

async fn roots_between(
    db: &impl ConnectionTrait,
    account: Uuid,
    limit: i64,
    after: Option<&str>,
    skip: &[String],
) -> Result<Vec<String>, DbErr> {
    let rows = db
        .query_all_raw(sql(
            "SELECT root_remote_id AS id FROM inbox_items \
             WHERE social_account_id = $1 AND kind = 'comment' AND replied_at IS NULL \
             AND root_remote_id IS NOT NULL \
             AND received_at > now() - make_interval(days => $2) \
             AND ($3::text IS NULL OR root_remote_id > $3) \
             AND root_remote_id <> ALL($5::text[]) \
             GROUP BY root_remote_id ORDER BY root_remote_id LIMIT $4",
            vec![
                account.into(),
                ANSWERED_DAYS.into(),
                after.map(str::to_owned).into(),
                limit.into(),
                skip.to_vec().into(),
            ],
        ))
        .await?;
    rows.iter().map(|r| r.try_get("", "id")).collect()
}

/// Where the account's slow pass resumes (`older_cursor`): the last root it read, NULL at the end.
pub(crate) async fn older_cursor(
    db: &impl ConnectionTrait,
    account: Uuid,
) -> Result<Option<String>, DbErr> {
    db.query_one_raw(sql(
        "SELECT older_cursor FROM social_accounts WHERE id = $1",
        vec![account.into()],
    ))
    .await?
    .map(|r| r.try_get("", "older_cursor"))
    .transpose()
    .map(Option::flatten)
}

/// Keeps where the slow pass reached; NULL means the next round starts over.
pub(crate) async fn keep_older(
    db: &impl ConnectionTrait,
    account: Uuid,
    next: Option<&str>,
) -> Result<(), DbErr> {
    db.execute_raw(sql(
        "UPDATE social_accounts SET older_cursor = $2 WHERE id = $1",
        vec![account.into(), next.map(str::to_owned).into()],
    ))
    .await
    .map(|_| ())
}

/// Whether the account's slow pass is due (not for `minutes`), stamping it when it is, so two
/// instances never run one account's pass twice.
pub(crate) async fn older_due(
    db: &impl ConnectionTrait,
    account: Uuid,
    minutes: i32,
) -> Result<bool, DbErr> {
    let rows = db
        .execute_raw(sql(
            "UPDATE social_accounts SET older_at = now() WHERE id = $1 \
             AND (older_at IS NULL OR older_at < now() - make_interval(mins => $2))",
            vec![account.into(), minutes.into()],
        ))
        .await?;
    Ok(rows.rows_affected() == 1)
}

/// The most posts read a round for `remember_posts`: two `getPosts` calls.
const POSTS_A_ROUND: usize = 50;

/// Reads once the Bluesky posts that new comments and mentions sit under and keeps them in
/// `inbox_posts` for the Comments page, so showing them never calls Bluesky. Ours are read too:
/// their text comes from `posts`, their picture from here (`http::handlers::inbox::post_context`).
/// A read that fails leaves them unread; the next new comment under the same post tries again.
async fn remember_posts(
    app: &AppState,
    c: &Creds<'_>,
    account: &SocialAccount,
    fresh: &[InboxItem],
) -> Result<(), DbErr> {
    let mut roots: Vec<String> = fresh
        .iter()
        .filter(|i| i.kind == "comment" || i.kind == "mention")
        .map(|i| {
            i.root_remote_id
                .clone()
                .unwrap_or_else(|| i.remote_id.clone())
        })
        .filter(|r| r.starts_with("at://"))
        .collect();
    roots.sort();
    roots.dedup();
    if roots.is_empty() {
        return Ok(());
    }
    let known = app
        .db
        .query_all_raw(sql(
            "SELECT remote_id FROM inbox_posts WHERE social_account_id = $1 AND remote_id = ANY($2)",
            vec![account.id.into(), roots.clone().into()],
        ))
        .await?
        .iter()
        .map(|r| r.try_get::<String>("", "remote_id"))
        .collect::<Result<Vec<_>, _>>()?;
    roots.retain(|r| !known.contains(r));
    roots.truncate(POSTS_A_ROUND);
    for chunk in roots.chunks(25) {
        let uris: Vec<&str> = chunk.iter().map(String::as_str).collect();
        let posts = match app.connectors.bluesky.posts(c, &uris).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(code = e.code(), account = %account.id, "post context read failed");
                return Ok(());
            }
        };
        for p in posts {
            let Some(uri) = p["uri"].as_str() else {
                continue;
            };
            let posted = p["record"]["createdAt"]
                .as_str()
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok());
            app.db
                .execute_raw(sql(
                    "INSERT INTO inbox_posts (social_account_id, remote_id, text, media_url, url, \
                     posted_at) VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
                    vec![
                        account.id.into(),
                        uri.into(),
                        clip(p["record"]["text"].as_str().unwrap_or_default()).into(),
                        first_media(&p["embed"]).into(),
                        crate::services::connectors::bluesky::post_url(uri).into(),
                        posted.into(),
                    ],
                ))
                .await?;
        }
    }
    Ok(())
}

/// The post a comment or mention sits under, as its network gave it: the text shown above the
/// comment on the Comments page.
#[derive(Debug, Default, Clone)]
pub(crate) struct Caption {
    pub text: String,
    pub media_url: Option<String>,
    pub url: Option<String>,
    pub posted_at: Option<DateTime<FixedOffset>>,
}

/// The still picture of an Instagram or Threads post as its network answers it: a video's
/// `thumbnail_url` first, else its `media_url`, unless that is the video or audio file itself
/// (`media_type` says so, or the file's name does for an album that opens with a video). A file
/// like that is never a picture to show. https only.
pub(crate) fn still(v: &serde_json::Value) -> Option<String> {
    let https = |key: &str| v[key].as_str().filter(|u| u.starts_with("https://"));
    if let Some(thumbnail) = https("thumbnail_url") {
        return Some(thumbnail.to_owned());
    }
    let kind = v["media_type"].as_str().unwrap_or_default();
    if kind.contains("VIDEO") || kind.contains("AUDIO") {
        return None;
    }
    let url = https("media_url")?;
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let file = path.to_ascii_lowercase();
    let played = [".mp4", ".mov", ".m4v", ".webm", ".mp3", ".m4a"];
    (!played.iter().any(|ext| file.ends_with(ext))).then(|| url.to_owned())
}

/// Captions read in one pass: one call each, so a small number, never one per comment.
pub(crate) const CAPTIONS_A_ROUND: i64 = 10;
/// A caption that could not be read is tried again after this many minutes, longer each time.
const CAPTION_RETRY_MINUTES: i32 = 60;
/// Attempts after which a post's caption is left alone (an empty one, never shown).
const CAPTION_ATTEMPTS: i32 = 4;
/// Comments older than this are not read a caption for: the page shows what it did before.
const CAPTION_DAYS: i32 = 30;

/// The posts `account`'s comments and mentions of the last `CAPTION_DAYS` days sit under that
/// still need a caption: never read, or a read that failed and is due again. Ours (`post_id`
/// set) are here only with `ours_too`, and only when they carry media: `posts` already holds
/// their text, but the one picture of a post that keeps working is the network's own (a post's
/// `media` are the addresses its files were read from at publish time, a video file or a link
/// that expires among them), so `http::handlers::inbox::post_context` shows this one. A network
/// that gives no picture passes `false` and reads nothing for ours. At most `CAPTIONS_A_ROUND`,
/// so one pass stays cheap, and a post is read once ever: its row in `inbox_posts` is the record
/// of it.
pub(crate) async fn captions_due(
    db: &impl ConnectionTrait,
    account: Uuid,
    ours_too: bool,
) -> Result<Vec<String>, DbErr> {
    let rows = db
        .query_all_raw(sql(
            "SELECT DISTINCT COALESCE(i.root_remote_id, i.remote_id) AS id \
             FROM inbox_items i \
             LEFT JOIN inbox_posts p ON p.social_account_id = i.social_account_id \
               AND p.remote_id = COALESCE(i.root_remote_id, i.remote_id) \
             WHERE i.social_account_id = $1 AND i.kind IN ('comment', 'mention') \
               AND i.root_remote_id IS NOT NULL \
               AND (i.post_id IS NULL OR ($4 AND EXISTS (SELECT 1 FROM posts o \
                 WHERE o.id = i.post_id AND o.media <> '[]'::jsonb))) \
               AND i.received_at > now() - make_interval(days => $2) \
               AND (p.remote_id IS NULL OR (p.next_try_at IS NOT NULL AND p.next_try_at <= now())) \
             ORDER BY 1 LIMIT $3",
            vec![
                account.into(),
                CAPTION_DAYS.into(),
                CAPTIONS_A_ROUND.into(),
                ours_too.into(),
            ],
        ))
        .await?;
    rows.iter().map(|r| r.try_get("", "id")).collect()
}

/// Keeps a caption read from the network, an empty one included (the post has none): the row is
/// the record of the one read, so it is never read again.
pub(crate) async fn keep_caption(
    db: &impl ConnectionTrait,
    account: Uuid,
    remote_id: &str,
    c: &Caption,
) -> Result<(), DbErr> {
    db.execute_raw(sql(
        "INSERT INTO inbox_posts (social_account_id, remote_id, text, media_url, url, posted_at, \
         attempts, next_try_at, last_error) VALUES ($1, $2, $3, $4, $5, $6, 0, NULL, NULL) \
         ON CONFLICT (social_account_id, remote_id) DO UPDATE SET text = EXCLUDED.text, \
         media_url = EXCLUDED.media_url, url = EXCLUDED.url, posted_at = EXCLUDED.posted_at, \
         fetched_at = now(), next_try_at = NULL, last_error = NULL",
        vec![
            account.into(),
            remote_id.into(),
            clip(&c.text).into(),
            c.media_url.clone().into(),
            c.url.clone().into(),
            c.posted_at.into(),
        ],
    ))
    .await
    .map(|_| ())
}

/// Notes a caption read that failed: the post is tried again later, and the comment it sits under
/// stays exactly as it arrived. After `CAPTION_ATTEMPTS` it is left alone with no caption.
pub(crate) async fn caption_failed(
    db: &impl ConnectionTrait,
    account: Uuid,
    remote_id: &str,
    why: &str,
) -> Result<(), DbErr> {
    db.execute_raw(sql(
        "INSERT INTO inbox_posts (social_account_id, remote_id, attempts, next_try_at, last_error) \
         VALUES ($1, $2, 1, now() + make_interval(mins => $3), $4) \
         ON CONFLICT (social_account_id, remote_id) DO UPDATE SET \
         attempts = inbox_posts.attempts + 1, \
         next_try_at = CASE WHEN inbox_posts.attempts + 1 >= $5 THEN NULL \
           ELSE now() + make_interval(mins => $3 * (inbox_posts.attempts + 1)) END, \
         last_error = $4, fetched_at = now()",
        vec![
            account.into(),
            remote_id.into(),
            CAPTION_RETRY_MINUTES.into(),
            why.into(),
            CAPTION_ATTEMPTS.into(),
        ],
    ))
    .await
    .map(|_| ())
}

/// The first picture of a Bluesky post view's embed: an image, a video's thumbnail or a link
/// card's image, also inside a quote with media. https only.
pub(crate) fn first_media(embed: &serde_json::Value) -> Option<String> {
    let e = if embed["media"].is_object() {
        &embed["media"]
    } else {
        embed
    };
    [
        &e["images"][0]["thumb"],
        &e["thumbnail"],
        &e["external"]["thumb"],
    ]
    .into_iter()
    .find_map(|v| {
        v.as_str()
            .filter(|u| u.starts_with("https://"))
            .map(str::to_owned)
    })
}

pub(crate) fn clip(text: &str) -> String {
    text.chars().take(MAX_TEXT_CHARS).collect()
}

// The post a comment hangs off: our target's remote id is the comment's parent or root. A
// Facebook Reel's target keeps the video id instead, which `meta_inbox` looks up after the 200.
// The author's contact is upserted in the same statement, so an item never lacks one. The
// contact keeps the handle, name and avatar of its newest item (`$17`, when it came) that gave
// one, so an old item read late or delivered again changes none of them; it stores nothing.
// A like or repost makes no contact: people who only liked are not people who wrote to us. Nor
// does a LinkedIn comment: its terms allow no contact list of members.
// The same text brings a known contact up to date (`hit`) and, on a race, the one a parallel
// statement just made (`ON CONFLICT`).
macro_rules! contact_set {
    () => {
        "handle = CASE WHEN $17 < k.last_seen_at THEN COALESCE(k.handle, $13) \
            ELSE COALESCE($13, k.handle) END, \
        display_name = CASE WHEN $17 < k.last_seen_at THEN COALESCE(k.display_name, $14) \
            ELSE COALESCE($14, k.display_name) END, \
        avatar_url = CASE WHEN $17 < k.last_seen_at THEN COALESCE(k.avatar_url, $15) \
            ELSE COALESCE($15, k.avatar_url) END, \
        first_seen_at = LEAST(k.first_seen_at, $17), \
        last_seen_at = GREATEST(k.last_seen_at, $17)"
    };
}

// A contact and an item each get a `number` from an identity, which counts every row an INSERT
// proposes, kept or not. So a known contact is updated first (`hit`) and only a new one inserted,
// and an item already stored is not proposed again: a re-read burns no number.
// A Telegram post is kept as every message it made (`31,32`, one per photo of an album), and what
// answers one in the group it was posted to names it `<chat>:<message>`: both find their post.
const INSERT: &str = concat!(
    "WITH hit AS (UPDATE contacts k SET ",
    contact_set!(),
    " WHERE k.team_id = $2 AND k.platform = $4 AND k.external_id = $12 \
    AND $5 NOT IN ('like', 'repost') AND $4 <> 'linkedin' RETURNING k.id), \
    c AS (INSERT INTO contacts AS k (id, team_id, platform, external_id, \
    handle, display_name, avatar_url, first_seen_at, last_seen_at) \
    SELECT $24, $2, $4, $12, $13, $14, $15, $17, $17 WHERE $5 NOT IN ('like', 'repost') \
    AND $4 <> 'linkedin' AND NOT EXISTS (SELECT 1 FROM hit) \
    AND (NOT $27 OR EXISTS (SELECT 1 FROM subscriptions s JOIN plans p ON p.id = s.plan_id \
      WHERE s.team_id = $2 AND s.status IN ('trialing', 'active', 'past_due') \
      AND (p.max_contacts IS NULL OR (SELECT count(*) FROM contacts x WHERE x.team_id = $2) \
        < p.max_contacts))) \
    ON CONFLICT (team_id, platform, external_id) DO UPDATE SET ",
    contact_set!(),
    " RETURNING id) \
    INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, \
    remote_id, remote_cid, parent_remote_id, root_remote_id, root_remote_cid, convo_id, \
    author_id, author_handle, author_name, author_avatar, text, received_at, permalink, \
    story_reply, story_id, story_url, state, button_payload, attachments, post_id, contact_id, \
    automated_at, read_by_them_at) \
    SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, \
    $19, $20, $21, $22, $23, $25, COALESCE((SELECT t.post_id FROM post_targets t \
      WHERE t.social_account_id = $3 AND t.remote_id IN ($8, $9) \
      AND t.share IS DISTINCT FROM 'repost' LIMIT 1), \
     CASE WHEN $4 = 'telegram' THEN (SELECT t.post_id FROM post_targets t \
      JOIN social_accounts a ON a.id = t.social_account_id WHERE t.social_account_id = $3 \
      AND CASE WHEN strpos($9, ':') = 0 THEN $9 \
        WHEN split_part($9, ':', 1) = a.external_id THEN split_part($9, ':', 2) END \
        = ANY(string_to_array(t.remote_id, ',')) LIMIT 1) END), (SELECT id FROM hit UNION ALL SELECT id FROM c LIMIT 1), \
     CASE WHEN $26 THEN now() END, \
     CASE WHEN $5 = 'dm' THEN (SELECT max(x.read_by_them_at) FROM inbox_items x \
       WHERE x.social_account_id = $3 AND x.kind = 'dm' AND x.author_id = $12) END \
    WHERE NOT EXISTS (SELECT 1 FROM inbox_items e WHERE e.social_account_id = $3 AND e.remote_id = $6) \
    ON CONFLICT (social_account_id, remote_id) DO NOTHING RETURNING *"
);

/// An item to store, from any platform.
#[derive(Clone)]
pub struct Fresh {
    pub kind: &'static str,
    pub remote_id: String,
    pub remote_cid: Option<String>,
    /// The post or comment it answers.
    pub parent: Option<String>,
    /// The thread's first post, and its cid.
    pub root: (Option<String>, Option<String>),
    pub convo_id: Option<String>,
    pub author: Author,
    pub text: String,
    pub at: DateTime<FixedOffset>,
    pub permalink: Option<String>,
    /// For a DM replying to a story: the story's id and link, when given.
    pub story: Option<(Option<String>, Option<String>)>,
    /// For a DM that is a click on a quick reply button (Meta): the button's payload.
    pub button_payload: Option<String>,
    /// Kept up to `MAX_ATTACHMENTS`.
    pub attachments: Vec<Attachment>,
}

/// A button under a DM: a quick reply on Messenger and Instagram, whose click comes back as a
/// `button_clicked` item carrying `payload`, or a link button that opens `url` (https only) and
/// sends nothing. Exactly one of `payload` and `url` is set. With any link button the message
/// goes as Messenger's button template or Instagram's generic template. Bluesky and other
/// networks without buttons show the labels (and a link's address) as numbered lines after the
/// text, and an answer is an ordinary DM.
#[derive(Serialize, Deserialize, ToSchema, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Button {
    /// 1 to 20 characters.
    pub label: String,
    /// Sends this payload back as a `button_clicked` item when tapped: 1 to 64 characters of
    /// `a-z`, `0-9`, `_` and `-`. Never set together with `url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
    /// An https address the button opens, at most 2000 characters. Never set together with `payload`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// `text` as it goes out where there are no buttons: the labels after it, one numbered line each,
/// with a link button's address after its label.
pub fn numbered(text: &str, buttons: &[Button]) -> String {
    let mut out = text.to_owned();
    for (i, b) in buttons.iter().enumerate() {
        match &b.url {
            Some(url) => out.push_str(&format!("\n{}. {}: {}", i + 1, b.label, url)),
            None => out.push_str(&format!("\n{}. {}", i + 1, b.label)),
        }
    }
    out
}

/// Stores `f` for `account`; the new item, or `None` when it was already there. The unique key
/// is the account and the platform's id, so a repeated read or webhook delivery adds nothing.
/// Its author's contact (one per team, platform and author id) is made or brought up to date in
/// the same statement, and the item points at it. A new DM that says `stop`, `unsubscribe` or
/// `start` then opts its author out of broadcasts or back in (`opt_out`, `contact_opt_outs`),
/// which only broadcasts read.
pub async fn store(
    db: &DatabaseConnection,
    account: &SocialAccount,
    f: Fresh,
    billing: bool,
) -> Result<Option<InboxItem>, DbErr> {
    store_with(db, account, f, (true, false), billing).await
}

/// `store`; with `opt` false a `stop` or `start` changes nobody's broadcast opt-out (a message read
/// late, which a newer one from its author may already have overruled), and with `automated` the
/// item is stored as already automated, in the same statement, so no automation answers it. With
/// `billing` on, a new author makes no contact once the team's plan has its `max_contacts` (the
/// item is stored all the same, without a contact; contacts it has stay and keep updating).
pub async fn store_with(
    db: &DatabaseConnection,
    account: &SocialAccount,
    f: Fresh,
    (opt, automated): (bool, bool),
    billing: bool,
) -> Result<Option<InboxItem>, DbErr> {
    // A comment or mention written by another connected account of the team is the team
    // answering, not work: it is kept done and automated, and it answers what it is under.
    let teammate = matches!(f.kind, "comment" | "mention") && by_teammate(db, account, &f).await?;
    let answer = teammate.then(|| f.clone());
    let automated = automated || teammate;
    let values: Vec<Value> = vec![
        Uuid::now_v7().into(),
        account.team_id.into(),
        account.id.into(),
        account.provider.clone().into(),
        f.kind.into(),
        f.remote_id.into(),
        f.remote_cid.into(),
        f.parent.into(),
        f.root.0.into(),
        f.root.1.into(),
        f.convo_id.into(),
        f.author.did.into(),
        f.author.handle.into(),
        f.author.display_name.into(),
        f.author.avatar.into(),
        clip(&f.text).into(),
        f.at.into(),
        f.permalink.into(),
        f.story.is_some().into(),
        f.story.clone().and_then(|s| s.0).into(),
        f.story.and_then(|s| s.1).into(),
        // A follow, like or repost is not work to answer, nor is the team's own comment.
        (if teammate || ACTIVITY.contains(&f.kind) {
            "done"
        } else {
            "open"
        })
        .into(),
        f.button_payload.into(),
        Uuid::now_v7().into(),
        serde_json::json!(f.attachments[..f.attachments.len().min(MAX_ATTACHMENTS)]).into(),
        automated.into(),
        billing.into(),
    ];
    let item = db
        .query_one_raw(sql(INSERT, values))
        .await?
        .map(|r| InboxItem::from_result(&r))
        .transpose()?;
    if let Some(reply) = answer.filter(|_| item.is_some()) {
        answered_elsewhere(db, account.id, &reply).await?;
    }
    let said = item.as_ref().filter(|_| opt);
    if let Some((i, out)) = said.and_then(|i| Some((i, opt_out(i)?))) {
        let person: Vec<Value> = vec![
            i.team_id.into(),
            i.platform.clone().into(),
            i.author_id.clone().into(),
        ];
        db.execute_raw(sql(if out { OPT_OUT } else { OPT_IN }, person))
            .await?;
    }
    Ok(item)
}

/// Whether `f` was written by another account the team has connected on the same network, by
/// its id there or, when the network gave one, its handle (any case; a Mastodon account's is
/// kept with a leading `@`).
async fn by_teammate(
    db: &impl ConnectionTrait,
    account: &SocialAccount,
    f: &Fresh,
) -> Result<bool, DbErr> {
    let stmt = sql(
        "SELECT EXISTS (SELECT 1 FROM social_accounts a WHERE a.team_id = $1 AND a.provider = $2 \
         AND a.id <> $3 AND (a.external_id = $4 \
           OR ($5::text IS NOT NULL AND lower(ltrim(a.handle, '@')) = lower($5)))) AS ok",
        vec![
            account.team_id.into(),
            account.provider.clone().into(),
            account.id.into(),
            f.author.did.clone().into(),
            f.author.handle.clone().into(),
        ],
    );
    match db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "ok"),
        None => Ok(false),
    }
}

/// Opts a person (team, platform, the platform's id of them) out of broadcasts, or back in.
/// The row is the person's, not a contact's: it stays when the contact is deleted, so a contact
/// made again by a later item is still opted out.
pub const OPT_OUT: &str = "INSERT INTO contact_opt_outs (team_id, platform, external_id) \
    VALUES ($1, $2, $3) ON CONFLICT DO NOTHING";
pub const OPT_IN: &str =
    "DELETE FROM contact_opt_outs WHERE team_id = $1 AND platform = $2 AND external_id = $3";

/// What a new DM says about broadcasts: its whole text is `stop` or `unsubscribe` (opt out,
/// `true`) or `start` (back in), whatever the case. Anything else says nothing.
fn opt_out(item: &InboxItem) -> Option<bool> {
    if item.kind != "dm" {
        return None;
    }
    match item.text.trim().to_lowercase().as_str() {
        "stop" | "unsubscribe" => Some(true),
        "start" => Some(false),
        _ => None,
    }
}

/// Stores a notification; the new item, or `None` when it was already there.
async fn store_notification(
    db: &DatabaseConnection,
    account: &SocialAccount,
    n: &Notification,
    billing: bool,
) -> Result<Option<InboxItem>, DbErr> {
    let fresh = Fresh {
        kind: n.kind,
        remote_id: n.uri.clone(),
        remote_cid: n.cid.clone(),
        parent: n.parent_uri.clone(),
        root: (Some(n.root.0.clone()), n.root.1.clone()),
        convo_id: None,
        author: n.author.clone(),
        text: n.text.clone(),
        at: n.indexed_at,
        permalink: n.permalink.clone(),
        story: None,
        button_payload: None,
        attachments: n.attachments.clone(),
    };
    store(db, account, fresh, billing).await
}

async fn store_message(
    db: &DatabaseConnection,
    account: &SocialAccount,
    m: &Message,
    billing: bool,
) -> Result<Option<InboxItem>, DbErr> {
    let fresh = Fresh {
        kind: "dm",
        remote_id: m.id.clone(),
        remote_cid: None,
        parent: None,
        root: (None, None),
        convo_id: Some(m.convo_id.clone()),
        author: m.sender.clone(),
        text: m.text.clone(),
        at: m.sent_at,
        permalink: None,
        story: None,
        button_payload: None,
        attachments: Vec::new(),
    };
    store(db, account, fresh, billing).await
}

/// How a reply goes out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Via {
    /// A reply in the item's thread (comments and mentions).
    Public,
    /// A DM: in the item's conversation, or to the item's author.
    Dm,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Dm => "dm",
        }
    }
}

/// `text` fits a Bluesky post (`Public`) or chat message (`Dm`).
pub fn fits(via: Via, text: &str) -> bool {
    match via {
        Via::Public => socialreins_core::post::validate("bluesky", text, &[]).is_ok(),
        Via::Dm => {
            !text.trim().is_empty()
                && text.len() <= DM_MAX_BYTES
                && text.graphemes(true).count() <= DM_MAX_GRAPHEMES
        }
    }
}

/// `text` fits a reply on `platform`: Facebook takes comments of 8000 characters and messages of
/// 2000; Instagram comments of 2200 characters and messages of 1000 bytes; X replies of 280
/// weighted characters and messages of 10,000; Threads replies of 500 characters with an emoji
/// counted as its UTF-8 bytes, and no messages; Mastodon statuses of 500, private ones too; any other platform is held to `fits`.
pub fn fits_on(platform: &str, via: Via, text: &str) -> bool {
    let chars = text.chars().count();
    let some = !text.trim().is_empty();
    match (platform, via) {
        ("facebook", Via::Public) => some && chars <= 8000,
        ("facebook", Via::Dm) => some && chars <= 2000,
        ("instagram", Via::Public) => some && chars <= 2200,
        ("instagram", Via::Dm) => some && text.len() <= 1000,
        ("x", Via::Public) => some && socialreins_core::post::check_x_short([text]).is_none(),
        ("x", Via::Dm) => some && chars <= 10_000,
        ("threads", Via::Public) => socialreins_core::post::validate("threads", text, &[]).is_ok(),
        ("threads", Via::Dm) => false,
        // Mastodon's own limit; an account's server may take more (`fits_for`).
        ("mastodon", _) => socialreins_core::post::validate("mastodon", text, &[]).is_ok(),
        ("youtube", Via::Public) => some && chars <= 10_000,
        ("youtube", Via::Dm) => false,
        ("linkedin", Via::Public) => {
            some && chars <= crate::services::connectors::linkedin::COMMENT_MAX
        }
        ("linkedin", Via::Dm) => false,
        // Telegram counts characters of the text it takes (4096), in a chat or a group alike.
        ("telegram", _) => some && chars <= 4096,
        _ => fits(via, text),
    }
}

/// `fits_on` for `account`: an X account on a paid plan takes replies of 25,000, as X counts, and
/// a Mastodon account what its server takes.
pub fn fits_for(account: &SocialAccount, via: Via, text: &str) -> bool {
    match account.provider.as_str() {
        "x" => crate::services::x_automation::fits(&account.meta, via, text),
        "mastodon" => {
            let most = crate::services::connectors::mastodon::Limits::from_meta(&account.meta);
            !text.trim().is_empty()
                && socialreins_core::post::mastodon_length(text) as u64 <= most.max_characters
        }
        other => fits_on(other, via, text),
    }
}

/// Sends `text` for `item` from `account`, once, and records it on the item (a reply row and
/// `replied_at`). The inner `Err` says why nothing was sent.
/// `skip`: byte ranges of `text` filled in from someone else, which never become links.
#[allow(clippy::too_many_arguments)]
pub async fn send(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    via: Via,
    text: &str,
    skip: &[std::ops::Range<usize>],
    sent_by: Option<Uuid>,
    automation_id: Option<Uuid>,
) -> Result<Result<InboxReply, InboxError>, DbErr> {
    let from = (sent_by, automation_id);
    let with = (&[][..], &Attached::default());
    send_with(app, account, item, via, text, skip, from, with).await
}

/// `send` with `buttons` under a DM (`from`: who sent it, a user or an automation): quick
/// replies on Facebook and Instagram (or a button/generic template when a button opens a link),
/// numbered lines after the text on Bluesky and other networks without buttons. `images` are an
/// automation's picture, made ready by `reply_attachments`.
#[allow(clippy::too_many_arguments)]
pub async fn send_with(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    via: Via,
    text: &str,
    skip: &[std::ops::Range<usize>],
    from: (Option<Uuid>, Option<Uuid>),
    (buttons, images): (&[Button], &Attached),
) -> Result<Result<InboxReply, InboxError>, DbErr> {
    send_inner(
        app,
        account,
        item,
        via,
        text,
        skip,
        from,
        (buttons, false, images, Origin::default()),
    )
    .await
}

/// Where a sent reply came from, written on its `inbox_replies` row
/// when it is sent and never worked out afterwards. The default is untagged (every column
/// NULL): a broadcast, and a person's reply while the team's learning is off.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Origin {
    /// `manual`, `ai` (a suggestion sent unchanged), `ai_edited` or `automation`.
    pub kind: Option<&'static str>,
    /// For `ai` and `ai_edited`: the kept set and the position in it of the suggestion.
    pub suggestion: Option<(Uuid, i16)>,
    /// For `ai` (0.0) and `ai_edited`: how much of the suggestion changed, 0.0 to 1.0.
    pub edit_ratio: Option<f32>,
}

impl Origin {
    /// A person's own words.
    pub fn manual() -> Self {
        Self {
            kind: Some("manual"),
            ..Self::default()
        }
    }

    /// An automation's send, an AI step's included: no person chose the text.
    pub fn automation() -> Self {
        Self {
            kind: Some("automation"),
            ..Self::default()
        }
    }

    /// The suggestion at `index` of the kept set `set`, sent after `edit_ratio` of it changed:
    /// `ai` when nothing did, else `ai_edited`.
    pub fn suggested(set: Uuid, index: i16, edit_ratio: f32) -> Self {
        Self {
            kind: Some(if edit_ratio > 0.0 { "ai_edited" } else { "ai" }),
            suggestion: Some((set, index)),
            edit_ratio: Some(edit_ratio),
        }
    }
}

/// The pictures of a person's reply, as `reply_attachments` made them ready: Bluesky takes the
/// bytes (shrunk to its limit), Meta fetches brain's public link to each upload itself. Only one
/// of the two is ever filled.
#[derive(Default)]
pub struct Attached {
    /// A public reply on Bluesky.
    pub pictures: Vec<Picture>,
    /// A Facebook or Instagram DM (each its own message, before the text) or a Facebook comment
    /// reply (one picture, in the comment's `attachment_url`).
    pub links: Vec<String>,
}

impl Attached {
    fn is_empty(&self) -> bool {
        self.pictures.is_empty() && self.links.is_empty()
    }
}

/// Most pictures on a Facebook or Instagram DM.
pub const META_DM_IMAGES: usize = 4;
/// Most pictures on a Facebook comment reply: its `attachment_url` takes one.
pub const META_COMMENT_IMAGES: usize = 1;
/// The most Meta takes of one image (Messenger and Instagram: 8 MB), in bytes.
pub const META_IMAGE_BYTES: usize = 8_000_000;
/// The image types Messenger and Instagram take; WebP is not among them.
pub const META_IMAGE_TYPES: [&str; 3] = ["image/jpeg", "image/png", "image/gif"];

/// A reply a person typed in the inbox: the only send that may use Meta's Human Agent tag, after
/// the 24 hours (`META_HUMAN_AGENT`). It carries `images` (a public reply on
/// Bluesky, a Facebook or Instagram DM, a Facebook comment reply; `reply_attachments` checked); an
/// automation's DM step carries one (`send_with`), a broadcast none. Neither ever uses the tag. `human` is false when an API token sent it: then the tag
/// stays off, because an app wrote the text. `origin` is where the
/// text came from (`ai_settings::origin_of`), kept on the reply's row.
pub async fn send_as_person(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    via: Via,
    text: &str,
    (user, human, images): (Uuid, bool, &Attached),
    origin: Origin,
) -> Result<Result<InboxReply, InboxError>, DbErr> {
    let from = (Some(user), None);
    send_inner(
        app,
        account,
        item,
        via,
        text,
        &[],
        from,
        (&[], human, images, origin),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn send_inner(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    via: Via,
    text: &str,
    skip: &[std::ops::Range<usize>],
    (sent_by, automation_id): (Option<Uuid>, Option<Uuid>),
    (buttons, human, images, origin): (&[Button], bool, &Attached, Origin),
) -> Result<Result<InboxReply, InboxError>, DbErr> {
    let meta = matches!(account.provider.as_str(), "facebook" | "instagram");
    let lined = numbered(text, buttons);
    // `skip` still holds: the lines come after everything it names.
    let text = if meta { text } else { &lined };
    if !meta
        && !matches!(
            account.provider.as_str(),
            "bluesky" | "x" | "threads" | "youtube" | "linkedin" | "telegram" | "mastodon"
        )
    {
        return Ok(Err(InboxError::Invalid("unsupported_platform")));
    }
    // Threads and YouTube have no DMs: say so, rather than "too long".
    if account.provider == "threads" && via == Via::Dm {
        return Ok(Err(InboxError::Invalid("threads_no_dm")));
    }
    // A private message there is answered by a person, never by an automation or a broadcast, and
    // a public post takes no private reply.
    if account.provider == "mastodon"
        && via == Via::Dm
        && (item.kind != "dm" || automation_id.is_some())
    {
        return Ok(Err(InboxError::Invalid("mastodon_no_dm")));
    }
    if account.provider == "youtube" && via == Via::Dm {
        return Ok(Err(InboxError::Invalid("youtube_no_dm")));
    }
    if account.provider == "linkedin" && via == Via::Dm {
        return Ok(Err(InboxError::Invalid("linkedin_no_dm")));
    }
    // Pictures go where the network takes them: Bluesky on a public reply, Meta in a DM to a
    // person or on a Facebook comment (Instagram has no media on a comment reply, and a private
    // reply to a comment is one message only).
    let fits = (images.links.is_empty()
        || match (account.provider.as_str(), via) {
            ("facebook" | "instagram", Via::Dm) => item.kind == "dm",
            ("facebook", Via::Public) => item.kind == "comment",
            _ => false,
        })
        && (images.pictures.is_empty() || (account.provider == "bluesky" && via == Via::Public));
    if !images.is_empty() && !fits {
        return Ok(Err(InboxError::Invalid("images_not_supported")));
    }
    if account.provider == "x" && !crate::http::handlers::x::x_replies(&account.meta) {
        return Ok(Err(InboxError::Invalid(
            crate::services::x_automation::REPLY_OFF,
        )));
    }
    if !fits_for(account, via, text) {
        return Ok(Err(InboxError::Invalid("too_long")));
    }
    // An automation's send on X stops when the account's budget or the team's credits are used
    // up, or X refused for credits, and says which.
    let x_auto = account.provider == "x" && automation_id.is_some();
    if x_auto {
        if let Some(why) = crate::services::x_automation::blocked(app, account).await? {
            return Ok(Err(InboxError::Invalid(why)));
        }
    }
    let sent = if meta {
        meta_inbox::send(
            app,
            account,
            item,
            via,
            text,
            (buttons, human, &images.links),
        )
        .await?
    } else if account.provider == "x" {
        crate::services::x_inbox::send(app, account, item, via, text).await
    } else if account.provider == "threads" {
        crate::services::threads_inbox::send(app, account, item, text).await
    } else if account.provider == "mastodon" {
        crate::services::mastodon_inbox::send(app, account, item, text).await
    } else if account.provider == "youtube" {
        crate::services::youtube_inbox::send(app, account, item, text).await
    } else if account.provider == "linkedin" {
        crate::services::linkedin_inbox::send(app, account, item, text).await
    } else if account.provider == "telegram" {
        crate::services::telegram_inbox::send(app, account, item, text).await
    } else {
        send_bluesky(app, account, item, (via, text, skip), &images.pictures).await
    };
    // Every write X took is counted against the account's budget, a person's too (which the
    // budget never blocks); a failure to count is logged, as the reply is already out.
    if account.provider == "x" && sent.is_ok() {
        if let Err(e) = crate::services::x_automation::spent(&app.db, account.id).await {
            tracing::error!(error = %e, item = %item.id, "x write not counted against the budget");
        }
    }
    let remote_id = match sent {
        Ok(id) => id,
        Err(e) => {
            // A refused password is the account's state, not this send's: say so everywhere.
            if matches!(
                e,
                InboxError::Reconnect
                    | InboxError::ThreadsReconnect
                    | InboxError::MastodonReconnect
                    | InboxError::TelegramReconnect
            ) && !meta
            {
                crate::jobs::expiry::flag_reconnect(&app.db, account.id).await;
            }
            return Ok(Err(e));
        }
    };
    // An automation's reply is tagged here, so no caller can forget it.
    let origin = if automation_id.is_some() {
        Origin::automation()
    } else {
        origin
    };
    // The network's echo of this very message may have come first and been kept as written
    // elsewhere (`sent_elsewhere`): it is this reply, so it is replaced.
    if !remote_id.is_empty() {
        let stmt = sql(
            "DELETE FROM inbox_replies r USING inbox_items i WHERE i.id = r.inbox_item_id \
             AND i.social_account_id = $1 AND r.elsewhere AND r.remote_id = $2",
            vec![item.social_account_id.into(), remote_id.clone().into()],
        );
        app.db.execute_raw(stmt).await?;
    }
    let id = Uuid::now_v7();
    let kind = via.as_str().to_owned();
    let remote_id = Some(remote_id).filter(|r| !r.is_empty());
    let (origin_kind, suggestion) = (origin.kind.map(str::to_owned), origin.suggestion);
    let reply = app
        .within(async {
            create!(InboxReply {
                id,
                inbox_item_id: item.id,
                kind,
                text: text.to_owned(),
                remote_id,
                sent_by,
                automation_id,
                origin: origin_kind,
                suggestion_set_id: suggestion.map(|s| s.0),
                suggestion_index: suggestion.map(|s| s.1),
                edit_ratio: origin.edit_ratio,
            })
            .await?;
            InboxReply::find(id)
                .await?
                .ok_or_else(|| laravel::Error::msg("reply vanished"))
        })
        .await
        .map_err(db_err)?;
    // A comment or mention answered from here is done, as one answered on the network is
    // (`answered_elsewhere`); a DM's conversation is closed by the caller.
    let stmt = sql(
        "UPDATE inbox_items SET replied_at = now(), ai_draft = NULL, state = CASE WHEN kind IN \
         ('comment', 'mention') THEN 'done' ELSE state END WHERE id = $1",
        vec![item.id.into()],
    );
    app.db.execute_raw(stmt).await?;
    Ok(Ok(reply))
}

/// What a person's reply to an item of `platform` carries, from `(upload link, alt text)` pairs:
/// the pictures of a Bluesky public reply (`reply_pictures`), or the links Meta fetches for a
/// Facebook or Instagram DM (up to 4) or a Facebook comment reply (1). Any other reply takes
/// none: `images_not_supported`. Nothing is sent here, so an `Err` leaves the reply unsent.
pub async fn reply_attachments(
    app: &AppState,
    team: Uuid,
    (platform, via): (&str, Via),
    images: &[(String, String)],
) -> Result<Attached, InboxError> {
    match (platform, via) {
        ("bluesky", Via::Public) => Ok(Attached {
            pictures: reply_pictures(app, team, images).await?,
            links: Vec::new(),
        }),
        ("facebook" | "instagram", Via::Dm) => Ok(Attached {
            pictures: Vec::new(),
            links: meta_image_links(app, team, images, META_DM_IMAGES).await?,
        }),
        ("facebook", Via::Public) => Ok(Attached {
            pictures: Vec::new(),
            links: meta_image_links(app, team, images, META_COMMENT_IMAGES).await?,
        }),
        _ => Err(InboxError::Invalid("images_not_supported")),
    }
}

/// Brain's public links to the uploads in `images` for Meta to fetch: at most `most`, each a
/// finished upload of `team`, a JPEG, PNG or GIF of at most 8 MB. Meta has no alt text on these,
/// so it is left out.
async fn meta_image_links(
    app: &AppState,
    team: Uuid,
    images: &[(String, String)],
    most: usize,
) -> Result<Vec<String>, InboxError> {
    use crate::services::media::ReplyImageFail as Fail;
    if images.len() > most {
        return Err(InboxError::Invalid("too_many_images"));
    }
    let mut links = Vec::new();
    for (url, _) in images {
        let got = app
            .media
            .reply_image_link(&app.db, (team, url), (&META_IMAGE_TYPES, META_IMAGE_BYTES))
            .await;
        links.push(got.map_err(|f| {
            InboxError::Invalid(match f {
                Fail::Gone => "image_gone",
                Fail::Unreadable => "image_unreadable",
                Fail::NotImage => "image_not_supported",
                Fail::TooLarge => "image_too_large",
            })
        })?);
    }
    Ok(links)
}

/// The pictures of a Bluesky reply, from `(upload link, alt text)` pairs: at most 4, each a
/// finished upload of `team` in a type Bluesky takes, shrunk under its 1 MB limit when it can
/// be. Nothing is sent here, so an `Err` leaves the reply unsent.
pub async fn reply_pictures(
    app: &AppState,
    team: Uuid,
    images: &[(String, String)],
) -> Result<Vec<Picture>, InboxError> {
    use crate::services::media::ReplyImageFail as Fail;
    use socialreins_core::post::{check_alt, image_limit, normal_alt};
    if images.len() > crate::services::connectors::bluesky::MAX_IMAGES {
        return Err(InboxError::Invalid("too_many_images"));
    }
    let (urls, alts): (Vec<String>, Vec<String>) = images.iter().cloned().unzip();
    if !check_alt(&urls, &alts).is_empty() {
        return Err(InboxError::Invalid("image_alt_invalid"));
    }
    // `normal_alt` gives an empty list when no picture has alt text.
    let alts = normal_alt(urls.len(), &alts);
    let (_, max, side) = image_limit("bluesky").unwrap_or(("", 1_000_000, 2000));
    let mut out = Vec::new();
    for (i, url) in urls.iter().enumerate() {
        let alt = alts.get(i).cloned().unwrap_or_default();
        let got = app
            .media
            .reply_image(&app.db, (team, url), (max as usize, side))
            .await;
        let (bytes, mime) = got.map_err(|f| {
            InboxError::Invalid(match f {
                Fail::Gone => "image_gone",
                Fail::Unreadable => "image_unreadable",
                Fail::NotImage => "image_not_supported",
                Fail::TooLarge => "image_too_large",
            })
        })?;
        out.push(Picture { bytes, mime, alt });
    }
    Ok(out)
}

/// The posts above `uri` in its thread (and `uri` itself last, with `with_post`), read as
/// `account` sees them.
pub async fn thread_above(
    app: &AppState,
    account: &SocialAccount,
    uri: &str,
    with_post: bool,
) -> Result<crate::services::connectors::bluesky::Thread, InboxError> {
    let Some(secret) = secret(app, account) else {
        return Err(InboxError::Reconnect);
    };
    let c = Creds {
        pds: pds(account),
        did: &account.external_id,
        password: &secret,
    };
    app.connectors
        .bluesky
        .thread_above(&c, uri, with_post)
        .await
}

/// The Bluesky half of `send`: the id of what went out.
async fn send_bluesky(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    (via, text, skip): (Via, &str, &[std::ops::Range<usize>]),
    images: &[Picture],
) -> Result<String, InboxError> {
    if via == Via::Dm && !account.dm_access {
        return Err(InboxError::NoDmAccess);
    }
    let Some(secret) = secret(app, account) else {
        return Err(InboxError::Reconnect);
    };
    let c = Creds {
        pds: pds(account),
        did: &account.external_id,
        password: &secret,
    };
    match via {
        Via::Public => {
            let parent = item
                .remote_cid
                .as_deref()
                .map(|cid| (&*item.remote_id, cid));
            let root = item
                .root_remote_id
                .as_deref()
                .zip(item.root_remote_cid.as_deref());
            match (item.kind.as_str(), parent, root) {
                ("comment" | "mention", Some(parent), Some(root)) => {
                    app.connectors.bluesky.can_reply(&c, parent.0).await?;
                    app.connectors
                        .bluesky
                        .reply(&c, text, skip, (parent, root), images)
                        .await
                }
                _ => Err(InboxError::Invalid("not_repliable")),
            }
        }
        Via::Dm => {
            let convo = item.convo_id.as_deref();
            app.connectors
                .bluesky
                .send_dm(&c, convo, &item.author_id, text, skip)
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_videos_own_file_is_never_its_still() {
        use serde_json::json;
        let still = |v: serde_json::Value| super::still(&v);
        // A video's still comes first.
        let reel = json!({"media_type": "VIDEO", "media_url": "https://v.example/clip.mp4?x=1",
            "thumbnail_url": "https://i.example/still.jpg"});
        assert_eq!(still(reel).as_deref(), Some("https://i.example/still.jpg"));
        // No still: the file is a video, so there is no picture.
        let bare = json!({"media_type": "VIDEO", "media_url": "https://v.example/clip"});
        assert_eq!(still(bare), None);
        assert_eq!(
            still(json!({"media_type": "AUDIO", "media_url": "https://v.example/a"})),
            None
        );
        // An album that opens with a video names the file.
        let album = json!({"media_type": "CAROUSEL_ALBUM",
            "media_url": "https://v.example/first.MP4?oe=1"});
        assert_eq!(still(album), None);
        let photo = json!({"media_type": "IMAGE", "media_url": "https://i.example/p.jpg?oe=1"});
        assert_eq!(
            still(photo).as_deref(),
            Some("https://i.example/p.jpg?oe=1")
        );
        // An answer with no type (an older shape) keeps its picture; plain http never passes.
        assert_eq!(
            still(json!({"media_url": "https://i.example/p.jpg"})).as_deref(),
            Some("https://i.example/p.jpg")
        );
        assert_eq!(still(json!({"media_url": "http://i.example/p.jpg"})), None);
        assert_eq!(still(json!({"media_type": "TEXT_POST"})), None);
    }

    #[test]
    fn first_media_reads_images_videos_cards_and_quotes_with_media() {
        use serde_json::json;
        let img = json!({"images": [{"thumb": "https://cdn.test/a"}]});
        assert_eq!(
            super::first_media(&img).as_deref(),
            Some("https://cdn.test/a")
        );
        let video = json!({"thumbnail": "https://cdn.test/v"});
        assert_eq!(
            super::first_media(&video).as_deref(),
            Some("https://cdn.test/v")
        );
        let card = json!({"external": {"thumb": "https://cdn.test/c"}});
        assert_eq!(
            super::first_media(&card).as_deref(),
            Some("https://cdn.test/c")
        );
        let quote = json!({"media": {"images": [{"thumb": "https://cdn.test/q"}]}});
        assert_eq!(
            super::first_media(&quote).as_deref(),
            Some("https://cdn.test/q")
        );
        assert_eq!(
            super::first_media(&json!({"images": [{"thumb": "http://plain"}]})),
            None
        );
        assert_eq!(super::first_media(&json!(null)), None);
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn a_linkedin_reply_holds_1250_characters_and_no_message() {
        assert!(fits_on("linkedin", Via::Public, &"a".repeat(1250)));
        assert!(!fits_on("linkedin", Via::Public, &"a".repeat(1251)));
        assert!(!fits_on("linkedin", Via::Public, "  "));
        assert!(!fits_on("linkedin", Via::Dm, "hello"));
        // A private mention on Mastodon is a status, held to the same length.
        assert!(fits_on("mastodon", Via::Dm, &"a".repeat(500)));
        assert!(!fits_on("mastodon", Via::Dm, &"a".repeat(501)));
    }

    #[test]
    fn filters_become_numbered_sql() {
        let inbox = Uuid::now_v7();
        let f = Filters {
            kinds: vec!["comment".into(), "dm".into()],
            keywords: vec!["50%_off".into(), "Guide".into()],
            unanswered: true,
            ..Filters::default()
        };
        let mut values: Vec<Value> = vec![Uuid::nil().into()];
        let got = filter_sql(Some(inbox), &f, &mut values);
        assert!(got.starts_with(
            " AND EXISTS (SELECT 1 FROM inbox_accounts ia WHERE ia.inbox_id = $2 \
             AND ia.social_account_id = i.social_account_id)"
        ));
        assert!(got.contains(" AND i.kind IN ($3, $4)"));
        assert!(got.contains(" AND (i.text ILIKE $5 OR i.text ILIKE $6)"));
        assert!(got.ends_with(" AND i.replied_at IS NULL"));
        assert_eq!(values.len(), 6);
        assert_eq!(values[1], Value::from(inbox));
        assert_eq!(values[4], Value::from("%50\\%\\_off%".to_owned()));
        // "All" holds every account.
        let mut values = Vec::new();
        assert_eq!(filter_sql(None, &Filters::default(), &mut values), "");
        assert!(values.is_empty());
    }

    #[test]
    fn filters_are_checked_and_normalized() {
        let ok = Filters {
            kinds: vec!["mention".into()],
            keywords: vec![" Guide ".into(), "guide".into()],
            ..Filters::default()
        }
        .checked()
        .unwrap();
        assert_eq!(ok.keywords, ["Guide"]);
        for bad in [
            Filters {
                kinds: vec!["like".into()],
                ..Filters::default()
            },
            Filters {
                keywords: vec!["  ".into()],
                ..Filters::default()
            },
        ] {
            assert_eq!(bad.checked(), Err("invalid_filters"));
        }
        for unknown in [json!({"kind": ["dm"]}), json!({"account_ids": []})] {
            assert!(serde_json::from_value::<Filters>(unknown).is_err());
        }
    }

    #[test]
    fn meta_replies_have_their_own_limits() {
        assert!(fits_on("facebook", Via::Public, &"a".repeat(8000)));
        assert!(!fits_on("facebook", Via::Public, &"a".repeat(8001)));
        assert!(fits_on("facebook", Via::Dm, &"a".repeat(2000)));
        assert!(!fits_on("facebook", Via::Dm, &"a".repeat(2001)));
        assert!(fits_on("instagram", Via::Public, &"a".repeat(2200)));
        assert!(!fits_on("instagram", Via::Public, &"a".repeat(2201)));
        assert!(fits_on("instagram", Via::Dm, &"a".repeat(1000)));
        assert!(!fits_on("instagram", Via::Dm, &"a".repeat(1001)));
        assert!(!fits_on("instagram", Via::Dm, " "));
        assert!(!fits_on("bluesky", Via::Public, &"a".repeat(301)));
    }

    #[test]
    fn tags_are_trimmed_lowercased_and_checked() {
        assert_eq!(tag("  VIP Lead "), Some("vip lead".into()));
        assert_eq!(tag(&"a".repeat(30)), Some("a".repeat(30)));
        let hidden = [
            "vi\u{200B}p",
            "\u{202E}vip",
            "v\u{2060}ip",
            "vip\u{FEFF}x",
            "a\u{200F}b",
        ];
        for bad in hidden {
            assert_eq!(tag(bad), None, "{bad:?}");
        }
        for bad in ["", "  ", "a,b", "a\tb", &"a".repeat(31)] {
            assert_eq!(tag(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn numbered_buttons_show_a_link_after_its_label() {
        let buttons = [
            Button {
                label: "Site".into(),
                payload: None,
                url: Some("https://example.com/a".into()),
            },
            Button {
                label: "Chat".into(),
                payload: Some("chat".into()),
                url: None,
            },
        ];
        assert_eq!(
            numbered("Pick one", &buttons),
            "Pick one\n1. Site: https://example.com/a\n2. Chat"
        );
    }

    #[test]
    fn dm_and_post_limits() {
        assert!(fits(Via::Public, &"a".repeat(300)));
        assert!(!fits(Via::Public, &"a".repeat(301)));
        assert!(fits(Via::Dm, &"a".repeat(1000)));
        assert!(!fits(Via::Dm, &"a".repeat(1001)));
        assert!(!fits(Via::Dm, " "));
    }
}
