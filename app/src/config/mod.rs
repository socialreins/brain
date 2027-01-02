//! `Config`: every setting is an environment variable, and its default lives here. `database` is
//! the Laravel connection's own section.
pub mod database;
pub mod mail;
pub mod site;
pub mod urls;
pub mod warning;

use std::net::IpAddr;
use std::sync::Arc;

use axum::http::HeaderValue;
use object_store::{aws::AmazonS3Builder, local::LocalFileSystem, ObjectStore};
use webauthn_rs::{prelude::Url, Webauthn, WebauthnBuilder};

use socialreins_core::crypto::Cipher;

use crate::mail::Mailer;

use self::warning::ConfigWarning;

use crate::services::connectors::{
    bluesky::Bluesky, google::Google, linkedin::LinkedIn, mastodon::Mastodon, meta,
    pinterest::Pinterest, threads::Threads, tiktok::TikTok, x::X, youtube::YouTube,
};

use crate::services::media::Media;

use crate::services::turnstile::Turnstile;

/// `TEAM_STORAGE_BYTES`'s default: the uploads a team keeps, 5 GiB.
pub(crate) const DEFAULT_TEAM_STORAGE_BYTES: i64 = 5 << 30;

/// Public Bluesky AppView (handle resolution, profiles) and the `did:plc` directory.
const BLUESKY_APPVIEW: &str = "https://public.api.bsky.app";
const PLC_DIRECTORY: &str = "https://plc.directory";

