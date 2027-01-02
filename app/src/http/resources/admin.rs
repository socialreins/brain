//! What `admin` answers: the shapes its handlers serialise.
use crate::http::handlers::admin::UserTeam;
use crate::http::resources::waitlist::AdminSignup;
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use std::collections::BTreeMap;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct AccountTotals {
    pub total: i64,
    /// Connected accounts per provider, e.g. `{"bluesky": 3}`; a provider with none is absent.
    pub by_provider: BTreeMap<String, i64>,
}

#[derive(Serialize, ToSchema)]
pub struct WaitlistTotals {
    pub total: i64,
    pub verified: i64,
    /// Invited: an admin approved the email for sign-up (`approved_at`).
    pub approved: i64,
    /// Approved emails that have an account.
    pub signed_up: i64,
}

#[derive(Serialize, ToSchema)]
pub struct Overview {
    pub users: i64,
    /// Accounts created in the last 7 days.
    pub new_users_7d: i64,
    pub teams: i64,
    pub accounts: AccountTotals,
    /// Posts per status. `scheduled`, `published` and `failed` are always there; `draft`,
    /// `queued` and `deleted` only when a post has that status.
    pub posts: BTreeMap<String, i64>,
    pub waitlist: WaitlistTotals,
    /// What the server said at start about its own settings that look like a slip (a
    /// `BRAIN_URL` or `WEB_URL` left at `localhost`, an `http://` web address behind a proxy,
    /// the two addresses on different domains, a missing Railway grace, and so on): the same
    /// lines as the boot log, empty when there are none. An admin can hide a warning
    /// (`PUT /admin/config-warnings/{id}`): this list leaves the hidden ones out, so a web build
    /// from before that existed stays quiet about them too.
    pub config_warnings: Vec<String>,
    /// The same warnings with a stable id each and whether an admin hid it, hidden ones included,
    /// so the console can list them under "hidden warnings" with an undo.
    pub config_warning_items: Vec<ConfigWarningItem>,
    /// What this server runs and what the update check found.
    pub running: Running,
}

/// One boot warning and whether an admin hid it.
#[derive(Serialize, ToSchema)]
pub struct ConfigWarningItem {
    /// Stable, such as `stripe_without_billing`.
    pub id: String,
    pub text: String,
    /// Hidden by an admin, and its text has not changed since. A changed warning shows again.
    pub hidden: bool,
}

impl From<crate::services::config_warnings::Item> for ConfigWarningItem {
    fn from(i: crate::services::config_warnings::Item) -> Self {
        Self {
            id: i.id,
            text: i.text,
            hidden: i.hidden,
        }
    }
}

/// The warnings after a hide or an undo.
#[derive(Serialize, ToSchema)]
pub struct ConfigWarningList {
    pub config_warnings: Vec<String>,
    pub config_warning_items: Vec<ConfigWarningItem>,
}

/// The release this server runs and, when an admin turned the check on, the newest one GitHub names.
#[derive(Serialize, ToSchema)]
pub struct Running {
    /// The release tag baked into the image (`v0.4.1`), `dev` for a build that is not a release.
    pub release: String,
    /// The commit it was built from.
    pub commit: String,
    /// The switch is on (Admin, Settings, Error tracking and updates). Off, nothing is requested.
    pub update_check: bool,
    /// The newest release tag GitHub named, only while the switch is on and a read has happened.
    pub latest: Option<String>,
    /// When that was read.
    pub latest_checked_at: Option<DateTime<FixedOffset>>,
    /// `latest` is a newer release than `release`.
    pub update_available: bool,
}

#[derive(Serialize, ToSchema)]
pub struct AdminUser {
    pub id: Uuid,
    pub email: String,
    pub name: String,
    /// In `ADMIN_EMAILS`.
    pub is_admin: bool,
    pub created_at: DateTime<FixedOffset>,
    /// When the newest session still stored began; `null` once signed out everywhere or
    /// expired. Sign-ins are not tracked beyond that.
    pub last_sign_in_at: Option<DateTime<FixedOffset>>,
    /// Oldest membership first.
    pub teams: Vec<UserTeam>,
}

#[derive(Serialize, ToSchema)]
pub struct AdminUsers {
    /// Users matching `q`, whatever the page.
    pub total: i64,
    /// Newest first.
    pub users: Vec<AdminUser>,
}

