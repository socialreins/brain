//! LinkedIn comments in the inbox, and a person answering them. Everything here is behind
//! a capability that stays off until LinkedIn has approved the Community Management API for the
//! app and an account was connected with its Page scopes (`capability`):
//! - `LINKEDIN_COMMUNITY_API=true` (`LinkedIn::community_api`) says the approval came;
//! - the account is a Page (`meta.organization`, `urn:li:organization:...`): a member's comments
//!   cannot be read by an app at all, only the Page's (`r_member_social_feed` is closed);
//! - the token carries `r_organization_social_feed` and `w_organization_social_feed`
//!   (`meta.scopes`, what LinkedIn said it granted).
//!
//! Without all three the account shows `needs_approval`, `personal_profile` or `needs_scope`, no
//! LinkedIn call is made. Pages connect through an app of their own (`linkedin::App::Pages`),
//! which is off until the same approval.
//!
//! LinkedIn's terms (read 2026-12-24) set what may happen to a member's comment, and the code
//! keeps to them for every `linkedin` item:
//! - no automation runs on it (`automations_of`, `automations::run`): the API terms forbid
//!   automated posting, so a person writes and sends each reply;
//! - its text is kept `KEEP_HOURS` and then deleted (`purge`). It is never in `inbox_items.text`,
//!   only in `inbox_texts` (`keep_text`), which the database backup leaves out, and `fill` puts it
//!   on the items a person is shown. The item stays, with the member's id and the link, which may
//!   be kept: deleting it would let the next read store it again;
//! - it is copied nowhere: no contact, AI call or example, testimonial, account export, mail or
//!   chat message, or archive of a disconnected account.
//!
//! LinkedIn pushes nothing on the Development tier, so a ready Page is polled: the comments of its
//! newest posts (`POSTS`, published through SocialReins in the last `POST_DAYS` days), one call
//! each, every `POLL_MINUTES`, and the replies under at most `THREADS` comments that have new ones,
//! one call each. The Development tier allows 100 calls a day for a member and 500
//! for the app, so a Page reads at most `READ_CALLS` a day and writes (replies, likes) up to
//! `DAILY_CALLS`, counted in `meta.linkedin_inbox`. A failed round waits for the next interval and
//! is never retried.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use chrono::DateTime;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

use crate::{
    models::{InboxItem, SocialAccount},
    state::AppState,
};

use crate::services::connectors::{
    bluesky::{Author, InboxError, PostError},
    linkedin::{post_url, Comment},
};

use crate::services::inbox::{self, Fresh};

/// Scopes a Page connection must hold, both from the Community Management API.
pub const PAGE_SCOPES: [&str; 2] = ["r_organization_social_feed", "w_organization_social_feed"];
pub const POLL_MINUTES: i64 = 180;
const POSTS: i64 = 5;
const POST_DAYS: i64 = 14;
/// Comments whose replies one round reads: with `POSTS` this is 80 calls a day, `READ_CALLS`.
const THREADS: usize = 5;
/// Calls a Page may spend a day reading, and reading plus writing (LinkedIn's per-member limit on
/// the Development tier is 100).
pub const READ_CALLS: i64 = 80;
pub const DAILY_CALLS: i64 = 100;
/// Hours a member's comment keeps its text. LinkedIn allows 48; the purge runs once an hour, and
/// the rest is room for a round that fails or a server that is briefly down.
pub const KEEP_HOURS: i64 = 46;
/// When this process last ran `purge`.
static PURGED: Mutex<Option<Instant>> = Mutex::new(None);

/// What a LinkedIn account can do with comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    /// LinkedIn has not approved the Community Management API for this app (or the server does
    /// not say it did).
    NeedsApproval,
    /// A personal profile: LinkedIn lets no app read comments on a member's posts.
    PersonalProfile,
    /// A Page connected without the comment scopes: connect it again.
    NeedsScope,
    Ready,
    /// Comments can be read and answered by a person; an automation may not (`automations_of`).
    NoAutomations,
}

impl Capability {
    pub fn code(self) -> &'static str {
        match self {
            Self::NeedsApproval => "linkedin_needs_approval",
            Self::PersonalProfile => "linkedin_personal_profile",
            Self::NeedsScope => "linkedin_needs_scope",
            Self::Ready => "ready",
            Self::NoAutomations => "linkedin_no_automations",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::NeedsApproval => {
                "Comments on LinkedIn need LinkedIn's approval of the \
                 Community Management API for this app. Until it is granted, LinkedIn accounts \
                 publish only."
            }
            Self::PersonalProfile => {
                "LinkedIn lets apps read comments on a Page's posts, not on a personal \
                 profile's. Connect the Page to answer them here."
            }
            Self::NeedsScope => {
                "This Page was connected without the comment permissions. Connect it again and \
                 accept them."
            }
            Self::Ready => "",
            Self::NoAutomations => {
                "LinkedIn does not let apps answer comments automatically. Answer them yourself \
                 in the inbox."
            }
        }
    }
}