/// No `Debug`: `database_url` carries a password.
#[derive(Clone)]
pub struct Config {
    pub database_url: String,
    /// `DATABASE_MAX_CONNECTIONS` (default 20, 5 to 500): the most connections this process
    /// opens to Postgres. Keep it under Postgres's `max_connections` divided by the replicas.
    pub database_max_connections: u32,
    /// `DB_MAX_CONNECTIONS` (default 5, 1 to 100): the most connections the Laravel connection
    /// (`config::database`) opens, on top of `database_max_connections`. Tables move to it one at
    /// a time, and the old pool shrinks as they do.
    pub laravel_max_connections: u32,
    /// `DATABASE_STATEMENT_TIMEOUT_SECONDS` (default 300, 0 is none, else 5 to 86400): Postgres
    /// `statement_timeout` of every connection of the app pool (not of migrations).
    pub database_statement_timeout: u64,
    /// `DATABASE_IDLE_IN_TRANSACTION_TIMEOUT_SECONDS` (default 1800, 0 is none, else 5 to
    /// 86400): Postgres `idle_in_transaction_session_timeout` of the app pool. Must stay above
    /// the longest round that holds a lock transaction while it works elsewhere.
    pub database_idle_in_transaction_timeout: u64,
    /// `PUBLISH_DRAIN_SECONDS` (default 120, 10 to 3000): how long a stopping process waits for
    /// the posts it is publishing (`publish::drain`). Set `RAILWAY_DEPLOYMENT_DRAINING_SECONDS`
    /// above it, or Railway kills the process first.
    pub publish_drain: std::time::Duration,
    /// `RAILWAY_DEPLOYMENT_DRAINING_SECONDS`, Railway's SIGTERM to SIGKILL grace (0 when unset):
    /// read only to warn when it cannot cover the drain (`drain_warning`).
    pub railway_draining: u64,
    /// `INBOX_RETENTION_DAYS` (default 365, 0 keeps everything, else 1 to 3650): how long inbox
    /// items are kept. The daily purge (`jobs::purges::purge_old_inbox_items`) deletes older ones
    /// with their replies and automation runs; contacts, posts and media stay.
    pub inbox_retention_days: i64,
    /// `TEAM_STORAGE_BYTES` (default 5 GiB, 0 is unlimited, else up to 1 TiB): the bytes of
    /// uploads a team may keep, for a team with no `teams.storage_budget_bytes` of its own
    /// (`http::handlers::uploads`). `MEDIA_MAX_BYTES` still caps one file.
    pub team_storage_bytes: i64,
    pub port: u16,
    pub cors_origins: Vec<HeaderValue>,
    /// `RAILWAY_GIT_COMMIT_SHA`, else `GIT_COMMIT` (baked into published images), else `dev`.
    pub git_commit: String,
    /// `APP_VERSION`: the release tag baked into a published image (`v0.4.1`), else `dev`.
    pub app_version: String,
    /// Where the update check asks for the newest release (`services::updates::URL`); tests point it
    /// at a stand-in. Not an environment variable.
    pub update_url: String,
    /// `TRUST_PROXY=true` only behind a proxy that sets `X-Forwarded-For` (Railway). Off by
    /// default: a client could otherwise spoof the header to dodge the rate limit.
    pub trust_proxy: bool,
    /// `ACCEPT_NEW_ENCRYPTION_KEY=true`: start on an `ENCRYPTION_KEY` that is not the one that sealed
    /// the database (the original is lost), instead of refusing (`services::key_check`). Every saved
    /// login then has to be connected again; take it out of the environment after that start.
    pub accept_new_encryption_key: bool,
    /// `TERMS_REQUIRED` (default `true`): ask each person to accept the Terms of Service and Privacy
    /// Policy before using the app. A private self-host sets `false`: the text is the hosted
    /// service's, so brain then leaves `terms` out of the person's record and the web app lets them in.
    pub terms_required: bool,
    /// `BRAIN_URL`: this API's public base URL, used in emailed links. No trailing slash.
    pub brain_url: String,
    /// `BRAIN_PROXY_URL` is set (it is the web app's variable, read here only to leave out the
    /// one-domain warning of `config::urls`): the web app reaches brain through its own address.
    pub brain_proxy: bool,
    /// `WEB_URL`: the web app's public base URL, where sign-in lands. An `http://` URL turns
    /// off the cookie's `Secure` flag for local dev. No trailing slash.
    pub web_url: String,
    /// `SHORT_LINK_BASE`: where a post's short links live, `<base>/l/<code>` (`short_links.rs`).
    /// The web app answers that address by asking brain where the code goes. Default: `WEB_URL`.
    /// No trailing slash.
    pub short_link_base: String,
    /// `REGISTRATION_DISABLED=true`: magic links create only `OWNER_EMAIL`'s account (or, with
    /// no `OWNER_EMAIL`, the first account) and invited ones; existing users still sign in.
    pub registration_disabled: bool,
    /// `BILLING_ENABLED=true`: Cloud billing. A team's plan then caps what it may use
    /// (`GET /v1/team/billing`). Off by default and on a self-hosted install, where nothing is capped.
    pub billing_enabled: bool,
    /// `MODULES` is set: it decides every module, so the console cannot switch them.
    pub modules_locked: bool,
    /// `OWNER_EMAIL`, normalized: the one stranger a closed install still lets sign up.
    pub owner_email: Option<String>,
    /// `SIGNUP_DOMAINS`, lowercased domains and normalized emails: when not empty, a new account's
    /// email domain or whole address must be one of these exactly (`OWNER_EMAIL` and invited
    /// emails excepted); existing users still sign in.
    pub signup_domains: Vec<String>,
    /// `REGISTRATION_DISABLED` or `SIGNUP_DOMAINS` is in the environment, whatever its value (so
    /// `REGISTRATION_DISABLED=false` counts): the operator wrote the sign-up rules in `.env`, which
    /// the admin console's checklist then takes as a decision (`signup_env_set`).
    pub signup_env_set: bool,
    /// `RESEND_API_KEY`, else `SMTP_URL` (either needs `MAIL_FROM`), else the log, which needs
    /// `MAIL_LOG=true` so sign-in links never reach the log by accident, else `Mailer::Off`.
    /// What an admin saves in the panel replaces this at start (`AppSettings`).
    pub mailer: Mailer,
    /// Resend's API address: only a test points it elsewhere.
    pub resend_endpoint: String,
    /// The environment's value of each setting an admin can also save in the console
    /// (`settings::DEFS`), by key.
    pub settings_env: std::collections::HashMap<String, String>,
    /// WebAuthn relying party: `PASSKEY_RP_ID` (default: the host of `WEB_URL`) is the domain
    /// web and brain share, `PASSKEY_RP_ORIGIN` (default: the origin of `WEB_URL`) is where the
    /// browser runs the ceremony.
    pub webauthn: Arc<Webauthn>,
    /// `ENCRYPTION_KEY` (required): 32 bytes, base64. Seals platform tokens at rest.
    pub cipher: Arc<Cipher>,
    pub bluesky: Bluesky,
    /// `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` (both or neither): Google sign-in, with
    /// the redirect URI `{BRAIN_URL}/auth/google/callback`.
    pub google: Option<Google>,
    /// `TURNSTILE_SITE_KEY` and `TURNSTILE_SECRET_KEY` (both or neither): a Cloudflare
    /// Turnstile captcha on sign-in links and the contact form. Off when unset.
    pub turnstile: Option<Turnstile>,
    /// `WEB_SERVER_KEY` (at least 32 characters, `openssl rand -hex 32`; the web app has the
    /// same): sent as `X-Web-Key` by the web server's own reads of the public pages, which then
    /// do not count against the per-IP page limit (every one comes from one address). Unset:
    /// no one is exempt.
    pub web_server_key: Option<String>,
    /// `CONTACT_TO`, normalized: where `POST /v1/contact` mails messages. Off when unset.
    pub contact_to: Option<String>,
    /// `ADMIN_EMAILS`, comma-separated and normalized: users who may read `/v1/admin/*`.
    /// Empty when unset.
    pub admin_emails: Vec<String>,
    /// `REVIEW_LOGIN_TOKEN`: turns on `GET /review-login/{token}`, a sign-in to a fixed demo
    /// account for app-store reviewers (Meta App Review). Unset, the route is a 404.
    pub review_login_token: Option<String>,
    /// `REVIEW_LOGIN_PASSWORD`: turns on `POST /auth/review-login`, the same demo account by
    /// address and password, for a reviewer who must be given a login.
    pub review_login_password: Option<String>,
    /// Where post media is stored while a post publishes. `S3_BUCKET`, `S3_ENDPOINT`,
    /// `S3_ACCESS_KEY_ID` and `S3_SECRET_ACCESS_KEY` (all or none; `S3_REGION`, default `auto`):
    /// an S3-compatible bucket, path-style (Cloudflare R2, AWS S3, MinIO). Else local disk at
    /// `MEDIA_DIR` (default `./media`, created when missing).
    pub media: Media,
    /// `THREADS_APP_ID` and `THREADS_APP_SECRET`: connecting Threads accounts, with the
    /// redirect URI `{BRAIN_URL}/connect/threads/callback`. Publishing with a connected
    /// account's token needs neither.
    pub threads: Threads,
    /// `LINKEDIN_CLIENT_ID` and `LINKEDIN_CLIENT_SECRET`: connecting LinkedIn profiles, with the
    /// redirect URI `{BRAIN_URL}/connect/linkedin/callback`. Publishing with a connected
    /// account's token needs neither. `LINKEDIN_PAGES_CLIENT_ID` and `LINKEDIN_PAGES_CLIENT_SECRET`:
    /// the second app, for Company Pages, with `{BRAIN_URL}/connect/linkedin-pages/callback`.
    pub linkedin: LinkedIn,
    /// `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` again: connecting YouTube channels, with the
    /// redirect URI `{BRAIN_URL}/connect/youtube/callback` (not the sign-in one). Publishing
    /// with a connected channel's token needs neither, but renewing it does.
    pub youtube: YouTube,
    /// `X_CLIENT_ID` and `X_CLIENT_SECRET`: connecting X accounts (OAuth 2.0 with PKCE), with the
    /// redirect URI `{BRAIN_URL}/connect/x/callback`. Renewing a token needs them too; posting
    /// with a live one does not.
    pub x: X,
    /// `TIKTOK_CLIENT_KEY` and `TIKTOK_CLIENT_SECRET`: connecting TikTok accounts, with the
    /// redirect URI `{BRAIN_URL}/connect/tiktok/callback`. Renewing a token needs them too;
    /// posting with a live one does not.
    pub tiktok: TikTok,
    /// Telegram: no app of ours. A team connects a chat with its own bot's token, which is
    /// stored sealed on the account. `TELEGRAM_API_URL` (default `https://api.telegram.org`)
    /// names another Bot API, such as a local Bot API server.
    pub telegram: crate::services::connectors::telegram::Telegram,
    /// `PINTEREST_APP_ID` and `PINTEREST_APP_SECRET`: connecting Pinterest accounts, with the
    /// redirect URI `{BRAIN_URL}/connect/pinterest/callback`. Renewing a token needs them too;
    /// posting with a live one does not. `PINTEREST_SANDBOX` sends the calls to Pinterest's
    /// test area, the only place an app with Trial access can make pins.
    pub pinterest: Pinterest,
    /// Mastodon: no app of its own to configure. SocialReins registers itself on each server an
    /// account is connected from (`mastodon_apps`), with the redirect URI
    /// `{BRAIN_URL}/connect/mastodon/callback/{server}`.
    pub mastodon: Mastodon,
    /// `META_APP_ID` and `META_APP_SECRET`: connecting Facebook Pages and Instagram accounts,
    /// with the redirect URI `{BRAIN_URL}/connect/meta/callback`, on Graph API
    /// `META_GRAPH_VERSION` (default `v26.0`). Publishing with a stored Page token needs neither.
    /// `META_HUMAN_AGENT=true` once Meta granted the app the Human Agent feature: a person's reply
    /// may then go out up to 7 days after the last message, with the HUMAN_AGENT tag.
    /// `META_WEBHOOK_VERIFY_TOKEN` turns on `GET /webhooks/meta` (the handshake when the webhook
    /// is registered in the Meta app); `POST /webhooks/meta` is signed with `META_APP_SECRET`.
    pub meta: meta::Meta,
    /// `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET` and `STRIPE_PRICE_SCHEDULER`,
    /// `STRIPE_PRICE_AUTOMATION` with their `_YEARLY` twins, and `STRIPE_PRICE_X100`,
    /// `STRIPE_PRICE_X500` (credit packs): Cloud checkout, the customer portal and `POST /webhooks/stripe`.
    /// Needed only with `BILLING_ENABLED`.
    pub stripe: crate::modules::billing::stripe::Stripe,
    /// `ANTHROPIC_API_KEY`: our key for AI steps in automations when a team has none of its
    /// own. On Cloud each such reply costs 1 `ai` credit; unset, only teams with a key get them.
    pub ai: crate::services::ai::Ai,
}

