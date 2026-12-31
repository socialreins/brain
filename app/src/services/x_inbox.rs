//! X in the inbox: mentions and replies to the account's posts, and (when asked for) direct
//! messages, polled into `inbox_items` like Bluesky's, so filters, inboxes, contacts and
//! automations work on them unchanged. Replies and DMs go out through `inbox::send`, once.
//!
//! Reading X costs money (pay-per-use credits, billed per post, user or DM event returned), so
//! everything is opt-in per account (`x_inbox.enabled`, off by default) and spending is held to
//! what the team set:
//! - the poll is slow (`poll_minutes`, 60 by default, at least 15) and asks X only for what is
//!   new: mentions after `mentions_since_id`, so a quiet account's poll returns, and costs,
//!   nothing; DMs have no such cursor, so one event is asked for first, and more only when it is
//!   new;
//! - each account has a monthly budget (`budget_micros`, $2 by default); what X returned is
//!   counted against it and polling stops, `paused_reason = budget`, when it is used up, until the
//!   month turns or the budget is raised. A read X got whose answer never came may be billed too:
//!   it counts for the most it could cost, once a day (`unread_cost`), and is asked for again;
//! - when X says the app is out of credits, or its usage cap is reached, polling stops
//!   (`credits`, `usage_capped`) until a person resumes it. No refusal is ever retried in a loop:
//!   a failed round waits for the next interval, and five in a row pause it (`errors`).
//!
//! With `BILLING_ENABLED` the team pays in its `x` credits too: 1 per reply, DM or action, and 1
//! for every `READS_PER_CREDIT` items read. Amounts here are millionths of a US dollar.
//!
//! X has no slow pass over older posts, unlike Threads, Instagram, Facebook and YouTube: the
//! mentions timeline is the only read already paid for, it goes forward from `mentions_since_id`,
//! and the replies under an older post of the account need `search/recent` or a conversation call
//! of their own, a paid read per post. A reply written under an old post is seen only when it also
//! @s the account, which the mentions read then brings in.
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

use crate::database::{ConnectionTrait, DbBackend, DbErr, QueryResult, Statement, Value};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{
    models::{InboxItem, SocialAccount},
    state::AppState,
};

use crate::services::automations;

use crate::services::billing;

use crate::services::connectors::{
    bluesky::{Author, InboxError, PostError},
    x::{
        inbox::{
            ApiError, DmEvent, DmTo, Granted, Mention, Mentions, DM_READ_MICROS, POST_READ_MICROS,
            USER_READ_MICROS,
        },
        status_url,
    },
};

use crate::services::inbox::{self, Fresh, Via};

pub const DEFAULT_POLL_MINUTES: i32 = 60;
pub const MIN_POLL_MINUTES: i32 = 15;
pub const MAX_POLL_MINUTES: i32 = 1440;
/// $2 a month for each account unless the team sets another.
pub const DEFAULT_BUDGET_MICROS: i64 = 2_000_000;
pub const MIN_BUDGET_MICROS: i64 = 100_000;
pub const MAX_BUDGET_MICROS: i64 = 100_000_000;
/// With billing on: items read for one `x` credit (a credit is $0.05, three items at most
/// $0.06 with their users, and a user is billed once a day).
pub const READS_PER_CREDIT: i32 = 3;
/// A first read (or one after a long pause) goes back at most this far, and takes at most
/// `FIRST_ITEMS`. DMs are asked for `DM_PAGE` at a time (each costs a DM event and its sender).
const FIRST_DAYS: i64 = 7;
const FIRST_ITEMS: u32 = 20;
const DM_PAGE: i64 = 10;
/// An item older than this when it is first read is history: no automation answers it.
const AUTOMATE_WITHIN_HOURS: i64 = 24;
/// Pages one read of one kind may take.
const MAX_PAGES: usize = 6;
/// Failed rounds in a row that pause the account.
const MAX_ERRORS: i32 = 5;
/// A pause for errors (`paused_reason = errors`) ends by itself this many hours after it began: a
/// provider outage must not leave the inbox, and the automations on it, off until a click. The
/// next read then ends the pause again at once if it still fails (`MAX_ERRORS - 1` errors are
/// kept), so an outage costs one read per wait.
const RESUME_HOURS: i32 = 2;
/// Accounts read at once across the process.
static SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(4));

/// One account's row of `x_inbox`.
#[derive(Clone, Debug)]
pub struct Settings {
    pub enabled: bool,
    pub read_dms: bool,
    pub poll_minutes: i32,
    pub budget_micros: i64,
    pub spent_micros: i64,
    pub units_owed: i32,
    pub mentions_since_id: Option<String>,
    pub dm_since_id: Option<String>,
    /// `<newest DM event id>:<UTC day>` of the last probe that was paid for.
    pub dm_probe: Option<String>,
    pub next_poll_at: DateTime<Utc>,
    pub paused_reason: Option<String>,
    pub last_read_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub errors: i32,
}

