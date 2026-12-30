//! Mastodon in the inbox: replies to the account's posts (kind `comment`) and posts that mention
//! it (kind `mention`), read into `inbox_items` like the other networks'. A private mention
//! (`visibility: direct`), which is how Mastodon does messages, is a `dm` in the conversation
//! with whoever wrote it. It is answered by a person only: every one is stored as already
//! automated. Mastodon keeps a stranger's private mention out of the notifications (`filtered`,
//! its default since 4.3), so those are asked for too; anything else it filtered stays out.
//!
//! A new item is handed to the automations once the read is over, so a reply already written on
//! Mastodon keeps them quiet. What the first read of an account finds, what is older than a day
//! and what a bot wrote (`account.bot`: two bots would answer each other) is stored as already
//! automated.
//!
//! Reading is by polling every 5 minutes. The first read goes back `inbox::FIRST_DAYS` days,
//! newest first; every later one asks for what is immediately newer than the last notification
//! read (`mastodon_cursor`, `min_id`), oldest page first, and keeps the cursor after each stored
//! page, so a busy account is caught up over a few rounds and nothing is skipped. While an item
//! waits for an answer, the account's own newest statuses are read too, for replies it wrote on
//! Mastodon itself.
//!
//! An account connected before `read:notifications` was asked for gets `meta.replies_denied` the
//! first time its server refuses the read (the web asks it to reconnect) and is left alone until
//! then; posting and stats go on.
use std::{
    sync::LazyLock,
    time::{Duration as Wait, Instant},
};

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value as Param};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde_json::Value;
use socialreins_core::post::mastodon_length;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{
    models::{InboxItem, SocialAccount},
    state::AppState,
};

use crate::services::connectors::{
    bluesky::{Author, InboxError, PostError},
    mastodon::{Limits, Page, PAGE, RATE_LIMITED},
    UNSENT,
};

use crate::services::inbox::{self, Attachment, Fresh};
use crate::services::threads_inbox::{hand_on, Above};

/// An account is read again this long after its last read. A tick claims `READ_CHUNK` accounts at
/// a time, oldest read first, reads `READ_SLOTS` at once and claims the next chunk until nothing
/// is due or `TICK_BUDGET` is spent.
const EVERY_MINUTES: i32 = 5;
/// Taken off that wait when a tick looks for what is due: an account is stamped a moment after
/// its tick began, so at the full 5 minutes it is still too young and would wait for the sixth.
const TICK_SLACK_SECONDS: i32 = 30;
const READ_CHUNK: i64 = 16;
const READ_SLOTS: usize = 8;
const TICK_BUDGET: Wait = Wait::from_secs(45);
/// Accounts read at once across the process.
static SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(READ_SLOTS));
/// Longest one account's read takes; what it did not reach waits for the next round.
const READ_BUDGET: Wait = Wait::from_secs(25);
/// Pages of notifications one read follows.
const PAGES: usize = 5;
/// After a server rate limits an account's read, it is left alone this long.
const RETRY_MINUTES: i32 = 15;
/// After a server refuses the token, this long.
const PAUSE_MINUTES: i32 = 60;
/// Items older than this when first read are stored as already automated.
const AUTOMATE_WITHIN_HOURS: i64 = 24;
/// Posts shown above an item.
const CONTEXT_LEVELS: usize = 6;

fn sql(sql: &str, values: Vec<Param>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

fn text(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

fn https(v: &Value, key: &str) -> Option<String> {
    text(v, key).filter(|u| u.starts_with("https://"))
}

fn time(v: &Value) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(v.as_str()?).ok()
}

/// The account's server and its id there (`external_id` is `<id>@<server>`).
pub(crate) fn place(account: &SocialAccount) -> Option<(&str, &str)> {
    let host = account.meta["host"].as_str()?;
    let (id, _) = account.external_id.split_once('@')?;
    Some((host, id))
}

/// A status's HTML as text: a paragraph and a line break keep their lines, every other tag goes
/// (a shortened link's hidden parts are plain text between tags, so the whole address stays).
pub(crate) fn plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('>') else {
            rest = "";
            break;
        };
        let tag = rest[open + 1..open + close].to_ascii_lowercase();
        match tag.split([' ', '/']).next().unwrap_or_default() {
            "br" => out.push('\n'),
            "" if tag == "/p" => out.push_str("\n\n"),
            _ => {}
        }
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .trim()
        .to_owned()
}