impl Config {
    /// Settings that start fine but are probably a slip, logged once at boot. `on_railway` is
    /// whether `RAILWAY_ENVIRONMENT` is set. Not errors: production runs with Stripe set and
    /// billing off on purpose until launch, which is why an admin can hide a warning
    /// (`services::config_warnings`).
    pub fn warnings(&self, on_railway: bool) -> Vec<String> {
        self.warning_items(on_railway)
            .into_iter()
            .map(|w| w.text)
            .collect()
    }

    /// The same warnings, each with the stable id a hidden one is remembered by.
    pub fn warning_items(&self, on_railway: bool) -> Vec<ConfigWarning> {
        let mut out: Vec<ConfigWarning> = Vec::new();
        out.extend(urls::warnings(
            &self.brain_url,
            &self.web_url,
            on_railway,
            self.trust_proxy,
            self.brain_proxy,
        ));
        if self.stripe.configured() && !self.billing_enabled {
            out.push(ConfigWarning::new("stripe_without_billing", "STRIPE_SECRET_KEY is set but BILLING_ENABLED is not: every team has every plan feature and unmetered use of our AI key (capped by AI_DAILY_CAP only)"));
        }
        if on_railway && !self.trust_proxy {
            out.push(ConfigWarning::new("trust_proxy_railway", "TRUST_PROXY is not true behind Railway's proxy: every visitor shares one address, so per-IP limits are global"));
        }
        if on_railway {
            out.extend(
                drain_warning(self.publish_drain.as_secs(), self.railway_draining)
                    .map(|(id, text)| ConfigWarning::new(id, text)),
            );
        }
        if self.review_login_token.is_some() {
            out.push(ConfigWarning::new("review_login_token", "REVIEW_LOGIN_TOKEN is set: a link signs in as the demo team's owner; remove it when the app review ends"));
        } else if self.review_login_password.is_some() {
            out.push(ConfigWarning::new("review_login_token", "REVIEW_LOGIN_PASSWORD is set: a password signs in as the demo team's owner; remove it when the app review ends"));
        }
        out
    }

    /// Turns on exactly the modules `list` names (`MODULES`), over every other switch.
    pub fn set_modules(&mut self, list: &str) -> Result<(), String> {
        for (key, on) in crate::modules::from_list(list)? {
            if key == "billing.enabled" {
                self.billing_enabled = on;
            }
            self.settings_env.insert(key.to_owned(), on.to_string());
        }
        self.modules_locked = true;
        Ok(())
    }