impl Settings {
    /// What an account that never opted in has.
    pub fn off() -> Self {
        Self {
            enabled: false,
            read_dms: false,
            poll_minutes: DEFAULT_POLL_MINUTES,
            budget_micros: DEFAULT_BUDGET_MICROS,
            spent_micros: 0,
            units_owed: 0,
            mentions_since_id: None,
            dm_since_id: None,
            dm_probe: None,
            next_poll_at: Utc::now(),
            paused_reason: None,
            last_read_at: None,
            last_error: None,
            errors: 0,
        }
    }

    fn from_row(r: &QueryResult) -> Result<Self, DbErr> {
        Ok(Self {
            enabled: r.try_get("", "enabled")?,
            read_dms: r.try_get("", "read_dms")?,
            poll_minutes: r.try_get("", "poll_minutes")?,
            budget_micros: r.try_get("", "budget_micros")?,
            spent_micros: r.try_get("", "spent_micros")?,
            units_owed: r.try_get("", "units_owed")?,
            mentions_since_id: r.try_get("", "mentions_since_id")?,
            dm_since_id: r.try_get("", "dm_since_id")?,
            dm_probe: r.try_get("", "dm_probe")?,
            next_poll_at: r.try_get("", "next_poll_at")?,
            paused_reason: r.try_get("", "paused_reason")?,
            last_read_at: r.try_get("", "last_read_at")?,
            last_error: r.try_get("", "last_error")?,
            errors: r.try_get("", "errors")?,
        })
    }
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The account's settings, with this month's spending (a new month starts at 0 even before the
/// next tick says so), or `None` when it never opted in.
pub async fn load(db: &impl ConnectionTrait, account: Uuid) -> Result<Option<Settings>, DbErr> {
    let row = db
        .query_one_raw(sql(
            "SELECT enabled, read_dms, poll_minutes, budget_micros, \
             CASE WHEN period < (date_trunc('month', now() AT TIME ZONE 'UTC'))::date \
                  THEN 0 ELSE spent_micros END AS spent_micros, \
             units_owed, mentions_since_id, dm_since_id, dm_probe, next_poll_at, \
             CASE WHEN paused_reason = 'budget' AND period < \
                  (date_trunc('month', now() AT TIME ZONE 'UTC'))::date \
                  THEN NULL ELSE paused_reason END AS paused_reason, \
             last_read_at, last_error, errors FROM x_inbox WHERE social_account_id = $1",
            vec![account.into()],
        ))
        .await?;
    row.as_ref().map(Settings::from_row).transpose()
}

/// What a person chose.
pub struct Choice {
    pub enabled: bool,
    pub read_dms: bool,
    pub poll_minutes: i32,
    pub budget_micros: i64,
}

impl Choice {
    /// The error code when a value is out of range.
    pub fn checked(&self) -> Result<(), &'static str> {
        if !(MIN_POLL_MINUTES..=MAX_POLL_MINUTES).contains(&self.poll_minutes) {
            return Err("invalid_poll");
        }
        if !(MIN_BUDGET_MICROS..=MAX_BUDGET_MICROS).contains(&self.budget_micros) {
            return Err("invalid_budget");
        }
        Ok(())
    }
}

/// Saves `c` for the account. Switching on from off (or changing the budget up) clears a pause
/// the old values caused and polls at the next tick; the read cursors are kept, so a switch off
/// and on again never reads the same items twice.
pub async fn save(db: &impl ConnectionTrait, account: Uuid, c: &Choice) -> Result<(), DbErr> {
    db.execute_raw(sql(
        "INSERT INTO x_inbox (social_account_id, enabled, read_dms, poll_minutes, budget_micros) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (social_account_id) DO UPDATE SET \
           next_poll_at = CASE WHEN NOT x_inbox.enabled AND EXCLUDED.enabled THEN now() \
                          ELSE x_inbox.next_poll_at END, \
           errors = CASE WHEN NOT x_inbox.enabled AND EXCLUDED.enabled THEN 0 \
                    ELSE x_inbox.errors END, \
           paused_reason = CASE WHEN x_inbox.paused_reason = 'budget' \
                           AND EXCLUDED.budget_micros > x_inbox.budget_micros THEN NULL \
                           ELSE x_inbox.paused_reason END, \
           enabled = EXCLUDED.enabled, read_dms = EXCLUDED.read_dms, \
           poll_minutes = EXCLUDED.poll_minutes, budget_micros = EXCLUDED.budget_micros, \
           updated_at = now()",
        vec![
            account.into(),
            c.enabled.into(),
            c.read_dms.into(),
            c.poll_minutes.into(),
            c.budget_micros.into(),
        ],
    ))
    .await
    .map(|_| ())
}

/// Lets a paused account poll again, at the next tick. It never reads more than the budget
/// left allows, so resuming cannot overspend.
pub async fn resume(db: &impl ConnectionTrait, account: Uuid) -> Result<(), DbErr> {
    db.execute_raw(sql(
        "UPDATE x_inbox SET paused_reason = NULL, errors = 0, last_error = NULL, \
         next_poll_at = now(), updated_at = now() WHERE social_account_id = $1",
        vec![account.into()],
    ))
    .await
    .map(|_| ())
}

/// What a pause means to a person.
pub fn pause_message(reason: &str, last_error: Option<&str>) -> String {
    match reason {
        "credits" => ApiError::Credits.message(),
        "usage_capped" => ApiError::UsageCap.message(),
        "budget" => "This month's read budget for the account is used up. Reading starts again \
                     on the 1st (UTC), or raise the budget."
            .into(),
        _ => format!(
            "X failed {MAX_ERRORS} times in a row{}. It tries again by itself {RESUME_HOURS} hours after; check the account, then resume.",
            last_error.map(|e| format!(" ({e})")).unwrap_or_default()
        ),
    }
}

/// What reading and replying cost, for the settings page. Dollars.
pub struct Estimate {
    pub per_mention_usd: f64,
    pub per_dm_usd: f64,
    /// What polling costs when nothing new comes: DMs ask for their newest event (and its
    /// sender) once a day at most, mentions ask for nothing new and are free.
    pub idle_month_usd: f64,
    /// This month's spending carried to the month's end, never over the budget.
    pub projected_month_usd: f64,
}

fn usd(micros: i64) -> f64 {
    micros as f64 / 1e6
}

pub fn estimate(s: &Settings, now: DateTime<Utc>) -> Estimate {
    let (year, month) = (now.year(), now.month());
    let first = chrono::NaiveDate::from_ymd_opt(year, month, 1).unwrap_or_default();
    let next = chrono::NaiveDate::from_ymd_opt(year + i32::from(month == 12), month % 12 + 1, 1)
        .unwrap_or_default();
    let days = (next - first).num_days().max(1) as f64;
    let so_far = ((now.date_naive() - first).num_days() as f64 + 1.0).clamp(1.0, days);
    let projected = (s.spent_micros as f64 / so_far * days).min(s.budget_micros as f64);
    Estimate {
        per_mention_usd: usd(POST_READ_MICROS + USER_READ_MICROS),
        per_dm_usd: usd(DM_READ_MICROS + USER_READ_MICROS),
        idle_month_usd: if s.read_dms {
            usd(DM_READ_MICROS + USER_READ_MICROS) * 30.0
        } else {
            0.0
        },
        projected_month_usd: (projected / 1e3).round() / 1e3,
    }
}

/// `a` is a later X id than `b` (both plain digits, no leading zeros).
fn newer(a: &str, b: &str) -> bool {
    (a.len(), a) > (b.len(), b)
}

fn author_of(p: &crate::services::connectors::x::inbox::Person) -> Author {
    Author {
        did: p.id.clone(),
        handle: p.username.clone(),
        display_name: p.name.clone(),
        avatar: p.avatar.clone(),
    }
}

/// A reply to one of the account's posts is a `comment`; any other post that mentions it a
/// `mention`.
fn mention_fresh(account: &SocialAccount, m: &Mention) -> Fresh {
    let ours = m.in_reply_to_user.as_deref() == Some(account.external_id.as_str());
    Fresh {
        kind: if ours { "comment" } else { "mention" },
        remote_id: m.id.clone(),
        remote_cid: None,
        parent: m.replied_to.clone(),
        root: (m.conversation_id.clone(), None),
        convo_id: None,
        author: author_of(&m.author),
        text: m.text.clone(),
        at: m.at,
        permalink: Some(status_url(m.author.username.as_deref(), &m.id)),
        story: None,
        button_payload: None,
        attachments: m.attachments.clone(),
    }
}

fn dm_fresh(e: &DmEvent) -> Fresh {
    Fresh {
        kind: "dm",
        remote_id: e.id.clone(),
        remote_cid: None,
        parent: None,
        root: (None, None),
        convo_id: Some(e.conversation_id.clone()),
        author: author_of(&e.sender),
        text: e.text.clone(),
        at: e.at,
        permalink: None,
        story: None,
        button_payload: None,
        attachments: e.attachments.clone(),
    }
}

/// Why a round stopped.
enum Stop {
    Api(ApiError),
    Db(DbErr),
    /// The month's budget has no room for another call.
    Budget,
}

impl From<ApiError> for Stop {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

impl From<DbErr> for Stop {
    fn from(e: DbErr) -> Self {
        Self::Db(e)
    }
}

/// One round's progress, kept even when a later call fails.
#[derive(Default)]
struct Round {
    cost: i64,
    reads: i32,
    /// Where the next round starts, set once a kind was read to its end or its budget was.
    mentions_cursor: Option<String>,
    dm_cursor: Option<String>,
    /// More arrived than one round reads: the oldest of it is skipped (the cursor moves on).
    skipped: bool,
    /// Today's DM probe, once paid for (`x_inbox.dm_probe`).
    probe: Option<String>,
    fresh: Vec<InboxItem>,
    /// DMs the account wrote on X itself, kept as replies once the whole read is stored: a page
    /// holds newer messages than the next, so the one it answers may still be to come.
    sent: Vec<Fresh>,
}

impl Round {
    /// Counts a call's cost.
    fn pay(&mut self, micros: i64, reads: usize) {
        self.cost += micros;
        self.reads += reads as i32;
    }