/// What a status says: its content warning, when it has one, and its text.
fn words(status: &Value) -> String {
    let body = plain(status["content"].as_str().unwrap_or_default());
    match text(status, "spoiler_text") {
        Some(warning) if body.is_empty() => warning,
        Some(warning) => format!("{warning}\n\n{body}"),
        None => body,
    }
}

fn attachments(status: &Value) -> Vec<Attachment> {
    let all = status["media_attachments"].as_array().into_iter().flatten();
    all.filter_map(|m| {
        let kind = match m["type"].as_str()? {
            "image" => "image",
            "gifv" => "gif",
            "video" => "video",
            "audio" => "audio",
            _ => return None,
        };
        Attachment::new(kind, m["url"].as_str(), m["preview_url"].as_str())
    })
    .collect()
}

/// Whoever wrote a status, as `host` names them: their id there (as an account's own
/// `external_id` is written) and their whole handle, `user@server` (as every
/// author's, without a leading `@`).
fn author(host: &str, a: &Value) -> Option<Author> {
    let acct = text(a, "acct")?;
    let handle = if acct.contains('@') {
        acct
    } else {
        format!("{acct}@{host}")
    };
    Some(Author {
        did: format!("{}@{host}", text(a, "id")?),
        handle: Some(handle),
        display_name: text(a, "display_name"),
        avatar: https(a, "avatar"),
    })
}

/// A status as an item of `kind`. The thread's first post is not named by Mastodon, so a reply
/// is kept under the post it answers (`rooted` finds a better one).
fn fresh(host: &str, status: &Value, kind: &'static str) -> Option<Fresh> {
    let parent = text(status, "in_reply_to_id");
    Some(Fresh {
        kind,
        remote_id: text(status, "id")?,
        remote_cid: None,
        root: (parent.clone().filter(|_| kind == "comment"), None),
        parent,
        convo_id: None,
        author: author(host, &status["account"])?,
        text: words(status),
        at: time(&status["created_at"])?,
        permalink: https(status, "url"),
        attachments: attachments(status),
        story: None,
        button_payload: None,
    })
}

fn private(status: &Value) -> bool {
    status["visibility"] == "direct"
}

/// The item of a notification, if it is one for the inbox: a mention not written by the account
/// itself. A private one is a `dm`, a reply to one of its statuses a `comment`. Of what the
/// server filtered, only a private mention counts, and none by an account its moderators limited.
fn item_of(host: &str, me: &str, notice: &Value) -> Option<Fresh> {
    let status = &notice["status"];
    if notice["type"] != "mention" || status["account"]["id"] == me {
        return None;
    }
    if notice["filtered"] == true && (!private(status) || status["account"]["limited"] == true) {
        return None;
    }
    if private(status) {
        let f = fresh(host, status, "dm")?;
        return Some(Fresh {
            parent: None,
            convo_id: Some(f.author.did.clone()),
            ..f
        });
    }
    let kind = if status["in_reply_to_account_id"] == me {
        "comment"
    } else {
        "mention"
    };
    fresh(host, status, kind)
}

/// A private status the account `me` wrote itself, as a message to the person it answers, or to
/// the one person it names. `None` when that is nobody or several people.
fn message_to(host: &str, me: &str, status: &Value) -> Option<Fresh> {
    let named = status["mentions"].as_array().map_or(&[][..], Vec::as_slice);
    let to = text(status, "in_reply_to_account_id")
        .filter(|id| id != me)
        .or_else(|| match named {
            [one] => text(one, "id"),
            _ => None,
        })?;
    Some(Fresh {
        parent: None,
        convo_id: Some(format!("{to}@{host}")),
        ..fresh(host, status, "dm")?
    })
}