    pub fn from_env() -> Result<Self, String> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let database_url = var("DATABASE_URL").ok_or("missing required variable: DATABASE_URL")?;
        let database_max_connections = max_connections(var("DATABASE_MAX_CONNECTIONS"))?;
        let laravel_max_connections = laravel_max_connections(var("DB_MAX_CONNECTIONS"))?;
        let database_statement_timeout = timeout_seconds(
            var("DATABASE_STATEMENT_TIMEOUT_SECONDS"),
            "DATABASE_STATEMENT_TIMEOUT_SECONDS",
            300,
        )?;
        let database_idle_in_transaction_timeout = timeout_seconds(
            var("DATABASE_IDLE_IN_TRANSACTION_TIMEOUT_SECONDS"),
            "DATABASE_IDLE_IN_TRANSACTION_TIMEOUT_SECONDS",
            1800,
        )?;
        let publish_drain =
            std::time::Duration::from_secs(publish_drain(var("PUBLISH_DRAIN_SECONDS"))?);
        let inbox_retention_days = inbox_retention_days(var("INBOX_RETENTION_DAYS"))?;
        let team_storage_bytes = team_storage_bytes(var("TEAM_STORAGE_BYTES"))?;
        let port = match var("PORT") {
            Some(p) => p.parse().map_err(|_| "PORT: not a port number")?,
            None => 8080,
        };
        let flag = |name: &str| match var(name).as_deref() {
            None | Some("false") => Ok(false),
            Some("true") => Ok(true),
            Some(_) => Err(format!("{name}: expected true or false")),
        };
        let from = || var("MAIL_FROM").ok_or("MAIL_FROM: required when mail is configured");
        let mailer = match (var("RESEND_API_KEY"), var("SMTP_URL")) {
            (Some(key), _) => Mailer::resend(&key, &from()?)?,
            (None, Some(url)) => Mailer::smtp(&url, &from()?)?,
            (None, None) if flag("MAIL_LOG")? => Mailer::Log,
            // Mail may still be saved in the admin panel (Admin > Settings > Email), which is read
            // after this, so no variable is no reason to stop. Never the log, though: a lost
            // `RESEND_API_KEY` must not quietly put sign-in links there. `run` warns when the saved
            // settings give no mail either, and every send then fails (`mail::NOT_SET_UP`).
            (None, None) => Mailer::Off,
        };
        let web_url = base_url("WEB_URL", var("WEB_URL"), "http://localhost:3000")?;
        // Default: the web app only.
        let short_link_base = base_url("SHORT_LINK_BASE", var("SHORT_LINK_BASE"), &web_url)?;
        let origins = var("CORS_ORIGINS").unwrap_or_else(|| origin(&web_url).into());
        let rp_origin = var("PASSKEY_RP_ORIGIN").unwrap_or_else(|| origin(&web_url).into());
        let webauthn = webauthn(var("PASSKEY_RP_ID"), &rp_origin)?;
        let cipher = cipher(var("ENCRYPTION_KEY"))?;
        let google = match (var("GOOGLE_CLIENT_ID"), var("GOOGLE_CLIENT_SECRET")) {
            (Some(id), Some(secret)) => Some(Google::new(&id, &secret)?),
            (None, None) => None,
            _ => {
                return Err("GOOGLE_CLIENT_ID and GOOGLE_CLIENT_SECRET: set both or neither".into())
            }
        };
        let turnstile = match (var("TURNSTILE_SITE_KEY"), var("TURNSTILE_SECRET_KEY")) {
            (Some(site), Some(secret)) => Some(Turnstile::new(&site, &secret)?),
            (None, None) => None,
            _ => {
                return Err(
                    "TURNSTILE_SITE_KEY and TURNSTILE_SECRET_KEY: set both or neither".into(),
                )
            }
        };
        let contact_to = var("CONTACT_TO")
            .map(|e| {
                socialreins_core::email::normalize(&e).ok_or("CONTACT_TO: not an email address")
            })
            .transpose()?;
        let mut config = Self {
            database_url,
            database_max_connections,
            laravel_max_connections,
            database_statement_timeout,
            database_idle_in_transaction_timeout,
            publish_drain,
            railway_draining: var("RAILWAY_DEPLOYMENT_DRAINING_SECONDS")
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0),
            inbox_retention_days,
            team_storage_bytes,
            port,
            cors_origins: parse_origins(&origins)?,
            git_commit: var("RAILWAY_GIT_COMMIT_SHA")
                .or_else(|| var("GIT_COMMIT"))
                .unwrap_or_else(|| "dev".into()),
            app_version: var("APP_VERSION").unwrap_or_else(|| "dev".into()),
            update_url: crate::services::updates::URL.into(),
            trust_proxy: flag("TRUST_PROXY")?,
            accept_new_encryption_key: flag("ACCEPT_NEW_ENCRYPTION_KEY")?,
            terms_required: match var("TERMS_REQUIRED").as_deref() {
                None | Some("true") => true,
                Some("false") => false,
                Some(_) => return Err("TERMS_REQUIRED: expected true or false".into()),
            },
            brain_url: base_url("BRAIN_URL", var("BRAIN_URL"), "http://localhost:8080")?,
            brain_proxy: var("BRAIN_PROXY_URL").is_some(),
            web_url,
            short_link_base,
            registration_disabled: flag("REGISTRATION_DISABLED")?,
            billing_enabled: flag("BILLING_ENABLED")?,
            modules_locked: false,
            owner_email: owner_email(var("OWNER_EMAIL"))?,
            signup_domains: signup_domains(var("SIGNUP_DOMAINS"))?,
            signup_env_set: signup_env_set(
                var("REGISTRATION_DISABLED").as_deref(),
                var("SIGNUP_DOMAINS").as_deref(),
            ),
            mailer,
            resend_endpoint: crate::mail::RESEND_API.into(),
            settings_env: crate::services::settings::DEFS
                .iter()
                .filter_map(|d| var(d.env).map(|v| (d.key.to_owned(), v.trim().to_owned())))
                .collect(),
            webauthn,
            cipher: Arc::new(cipher),
            bluesky: Bluesky::new(BLUESKY_APPVIEW, PLC_DIRECTORY)?,
            google,
            turnstile,
            web_server_key: web_server_key(var("WEB_SERVER_KEY"))?,
            contact_to,
            admin_emails: admin_emails(var("ADMIN_EMAILS"))?,
            review_login_token: review_login_token(var("REVIEW_LOGIN_TOKEN"))?,
            review_login_password: review_login_password(var("REVIEW_LOGIN_PASSWORD"))?,
            media: {
                let mut media = Media::new(media_store(var)?, false);
                media.max_bytes = media_max_bytes(var("MEDIA_MAX_BYTES"))?;
                media.dir = var("S3_BUCKET").is_none().then(|| media_dir(var).into());
                media
            },
            threads: {
                let mut threads =
                    Threads::new(var("THREADS_APP_ID").zip(var("THREADS_APP_SECRET")))?;
                threads.webhook_token = var("THREADS_WEBHOOK_VERIFY_TOKEN");
                threads
            },
            linkedin: {
                let mut linkedin =
                    LinkedIn::new(var("LINKEDIN_CLIENT_ID").zip(var("LINKEDIN_CLIENT_SECRET")))?;
                linkedin
                    .pages_app_cell()
                    .set(var("LINKEDIN_PAGES_CLIENT_ID").zip(var("LINKEDIN_PAGES_CLIENT_SECRET")));
                linkedin.community_api = flag("LINKEDIN_COMMUNITY_API")?;
                linkedin
            },
            youtube: {
                let mut youtube =
                    YouTube::new(var("GOOGLE_CLIENT_ID").zip(var("GOOGLE_CLIENT_SECRET")))?;
                youtube.inbox_units = inbox_units(var("YOUTUBE_INBOX_UNITS"))?;
                youtube
            },
            x: {
                let mut x = X::new(var("X_CLIENT_ID").zip(var("X_CLIENT_SECRET")))?;
                x.post_stats = flag("X_POST_STATS")?;
                x.stats_reads = x_stats_reads(var("X_STATS_MONTHLY_READS"))?;
                x
            },
            telegram: crate::services::connectors::telegram::Telegram::new(&base_url(
                "TELEGRAM_API_URL",
                var("TELEGRAM_API_URL"),
                crate::services::connectors::telegram::API_URL,
            )?)?,
            tiktok: {
                let mut tiktok =
                    TikTok::new(var("TIKTOK_CLIENT_KEY").zip(var("TIKTOK_CLIENT_SECRET")))?;
                tiktok.video_list = flag("TIKTOK_VIDEO_LIST")?;
                tiktok
            },
            pinterest: Pinterest::new(var("PINTEREST_APP_ID").zip(var("PINTEREST_APP_SECRET")))?
                .sandbox(flag("PINTEREST_SANDBOX")?),
            mastodon: Mastodon::new()?,
            meta: {
                let mut meta = meta::Meta::new(
                    var("META_APP_ID").zip(var("META_APP_SECRET")),
                    &var("META_GRAPH_VERSION").unwrap_or_else(|| meta::DEFAULT_VERSION.into()),
                )?;
                meta.webhook_token = var("META_WEBHOOK_VERIFY_TOKEN");
                meta.human_agent = var("META_HUMAN_AGENT").is_some_and(|v| v == "true");
                meta
            },
            stripe: crate::modules::billing::stripe::Stripe::new(
                var("STRIPE_SECRET_KEY"),
                var("STRIPE_WEBHOOK_SECRET"),
                [
                    ("scheduler", "month", var("STRIPE_PRICE_SCHEDULER")),
                    ("automation", "month", var("STRIPE_PRICE_AUTOMATION")),
                    ("scheduler", "year", var("STRIPE_PRICE_SCHEDULER_YEARLY")),
                    ("automation", "year", var("STRIPE_PRICE_AUTOMATION_YEARLY")),
                ],
                [
                    ("x100", var("STRIPE_PRICE_X100")),
                    ("x500", var("STRIPE_PRICE_X500")),
                ],
            )?
            .with_agency(
                var("STRIPE_PRICE_AGENCY"),
                var("STRIPE_PRICE_AGENCY_YEARLY"),
            )?,
            ai: {
                let mut ai = crate::services::ai::Ai::new(var("ANTHROPIC_API_KEY"))?;
                ai.daily_cap = ai_daily_cap(var("AI_DAILY_CAP"))?;
                ai
            },
        };
        if let Some(list) = var("MODULES") {
            config.set_modules(&list)?;
        }
        Ok(config)
    }
}