/// The Page an account is, when it is one.
pub fn organization(meta: &serde_json::Value) -> Option<&str> {
    meta["organization"]
        .as_str()
        .filter(|o| o.starts_with("urn:li:organization:") && o.len() > 20)
}

pub fn capability(app: &AppState, account: &SocialAccount) -> Capability {
    capability_of(app.connectors.linkedin.community_api(), &account.meta)
}

/// `capability` from the server's approval flag and an account's `meta`.
pub fn capability_of(approved: bool, meta: &serde_json::Value) -> Capability {
    if !approved {
        return Capability::NeedsApproval;
    }
    if organization(meta).is_none() {
        return Capability::PersonalProfile;
    }
    let granted = |s: &str| {
        meta["scopes"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(s)))
    };
    match PAGE_SCOPES.iter().all(|s| granted(s)) {
        true => Capability::Ready,
        false => Capability::NeedsScope,
    }
}

/// What keeps automations off an account: what keeps its comments unread, else LinkedIn's terms.
/// Never `Ready`.
pub fn automations_of(approved: bool, meta: &serde_json::Value) -> Capability {
    match capability_of(approved, meta) {
        Capability::Ready => Capability::NoAutomations,
        c => c,
    }
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Counts one call against the Page's day (the database's), unless `cap` calls were spent.
async fn reserve(db: &impl ConnectionTrait, id: Uuid, cap: i64) -> Result<bool, DbErr> {
    let hit = db
        .query_all_raw(sql(
            "UPDATE social_accounts SET meta = meta || jsonb_build_object('linkedin_inbox', \
               COALESCE(meta->'linkedin_inbox', '{}'::jsonb) || jsonb_build_object('day', \
               (now() AT TIME ZONE 'UTC')::date::text, 'calls', CASE WHEN meta->'linkedin_inbox'->>'day' = \
               (now() AT TIME ZONE 'UTC')::date::text THEN COALESCE((meta->'linkedin_inbox'->>'calls')::int, 0) + 1 \
               ELSE 1 END)) \
             WHERE id = $1 AND (COALESCE(meta->'linkedin_inbox'->>'day', '') <> (now() AT TIME ZONE 'UTC')::date::text \
               OR COALESCE((meta->'linkedin_inbox'->>'calls')::int, 0) < $2) RETURNING id",
            vec![id.into(), cap.into()],
        ))
        .await?;
    Ok(!hit.is_empty())
}

fn refused(e: PostError) -> InboxError {
    match e {
        PostError::Reconnect | PostError::Denied => InboxError::LinkedInReconnect,
        PostError::Failed(why) => InboxError::LinkedIn(why),
    }
}

/// What a write needs: a ready Page, its token and a call left today. The Page's urn and token.
async fn writable(app: &AppState, account: &SocialAccount) -> Result<(String, String), InboxError> {
    match capability(app, account) {
        Capability::Ready => {}
        c => return Err(InboxError::Invalid(c.code())),
    }
    let (Some(org), Some(token)) = (organization(&account.meta), inbox::secret(app, account))
    else {
        return Err(InboxError::LinkedInReconnect);
    };
    match reserve(&app.db, account.id, DAILY_CALLS).await {
        Ok(true) => Ok((org.to_owned(), token)),
        Ok(false) => Err(InboxError::Invalid("linkedin_call_budget")),
        Err(e) => {
            tracing::error!(error = %e, "linkedin call budget failed");
            Err(InboxError::LinkedIn(
                "This could not be sent. Try again.".into(),
            ))
        }
    }
}

/// Answers a comment as the Page, once (`w_organization_social_feed`). The id of what went out.
pub async fn send(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    text: &str,
) -> Result<String, InboxError> {
    let Some(post) = item
        .root_remote_id
        .as_deref()
        .filter(|_| item.kind == "comment")
    else {
        return Err(InboxError::Invalid("not_repliable"));
    };
    let (org, token) = writable(app, account).await?;
    // LinkedIn shows one level of replies: a reply is answered under the comment it belongs to.
    let under = item
        .parent_remote_id
        .as_deref()
        .filter(|p| p.starts_with("urn:li:comment:"))
        .unwrap_or(&item.remote_id);
    let parent = (org.as_str(), post, under);
    app.connectors
        .linkedin
        .reply(&token, parent, text)
        .await
        .map_err(|e| match e {
            PostError::Failed(why) if crate::services::connectors::reply_in_doubt(&why) => {
                InboxError::Unsure(crate::services::connectors::without_doubt(&why))
            }
            e => refused(e),
        })
}