/// A reply under a reply sent from here belongs to the thread that one answered.
async fn rooted(db: &impl ConnectionTrait, account: Uuid, f: &mut Fresh) -> Result<(), DbErr> {
    let Some(parent) = f.parent.clone().filter(|_| f.kind == "comment") else {
        return Ok(());
    };
    let stmt = sql(
        "SELECT COALESCE(i.root_remote_id, i.remote_id) AS root FROM inbox_replies r \
         JOIN inbox_items i ON i.id = r.inbox_item_id \
         WHERE i.social_account_id = $1 AND r.remote_id = $2 LIMIT 1",
        vec![account.into(), parent.into()],
    );
    if let Some(row) = db.query_one_raw(stmt).await? {
        f.root.0 = Some(row.try_get("", "root")?);
    }
    Ok(())
}

fn inbox_error(e: PostError) -> InboxError {
    match e {
        PostError::Reconnect => InboxError::MastodonReconnect,
        PostError::Denied => InboxError::MastodonDenied,
        PostError::Failed(why) if why.contains(RATE_LIMITED) => InboxError::RateLimited,
        PostError::Failed(why) => InboxError::Mastodon(why),
    }
}

/// Marks the account for what stopped its read: a dead token, a missing permission or a rate
/// limit. Anything else is logged, and the next round tries again.
async fn failed(app: &AppState, account: &SocialAccount, e: &InboxError) -> Result<(), DbErr> {
    let stmt = match e {
        InboxError::MastodonReconnect => sql(
            "UPDATE social_accounts SET inbox_error_at = now() WHERE id = $1",
            vec![account.id.into()],
        ),
        InboxError::RateLimited => sql(
            "UPDATE social_accounts SET inbox_retry_at = now() + make_interval(mins => $2) \
             WHERE id = $1",
            vec![account.id.into(), RETRY_MINUTES.into()],
        ),
        InboxError::MastodonDenied => sql(
            "UPDATE social_accounts SET mastodon_synced_at = NULL, \
             meta = meta || '{\"replies_denied\": true}'::jsonb WHERE id = $1",
            vec![account.id.into()],
        ),
        _ => {
            tracing::warn!(code = e.code(), account = %account.id, "mastodon read failed");
            return Ok(());
        }
    };
    app.db.execute_raw(stmt).await?;
    if *e == InboxError::MastodonReconnect {
        crate::jobs::expiry::flag_reconnect(&app.db, account.id).await;
    }
    Ok(())
}

/// Stores the items of one page (each with whether a bot wrote it), oldest first, and gives back
/// the new ones an automation may answer. `first`: the account was never read to the end.
async fn store(
    app: &AppState,
    account: &SocialAccount,
    mut items: Vec<(Fresh, bool)>,
    first: bool,
) -> Result<Vec<InboxItem>, DbErr> {
    items.sort_by_key(|(f, _)| f.at);
    let old = Utc::now() - Duration::hours(AUTOMATE_WITHIN_HOURS);
    let mut new = Vec::new();
    for (mut f, bot) in items {
        rooted(&app.db, account.id, &mut f).await?;
        let quiet = first || bot || f.kind == "dm" || f.at < old;
        let billing = app.billing.on();
        let stored = inbox::store_with(&app.db, account, f, (false, quiet), billing).await?;
        new.extend(stored.filter(|_| !quiet));
    }
    Ok(new)
}

/// The last notification read; empty when the account was read and had none.
async fn cursor(db: &impl ConnectionTrait, account: Uuid) -> Result<Option<String>, DbErr> {
    let stmt = sql(
        "SELECT mastodon_cursor FROM social_accounts WHERE id = $1",
        vec![account.into()],
    );
    match db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "mastodon_cursor"),
        None => Ok(None),
    }
}

async fn keep_cursor(db: &impl ConnectionTrait, account: Uuid, at: &str) -> Result<(), DbErr> {
    let stmt = sql(
        "UPDATE social_accounts SET mastodon_cursor = $2 WHERE id = $1",
        vec![account.into(), at.into()],
    );
    db.execute_raw(stmt).await.map(|_| ())
}