/// `OWNER_EMAIL`, trimmed and lowercased like every sign-in email, so it matches in any case.
fn owner_email(raw: Option<String>) -> Result<Option<String>, &'static str> {
    raw.map(|e| socialreins_core::email::normalize(&e).ok_or("OWNER_EMAIL: not an email address"))
        .transpose()
}

/// Whether the environment sets the sign-up rules itself: `REGISTRATION_DISABLED` or
/// `SIGNUP_DOMAINS` is there with a value, even the default one (`REGISTRATION_DISABLED=false` is
/// a choice for an open server). Blank is the same as unset, as everywhere else in `from_env`.
pub(crate) fn signup_env_set(registration_disabled: Option<&str>, domains: Option<&str>) -> bool {
    [registration_disabled, domains]
        .into_iter()
        .flatten()
        .any(|v| !v.trim().is_empty())
}

/// `SIGNUP_DOMAINS`: comma-separated, each trimmed and lowercased; blank entries are skipped.
/// Blank means open. Otherwise every entry must be a plain domain or, with an `@`, an email
/// address (normalized like `OWNER_EMAIL`), and at least one must be given, so a typo fails at
/// startup instead of silently closing or opening sign-up.
fn signup_domains(raw: Option<String>) -> Result<Vec<String>, String> {
    let raw = raw.unwrap_or_default();
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let domains: Vec<String> = raw
        .split(',')
        .map(|d| d.trim().to_lowercase())
        .filter(|d| !d.is_empty())
        .collect();
    if domains.is_empty() {
        return Err("SIGNUP_DOMAINS: no domain given".into());
    }
    domains.iter().map(|d| signup_entry(d)).collect()
}

/// One trimmed, lowercased `SIGNUP_DOMAINS` entry, checked: a plain domain or, with an `@`, an
/// email address. Also checks the entries saved from the admin console.
pub(crate) fn signup_entry(d: &str) -> Result<String, String> {
    if d.contains('@') {
        return socialreins_core::email::normalize(d)
            .ok_or_else(|| "SIGNUP_DOMAINS: an entry with @ is not an email address".into());
    }
    let plain = !d.chars().any(char::is_whitespace) && d.split('.').all(|label| !label.is_empty());
    if !plain {
        return Err(format!("SIGNUP_DOMAINS: not a plain domain: {d}"));
    }
    Ok(d.to_owned())
}

/// A review login token shorter than this is refused at start: the link is the whole credential.
const MIN_REVIEW_TOKEN_LEN: usize = 32;

/// `REVIEW_LOGIN_TOKEN`: unset, or at least `MIN_REVIEW_TOKEN_LEN` characters (`openssl rand -hex 32`).
fn review_login_token(raw: Option<String>) -> Result<Option<String>, String> {
    match raw {
        Some(t) if t.chars().count() < MIN_REVIEW_TOKEN_LEN => Err(format!(
            "REVIEW_LOGIN_TOKEN: needs at least {MIN_REVIEW_TOKEN_LEN} characters, \
             e.g. `openssl rand -hex 32`"
        )),
        t => Ok(t),
    }
}

/// A review password shorter than this is refused at start.
const MIN_REVIEW_PASSWORD_LEN: usize = 16;

/// `REVIEW_LOGIN_PASSWORD`: unset, or at least `MIN_REVIEW_PASSWORD_LEN` characters.
fn review_login_password(raw: Option<String>) -> Result<Option<String>, String> {
    match raw {
        Some(p) if p.chars().count() < MIN_REVIEW_PASSWORD_LEN => Err(format!(
            "REVIEW_LOGIN_PASSWORD: needs at least {MIN_REVIEW_PASSWORD_LEN} characters, \
             e.g. `openssl rand -hex 16`"
        )),
        p => Ok(p),
    }
}

/// `WEB_SERVER_KEY`: unset, or at least `MIN_REVIEW_TOKEN_LEN` characters.
fn web_server_key(raw: Option<String>) -> Result<Option<String>, String> {
    match raw {
        Some(t) if t.chars().count() < MIN_REVIEW_TOKEN_LEN => Err(format!(
            "WEB_SERVER_KEY: needs at least {MIN_REVIEW_TOKEN_LEN} characters, \
             e.g. `openssl rand -hex 32`"
        )),
        t => Ok(t),
    }
}

/// `ADMIN_EMAILS`: each address normalized like `OWNER_EMAIL`; blank entries are skipped.
fn admin_emails(raw: Option<String>) -> Result<Vec<String>, String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(|e| {
            socialreins_core::email::normalize(e)
                .ok_or_else(|| format!("ADMIN_EMAILS: not an email address: {e}"))
        })
        .collect()
}

/// `PUBLISH_DRAIN_SECONDS`: 10 to 3000, default 120 (`publish::DRAIN`).
fn publish_drain(value: Option<String>) -> Result<u64, String> {
    match value.map(|v| v.trim().parse::<u64>()) {
        None => Ok(crate::services::publish::DRAIN.as_secs()),
        Some(Ok(n)) if (10..=3000).contains(&n) => Ok(n),
        Some(_) => Err("PUBLISH_DRAIN_SECONDS: a number from 10 to 3000".into()),
    }
}

/// A deploy must never cut a post mid-publish, or it fails as "may have posted": the drain has
/// to outlast the longest a claimed post may run (`publish::STUCK_MINUTES`), and Railway's grace
/// has to outlast the drain.
fn drain_warning(drain: u64, railway: u64) -> Option<(&'static str, &'static str)> {
    if railway <= drain {
        Some(("railway_drain_short", "RAILWAY_DEPLOYMENT_DRAINING_SECONDS is not above PUBLISH_DRAIN_SECONDS: a deploy kills brain before the posts it is publishing finish, and they fail as may have posted"))
    } else if drain < crate::services::publish::STUCK_MINUTES as u64 * 60 {
        Some(("publish_drain_short", "PUBLISH_DRAIN_SECONDS is under publish::STUCK_MINUTES: a deploy can cut a long upload, which then fails as may have posted"))
    } else {
        None
    }
}

/// `INBOX_RETENTION_DAYS`'s default: a year of inbox history.
pub(crate) const DEFAULT_INBOX_RETENTION_DAYS: i64 = 365;