/// Likes a comment as the Page, once.
pub async fn like(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
) -> Result<(), InboxError> {
    if item.kind != "comment" {
        return Err(InboxError::Invalid("not_supported"));
    }
    let (org, token) = writable(app, account).await?;
    app.connectors
        .linkedin
        .like_comment(&token, &org, &item.remote_id)
        .await
        .map_err(refused)
}

/// What a person may do to a comment besides answering it.
pub fn moderations(item: &InboxItem) -> Vec<&'static str> {
    if item.platform != "linkedin" || item.kind != "comment" {
        return Vec::new();
    }
    vec![if item.moderation["liked"].as_bool() == Some(true) {
        "unlike"
    } else {
        "like"
    }]
}

/// A person's like of a comment as the Page, or the like taken back, kept on the item.
pub async fn set_like(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    on: bool,
) -> Result<Result<(), InboxError>, DbErr> {
    let done = if on {
        like(app, account, item).await
    } else {
        unlike(app, account, item).await
    };
    if let Err(e) = done {
        return Ok(Err(e));
    }
    app.db
        .execute_raw(sql(
            "UPDATE inbox_items SET moderation = moderation || $2::jsonb WHERE id = $1",
            vec![item.id.into(), serde_json::json!({ "liked": on }).into()],
        ))
        .await?;
    Ok(Ok(()))
}

/// Takes the Page's like of a comment back, once.
async fn unlike(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
) -> Result<(), InboxError> {
    if item.kind != "comment" {
        return Err(InboxError::Invalid("not_supported"));
    }
    let (org, token) = writable(app, account).await?;
    app.connectors
        .linkedin
        .unlike_comment(&token, &org, &item.remote_id)
        .await
        .map_err(refused)
}

fn fresh_of(post: &str, c: &Comment) -> Option<Fresh> {
    let who = c.actor.rsplit(':').next().filter(|w| !w.is_empty())?;
    Some(Fresh {
        kind: "comment",
        remote_id: c.urn.clone(),
        remote_cid: None,
        parent: Some(c.parent.clone().unwrap_or_else(|| post.to_owned())),
        root: (Some(post.to_owned()), None),
        convo_id: None,
        author: Author {
            did: who.to_owned(),
            handle: None,
            display_name: None,
            avatar: None,
        },
        text: c.text.clone(),
        at: DateTime::from_timestamp_millis(c.at_ms)?.fixed_offset(),
        permalink: Some(post_url(post)),
        story: None,
        button_payload: None,
        attachments: Vec::new(),
    })
}

/// Keeps what a read of `post` found: the Page's own comments, written on LinkedIn, answer the
/// comment they are under, and the others are stored.
async fn keep(
    app: &AppState,
    account: &SocialAccount,
    (post, own): (&str, &str),
    comments: &[Comment],
) -> Result<(), DbErr> {
    for c in comments.iter().filter(|c| c.actor == own) {
        if let Some(f) = fresh_of(post, c) {
            inbox::answered_elsewhere(&app.db, account.id, &f).await?;
        }
    }
    for c in comments.iter().filter(|c| c.actor != own) {
        let Some(mut f) = fresh_of(post, c) else {
            continue;
        };
        let (words, remote) = (std::mem::take(&mut f.text), f.remote_id.clone());
        // Stored as already automated, so the sweep never takes it.
        inbox::store_with(&app.db, account, f, (false, true), app.billing.on()).await?;
        keep_text(&app.db, account.id, &remote, &words).await?;
    }
    Ok(())
}

/// Whether LinkedIn counts more replies under a comment than the inbox holds, ours included.
async fn has_new_replies(
    db: &impl ConnectionTrait,
    account: Uuid,
    c: &Comment,
) -> Result<bool, DbErr> {
    if c.replies <= 0 {
        return Ok(false);
    }
    let row = db
        .query_one_raw(sql(
            "SELECT (SELECT count(*) FROM inbox_items WHERE social_account_id = $1 \
               AND parent_remote_id = $2) + (SELECT count(*) FROM inbox_replies r \
               JOIN inbox_items i ON i.id = r.inbox_item_id WHERE i.social_account_id = $1 \
               AND (i.remote_id = $2 OR i.parent_remote_id = $2)) AS n",
            vec![account.into(), c.urn.clone().into()],
        ))
        .await?;
    let held: i64 = row.map_or(Ok(0), |r| r.try_get("", "n"))?;
    Ok(c.replies > held)
}

