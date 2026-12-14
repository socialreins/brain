use std::sync::Arc;

use crate::database::DatabaseConnection;
use axum::http::HeaderValue;
use socialreins_core::crypto::Cipher;
use webauthn_rs::Webauthn;

use crate::{config::Config, mail::Mailer};

use crate::services::connectors::bluesky::Bluesky;

use crate::services::provider_apps::{Live, ProviderApps, Wiring};

use crate::services::rate_limit::RateLimiter;

#[derive(Clone)]
pub struct AppState {
    pub db: DatabaseConnection,
    pub git_commit: String,
    /// `TRUST_PROXY`: take the client IP from `X-Forwarded-For` (see `rate_limit::ClientIp`).
    pub trust_proxy: bool,
    /// `TERMS_REQUIRED`: whether sign-in asks for the Terms (`Config::terms_required`).
    pub terms_required: bool,
    /// Per-IP limit on `POST /v1/waitlist`.
    pub waitlist_limiter: Arc<RateLimiter>,
    /// Per-IP limit shared by `POST /auth/link` and `POST /auth/magic`.
    pub magic_link_limiter: Arc<RateLimiter>,
    /// Per-IP limit on every passkey and Google sign-in attempt.
    pub login_limiter: Arc<RateLimiter>,
    /// Per-user burst limit on `POST /v1/team/invitations`, each of which sends an email. The
    /// daily caps live in Postgres (`rate_limit::daily_reserve`).
    pub invitation_limiter: Arc<RateLimiter>,
    /// Per-user burst limit on `POST /v1/connections/bluesky`, each of which tries a password
    /// on a Bluesky server. Per IP it shares `login_limiter`; daily caps live in Postgres.
    pub connect_limiter: Arc<RateLimiter>,
    /// Per-user limit on publish-now and take-down calls, each of which calls a platform.
    pub post_limiter: Arc<RateLimiter>,
    /// Per-user limit on moderating comments from the inbox (a spam wave takes many).
    pub moderate_limiter: Arc<RateLimiter>,
    /// One Meta `mark_seen` a minute for a conversation (`meta_inbox::mark_seen`), keyed by the
    /// account and the person: opening the same conversation again adds nothing.
    pub meta_seen_limiter: Arc<RateLimiter>,
    /// Per-user limit on what an inbox item asks Bluesky live: a thread read
    /// (`GET /inbox-items/{id}/thread`) or an action (`POST /inbox-items/{id}/actions`).
    pub live_limiter: Arc<RateLimiter>,
    /// Per-team limit on `POST /v1/uploads`.
    pub upload_limiter: Arc<RateLimiter>,
    /// `TEAM_STORAGE_BYTES`: the upload bytes a team with no `teams.storage_budget_bytes` may
    /// keep, 0 for unlimited (`http::handlers::uploads`).
    pub team_storage_bytes: i64,
    /// Per-token limit on every request made with an API token.
    pub api_token_limiter: Arc<RateLimiter>,
    /// Per-IP limit on MCP OAuth client registration and the token endpoint.
    pub mcp_oauth_limiter: Arc<RateLimiter>,
    pub brain_url: String,
    pub web_url: String,
    /// `SHORT_LINK_BASE`: a short link is `<this>/l/<code>` (`short_links.rs`).
    pub short_link_base: String,
    /// `CORS_ORIGINS`: the web app's origins, the only ones that may call its state-changing
    /// `/auth` endpoints.
    pub web_origins: Vec<HeaderValue>,
    pub webauthn: Arc<Webauthn>,
    pub registration_disabled: bool,
    pub billing_enabled: bool,
    /// `INBOX_RETENTION_DAYS`: how long inbox items are kept, 0 keeps everything
    /// (`console::scheduler::purge_old_inbox_items`).
    pub inbox_retention_days: i64,
    pub stripe: crate::services::stripe::Stripe,
    /// AI steps in automations (`ai.rs`).
    pub ai: crate::services::ai::Ai,
    pub owner_email: Option<String>,
    pub signup_domains: Vec<String>,
    /// Follows the mail settings saved in the console (`settings.rs`).
    pub mailer: Mailer,
    /// The server settings saved in the admin console.
    pub settings: crate::services::settings::AppSettings,
    pub cipher: Arc<Cipher>,
    pub bluesky: Bluesky,
    /// Google sign-in: the Google app, which the admin console can swap while the server runs
    /// (`provider_apps`).
    pub google:
        crate::services::provider_apps::Live<Option<crate::services::connectors::google::Google>>,
    /// Who is a site admin (`admins.rs`).
    pub admins: crate::services::admins::Admins,
    /// The apps saved in the admin console, applied to the connectors (`provider_apps.rs`).
    pub provider_apps: crate::services::provider_apps::ProviderApps,
    pub webhooks: crate::services::webhooks::Webhooks,
    pub turnstile: Option<crate::services::turnstile::Turnstile>,
    /// `WEB_SERVER_KEY`: the web server's key for `X-Web-Key` (`is_web_server`).
    pub web_server_key: Option<String>,
    pub contact_to: Option<String>,
    /// Per-IP limit on `POST /v1/contact`, each of which sends an email.
    pub contact_limiter: Arc<RateLimiter>,
    /// Per-IP limit on `GET /v1/public/pages/{code}`.
    pub page_limiter: Arc<RateLimiter>,
    /// A link in bio's redirect (`/public/bio/{handle}/go/{link}`), per IP.
    pub bio_go_limiter: Arc<RateLimiter>,
    /// Where a short link goes (`/public/short-links/{code}`), per IP; the web server's own
    /// calls (`is_web_server`) are left out.
    pub short_link_limiter: Arc<RateLimiter>,
    /// Client review links (`http/handlers/review.rs`): a visitor's reads and answers per IP, a
    /// link's own reads and answers per hour, and a person's new links per hour.
    pub review_read_limiter: Arc<RateLimiter>,
    pub review_decide_limiter: Arc<RateLimiter>,
    pub review_link_read_limiter: Arc<RateLimiter>,
    pub review_link_decide_limiter: Arc<RateLimiter>,
    pub review_make_limiter: Arc<RateLimiter>,
    /// Per-IP limit on `GET /v1/public/testimonials/{team}`, a team's public wall.
    pub wall_limiter: Arc<RateLimiter>,
    /// Per-IP limit on `GET /v1/public/image`, which fetches an image for a public page's visitor.
    pub image_limiter: Arc<RateLimiter>,
    /// Per user limit on `GET /v1/slugs/check`, which a form calls while someone types.
    pub slug_check_limiter: Arc<RateLimiter>,
    /// Per-IP limit on `GET /v1/public/team-slugs/{slug}`. Generous: the web app asks for
    /// every visitor of an unknown team address, from one address.
    pub slug_lookup_limiter: Arc<RateLimiter>,
    /// Per-IP limit on `POST /v1/public/newsletter/unsubscribe`. Generous: a mail provider
    /// posts its readers' one-click unsubscribes from few addresses.
    pub unsubscribe_limiter: Arc<RateLimiter>,
    /// `ADMIN_EMAILS`: users who may read `/v1/admin/*`.
    pub admin_emails: Vec<String>,
    /// `REVIEW_LOGIN_TOKEN`: `GET /review-login/{token}`.
    pub review_login_token: Option<String>,
    /// `GET /v1/waitlist/count`'s last answer and when it was read from the database.
    pub waitlist_count: Arc<std::sync::Mutex<Option<(std::time::Instant, u64)>>>,
    /// The Laravel application these services run in, set once it is built (`bootstrap::front`).
    /// Work that is not a request (the scheduler's rounds, a test calling a service) runs in its
    /// scope with `within`, so the Laravel models and database helpers have a context.
    pub laravel: Arc<std::sync::OnceLock<laravel::Application>>,
    /// Post media while a post publishes (`media.rs`).
    pub media: crate::services::media::Media,
    /// The client that reads RSS and Atom feeds (`feeds.rs`).
    pub feeds: crate::services::feeds::Fetcher,
    pub threads: crate::services::connectors::threads::Threads,
    pub linkedin: crate::services::connectors::linkedin::LinkedIn,
    pub youtube: crate::services::connectors::youtube::YouTube,
    pub x: crate::services::connectors::x::X,
    pub tiktok: crate::services::connectors::tiktok::TikTok,
    pub telegram: crate::services::connectors::telegram::Telegram,
    pub pinterest: crate::services::connectors::pinterest::Pinterest,
    pub mastodon: crate::services::connectors::mastodon::Mastodon,
    /// The Meta app for connecting, and its two publishers.
    pub meta: crate::services::connectors::meta::Meta,
    pub facebook: crate::services::connectors::meta::Facebook,
    pub instagram: crate::services::connectors::meta::Instagram,
}

