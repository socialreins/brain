use std::sync::Arc;

use crate::database::DatabaseConnection;
use socialreins_core::crypto::Cipher;
use webauthn_rs::Webauthn;

use crate::config::warning::ConfigWarning;
use crate::{config::Config, mail::Mailer};

use crate::services::connectors::Connectors;

/// How long `AppState::built` waits for the application.
const BUILD_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Clone)]
pub struct AppState {
    pub db: DatabaseConnection,
    /// Every rate limiter (`services::limiters`).
    pub limiters: crate::services::limiters::Limiters,
    /// The site's addresses, switches and keys (`config::site`).
    pub site: crate::config::site::Site,
    /// The providers an account can be connected to (`services::connectors`).
    pub connectors: crate::services::connectors::Connectors,
    pub webauthn: Arc<Webauthn>,
    pub stripe: crate::services::stripe::Stripe,
    /// AI steps in automations (`ai.rs`).
    pub ai: crate::services::ai::Ai,
    /// Follows the mail settings saved in the console (`settings.rs`).
    pub mailer: Mailer,
    /// The server settings saved in the admin console.
    pub settings: crate::services::settings::AppSettings,
    pub cipher: Arc<Cipher>,
    /// Who is a site admin (`admins.rs`).
    pub admins: crate::services::admins::Admins,
    pub webhooks: crate::services::webhooks::Webhooks,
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
}

impl AppState {
    /// Settings that only take effect at start are applied once, before the state is shared: media
    /// goes to the bucket saved in the admin console, when one is, in place of the environment's
    /// store, the largest video follows the saved cap, and billing, Turnstile and the contact address follow the saved settings (`settings.rs`). Files already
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
            self.site.billing_enabled = self.settings.billing_on();
        }
        if self.settings.group_saved("site") {
            let (turnstile, contact_to) = self.settings.site().map_err(str::to_owned)?;
            self.site.turnstile = turnstile.map(|mut t| {
                if let Some(old) = &self.site.turnstile {
                    t.verify_url.clone_from(&old.verify_url);
                }
                t
            });
            self.site.contact_to = contact_to;
        }
        self.media.max_bytes = self.settings.media_max_bytes(self.media.max_bytes);
        self.settings.mark_started();
        Ok(())
    }

    /// What the admin overview and "Check my setup" say looks like a slip: what the configuration
    /// said at start, and what the settings say now (a Terms and Privacy Policy that are not the
    /// operator's own), each with the stable id an admin's "hide this" is kept under.
    pub fn config_warning_items(&self) -> Vec<ConfigWarning> {
        let mut out = self.site.warning_items.clone();
        out.extend(
            self.settings
                .legal_warning(
                    self.settings.terms_required(self.site.terms_required),
                    self.site.hosted(),
                )
                .map(|text| ConfigWarning::new("legal_pages", text)),
        );
        out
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

    /// Waits until the Laravel application is built (`bootstrap::front` sets it), for what starts
    /// before that: the scheduler's rounds begin at once, and a round that runs while the application
    /// is still booting has no scope, so a model query in a task it spawns panics. Gives up after
    /// `BUILD_WAIT` (an application that never comes, such as a test with none) and says so.
    pub async fn built(&self) {
        let until = tokio::time::Instant::now() + BUILD_WAIT;
        while self.laravel.get().is_none() {
            if tokio::time::Instant::now() >= until {
                tracing::error!("the application was not built in time: a round runs without it");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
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
        let connectors = Connectors::new(config);
        // Google Drive reads with the same Google app as YouTube and sign-in (one cell).
        let google_app = connectors.youtube.app_cell();
        let drive_connections = std::sync::Arc::new(crate::services::team_drive::DbConnections {
            db: db.clone(),
            cipher: config.cipher.clone(),
        });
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
            limiters: crate::services::limiters::Limiters::new(),
            connectors,
            site: crate::config::site::Site::new(config),
            webauthn: config.webauthn.clone(),
            stripe: config.stripe.clone(),
            ai: config.ai.clone(),
            mailer,
            settings,
            cipher: config.cipher.clone(),
            admins: crate::services::admins::Admins::new(
                config.admin_emails.clone(),
                config.owner_email.clone(),
            ),
            webhooks: crate::services::webhooks::Webhooks::default(),
            waitlist_count: Arc::default(),
            laravel: Arc::default(),
            media: config
                .media
                .clone()
                .linked(&config.brain_url, config.cipher.clone())
                .with_sources(crate::services::media_source::Sources::default().with(
                    crate::services::media_source::Provider::Drive,
                    std::sync::Arc::new(crate::services::media_source::drive::Drive::new(
                        google_app,
                        drive_connections,
                    )),
                )),
            feeds: crate::services::feeds::Fetcher::new(None),
        }
    }
}