/// One read of `account`: its new replies and mentions, the replies it wrote on Mastodon, and
/// the text of the posts they sit under. Gives back the new items an automation may answer; when
/// it stops on a database error instead, `automations::sweep` takes up what it stored.
pub async fn read(app: &AppState, account: &SocialAccount) -> Result<Vec<InboxItem>, DbErr> {
    let mut new = Vec::new();
    let (Some(token), Some((host, me))) = (inbox::secret(app, account), place(account)) else {
        return Ok(new);
    };
    let deadline = Instant::now() + READ_BUDGET;
    let m = &app.connectors.mastodon;
    let floor = Utc::now() - Duration::days(inbox::FIRST_DAYS);
    let read_to = cursor(&app.db, account.id).await?;
    let first_read = read_to.is_none();
    let mut after = read_to.filter(|id| !id.is_empty());
    // Without a cursor: back from the newest, whose id is the cursor once the way back is done.
    let mut newest: Option<String> = None;
    let mut before: Option<String> = None;
    let mut whole = true;
    for _ in 0..PAGES {
        if Instant::now() >= deadline {
            whole = false;
            break;
        }
        let page = match (&after, &before) {
            (Some(id), _) => Page::After(id),
            (None, Some(id)) => Page::Before(id),
            (None, None) => Page::Newest,
        };
        let found = match m.notifications(host, &token, page).await {
            Ok(found) => found,
            Err(e) => {
                failed(app, account, &inbox_error(e)).await?;
                return Ok(new);
            }
        };
        let (Some(first), Some(last)) = (
            found.first().and_then(|n| text(n, "id")),
            found.last().and_then(|n| text(n, "id")),
        ) else {
            break;
        };
        let wanted = |n: &&Value| time(&n["created_at"]).is_some_and(|at| at >= floor);
        let items = found.iter().filter(|n| after.is_some() || wanted(n));
        let bot = |n: &Value| n["status"]["account"]["bot"] == true;
        let items = items.filter_map(|n| Some((item_of(host, me, n)?, bot(n))));
        new.extend(store(app, account, items.collect(), first_read).await?);
        if after.is_some() {
            keep_cursor(&app.db, account.id, &first).await?;
            after = Some(first);
        } else {
            newest.get_or_insert(first);
            before = Some(last);
            if found.last().is_none_or(|n| !wanted(&n)) {
                break;
            }
        }
        // A short page is the last one.
        if found.len() < PAGE {
            break;
        }
    }
    if whole && (newest.is_some() || first_read) {
        keep_cursor(&app.db, account.id, &newest.unwrap_or_default()).await?;
    }
    if let Err(e) = answered(app, account, (host, me, &token)).await? {
        failed(app, account, &e).await?;
        return Ok(new);
    }
    // A failure costs the caption, not the reply.
    if let Err(e) = captions(app, account, (host, &token)).await {
        tracing::warn!(error = %e, account = %account.id, "mastodon post captions not read");
    }
    Ok(new)
}

/// Replies and messages the account wrote on Mastodon itself answer what they are under. Asked for only while
/// an item of the last `inbox::ANSWERED_DAYS` days waits for an answer.
async fn answered(
    app: &AppState,
    account: &SocialAccount,
    (host, me, token): (&str, &str, &str),
) -> Result<Result<(), InboxError>, DbErr> {
    let stmt = sql(
        "SELECT EXISTS (SELECT 1 FROM inbox_items WHERE social_account_id = $1 \
         AND (kind IN ('comment', 'mention') OR (kind = 'dm' AND state = 'open')) \
         AND replied_at IS NULL AND received_at > now() - make_interval(days => $2)) AS waits",
        vec![account.id.into(), inbox::ANSWERED_DAYS.into()],
    );
    let waits: bool = match app.db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "waits")?,
        None => false,
    };
    if !waits {
        return Ok(Ok(()));
    }
    let own = match app.connectors.mastodon.statuses(host, token, me).await {
        Ok(own) => own,
        Err(e) => return Ok(Err(inbox_error(e))),
    };
    // Oldest first, so a message is answered by the first one written after it.
    for status in own.iter().rev() {
        if private(status) {
            if let Some(sent) = message_to(host, me, status) {
                inbox::sent_elsewhere(&app.db, account.id, &sent).await?;
            }
        } else if let Some(reply) = fresh(host, status, "comment").filter(|f| f.parent.is_some()) {
            inbox::answered_elsewhere(&app.db, account.id, &reply).await?;
        }
    }
    Ok(Ok(()))
}