/// The most `INBOX_RETENTION_DAYS` may be: ten years.
pub(crate) const MAX_INBOX_RETENTION_DAYS: i64 = 3650;

/// `INBOX_RETENTION_DAYS`: 0 (keep everything) to 3650, default 365.
fn inbox_retention_days(value: Option<String>) -> Result<i64, String> {
    match value.map(|v| v.trim().parse::<i64>()) {
        None => Ok(DEFAULT_INBOX_RETENTION_DAYS),
        Some(Ok(n)) if (0..=MAX_INBOX_RETENTION_DAYS).contains(&n) => Ok(n),
        Some(_) => {
            Err("INBOX_RETENTION_DAYS: a number of days from 0 to 3650, 0 keeps everything".into())
        }
    }
}

/// `DATABASE_MAX_CONNECTIONS`: 5 to 500, default 20.
fn max_connections(value: Option<String>) -> Result<u32, String> {
    match value.map(|v| v.trim().parse::<u32>()) {
        None => Ok(20),
        Some(Ok(n)) if (5..=500).contains(&n) => Ok(n),
        Some(_) => Err("DATABASE_MAX_CONNECTIONS: a number from 5 to 500".into()),
    }
}

/// `DB_MAX_CONNECTIONS`: the Laravel connection's pool, 1 to 100.
fn laravel_max_connections(value: Option<String>) -> Result<u32, String> {
    match value.map(|v| v.trim().parse::<u32>()) {
        None => Ok(5),
        Some(Ok(n)) if (1..=100).contains(&n) => Ok(n),
        Some(_) => Err("DB_MAX_CONNECTIONS: a number from 1 to 100".into()),
    }
}

/// A database timeout in seconds: 0 is none, else 5 to 86400 (a day).
fn timeout_seconds(value: Option<String>, name: &str, default: u64) -> Result<u64, String> {
    match value.map(|v| v.trim().parse::<u64>()) {
        None => Ok(default),
        Some(Ok(0)) => Ok(0),
        Some(Ok(n)) if (5..=86_400).contains(&n) => Ok(n),
        Some(_) => Err(format!("{name}: 0, or a number of seconds from 5 to 86400")),
    }
}

/// `MEDIA_MAX_BYTES`: the largest video stored, in bytes. Default and most: 1 GiB
/// (`media::MAX_BYTES`), which saving a post checks against whatever this says.
fn media_max_bytes(value: Option<String>) -> Result<usize, String> {
    let max = crate::services::media::MAX_BYTES;
    match value.map(|v| v.trim().parse::<usize>()) {
        None => Ok(max),
        Some(Ok(n)) if (1..=max).contains(&n) => Ok(n),
        Some(_) => Err(format!(
            "MEDIA_MAX_BYTES: a number of bytes from 1 to {max}"
        )),
    }
}

/// `TEAM_STORAGE_BYTES`: the bytes of uploads a team without a budget of its own may keep,
/// default 5 GiB (`DEFAULT_TEAM_STORAGE_BYTES`). 0 is unlimited; a value past the most
/// (`uploads::MAX_STORAGE_BYTES`, 1 TiB, the console's own limit) is refused at start, so a typo
/// fails there instead of silently capping or uncapping every team.
fn team_storage_bytes(value: Option<String>) -> Result<i64, String> {
    let max = crate::http::handlers::uploads::MAX_STORAGE_BYTES;
    match value.map(|v| v.trim().parse::<i64>()) {
        None => Ok(DEFAULT_TEAM_STORAGE_BYTES),
        Some(Ok(n)) if (0..=max).contains(&n) => Ok(n),
        Some(_) => Err(format!(
            "TEAM_STORAGE_BYTES: 0 (unlimited), or a number of bytes from 1 to {max} (1 TiB)"
        )),
    }
}

/// `YOUTUBE_INBOX_UNITS`: YouTube quota units a day all channels together may spend reading and
/// answering comments, 0 to 10,000 (default 4,000 of Google's 10,000 a day).
fn inbox_units(value: Option<String>) -> Result<i64, String> {
    match value.map(|v| v.trim().parse::<i64>()) {
        None => Ok(crate::services::connectors::youtube::DEFAULT_INBOX_UNITS),
        Some(Ok(n)) if (0..=10_000).contains(&n) => Ok(n),
        Some(_) => Err("YOUTUBE_INBOX_UNITS: a number of units from 0 to 10000".into()),
    }
}

/// `X_STATS_MONTHLY_READS`: X posts all accounts together may have read for their stats in a UTC
/// month, 0 to 1,000,000 (default 1,000, about $5 at X's price).
fn x_stats_reads(value: Option<String>) -> Result<i64, String> {
    match value.map(|v| v.trim().parse::<i64>()) {
        None => Ok(crate::services::connectors::x::DEFAULT_STATS_READS),
        Some(Ok(n)) if (0..=1_000_000).contains(&n) => Ok(n),
        Some(_) => Err("X_STATS_MONTHLY_READS: a number of posts from 0 to 1000000".into()),
    }
}

/// `AI_DAILY_CAP`: AI calls a team a day on `ANTHROPIC_API_KEY` while billing is off, 0 to 100,000
/// (default 200, 0 for none: a self-hoster paying for their own key may want that).
fn ai_daily_cap(value: Option<String>) -> Result<i64, String> {
    match value.map(|v| v.trim().parse::<i64>()) {
        None => Ok(crate::services::ai::DEFAULT_DAILY_CAP),
        Some(Ok(n)) if (0..=100_000).contains(&n) => Ok(n),
        Some(_) => Err("AI_DAILY_CAP: a number of calls from 0 to 100000".into()),
    }
}

/// `MEDIA_DIR`: where media is kept when no bucket is set.
fn media_dir(var: impl Fn(&str) -> Option<String>) -> String {
    var("MEDIA_DIR").unwrap_or_else(|| "./media".into())
}

/// The media store `Config::media` describes.
fn media_store(var: impl Fn(&str) -> Option<String>) -> Result<Arc<dyn ObjectStore>, String> {
    let s3 = [
        "S3_BUCKET",
        "S3_ENDPOINT",
        "S3_ACCESS_KEY_ID",
        "S3_SECRET_ACCESS_KEY",
    ]
    .map(&var);
    match s3 {
        [Some(bucket), Some(endpoint), Some(key_id), Some(secret)] => s3_store(
            &crate::services::settings::S3Params {
                bucket,
                endpoint,
                key_id,
                secret,
                region: var("S3_REGION").unwrap_or_else(|| "auto".into()),
            },
            crate::services::media::STORE_TIMEOUT,
            None,
        ),
        [None, None, None, None] => {
            let dir = media_dir(&var);
            std::fs::create_dir_all(&dir).map_err(|e| format!("MEDIA_DIR: {e}"))?;
            let local =
                LocalFileSystem::new_with_prefix(&dir).map_err(|e| format!("MEDIA_DIR: {e}"))?;
            Ok(Arc::new(local.with_automatic_cleanup(true)))
        }
        _ => Err(
            "S3_BUCKET, S3_ENDPOINT, S3_ACCESS_KEY_ID and S3_SECRET_ACCESS_KEY: set all \
                  or none"
                .into(),
        ),
    }
}