/// Reads the comments of one Page's newest posts, and the replies under them.
async fn poll(app: &AppState, id: Uuid) -> Result<(), DbErr> {
    let Some(account) = SocialAccount::find(id)
        .await
        .map_err(crate::models::db_err)?
    else {
        return Ok(());
    };
    let (Capability::Ready, Some(own), Some(token)) = (
        capability(app, &account),
        organization(&account.meta).map(str::to_owned),
        inbox::secret(app, &account),
    ) else {
        return Ok(());
    };
    let posts: Vec<String> = app
        .db
        .query_all_raw(sql(
            "SELECT remote_id FROM post_targets WHERE social_account_id = $1 \
             AND status = 'published' AND remote_id LIKE 'urn:li:%' \
             AND published_at > now() - make_interval(days => $2) \
             ORDER BY published_at DESC LIMIT $3",
            vec![id.into(), (POST_DAYS as i32).into(), POSTS.into()],
        ))
        .await?
        .iter()
        .filter_map(|r| r.try_get("", "remote_id").ok())
        .collect();
    let mut threads = THREADS;
    for post in &posts {
        if !reserve(&app.db, id, READ_CALLS).await? {
            return Ok(());
        }
        let comments = match app.connectors.linkedin.comments(&token, post).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(account = %id, "linkedin comments read failed");
                // A dead token ends the round; a post that cannot be read (deleted, refused) does not
                // stop the others.
                if matches!(e, PostError::Reconnect) {
                    crate::jobs::expiry::flag_reconnect(&app.db, id).await;
                    return Ok(());
                }
                continue;
            }
        };
        keep(app, &account, (post, &own), &comments).await?;
        // LinkedIn lists the replies to a comment only when asked by the comment's own URN.
        for c in &comments {
            if threads == 0 || !has_new_replies(&app.db, id, c).await? {
                continue;
            }
            threads -= 1;
            if !reserve(&app.db, id, READ_CALLS).await? {
                return Ok(());
            }
            let mut replies = match app.connectors.linkedin.comments(&token, &c.urn).await {
                Ok(r) => r,
                Err(_) => {
                    tracing::warn!(account = %id, "linkedin replies read failed");
                    continue;
                }
            };
            for r in &mut replies {
                r.parent.get_or_insert_with(|| c.urn.clone());
            }
            keep(app, &account, (post, &own), &replies).await?;
        }
    }
    // The text of the posts these comments sit under, once each. A failure costs the caption, not
    // the comment.
    if let Err(e) = captions(app, &account).await {
        tracing::warn!(error = %e, account = %id, "linkedin post captions not read");
    }
    Ok(())
}

/// Reads the text of the posts the Page's comments sit under, once each (`inbox_posts`), by the
/// post urn a comment carries. Comments here are on the Page's own posts, whose text `posts` holds
/// already, so this only runs for a post that is not ours (a comment read on an older post whose
/// target was removed): LinkedIn gives no picture here, so there is nothing to read for ours. At most `inbox::CAPTIONS_A_ROUND` posts a pass; a failed read is recorded
/// and tried again later.
pub async fn captions(app: &AppState, account: &SocialAccount) -> Result<usize, DbErr> {
    let Some(token) = inbox::secret(app, account) else {
        return Ok(0);
    };
    let posts = inbox::captions_due(&app.db, account.id, false).await?;
    let mut read = 0;
    for post in posts {
        // A call is a call: the day's budget bounds the read like any other.
        if !reserve(&app.db, account.id, READ_CALLS).await? {
            break;
        }
        match app.connectors.linkedin.post(&token, &post).await {
            Ok(text) => {
                let caption = inbox::Caption {
                    text,
                    media_url: None,
                    url: Some(post_url(&post)),
                    posted_at: None,
                };
                inbox::keep_caption(&app.db, account.id, &post, &caption).await?;
                read += 1;
            }
            Err(PostError::Reconnect) => break,
            Err(e) => {
                let why = match e {
                    PostError::Failed(why) => why,
                    _ => "refused".to_owned(),
                };
                tracing::warn!(account = %account.id, post = %post, "post caption read failed");
                inbox::caption_failed(&app.db, account.id, &post, &why).await?;
            }
        }
    }
    Ok(read)
}