#[derive(Serialize, ToSchema)]
pub struct AdminTeam {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<FixedOffset>,
    pub members: i64,
    /// Connected social accounts.
    pub accounts: i64,
    /// Posts of any status but `deleted`.
    pub posts: i64,
    /// The owner's email (the longest-standing one when there are several).
    pub owner_email: Option<String>,
    /// The plan id (`scheduler`, `automation`), `null` when the team never had one.
    pub plan: Option<String>,
    /// `trialing`, `active`, `past_due` or `canceled`.
    pub plan_status: Option<String>,
    /// `stripe`, or `comp` for a free plan an admin gave.
    pub plan_provider: Option<String>,
    /// Bytes of uploads the team keeps now (`media_uploads`, an upload in progress counting what
    /// it may take).
    pub storage_used: i64,
    /// The team's upload budget in bytes: its own `storage_budget_bytes` when set, else
    /// `TEAM_STORAGE_BYTES`. 0 is unlimited.
    pub storage_budget: i64,
    /// The budget an admin set for this team alone (`storage_budget_bytes`), `null` while it
    /// uses `TEAM_STORAGE_BYTES`.
    pub storage_budget_override: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct AdminTeams {
    /// Teams matching `q`, whatever the page.
    pub total: i64,
    /// Newest first.
    pub teams: Vec<AdminTeam>,
}

#[derive(Serialize, ToSchema)]
pub struct Approval {
    pub signup: AdminSignup,
    /// `sent`: the invite email went out (`signup.invite_sent_at` is now and
    /// `signup.invite_unsure_at` is empty). `failed`: the mail provider refused it, so nothing
    /// went out: the approval stands and `signup.invite_sent_at` is as it was, and
    /// `POST /admin/waitlist/{id}/resend-invite` sends it again. `unsure`: the provider did not
    /// answer in time, so the email may have gone out (`signup.invite_unsure_at` is now; a resend
    /// keeps its hit on the daily cap, and the approval stands as for `failed`): check the
    /// person's inbox or the provider's log before sending it again. `already_approved` (approve
    /// only): approved before, nothing was sent now.
    pub mail: String,
}

#[derive(Serialize, ToSchema)]
pub struct InvitePreview {
    /// Verified signups not yet invited.
    pub eligible: i64,
    /// How many invite emails may still go out in the next 24 hours.
    pub left_today: i64,
    /// The oldest `count` of them, oldest first: who `POST /admin/waitlist-invites` would invite.
    pub selected: Vec<AdminSignup>,
}

#[derive(Serialize, ToSchema)]
pub struct Invited {
    /// Approved and mailed now.
    pub sent: u32,
    /// The mail provider refused the mail, so nothing went out. As after a single approve the
    /// approval stands with `invite_sent_at` empty (`failed_signups`): resend the invite with
    /// `POST /admin/waitlist/{id}/resend-invite`. A signup whose approval could not be written
    /// counts here too, is not listed and is not approved, so a later batch may try it again.
    pub failed: u32,
    /// Not mailed because the daily cap was reached: not approved either.
    pub capped: u32,
    /// Unknown, not verified or already invited: left alone, not mailed again.
    pub skipped: u32,
    /// The mail provider did not answer in time: the mail may or may not have gone out, so the
    /// signup stays approved and is not mailed again (`unsure_signups`, `invite_sent_at` empty
    /// and `invite_unsure_at` now): check the person's inbox or the provider's log, then resend
    /// the invite with `POST /admin/waitlist/{id}/resend-invite` if it did not arrive.
    pub unsure: u32,
    /// Who the `failed` mails were for: approved, `invite_sent_at` empty, safe to resend.
    pub failed_signups: Vec<AdminSignup>,
    /// Who the `unsure` mails were for: approved, `invite_sent_at` empty, `invite_unsure_at` set,
    /// check before a resend.
    pub unsure_signups: Vec<AdminSignup>,
}

#[derive(Serialize, ToSchema)]
pub struct PageReportRow {
    pub id: Uuid,
    /// `page` for a public post page, `wall` for a team's public wall, `bio` for a link in bio page.
    pub kind: String,
    /// The target's address: the page's `code` (`/p/{code}`), or the team's address now
    /// (`/wall/{target}`), or the link in bio page's handle now (`/l/{target}`).
    pub target: String,
    pub team_id: Uuid,
    pub team: String,
    /// `phishing`, `spam`, `illegal` or `other`.
    pub reason: String,
    pub message: String,
    /// The reporter's email, when given.
    pub contact: Option<String>,
    pub created_at: DateTime<FixedOffset>,
    /// Reports about this target in all.
    pub reports: i64,
    /// Whether an admin took the page or the wall down.
    pub taken_down: bool,
}

#[derive(Serialize, ToSchema)]
pub struct PageReports {
    pub reports: Vec<PageReportRow>,
}

/// A short link as the console sees it.
#[derive(Serialize, ToSchema)]
pub struct AdminShortLink {
    pub code: String,
    /// Where the link goes.
    pub url: String,
    /// Switched off by itself.
    pub disabled: bool,
    /// The team's slug, else its code.
    pub team: String,
    pub team_id: Uuid,
    /// All of the team's short links are switched off, this one with them.
    pub team_disabled: bool,
    pub platform: String,
    /// Clicks counted so far, all days together.
    pub clicks: i64,
}

#[derive(Serialize, ToSchema)]
pub struct CreditsGranted {
    /// The team's balance of that kind now.
    pub balance: i64,
}

/// The steps of the "Set up your server" checklist an admin skipped. The install's, not a browser's.
#[derive(Serialize, ToSchema)]
pub struct SetupState {
    /// Step ids, sorted. A skipped step is not counted as left.
    pub skipped: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct SignupSettings {
    /// `open`: anyone may sign up. `closed`: nobody new. `domains`: only the listed domains and
    /// addresses. `OWNER_EMAIL`, invited emails and approved waitlist emails pass in every mode.
    pub mode: String,
    /// Email domains and whole email addresses, lowercase. Only mode `domains` uses them (and
    /// `closed` on a server with no account and no `OWNER_EMAIL`, for the first sign-up).
    pub domains: Vec<String>,
    /// `saved` once set here, else `env`: `REGISTRATION_DISABLED` and `SIGNUP_DOMAINS` apply.
    pub source: String,
    /// `REGISTRATION_DISABLED` or `SIGNUP_DOMAINS` is set in the server's environment (even to its
    /// default, such as `REGISTRATION_DISABLED=false`): whoever runs it wrote the rules in `.env`,
    /// so with `source` `env` they have decided. False when neither is set and nothing is saved.
    pub env_set: bool,
}

/// An extra value of a social app that is kept sealed and never given back.
#[derive(Serialize, ToSchema)]
pub struct AppExtra {
    /// The key to send in `extra`.
    pub name: String,
    pub label: String,
    /// A value is saved here. One from the server's settings is not shown.
    pub set: bool,
    /// What the saved value shows of itself: eight dots and its last four characters, only the
    /// dots when it has fewer than 12; `null` when none is saved.
    pub masked: Option<String>,
    /// Without it a feature does not work (Facebook and Instagram comments and messages arrive
    /// only through the webhook). Saving the app does not insist on it.
    pub required: bool,
    /// A value is in force, saved here or from the server's settings.
    pub in_use: bool,
    /// What it is for, and what happens without it.
    pub help: String,
}

/// A yes or no for an approval the network granted the app, ticked here.
#[derive(Serialize, ToSchema)]
pub struct AppFlag {
    pub label: String,
    pub help: String,
    pub on: bool,
    /// `saved` (ticked or unticked here, replacing the server's settings), `env` (the server's
    /// settings say yes) or `none`.
    pub source: String,
}

/// The app registered at one network, as an install uses it to connect accounts.
#[derive(Serialize, ToSchema)]
pub struct SocialApp {
    /// `meta`, `threads`, `linkedin`, `linkedin-pages`, `x`, `tiktok`, `pinterest` or `google`
    /// (which also serves YouTube and sign-in with Google).
    pub provider: String,
    pub name: String,
    /// Accounts of this network can be connected now.
    pub configured: bool,
    /// `saved` (set here, replacing the server's settings), `env` (the server's environment) or
    /// `none`.
    pub source: String,
    /// The app's id (shown: it is in every authorize link), when set up.
    pub client_id: Option<String>,
    /// A secret is in use, from either source. It is never returned.
    pub has_secret: bool,
    /// What the secret in use shows of itself, to tell which one it is: eight dots and its last
    /// four characters (`••••••••ab12`), only the dots when it has fewer than 12; `null` when
    /// none is in use.
    pub secret_masked: Option<String>,
    /// What the network's app form calls the id and the secret, for the page's fields.
    pub id_label: String,
    pub secret_label: String,
    /// The first of `redirect_uris`: the address to paste into the network's app.
    pub redirect_uri: String,
    /// Every address the app must allow (Google's also lists the sign-in one).
    pub redirect_uris: Vec<String>,
    /// The network's developer console, where the app is made.
    pub docs_url: String,
    /// Extra values: Meta's and Threads' webhook verify token.
    pub extra: Vec<AppExtra>,
    /// The addresses to paste into the app's webhook settings; empty for a network with no webhook.
    pub webhook_uris: Vec<String>,
    /// The permissions the app must be given, as SocialReins asks for them.
    pub scopes: Vec<String>,
    /// Review and limits, one sentence each.
    pub notes: Vec<String>,
    /// The approval tick (Meta Human Agent, LinkedIn Community Management API), when the network
    /// has one. `PUT /admin/settings/apps/{provider}/flag` changes it.
    pub flag: Option<AppFlag>,
}

#[derive(Serialize, ToSchema)]
pub struct AdminEntry {
    pub email: String,
    /// `env` (`ADMIN_EMAILS`), `owner` (`OWNER_EMAIL`), `saved` (named in the console) or
    /// `first_user` (nobody is named, so the oldest account is the admin).
    pub source: String,
    /// Only the ones named in the console can be removed here.
    pub removable: bool,
}

#[derive(Serialize, ToSchema)]
pub struct AdminList {
    /// Every site admin now.
    pub admins: Vec<AdminEntry>,
    /// `first_user` while nobody is named: the admin is only the oldest account, and the console
    /// should say so and ask for a name. `null` otherwise.
    pub notice: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ServerSetting {
    /// The key to save it under, such as `mail.from`.
    pub key: String,
    pub label: String,
    /// What it is for and where to find it, in plain words.
    pub help: String,
    /// A secret is sealed and never returned: `has_value` says one is in use and `masked` shows
    /// which.
    pub secret: bool,
    /// The environment variable this replaces.
    pub env: String,
    /// Only takes effect after the server restarts.
    pub restart: bool,
    /// `saved` here, `env` (the server's own settings) or `none`.
    pub source: String,
    pub has_value: bool,
    /// What applies while nothing is saved and the environment names nothing, for a setting that
    /// has a default worth showing (`null` otherwise). A number is in its own unit (days, bytes).
    pub default: Option<String>,
    /// What applies once no value is saved here: the environment's, else `default`; `null` for a
    /// secret, or when neither names one.
    pub fallback: Option<String>,
    /// The value, for a setting that is not a secret; `null` otherwise.
    pub value: Option<String>,
    /// What a secret in use shows of itself, to tell which one it is: eight dots and its last
    /// four characters (`••••••••ab12`), only the dots when it has fewer than 12, and for the
    /// SMTP address the address with its password hidden (`smtps://user:••••@host:465`). `null`
    /// for a setting that is not a secret or has no value.
    pub masked: Option<String>,
    /// A module switch that the server's `MODULES` decides, so it cannot be saved or removed here.
    pub locked: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ServerSettingGroup {
    pub group: String,
    pub label: String,
    pub help: String,
    /// The email group: a mail provider is set up (not the log). The AI group: the server has a
    /// key of its own. The billing group: the running server charges for plans. The site group: Turnstile is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured: Option<bool>,
    /// The email group: `resend`, `smtp` or `log`. The storage group: `bucket` or `disk`, what
    /// the running server uses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// A group with settings that need a restart: they changed since the server started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart_pending: Option<bool>,
    pub settings: Vec<ServerSetting>,
}

#[derive(Serialize, ToSchema)]
pub struct ServerSettings {
    pub groups: Vec<ServerSettingGroup>,
}

#[derive(Serialize, ToSchema)]
pub struct TestMailSent {
    pub ok: bool,
}

/// Sentry took the test error.
#[derive(Serialize, ToSchema)]
pub struct ErrorTrackingChecked {
    pub ok: bool,
    /// The host the error was sent to.
    pub host: String,
    /// The id to look for in Sentry.
    pub event_id: String,
    /// The running server already reports to this address; false while a saved change waits for a
    /// restart.
    pub running: bool,
}

#[derive(Serialize, ToSchema)]
pub struct StorageChecked {
    pub ok: bool,
    /// What was tried: the saved `bucket`, or the server's `disk`.
    pub provider: String,
}

#[derive(Serialize, ToSchema)]
pub struct TeamStorage {
    /// Bytes of uploads the team keeps now (an upload in progress counts what it may take).
    pub used: i64,
    /// The budget in force after the change: the team's own, else `TEAM_STORAGE_BYTES`.
    /// 0 is unlimited.
    pub budget: i64,
}

/// The team a failed post belongs to.
#[derive(Serialize, ToSchema)]
pub struct FailedPostTeam {
    pub id: Uuid,
    pub name: String,
}

/// One account whose target of a failed post failed.
#[derive(Serialize, serde::Deserialize, ToSchema)]
pub struct FailedAccount {
    /// `null` once the account was disconnected; then `provider`, `handle` and `display_name` are
    /// `null` too.
    pub social_account_id: Option<Uuid>,
    pub provider: Option<String>,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    /// What the target failed with, as its team sees it on the post.
    pub error: Option<String>,
}

/// A post that failed to publish, on any team. Never carries the post's text, media or a token.
#[derive(Serialize, ToSchema)]
pub struct FailedPost {
    pub id: Uuid,
    pub team: FailedPostTeam,
    /// The network, e.g. `bluesky`.
    pub platform: String,
    pub scheduled_at: Option<DateTime<FixedOffset>>,
    /// When the post last changed: it failed then.
    pub failed_at: DateTime<FixedOffset>,
    /// Why it failed, the text its team sees on the post (naming each account that failed); `null`
    /// when none was recorded.
    pub error: Option<String>,
    /// The accounts whose target failed, oldest first; empty when the post failed before any was
    /// tried.
    pub accounts: Vec<FailedAccount>,
}

#[derive(Serialize, ToSchema)]
pub struct FailedPosts {
    /// Every failed post that matches, whatever the page.
    pub total: i64,
    /// Newest failure first.
    pub posts: Vec<FailedPost>,
}

/// How a check of the diagnostics report came out.
#[derive(Serialize, ToSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SetupCheckStatus {
    /// Works.
    Ok,
    /// Works, but something should change soon, or the check could not be sure.
    Warn,
    /// Broken: a feature will not work until it is fixed.
    Fail,
    /// Not run: it does not apply here, or it needs something that was not available.
    Skipped,
}

/// One line of the "Check my setup" report. Never holds a secret or a full environment value.
#[derive(Serialize, ToSchema, Clone, Debug, PartialEq, Eq)]
pub struct SetupCheck {
    /// A stable name: `database`, `scheduler`, `mail`, `storage`, `urls`, `webhook`, `clock`,
    /// `version`, `restart`, `backup` or `config`.
    pub id: String,
    /// What it checks, in a few words.
    pub label: String,
    pub status: SetupCheckStatus,
    /// What was found, in a sentence or two.
    pub detail: String,
    /// What to do about it; absent when there is nothing to do.
    pub fix: Option<String>,
    /// A page of the web app that helps: an admin settings page or a docs page, as a path
    /// (`/admin/settings/email`).
    pub fix_link: Option<String>,
}

/// One loop of the scheduler and when it last finished a round.
#[derive(Serialize, ToSchema, Clone, Debug, PartialEq, Eq)]
pub struct LoopTick {
    pub name: String,
    /// How often it runs.
    pub period_seconds: u64,
    /// When a round last finished; `null` before the first.
    pub last_tick_at: Option<DateTime<FixedOffset>>,
    /// It has been silent for more than three periods and a minute.
    pub stale: bool,
}

/// The answer to `POST /v1/admin/diagnostics`: every check, run just now.
#[derive(Serialize, ToSchema)]
pub struct Diagnostics {
    pub checked_at: DateTime<FixedOffset>,
    pub checks: Vec<SetupCheck>,
    /// The scheduler's loops on the server that answered, in the order they started.
    pub loops: Vec<LoopTick>,
}