/// An S3-compatible bucket as media storage. A request, and its retries, may take `timeout`
/// (`None` retries as many times as object_store's default, `Some(n)` stops after `n`).
pub fn s3_store(
    p: &crate::services::settings::S3Params,
    timeout: std::time::Duration,
    max_retries: Option<usize>,
) -> Result<Arc<dyn ObjectStore>, String> {
    let mut retry = object_store::RetryConfig {
        retry_timeout: timeout,
        ..Default::default()
    };
    if let Some(n) = max_retries {
        retry.max_retries = n;
    }
    let s3 = AmazonS3Builder::new()
        .with_bucket_name(&p.bucket)
        .with_endpoint(&p.endpoint)
        .with_region(&p.region)
        .with_access_key_id(&p.key_id)
        .with_secret_access_key(&p.secret)
        // 0.14 deletes with the bulk `POST ?delete`; keep the plain `DELETE /key` R2 has always had.
        .with_disable_bulk_delete(true)
        // object_store's defaults (30 s a request, retries within 180 s) end a read
        // of a large video early: a request, and its retries, may take what the
        // largest file takes at the slowest speed a download may have.
        .with_client_options(object_store::ClientOptions::new().with_timeout(timeout))
        .with_retry(retry)
        .build()
        .map_err(|e| format!("S3_BUCKET: {e}"))?;
    Ok(Arc::new(s3))
}

/// `ENCRYPTION_KEY`: brain does not start without a valid one.
fn cipher(key: Option<String>) -> Result<Cipher, &'static str> {
    let key = key.ok_or(
        "missing required variable: ENCRYPTION_KEY (generate one: openssl rand -base64 32)",
    )?;
    Cipher::from_base64(&key).ok_or("ENCRYPTION_KEY: expected 32 bytes, base64")
}

fn base_url(name: &str, value: Option<String>, default: &str) -> Result<String, String> {
    let url = value.unwrap_or_else(|| default.into());
    let url = url.trim().trim_end_matches('/');
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("{name}: expected an http:// or https:// URL"));
    }
    Ok(url.into())
}

fn webauthn(rp_id: Option<String>, rp_origin: &str) -> Result<Arc<Webauthn>, String> {
    let url = Url::parse(rp_origin).map_err(|_| "PASSKEY_RP_ORIGIN: not a URL")?;
    // A passkey belongs to a domain name, never to an IP address. An install reached by address (a
    // home network) still has to start: the relying party is then a name no such browser is on, so
    // passkeys stay out of use and email links work.
    if rp_id.is_none() && urls::host(rp_origin).is_some_and(|h| h.parse::<IpAddr>().is_ok()) {
        return webauthn(None, "http://localhost");
    }
    let rp_id = rp_id.unwrap_or_else(|| url.host_str().unwrap_or_default().into());
    WebauthnBuilder::new(&rp_id, &url)
        .and_then(|b| b.rp_name("SocialReins").build())
        .map(Arc::new)
        .map_err(|_| {
            "PASSKEY_RP_ID: must be the host of PASSKEY_RP_ORIGIN or a parent domain".into()
        })
}

/// `scheme://host[:port]` of an absolute URL, e.g. the origin a browser sends for it.
pub fn origin(url: &str) -> &str {
    let host_start = url.find("://").map_or(0, |i| i + 3);
    url[host_start..]
        .find(['/', '?', '#'])
        .map_or(url, |end| &url[..host_start + end])
}