impl AppState {
    /// Settings that only take effect at start are applied once, before the state is shared: media
    /// goes to the bucket saved in the admin console, when one is, in place of the environment's
    /// store, and billing, Turnstile and the contact address follow the saved settings (`settings.rs`). Files already
    /// stored stay where they are, which is why neither changes while running.
    pub fn use_saved_settings(&mut self) -> Result<(), String> {
        if self.settings.group_saved("storage") {
            if let Some(params) = self.settings.storage().map_err(str::to_owned)? {
                self.media.store =
                    crate::config::s3_store(&params, crate::services::media::STORE_TIMEOUT, None)?;
                self.media.dir = None;
            }
        }
        if self.settings.group_saved("billing") {
            let mut stripe = self.settings.stripe().map_err(str::to_owned)?;
            stripe.api_url.clone_from(&self.stripe.api_url);
            self.stripe = stripe;
            self.billing_enabled = self.settings.billing_on();
        }
        if self.settings.group_saved("site") {
            let (turnstile, contact_to) = self.settings.site().map_err(str::to_owned)?;
            self.turnstile = turnstile.map(|mut t| {
                if let Some(old) = &self.turnstile {
                    t.verify_url.clone_from(&old.verify_url);
                }
                t
            });
            self.contact_to = contact_to;
        }
        self.settings.mark_started();
        Ok(())
    }