/// Keeps a comment's words for the hours they may be kept, counted from when its item was stored.
/// Run at every read of the comment: it adds what a failed round left out, and nothing once the
/// hours are over.
async fn keep_text(
    db: &impl ConnectionTrait,
    account: Uuid,
    remote: &str,
    words: &str,
) -> Result<(), DbErr> {
    if words.is_empty() {
        return Ok(());
    }
    db.execute_raw(sql(
        "INSERT INTO inbox_texts (item_id, text, created_at) SELECT id, $3, created_at \
         FROM inbox_items WHERE social_account_id = $1 AND remote_id = $2 \
         AND created_at > now() - make_interval(hours => $4) ON CONFLICT (item_id) DO NOTHING",
        vec![
            account.into(),
            remote.into(),
            inbox::clip(words).into(),
            (KEEP_HOURS as i32).into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Puts the words still kept on the LinkedIn items of `items`, to show them to a person. Not for
/// anything that stores or sends an item's text.
pub async fn fill(db: &impl ConnectionTrait, items: &mut [InboxItem]) -> Result<(), DbErr> {
    let ids: Vec<Uuid> = items
        .iter()
        .filter(|i| i.platform == "linkedin")
        .map(|i| i.id)
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let rows = db
        .query_all_raw(sql(
            "SELECT item_id, text FROM inbox_texts WHERE item_id = ANY($1)",
            vec![ids.into()],
        ))
        .await?;
    let mut words = HashMap::new();
    for r in &rows {
        words.insert(
            r.try_get::<Uuid>("", "item_id")?,
            r.try_get::<String>("", "text")?,
        );
    }
    for item in items {
        if let Some(text) = words.remove(&item.id) {
            item.text = text;
        }
    }
    Ok(())
}

/// Deletes the words of members' comments stored more than `KEEP_HOURS` ago. How many.
pub async fn purge(db: &impl ConnectionTrait) -> Result<u64, DbErr> {
    let done = db
        .execute_raw(sql(
            "DELETE FROM inbox_texts WHERE created_at < now() - make_interval(hours => $1)",
            vec![(KEEP_HOURS as i32).into()],
        ))
        .await?;
    Ok(done.rows_affected())
}

/// `purge`, at most once an hour; a failed one is tried again next round. It does not ask for the
/// capability: what was stored has to go when that is switched off too.
pub async fn purge_due(app: &AppState) -> Result<(), DbErr> {
    let ran = |t: &Mutex<Option<Instant>>| *t.lock().unwrap_or_else(|e| e.into_inner());
    if ran(&PURGED).is_some_and(|t| t.elapsed() < Duration::from_secs(3600)) {
        return Ok(());
    }
    let gone = purge(&app.db).await?;
    *PURGED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    if gone > 0 {
        tracing::info!(gone, "linkedin comment texts past their hours deleted");
    }
    Ok(())
}

/// Reads the Pages that are due. Does nothing until the capability is on.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    app.within(tick_in_scope(app)).await
}

async fn tick_in_scope(app: &AppState) -> Result<(), DbErr> {
    if !app.connectors.linkedin.community_api() {
        return Ok(());
    }
    let claimed = app
        .db
        .query_all_raw(sql(
            "UPDATE social_accounts SET meta = meta || jsonb_build_object('linkedin_inbox', \
               COALESCE(meta->'linkedin_inbox', '{}'::jsonb) || jsonb_build_object('next_at', \
               to_char((now() + make_interval(mins => $1)) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'))) \
             WHERE id IN (SELECT id FROM social_accounts WHERE provider = 'linkedin' \
               AND meta->>'organization' LIKE 'urn:li:organization:%' \
               AND COALESCE(meta->>'reconnect', 'false') <> 'true' \
               AND COALESCE((meta->'linkedin_inbox'->>'next_at')::timestamptz, 'epoch') <= now() \
               ORDER BY id LIMIT 20 FOR UPDATE SKIP LOCKED) RETURNING id",
            vec![(POLL_MINUTES as i32).into()],
        ))
        .await?;
    let reads: Vec<_> = claimed
        .iter()
        .filter_map(|r| r.try_get::<Uuid>("", "id").ok())
        .map(|id| {
            let app = app.clone();
            crate::http::task::spawn(async move {
                if let Err(e) = poll(&app, id).await {
                    tracing::error!(error = %e, account = %id, "linkedin inbox poll failed");
                }
            })
        })
        .collect();
    for read in reads {
        let _ = read.await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_page_urn_counts() {
        let page = |o: &str| serde_json::json!({ "organization": o });
        assert!(organization(&page("urn:li:organization:123")).is_some());
        assert!(organization(&page("urn:li:person:123")).is_none());
        assert!(organization(&page("urn:li:organization:")).is_none());
        assert!(organization(&serde_json::json!({})).is_none());
    }
}