/// Comma-separated origins, e.g. `https://a.com, http://localhost:3000`.
fn parse_origins(list: &str) -> Result<Vec<HeaderValue>, String> {
    list.split(',')
        .map(str::trim)
        .filter(|o| !o.is_empty())
        .map(|o| HeaderValue::from_str(o).map_err(|_| format!("CORS_ORIGINS: invalid origin {o}")))
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_publish_drain_defaults_to_two_minutes_and_is_bounded() {
        let drain = |v: &str| super::publish_drain(Some(v.into()));
        assert_eq!(super::publish_drain(None), Ok(120));
        assert_eq!(drain(" 540 "), Ok(540));
        for bad in ["9", "3001", "-1", "soon", ""] {
            assert!(drain(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_drain_shorter_than_the_longest_publish_or_railways_grace_is_warned() {
        let full = crate::services::publish::STUCK_MINUTES as u64 * 60;
        assert_eq!(super::drain_warning(full, full + 60), None);
        let (id, text) = super::drain_warning(full, 0).unwrap();
        assert_eq!(id, "railway_drain_short");
        assert!(text.starts_with("RAILWAY_"));
        assert!(super::drain_warning(full, full)
            .unwrap()
            .1
            .starts_with("RAILWAY_"));
        let (id, text) = super::drain_warning(540, 600).unwrap();
        assert_eq!(id, "publish_drain_short");
        assert!(text.starts_with("PUBLISH_"));
    }

    #[test]
    fn inbox_retention_is_a_year_by_default_and_zero_keeps_everything() {
        let days = |v: &str| super::inbox_retention_days(Some(v.into()));
        assert_eq!(super::inbox_retention_days(None), Ok(365));
        assert_eq!(days("0"), Ok(0));
        assert_eq!(days(" 30 "), Ok(30));
        assert_eq!(days("3650"), Ok(3650));
        for bad in ["-1", "3651", "soon", ""] {
            assert!(days(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pool_size_defaults_to_20_and_is_bounded() {
        let size = |v: &str| super::max_connections(Some(v.into()));
        assert_eq!(super::max_connections(None), Ok(20));
        assert_eq!(size(" 35 "), Ok(35));
        assert_eq!(size("5"), Ok(5));
        for bad in ["4", "1", "0", "501", "-3", "many", ""] {
            assert!(size(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn database_timeouts_are_zero_or_five_seconds_to_a_day() {
        let t = |v: Option<&str>| super::timeout_seconds(v.map(Into::into), "X", 300);
        assert_eq!(t(None), Ok(300));
        assert_eq!(t(Some("0")), Ok(0));
        assert_eq!(t(Some(" 5 ")), Ok(5));
        assert_eq!(t(Some("86400")), Ok(86_400));
        for bad in ["1", "4", "86401", "-1", "soon", ""] {
            assert!(t(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn review_token_needs_32_characters() {
        assert_eq!(super::review_login_token(None), Ok(None));
        assert!(super::review_login_token(Some("a".repeat(31))).is_err());
        let ok = Some("a".repeat(32));
        assert_eq!(super::review_login_token(ok.clone()), Ok(ok));
    }

    #[test]
    fn origins_split_and_trim() {
        let o = super::parse_origins(" https://a.com ,http://localhost:3000,").unwrap();
        assert_eq!(o, ["https://a.com", "http://localhost:3000"]);
    }

    #[test]
    fn origin_drops_the_path() {
        assert_eq!(
            super::origin("https://a.com:8443/x/y?z"),
            "https://a.com:8443"
        );
        assert_eq!(
            super::origin("http://localhost:3000"),
            "http://localhost:3000"
        );
        assert_eq!(
            super::origin("https://a.com.evil.test/"),
            "https://a.com.evil.test"
        );
    }

    #[test]
    fn passkey_rp_id_must_cover_the_origin() {
        assert!(super::webauthn(None, "http://localhost:3000").is_ok());
        let id = |v: &str| super::webauthn(Some(v.into()), "https://app.example.com");
        assert!(id("example.com").is_ok());
        assert!(id("other.com").is_err());
        assert!(id("ample.com").is_err());
    }

    #[test]
    fn an_ip_address_as_the_web_address_starts_without_passkeys() {
        for url in [
            "http://192.168.1.10:3000",
            "https://203.0.113.9",
            "http://127.0.0.1:3000",
            "http://[::1]:3000",
        ] {
            assert!(super::webauthn(None, url).is_ok(), "{url}");
        }
        // An id someone chose is still held to the origin.
        assert!(super::webauthn(Some("example.com".into()), "http://192.168.1.10:3000").is_err());
    }

    #[test]
    fn owner_email_is_normalized_and_checked() {
        let owner = |v: &str| super::owner_email(Some(v.into()));
        assert_eq!(
            owner(" Me@Example.COM ").unwrap().as_deref(),
            Some("me@example.com")
        );
        assert!(owner("not-an-email").is_err());
        assert_eq!(super::owner_email(None).unwrap(), None);
    }

    #[test]
    fn the_env_sets_the_signup_rules_when_either_variable_has_a_value() {
        let set = super::signup_env_set;
        // Neither: a server nobody has decided for.
        assert!(!set(None, None));
        // Blank is unset, as everywhere else in `from_env`.
        assert!(!set(Some(""), Some("  ")));
        // Either one, even at its default: `false` is the operator saying "open".
        assert!(set(Some("false"), None));
        assert!(set(Some("true"), None));
        assert!(set(None, Some("socialreins.com")));
        assert!(set(Some("false"), Some("a.test, b.test")));
        assert!(set(Some(""), Some("a.test")));
    }

    #[test]
    fn signup_domains_split_and_lowercase() {
        let domains = |v: &str| super::signup_domains(Some(v.into()));
        assert_eq!(
            domains(" Example.org, ,socialreins.com,").unwrap(),
            ["example.org", "socialreins.com"]
        );
        assert_eq!(
            domains("example.org, Jane.Doe+x@Example.COM ").unwrap(),
            ["example.org", "jane.doe+x@example.com"]
        );
        assert!(super::signup_domains(None).unwrap().is_empty());
        assert!(domains("  ").unwrap().is_empty());
        for bad in [
            " , ",
            "@example.org",
            "me@",
            "me@@example.org",
            "me@you@example.org",
            "me@example",
            "example.org, me@bad..dev",
            ".example.org",
            "example.org.",
            "example..org",
            "har un.dev",
        ] {
            assert!(domains(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn admin_emails_split_and_normalize() {
        let admins = |v: &str| super::admin_emails(Some(v.into()));
        assert_eq!(
            admins(" A@Example.com, ,b@example.com,").unwrap(),
            ["a@example.com", "b@example.com"]
        );
        assert!(admins("a@example.com,nope").is_err());
        assert!(super::admin_emails(None).unwrap().is_empty());
    }

    #[test]
    fn encryption_key_is_required_and_checked() {
        assert!(super::cipher(None).is_err());
        assert!(super::cipher(Some("c2hvcnQ=".into())).is_err());
        let key = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
        assert!(super::cipher(Some(key.into())).is_ok());
    }

    #[test]
    fn media_is_on_disk_unless_the_whole_bucket_is_set() {
        let dir = std::env::temp_dir().join(format!("media-{}", uuid::Uuid::now_v7()));
        let dir = dir.to_str().unwrap().to_owned();
        let with = |pairs: &[(&str, &str)], dir: &str| {
            let mut vars: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            vars.push(("MEDIA_DIR".into(), dir.to_owned()));
            super::media_store(move |n: &str| {
                vars.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone())
            })
        };
        let local = with(&[], &dir).ok().unwrap();
        assert!(local.to_string().contains("LocalFileSystem"), "{local}");
        assert!(std::path::Path::new(&dir).is_dir());
        let full = [
            ("S3_BUCKET", "media"),
            ("S3_ENDPOINT", "https://acct.r2.cloudflarestorage.com"),
            ("S3_ACCESS_KEY_ID", "id"),
            ("S3_SECRET_ACCESS_KEY", "secret"),
        ];
        let s3 = with(&full, &dir).ok().unwrap();
        assert!(s3.to_string().contains("media"), "{s3}");
        for n in 0..full.len() {
            let mut partial = full.to_vec();
            partial.remove(n);
            assert!(with(&partial, &dir).is_err(), "without {}", full[n].0);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_largest_video_is_a_gib_unless_lowered() {
        let max = |v: &str| super::media_max_bytes(Some(v.into()));
        assert_eq!(super::media_max_bytes(None), Ok(1 << 30));
        assert_eq!(max("300000000"), Ok(300_000_000));
        assert_eq!(max(" 1073741824 "), Ok(1 << 30));
        for bad in ["0", "1073741825", "1GB", "-5"] {
            assert!(max(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_team_keeps_five_gib_of_uploads_unless_set_otherwise() {
        let size = |v: &str| super::team_storage_bytes(Some(v.into()));
        assert_eq!(super::team_storage_bytes(None), Ok(5 << 30));
        assert_eq!(size("300000000"), Ok(300_000_000));
        assert_eq!(size(" 5368709120 "), Ok(5 << 30));
        // 0 is unlimited, and 1 TiB is still a number of bytes.
        assert_eq!(size("0"), Ok(0));
        assert_eq!(size("1099511627776"), Ok(1 << 40));
        for bad in ["-1", "1099511627777", "5GB", "1.5"] {
            assert!(size(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn base_urls_drop_the_trailing_slash_and_need_a_scheme() {
        let url = |v: &str| super::base_url("X", Some(v.into()), "http://d");
        assert_eq!(url("https://a.com/").unwrap(), "https://a.com");
        assert!(url("a.com").is_err());
        assert_eq!(super::base_url("X", None, "http://d").unwrap(), "http://d");
    }
}