    /// Whether a request carries the web server's own key (`WEB_SERVER_KEY`, `X-Web-Key`). Only
    /// the web server's reads of a public page send it, to be left out of the per-IP limit.
    pub fn is_web_server(&self, headers: &axum::http::HeaderMap) -> bool {
        use socialreins_core::token::{hash, same};
        let (Some(want), Some(got)) = (
            &self.web_server_key,
            headers.get("x-web-key").and_then(|v| v.to_str().ok()),
        ) else {
            return false;
        };
        same(&hash(got), &hash(want))
    }

    /// Every provider and whether an account of it can be connected now: Bluesky, Mastodon
    /// (registered on each server as it is first connected) and Telegram (the team's own bot)
    /// always, the others once their app is set up, from the environment or the admin console
    /// (`provider_apps`), so this follows a save at once.
    pub fn providers(&self) -> Vec<(&'static str, bool)> {
        vec![
            ("bluesky", true),
            ("meta", self.meta.configured()),
            ("threads", self.threads.configured()),
            ("linkedin", self.linkedin.configured()),
            ("x", self.x.configured()),
            ("tiktok", self.tiktok.configured()),
            ("youtube", self.youtube.configured()),
            ("pinterest", self.pinterest.configured()),
            ("mastodon", true),
            ("telegram", true),
        ]
    }

    /// A copy with no way back to the Laravel application. The application keeps this one as a
    /// service; a copy that pointed at the application would make a cycle (the application holds
    /// the state, which holds the application) and neither pool would ever close.
    pub fn detached(&self) -> Self {
        Self {
            laravel: Arc::default(),
            ..self.clone()
        }
    }

    /// Runs `work` with an application context: the caller's when it has one (a request, a job),
    /// else a fresh one of the Laravel application, which is how a scheduler round or a test
    /// that calls a service directly reaches the Laravel models. Before the application is
    /// built there is none and `work` runs as it is.
    pub async fn within<T>(&self, work: impl std::future::Future<Output = T>) -> T {
        // Boxed: the services' futures are large and a test thread's stack is small.
        let work = Box::pin(work);
        if laravel::context::Context::current().is_some() {
            return work.await;
        }
        match self.laravel.get() {
            Some(app) => app.scope(async || work.await).await,
            None => work.await,
        }
    }