/// Reads the text of the posts the account's replies sit under, once each (`inbox_posts`).
async fn captions(
    app: &AppState,
    account: &SocialAccount,
    (host, token): (&str, &str),
) -> Result<(), DbErr> {
    for post in inbox::captions_due(&app.db, account.id, false).await? {
        let read = app.connectors.mastodon.read_status(host, token, &post);
        match read.await.map_err(inbox_error) {
            Ok(Some(s)) => {
                let caption = inbox::Caption {
                    text: words(&s),
                    media_url: https(&s["media_attachments"][0], "preview_url"),
                    url: https(&s, "url"),
                    posted_at: time(&s["created_at"]),
                };
                inbox::keep_caption(&app.db, account.id, &post, &caption).await?;
            }
            Ok(None) => {
                inbox::caption_failed(&app.db, account.id, &post, "post_unavailable").await?;
            }
            Err(InboxError::MastodonReconnect | InboxError::RateLimited) => return Ok(()),
            Err(e) => inbox::caption_failed(&app.db, account.id, &post, e.code()).await?,
        }
    }
    Ok(())
}

/// One tick: rounds of due accounts, oldest read first, until none is due or `TICK_BUDGET` is
/// spent. A round claims its accounts by stamping them, so a second instance skips them and a
/// crash costs one interval.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    app.within(async {
        let deadline = Instant::now() + TICK_BUDGET;
        while round(app).await? == READ_CHUNK as usize && Instant::now() < deadline {}
        Ok(())
    })
    .await
}