    /// `read` of `what` (an account's mentions or DMs), which could cost `most`. One whose answer
    /// never came may be billed by X, so it counts for all of that.
    fn bill<T>(
        &mut self,
        what: (Uuid, &'static str),
        read: Result<T, ApiError>,
        most: i64,
    ) -> Result<T, ApiError> {
        if matches!(read, Err(ApiError::Unread)) {
            self.cost += unread_cost(what, most, Utc::now().date_naive());
        }
        read
    }

    /// The budget left, or `Budget` when it cannot cover `least` (what the call asked for can
    /// cost at most).
    fn room(&self, s: &Settings, least: i64) -> Result<i64, Stop> {
        let left = s.budget_micros - s.spent_micros - self.cost;
        if left < least {
            Err(Stop::Budget)
        } else {
            Ok(left)
        }
    }
}

/// What a read whose answer never came adds to the budget: `most`, less what such reads of the same
/// account counted on this day (UTC) already. The next try asks for the same posts, which X bills
/// once a day, so a few hours of trouble at X must not use up the month. In memory: after a
/// restart it counts again.
fn unread_cost(what: (Uuid, &'static str), most: i64, day: NaiveDate) -> i64 {
    type Counted = HashMap<(Uuid, &'static str), (NaiveDate, i64)>;
    static COUNTED: LazyLock<Mutex<Counted>> = LazyLock::new(Mutex::default);
    let mut counted = COUNTED.lock().unwrap_or_else(|e| e.into_inner());
    counted.retain(|_, (on, _)| *on >= day);
    let (_, already) = counted.entry(what).or_insert((day, 0));
    let more = (most - *already).max(0);
    *already += more;
    more
}

/// Stores `found` (newest first, as X sends them) oldest first, leaving out the account's own.
/// What a `first` read finds, and what is older than `AUTOMATE_WITHIN_HOURS`, is stored as
/// already automated.
async fn keep<T>(
    app: &AppState,
    account: &SocialAccount,
    round: &mut Round,
    (found, first): (&[T], bool),
    of: impl Fn(&T) -> (&str, Fresh),
) -> Result<(), DbErr> {
    let old = Utc::now() - Duration::hours(AUTOMATE_WITHIN_HOURS);
    for t in found.iter().rev() {
        let (author, fresh) = of(t);
        if author == account.external_id {
            if fresh.kind == "dm" {
                round.sent.push(fresh);
                continue;
            }
            // The account's own reply, written on X: it answers the post it is under.
            inbox::answered_elsewhere(&app.db, account.id, &fresh).await?;
            continue;
        }
        let stale = first || fresh.at < old;
        let item =
            inbox::store_with(&app.db, account, fresh, (true, stale), app.billing.on()).await?;
        round.fresh.extend(item.filter(|_| !stale));
    }
    Ok(())
}

/// Mentions of the account and replies to it. X sends the id of the post a reply answers but not
/// its text: reading that would be a paid read of its own for every comment, so a reply here shows
/// no caption for the post it answers rather than a guessed one. `expansions` names only the
/// author and media, which the mention already pays for.
async fn read_mentions(
    app: &AppState,
    account: &SocialAccount,
    token: &str,
    s: &Settings,
    round: &mut Round,
) -> Result<(), Stop> {
    let since = s.mentions_since_id.as_deref();
    let start = since
        .is_none()
        .then(|| Utc::now() - Duration::days(FIRST_DAYS));
    let per = POST_READ_MICROS + USER_READ_MICROS;
    let (mut page, mut pages, mut newest): (Option<String>, usize, Option<String>) =
        (None, 0, None);
    loop {
        // X takes pages of 5 at least: that is the least the call can cost.
        let left = match round.room(s, 5 * per) {
            // The budget ran out part way: the pages read are paid for, so the next round starts
            // after them instead of paying for them again.
            Err(e) if pages > 0 => {
                round.skipped = true;
                round.mentions_cursor = newest;
                return Err(e);
            }
            r => r?,
        };
        let most = if since.is_none() {
            FIRST_ITEMS.into()
        } else {
            50
        };
        let max = (left / per).clamp(5, most) as u32;
        let read = app
            .connectors
            .x
            .mentions(
                token,
                &account.external_id,
                (since, start),
                max,
                page.as_deref(),
            )
            .await;
        let r: Mentions = round.bill((account.id, "mentions"), read, i64::from(max) * per)?;
        round.pay(r.cost_micros(), r.posts);
        if pages == 0 {
            newest = r.newest_id.clone();
        }
        pages += 1;
        // Stored before the next call, so a failure later keeps what was already paid for.
        keep(app, account, round, (&r.items[..], since.is_none()), |m| {
            (&m.author.id, mention_fresh(account, m))
        })
        .await?;
        // A first read is one page; a later one follows older pages while it may.
        match r.next_token {
            Some(t) if since.is_some() && pages < MAX_PAGES => page = Some(t),
            Some(_) if since.is_some() => {
                round.skipped = true;
                break;
            }
            _ => break,
        }
    }
    // shortcut: a backlog of more than MAX_PAGES pages of 50 loses its oldest posts (said in
    // `last_error`), since going back for them could mean paying for the same pages again every
    // round. A failure of X above leaves the cursor, so the next round reads the same range again,
    // and storing a post twice adds nothing.
    round.mentions_cursor = newest;
    Ok(())
}

async fn read_dms(
    app: &AppState,
    account: &SocialAccount,
    token: &str,
    s: &Settings,
    round: &mut Round,
) -> Result<(), Stop> {
    let seen = s.dm_since_id.as_deref();
    let per = DM_READ_MICROS + USER_READ_MICROS;
    round.room(s, per)?;
    // X has no `since_id` for DMs: ask for the newest event, and for more only if it is new.
    let probe = app.connectors.x.dm_events(token, 1, None).await;
    let probe = round.bill((account.id, "dms"), probe, per)?;
    // A group's event counts, though it is not kept: it says something came since the last read.
    let Some(top) = probe.newest_id.clone() else {
        round.pay(probe.cost_micros(), probe.events);
        return Ok(());
    };
    // X bills a resource once a UTC day however often it comes back, so the same newest event
    // seen again today costs nothing more: an idle account's probe is paid once a day.
    let key = format!("{top}:{}", Utc::now().date_naive());
    if s.dm_probe.as_deref() != Some(key.as_str()) {
        round.pay(probe.cost_micros(), probe.events);
        round.probe = Some(key);
    }
    if seen.is_some_and(|s| !newer(&top, s)) {
        return Ok(());
    }
    let floor = (Utc::now() - Duration::days(FIRST_DAYS)).fixed_offset();
    let (mut page, mut pages): (Option<String>, usize) = (None, 0);
    loop {
        let left = match round.room(s, per) {
            Err(e) if pages > 0 => {
                round.skipped = true;
                round.dm_cursor = Some(top);
                return Err(e);
            }
            r => r?,
        };
        // The first page is small, so one new DM does not pay for fifty old ones; a page that
        // was all new is followed by bigger ones.
        let most = match (seen.is_none(), pages) {
            (true, _) => FIRST_ITEMS.into(),
            (false, 0) => DM_PAGE,
            (false, _) => 50,
        };
        let max = (left / per).clamp(1, most) as u32;
        let read = app
            .connectors
            .x
            .dm_events(token, max, page.as_deref())
            .await;
        let r = round.bill((account.id, "dms"), read, i64::from(max) * per)?;
        round.pay(r.cost_micros(), r.events);
        let held = |id: &str| seen.is_some_and(|s| !newer(id, s));
        let old = |e: &DmEvent| held(&e.id) || e.at < floor;
        let ends = r.oldest_id.as_deref().is_some_and(held) || r.items.iter().any(old);
        let fresh: Vec<DmEvent> = r.items.iter().take_while(|e| !old(e)).cloned().collect();
        keep(app, account, round, (&fresh[..], seen.is_none()), |e| {
            (&e.sender.id, dm_fresh(e))
        })
        .await?;
        pages += 1;
        match r.next_token {
            Some(t) if !ends && seen.is_some() && pages < MAX_PAGES => page = Some(t),
            Some(_) if !ends && seen.is_some() => {
                round.skipped = true;
                break;
            }
            _ => break,
        }
    }
    round.dm_cursor = Some(top);
    Ok(())
}

/// Notes a problem without pausing or counting an error.
async fn note(db: &impl ConnectionTrait, id: Uuid, text: &str) -> Result<(), DbErr> {
    db.execute_raw(sql(
        "UPDATE x_inbox SET last_error = $2, updated_at = now() WHERE social_account_id = $1",
        vec![id.into(), text.into()],
    ))
    .await
    .map(|_| ())
}

async fn pause(
    db: &impl ConnectionTrait,
    id: Uuid,
    reason: &str,
    last_error: Option<&str>,
) -> Result<(), DbErr> {
    tracing::warn!(account = %id, reason, "x inbox paused");
    db.execute_raw(sql(
        "UPDATE x_inbox SET paused_reason = $2, last_error = $3, updated_at = now() \
         WHERE social_account_id = $1",
        vec![
            id.into(),
            reason.into(),
            last_error.map(str::to_owned).into(),
        ],
    ))
    .await
    .map(|_| ())
}

/// Reads one account's mentions and DMs, stores what is new, spends, and moves its cursors.
async fn poll(app: &AppState, id: Uuid) -> Result<(), DbErr> {
    let _slot = SLOTS.acquire().await.ok();
    let db = &app.db;
    let Some(account) = SocialAccount::find(id)
        .await
        .map_err(crate::models::db_err)?
    else {
        return Ok(());
    };
    let Some(s) = load(db, id).await? else {
        return Ok(());
    };
    if !s.enabled || s.paused_reason.is_some() {
        return Ok(());
    }
    if app.billing.on() {
        if !billing::has_plan(db, account.team_id).await? {
            return note(db, id, "The team's plan has ended, so X is not read.").await;
        }
        if billing::balance(db, account.team_id, billing::Kind::X).await? < 1 {
            return note(db, id, "The team has no X credits. Add some to read X.").await;
        }
    }
    let token = match crate::http::handlers::x::fresh_token(app, &account).await {
        Ok(t) => t,
        Err(PostError::Reconnect | PostError::Denied) => {
            return note(db, id, &ApiError::Reconnect.message()).await
        }
        Err(PostError::Failed(why)) => return note(db, id, &why).await,
    };
    let granted = Granted::of(account.meta["scope"].as_str());
    let mut round = Round::default();
    let mut stop = read_mentions(app, &account, &token, &s, &mut round)
        .await
        .err();
    if stop.is_none() && s.read_dms && granted.dms {
        stop = read_dms(app, &account, &token, &s, &mut round).await.err();
    }
    round.sent.sort_by_key(|f| f.at);
    for f in &round.sent {
        if let Err(e) = inbox::sent_elsewhere(db, id, f).await {
            // What was read is still paid for below.
            stop.get_or_insert(Stop::Db(e));
            break;
        }
    }
    // Credits for what was read: whole credits for each `READS_PER_CREDIT` items, the rest
    // carried. A team that cannot pay is noted and not read again until it can (the check above).
    let mut owed = s.units_owed + round.reads;
    if app.billing.on() && owed >= READS_PER_CREDIT {
        let due = i64::from(owed / READS_PER_CREDIT);
        let kind = billing::Kind::X;
        // Pays what the team has; what it cannot pay stays owed, and the check above keeps
        // reads from going on for free once it has none.
        let take = due.min(billing::balance(db, account.team_id, kind).await?);
        if take > 0 {
            let reference = format!("xread:{id}:{}", Uuid::now_v7());
            let reason = "x inbox read";
            if let billing::Spent::Taken | billing::Spent::Repeated =
                billing::spend(db, account.team_id, kind, take, reason, Some(&reference)).await?
            {
                owed -= take as i32 * READS_PER_CREDIT;
            }
        }
        if take < due {
            note(db, id, "The team has no X credits. Add some to read X.").await?;
        }
    }
    let owed = if app.billing.on() { owed } else { 0 };
    let ok = stop.is_none();
    db.execute_raw(sql(
        "UPDATE x_inbox SET spent_micros = (CASE WHEN period < \
           (date_trunc('month', now() AT TIME ZONE 'UTC'))::date THEN 0 ELSE spent_micros END) + $2, \
         period = (date_trunc('month', now() AT TIME ZONE 'UTC'))::date, \
         mentions_since_id = COALESCE($3, mentions_since_id), \
         dm_since_id = COALESCE($4, dm_since_id), units_owed = $5, \
         dm_probe = COALESCE($7, dm_probe), \
         last_read_at = now(), updated_at = now(), \
         errors = CASE WHEN $6 THEN 0 ELSE errors END, \
         last_error = CASE WHEN $6 THEN NULL ELSE last_error END, \
         next_poll_at = now() + make_interval(mins => poll_minutes) \
         WHERE social_account_id = $1",
        vec![
            id.into(),
            round.cost.into(),
            round.mentions_cursor.clone().into(),
            round.dm_cursor.clone().into(),
            owed.into(),
            ok.into(),
            round.probe.clone().into(),
        ],
    ))
    .await?;
    let skipped = round.skipped.then_some(
        "More came in than one read takes, so the oldest were skipped. Read more often.",
    );
    if let Some(said) = skipped.filter(|_| ok) {
        note(db, id, said).await?;
    }
    if ok && s.read_dms && !granted.dms {
        note(db, id, "Reconnect the account to read its DMs.").await?;
    }
    match stop {
        None => {}
        Some(Stop::Db(e)) => return Err(e),
        Some(Stop::Budget) => pause(db, id, "budget", skipped).await?,
        Some(Stop::Api(e)) => on_error(app, &account, e).await?,
    }
    // Oldest first. The sweep of `automations` picks these up again if this is cut short.
    round.fresh.sort_by_key(|i| i.received_at);
    for item in &round.fresh {
        if let Err(e) = automations::run(app, &account, item).await {
            tracing::error!(error = %e, item = %item.id, "x automations failed");
        }
    }
    Ok(())
}

/// What an X refusal does to polling. Nothing here retries: the next try is the next interval.
async fn on_error(app: &AppState, account: &SocialAccount, e: ApiError) -> Result<(), DbErr> {
    let (db, id, said) = (&app.db, account.id, e.message());
    match e {
        ApiError::Credits => pause(db, id, "credits", Some(&said)).await,
        ApiError::UsageCap => pause(db, id, "usage_capped", Some(&said)).await,
        // Only a dead token marks the account: that also stops its publishing. A refusal that
        // merely names a permission (`Scope`) is an error like the rest.
        ApiError::Reconnect => {
            crate::jobs::expiry::flag_reconnect(db, id).await;
            note(db, id, &said).await
        }
        ApiError::RateLimited(at) => {
            let at = at.unwrap_or_else(|| Utc::now() + Duration::minutes(15));
            db.execute_raw(sql(
                "UPDATE x_inbox SET next_poll_at = GREATEST(next_poll_at, $2), last_error = $3, \
                 updated_at = now() WHERE social_account_id = $1",
                vec![id.into(), (at + Duration::minutes(1)).into(), said.into()],
            ))
            .await
            .map(|_| ())
        }
        ApiError::Scope
        | ApiError::NotAllowed(_)
        | ApiError::Refused(_)
        | ApiError::Maybe(_)
        | ApiError::Unreachable
        | ApiError::NeverSent
        | ApiError::Unread => {
            tracing::warn!(account = %id, why = %said, "x inbox read failed");
            let n = db
                .query_one_raw(sql(
                    "UPDATE x_inbox SET errors = errors + 1, last_error = $2, updated_at = now() \
                     WHERE social_account_id = $1 RETURNING errors",
                    vec![id.into(), said.clone().into()],
                ))
                .await?
                .map(|r| r.try_get::<i32>("", "errors"))
                .transpose()?
                .unwrap_or(0);
            if n >= MAX_ERRORS {
                pause(db, id, "errors", Some(&said)).await?;
            }
            Ok(())
        }
    }
}

/// One round: the new month's accounts start fresh, then every account that is on, not paused,
/// due, and not waiting for a reconnect is claimed (its next poll moves on first, so a crash
/// never makes it poll twice at once) and read, four at a time.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    app.within(tick_in_scope(app)).await
}

async fn tick_in_scope(app: &AppState) -> Result<(), DbErr> {
    app.db
        .execute_raw(sql(
            &format!(
                "UPDATE x_inbox SET paused_reason = NULL, errors = {}, next_poll_at = now(), \
                 updated_at = now() WHERE enabled AND paused_reason = 'errors' \
                 AND updated_at < now() - make_interval(hours => {RESUME_HOURS})",
                MAX_ERRORS - 1
            ),
            vec![],
        ))
        .await?;
    app.db
        .execute_raw(sql(
            "UPDATE x_inbox SET period = (date_trunc('month', now() AT TIME ZONE 'UTC'))::date, \
             spent_micros = 0, \
             paused_reason = CASE WHEN paused_reason = 'budget' THEN NULL ELSE paused_reason END \
             WHERE period < (date_trunc('month', now() AT TIME ZONE 'UTC'))::date",
            vec![],
        ))
        .await?;
    let claimed = app
        .db
        .query_all_raw(sql(
            "UPDATE x_inbox SET next_poll_at = now() + make_interval(mins => poll_minutes) \
             WHERE social_account_id IN (SELECT x.social_account_id FROM x_inbox x \
               JOIN social_accounts a ON a.id = x.social_account_id \
               WHERE x.enabled AND x.paused_reason IS NULL AND x.next_poll_at <= now() \
               AND COALESCE(a.meta->>'reconnect', 'false') <> 'true' \
               ORDER BY x.next_poll_at LIMIT 20 FOR UPDATE OF x SKIP LOCKED) \
             RETURNING social_account_id",
            vec![],
        ))
        .await?;
    let reads: Vec<_> = claimed
        .iter()
        .filter_map(|r| r.try_get::<Uuid>("", "social_account_id").ok())
        .map(|id| {
            let app = app.clone();
            crate::http::task::spawn(async move {
                if let Err(e) = poll(&app, id).await {
                    tracing::error!(error = %e, account = %id, "x inbox poll failed");
                }
            })
        })
        .collect();
    for read in reads {
        let _ = read.await;
    }
    Ok(())
}

/// A reply or an action costs the team one `x` credit with billing on: taken before the call,
/// and the reference to give back with, or `None` with billing off.
async fn hold(app: &AppState, team: Uuid, what: &str) -> Result<Option<String>, InboxError> {
    if !app.billing.on() {
        return Ok(None);
    }
    let reference = format!("xsend:{what}:{}", Uuid::now_v7());
    match billing::spend(&app.db, team, billing::Kind::X, 1, what, Some(&reference)).await {
        Ok(billing::Spent::Taken | billing::Spent::Repeated) => Ok(Some(reference)),
        Ok(billing::Spent::Short(_)) => Err(InboxError::X(
            "Sending on X needs 1 credit and the team has none. Add X credits.".into(),
        )),
        Err(e) => {
            tracing::error!(error = %e, "x credit spend failed");
            Err(InboxError::X("This could not be sent. Try again.".into()))
        }
    }
}

async fn give_back(app: &AppState, team: Uuid, held: Option<String>) {
    if let Some(reference) = held {
        let kind = billing::Kind::X;
        if let Err(e) = billing::grant(&app.db, team, kind, 1, "x unsent", Some(&reference)).await {
            tracing::error!(error = %e, "x credit refund failed");
        }
    }
}

/// X said no, or its connection never opened, so nothing went out. A 5xx, an answer with no id
/// or no answer at all may have done it, and keeps its credit.
fn clearly_refused(e: &ApiError) -> bool {
    !matches!(
        e,
        ApiError::Unreachable | ApiError::Unread | ApiError::Maybe(_)
    )
}

/// X's refusal as the inbox words it.
fn refused(e: ApiError, via: Via) -> InboxError {
    match e {
        ApiError::Reconnect | ApiError::Scope => InboxError::XReconnect,
        ApiError::RateLimited(_) => InboxError::RateLimited,
        ApiError::NotAllowed(_) if via == Via::Dm => InboxError::DmNotAllowed,
        other => InboxError::X(other.message()),
    }
}

async fn token_of(app: &AppState, account: &SocialAccount) -> Result<String, InboxError> {
    match crate::http::handlers::x::fresh_token(app, account).await {
        Ok(t) => Ok(t),
        Err(PostError::Reconnect | PostError::Denied) => Err(InboxError::XReconnect),
        Err(PostError::Failed(why)) => Err(InboxError::X(why)),
    }
}

/// Sends `text` for `item`, once: a reply to its post (comments and mentions) or a DM (in its
/// conversation, else to its author). The id of what went out. A DM X refuses because the
/// person does not follow the account and has DMs closed is `DmNotAllowed`, which automations
/// end as `skipped` and may answer with a public reply. A failure that never reached X gives
/// the credit back; one that may have gone out does not.
pub async fn send(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    via: Via,
    text: &str,
) -> Result<String, InboxError> {
    if via == Via::Public && !matches!(item.kind.as_str(), "comment" | "mention") {
        return Err(InboxError::Invalid("not_repliable"));
    }
    if via == Via::Dm && !Granted::of(account.meta["scope"].as_str()).dms {
        return Err(InboxError::XReconnect);
    }
    let token = token_of(app, account).await?;
    let held = hold(app, account.team_id, "x reply").await?;
    let sent = match via {
        Via::Public => app.connectors.x.reply(&token, text, &item.remote_id).await,
        Via::Dm => {
            let to = match item.convo_id.as_deref() {
                Some(c) => DmTo::Conversation(c),
                None => DmTo::Person(&item.author_id),
            };
            app.connectors.x.send_dm(&token, to, text).await
        }
    };
    match sent {
        Ok(id) => Ok(id),
        Err(e) => {
            if clearly_refused(&e) {
                give_back(app, account.team_id, held).await;
            }
            // As `clearly_refused`: a call that may have sent it is never "not sent".
            Err(match e {
                e if clearly_refused(&e) => refused(e, via),
                e => InboxError::Unsure(crate::services::connectors::without_doubt(&e.message())),
            })
        }
    }
}

/// What a person can do to an X item besides reply.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Like,
    Repost,
    Hide,
    Unhide,
}

impl Action {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "like" => Some(Self::Like),
            "repost" => Some(Self::Repost),
            "hide" => Some(Self::Hide),
            "unhide" => Some(Self::Unhide),
            _ => None,
        }
    }
}

/// Likes, reposts, hides or shows again the post of `item` (a comment or mention; hiding is for
/// replies to the account's own posts), once, never retried.
pub async fn act(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    action: Action,
) -> Result<(), InboxError> {
    if !crate::http::handlers::x::x_replies(&account.meta) {
        return Err(InboxError::Invalid(
            crate::services::x_automation::REPLY_OFF,
        ));
    }
    let g = Granted::of(account.meta["scope"].as_str());
    let hiding = matches!(action, Action::Hide | Action::Unhide);
    if !matches!(item.kind.as_str(), "comment" | "mention") || (hiding && item.kind != "comment") {
        return Err(InboxError::Invalid("not_repliable"));
    }
    if (action == Action::Like && !g.like) || (hiding && !g.hide) {
        return Err(InboxError::XReconnect);
    }
    let token = token_of(app, account).await?;
    let held = hold(app, account.team_id, "x action").await?;
    let done = match action {
        Action::Like | Action::Repost => {
            let repost = action == Action::Repost;
            app.connectors
                .x
                .react(&token, &account.external_id, &item.remote_id, repost)
                .await
        }
        Action::Hide | Action::Unhide => {
            app.connectors
                .x
                .hide(&token, &item.remote_id, action == Action::Hide)
                .await
        }
    };
    match done {
        Ok(()) => Ok(()),
        Err(e) => {
            if clearly_refused(&e) {
                give_back(app, account.team_id, held).await;
            }
            Err(refused(e, Via::Public))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_without_an_answer_count_once_a_day() {
        let (one, other) = (Uuid::now_v7(), Uuid::now_v7());
        let day = Utc::now().date_naive();
        assert_eq!(unread_cost((one, "dms"), 20, day), 20);
        assert_eq!(unread_cost((one, "dms"), 200, day), 180);
        assert_eq!(unread_cost((one, "dms"), 200, day), 0);
        assert_eq!(unread_cost((one, "mentions"), 750, day), 750);
        assert_eq!(unread_cost((other, "dms"), 20, day), 20);
        assert_eq!(unread_cost((one, "dms"), 200, day.succ_opt().unwrap()), 200);
    }
}