    pub fn new(db: DatabaseConnection, config: &Config) -> Self {
        let google = Live::new(config.google.clone());
        let provider_apps = ProviderApps::new(
            config.cipher.clone(),
            Wiring {
                meta: (config.meta.app_cell(), config.meta.webhook_cell()),
                threads: (config.threads.app_cell(), config.threads.webhook_cell()),
                linkedin: config.linkedin.app_cell(),
                x: config.x.app_cell(),
                tiktok: config.tiktok.app_cell(),
                pinterest: config.pinterest.app_cell(),
                youtube: config.youtube.app_cell(),
                google: google.clone(),
            },
        );
        let (mailer, mailer_cell) = Mailer::shared(config.mailer.clone());
        let settings = crate::services::settings::AppSettings::new(
            config.cipher.clone(),
            config.settings_env.clone(),
            config.mailer.clone(),
            mailer_cell,
            config.resend_endpoint.clone(),
            config.ai.over.clone(),
        );
        Self {
            db,
            git_commit: config.git_commit.clone(),
            trust_proxy: config.trust_proxy,
            terms_required: config.terms_required,
            waitlist_limiter: Arc::new(RateLimiter::per_minute("waitlist", 10)),
            magic_link_limiter: Arc::new(RateLimiter::per_minute("magic-link", 5)),
            login_limiter: Arc::new(RateLimiter::per_minute("login", 10)),
            invitation_limiter: Arc::new(RateLimiter::per_minute("invitation", 10)),
            connect_limiter: Arc::new(RateLimiter::per_minute("connect", 5)),
            post_limiter: Arc::new(RateLimiter::per_minute("post", 10)),
            moderate_limiter: Arc::new(RateLimiter::per_minute("moderate", 60)),
            meta_seen_limiter: Arc::new(RateLimiter::per_minute("meta-seen", 1)),
            live_limiter: Arc::new(RateLimiter::per_minute("live", 60)),
            upload_limiter: Arc::new(RateLimiter::per_minute("upload", 60)),
            team_storage_bytes: config.team_storage_bytes,
            api_token_limiter: Arc::new(RateLimiter::per_minute("api-token", 120)),
            mcp_oauth_limiter: Arc::new(RateLimiter::per_minute("mcp-oauth", 20)),
            brain_url: config.brain_url.clone(),
            web_url: config.web_url.clone(),
            short_link_base: config.short_link_base.clone(),
            web_origins: config.cors_origins.clone(),
            webauthn: config.webauthn.clone(),
            registration_disabled: config.registration_disabled,
            billing_enabled: config.billing_enabled,
            inbox_retention_days: config.inbox_retention_days,
            stripe: config.stripe.clone(),
            ai: config.ai.clone(),
            owner_email: config.owner_email.clone(),
            signup_domains: config.signup_domains.clone(),
            mailer,
            settings,
            cipher: config.cipher.clone(),
            bluesky: config.bluesky.clone(),
            google,
            provider_apps,
            admins: crate::services::admins::Admins::new(
                config.admin_emails.clone(),
                config.owner_email.clone(),
            ),
            webhooks: crate::services::webhooks::Webhooks::default(),
            turnstile: config.turnstile.clone(),
            web_server_key: config.web_server_key.clone(),
            contact_to: config.contact_to.clone(),
            contact_limiter: Arc::new(RateLimiter::new(
                "contact",
                5,
                std::time::Duration::from_secs(3600),
            )),
            page_limiter: Arc::new(RateLimiter::per_minute("page", 120)),
            bio_go_limiter: Arc::new(RateLimiter::per_minute("bio-go", 60)),
            short_link_limiter: Arc::new(RateLimiter::per_minute("short-link", 120)),
            review_read_limiter: Arc::new(RateLimiter::per_minute("review-read", 60)),
            review_decide_limiter: Arc::new(RateLimiter::per_minute("review-decide", 20)),
            review_link_read_limiter: Arc::new(RateLimiter::new(
                "review-link-read",
                600,
                std::time::Duration::from_secs(3600),
            )),
            review_link_decide_limiter: Arc::new(RateLimiter::new(
                "review-link-decide",
                60,
                std::time::Duration::from_secs(3600),
            )),
            review_make_limiter: Arc::new(RateLimiter::new(
                "review-make",
                30,
                std::time::Duration::from_secs(3600),
            )),
            wall_limiter: Arc::new(RateLimiter::per_minute("wall", 120)),
            image_limiter: Arc::new(RateLimiter::per_minute("image", 600)),
            slug_check_limiter: Arc::new(RateLimiter::per_minute("slug-check", 120)),
            slug_lookup_limiter: Arc::new(RateLimiter::per_minute("slug-lookup", 600)),
            unsubscribe_limiter: Arc::new(RateLimiter::per_minute("unsubscribe", 120)),
            admin_emails: config.admin_emails.clone(),
            review_login_token: config.review_login_token.clone(),
            waitlist_count: Arc::default(),
            laravel: Arc::default(),
            media: config
                .media
                .clone()
                .linked(&config.brain_url, config.cipher.clone()),
            feeds: crate::services::feeds::Fetcher::new(None),
            threads: config.threads.clone(),
            linkedin: config.linkedin.clone(),
            youtube: config.youtube.clone(),
            x: config.x.clone(),
            tiktok: config.tiktok.clone(),
            telegram: config.telegram.clone(),
            pinterest: config.pinterest.clone(),
            mastodon: config.mastodon.clone(),
            meta: config.meta.clone(),
            facebook: crate::services::connectors::meta::Facebook(config.meta.clone()),
            instagram: crate::services::connectors::meta::Instagram(config.meta.clone()),
        }
    }
}