async fn round(app: &AppState) -> Result<usize, DbErr> {
    let claim = sql(
        "WITH due AS (SELECT id FROM social_accounts WHERE provider = 'mastodon' \
         AND (mastodon_synced_at IS NULL \
           OR mastodon_synced_at < now() - make_interval(secs => $1)) \
         AND (inbox_error_at IS NULL OR inbox_error_at < now() - make_interval(mins => $2)) \
         AND (inbox_retry_at IS NULL OR inbox_retry_at < now()) \
         AND COALESCE(meta->>'reconnect', 'false') <> 'true' \
         AND COALESCE(meta->>'replies_denied', 'false') <> 'true' \
         ORDER BY mastodon_synced_at NULLS FIRST LIMIT $3 FOR UPDATE SKIP LOCKED) \
         UPDATE social_accounts a SET mastodon_synced_at = now() \
         FROM due WHERE a.id = due.id RETURNING a.id",
        vec![
            f64::from(EVERY_MINUTES * 60 - TICK_SLACK_SECONDS).into(),
            PAUSE_MINUTES.into(),
            READ_CHUNK.into(),
        ],
    );
    let rows = app.db.query_all_raw(claim).await?;
    let claimed = rows.len();
    let mut reads = Vec::new();
    for row in rows {
        let id: Uuid = row.try_get("", "id")?;
        let app = app.clone();
        reads.push(crate::http::task::spawn(async move {
            let Ok(_slot) = SLOTS.acquire().await else {
                return;
            };
            let done = match SocialAccount::find(id).await.map_err(crate::models::db_err) {
                Ok(Some(account)) => read(&app, &account)
                    .await
                    .map(|items| hand_on(&app, &account, items)),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            if let Err(e) = done {
                tracing::error!(error = %e, account = %id, "mastodon read failed");
            }
        }));
    }
    for r in reads {
        let _ = r.await;
    }
    Ok(claimed)
}

/// Whether `text` already names `acct` (`ann`, or `ann@other.example`), who `host` knows.
fn names(text: &str, acct: &str, host: &str) -> bool {
    let full = if acct.contains('@') {
        acct.to_owned()
    } else {
        format!("{acct}@{host}")
    };
    text.split_whitespace().any(|w| {
        let Some(w) = w.strip_prefix('@') else {
            return false;
        };
        let w = w.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_');
        w.eq_ignore_ascii_case(acct) || w.eq_ignore_ascii_case(&full)
    })
}

/// A reply under `item` as `account`; the id of the reply. It is as visible as the status it
/// answers (a `dm` is always answered in private) and starts with its author's handle, as Mastodon's own apps do: without the
/// mention its author would not be told. The status is read first, so one that is gone is told
/// before anything is sent.
pub async fn send(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    text: &str,
) -> Result<String, InboxError> {
    if !matches!(item.kind.as_str(), "comment" | "mention" | "dm") {
        return Err(InboxError::Invalid("not_repliable"));
    }
    let (Some(token), Some((host, _))) = (inbox::secret(app, account), place(account)) else {
        return Err(InboxError::MastodonReconnect);
    };
    let m = &app.connectors.mastodon;
    let status = m
        .read_status(host, &token, &item.remote_id)
        .await
        .map_err(inbox_error)?
        .ok_or(InboxError::Invalid("mastodon_post_gone"))?;
    let (Some(acct), Some(visibility)) = (
        self::text(&status["account"], "acct"),
        self::text(&status, "visibility"),
    ) else {
        return Err(InboxError::Mastodon(
            "The server did not say who wrote this post.".into(),
        ));
    };
    let visibility = if item.kind == "dm" {
        "direct".to_owned()
    } else {
        visibility
    };
    let words = if names(text, &acct, host) {
        text.to_owned()
    } else {
        format!("@{acct} {text}")
    };
    if mastodon_length(&words) as u64 > Limits::from_meta(&account.meta).max_characters {
        return Err(InboxError::Invalid("too_long"));
    }
    // The same words under the same item are one reply to the server, so trying again after an
    // answer that never came cannot post them twice.
    let key = Uuid::new_v5(&item.id, words.as_bytes()).to_string();
    let to = (item.remote_id.as_str(), visibility.as_str());
    m.reply(host, &token, to, &words, &key)
        .await
        .map_err(|e| match e {
            PostError::Failed(why) if !why.contains(UNSENT) => {
                InboxError::MastodonUnsure(crate::services::connectors::without_doubt(&why))
            }
            e => inbox_error(e),
        })
}

/// The posts above `item`, oldest first, at most `CONTEXT_LEVELS`; `true` when the chain was cut.
/// Private ones are left out.
pub async fn above(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
) -> Result<(Vec<Above>, bool), InboxError> {
    let (Some(token), Some((host, _))) = (inbox::secret(app, account), place(account)) else {
        return Err(InboxError::MastodonReconnect);
    };
    let found = app
        .connectors
        .mastodon
        .ancestors(host, &token, &item.remote_id)
        .await
        .map_err(inbox_error)?
        .ok_or(InboxError::Invalid("mastodon_post_gone"))?;
    let public: Vec<Fresh> = found
        .iter()
        .filter(|s| !private(s))
        .filter_map(|s| fresh(host, s, "comment"))
        .collect();
    let skip = public.len().saturating_sub(CONTEXT_LEVELS);
    let posts = public.into_iter().skip(skip).map(|f| Above {
        id: f.remote_id,
        author: f.author,
        text: f.text,
        at: f.at,
        permalink: f.permalink,
        attachments: f.attachments,
    });
    Ok((posts.collect(), skip > 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn notice(visibility: &str, author: &str, to: Option<&str>) -> Value {
        json!({"id": "9", "type": "mention", "created_at": "2026-12-20T10:00:00.000Z",
            "status": {"id": "501", "created_at": "2026-12-20T10:00:00.000Z",
                "visibility": visibility, "content": "<p>Hi</p>", "spoiler_text": "",
                "url": "https://m.example/@bob/501",
                "in_reply_to_id": to.map(|_| "400"), "in_reply_to_account_id": to,
                "account": {"id": author, "acct": "bob@far.example", "display_name": "Bob"}}})
    }

    #[test]
    fn a_status_reads_as_text_with_its_lines_links_and_warning() {
        let html = "<p>Hi <span class=\"h-card\"><a href=\"https://m.example/@us\">@<span>us\
            </span></a></span> &amp; all</p><p>one<br />two <a href=\"https://a.example/long\">\
            <span class=\"invisible\">https://</span><span class=\"ellipsis\">a.example/lo</span>\
            <span class=\"invisible\">ng</span></a></p>";
        assert_eq!(
            plain(html),
            "Hi @us & all\n\none\ntwo https://a.example/long"
        );
        // An escaped tag is what the person typed.
        assert_eq!(plain("<p>&lt;b&gt; &amp;lt;</p>"), "<b> &lt;");
        assert_eq!(plain("cut <a href"), "cut");
        let warned = json!({"content": "<p>end</p>", "spoiler_text": "Film spoiler"});
        assert_eq!(words(&warned), "Film spoiler\n\nend");
    }

    #[test]
    fn a_reply_to_us_is_a_comment_a_tag_a_mention_and_a_private_one_a_message() {
        let kind = |n: &Value| item_of("m.example", "109", n).map(|f| f.kind);
        assert_eq!(kind(&notice("public", "7", Some("109"))), Some("comment"));
        assert_eq!(kind(&notice("unlisted", "7", Some("8"))), Some("mention"));
        assert_eq!(kind(&notice("private", "7", None)), Some("mention"));
        assert_eq!(kind(&notice("direct", "7", Some("109"))), Some("dm"));
        assert_eq!(kind(&notice("direct", "109", Some("7"))), None);
        assert_eq!(kind(&notice("public", "109", Some("109"))), None);
        let mut follow = notice("public", "7", None);
        follow["type"] = "follow".into();
        assert_eq!(kind(&follow), None);

        let f = item_of("m.example", "109", &notice("public", "7", Some("109"))).unwrap();
        assert_eq!(f.author.did, "7@m.example");
        assert_eq!(f.author.handle.as_deref(), Some("bob@far.example"));
        assert_eq!(f.root.0.as_deref(), Some("400"));
    }

    #[test]
    fn of_what_the_server_filtered_only_a_private_mention_is_read() {
        let mut stranger = notice("direct", "7", None);
        stranger["filtered"] = true.into();
        let f = item_of("m.example", "109", &stranger).unwrap();
        assert_eq!((f.kind, f.convo_id.as_deref()), ("dm", Some("7@m.example")));
        assert!(f.parent.is_none() && f.root.0.is_none());
        stranger["status"]["account"]["limited"] = true.into();
        assert!(item_of("m.example", "109", &stranger).is_none());
        let mut public = notice("public", "7", Some("109"));
        public["filtered"] = true.into();
        assert!(item_of("m.example", "109", &public).is_none());
    }

    #[test]
    fn a_message_of_ours_goes_to_whom_it_answers_or_the_one_it_names() {
        let to = |answers: Option<&str>, named: &[&str]| {
            let mut status = notice("direct", "109", answers)["status"].clone();
            status["mentions"] = named.iter().map(|id| json!({ "id": id })).collect();
            message_to("m.example", "109", &status).and_then(|f| f.convo_id)
        };
        assert_eq!(to(Some("7"), &["7", "8"]).as_deref(), Some("7@m.example"));
        assert_eq!(to(None, &["8"]).as_deref(), Some("8@m.example"));
        // A second message under our own first one.
        assert_eq!(to(Some("109"), &["8"]).as_deref(), Some("8@m.example"));
        assert_eq!(to(None, &["7", "8"]), None);
        assert_eq!(to(None, &[]), None);
    }

    #[test]
    fn an_author_already_named_is_not_named_again() {
        assert!(names("@bob@far.example hi", "bob@far.example", "m.example"));
        assert!(names("thanks @Ann!", "ann", "m.example"));
        assert!(names("thanks @ann@m.example.", "ann", "m.example"));
        assert!(!names("thanks ann", "ann", "m.example"));
        // Another person of that name, on another server.
        assert!(!names("@bob hi", "bob@far.example", "m.example"));
    }
}
