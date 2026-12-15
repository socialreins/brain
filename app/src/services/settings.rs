//! The server settings an admin can set from the admin console instead of environment variables.
//! Each is listed in `DEFS` with its group, its words, whether it is a secret, and the
//! environment variable it replaces. What is saved (`app_settings`; a secret is sealed with
//! `ENCRYPTION_KEY`) overrides the environment, which overrides the default.
//!
//! The values are read at start and every minute (the scheduler), and a save applies at once on
//! the replica that took it. Something that is built from settings (the mailer today) is rebuilt
//! when they change, with no restart. A setting that cannot be swapped while running is marked
//! `restart`. Social apps have their own table and rules (`provider_apps.rs`).
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex},
};

use crate::database::{
    ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement, TransactionTrait,
};
use socialreins_core::crypto::Cipher;
use uuid::Uuid;

use crate::mail::Mailer;

use crate::services::provider_apps::Live;

/// A set of settings the console shows together.
pub struct Group {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
}

pub const GROUPS: &[Group] = &[
    Group {
        key: "email",
        label: "Email",
        help: "SocialReins sends sign-in links and notices by email. Without a provider, sign-in links are only written to the server's log.",
    },
    Group {
        key: "ai",
        label: "AI",
        help: "AI writes reply suggestions and automatic replies. Teams can bring their own key; this key is for teams that use the server's.",
    },
    Group {
        key: "billing",
        label: "Billing",
        help: "Only for a server that charges for plans, as socialreins.com does. A server for your own team leaves this empty: nothing is limited or charged. Billing uses Stripe.",
    },
    Group {
        key: "site",
        label: "Spam protection and contact",
        help: "Cloudflare Turnstile checks that a person, not a bot, is signing up or writing to you. The contact address receives what people send from your contact form.",
    },
    Group {
        key: "storage",
        label: "Media storage",
        help: "Pictures and videos for your posts are kept here while a post publishes. By default they go on the server's own disk. If the server has no persistent disk, or you want them elsewhere, use a bucket from Cloudflare R2, Amazon S3 or any S3-compatible service.",
    },
    Group {
        key: "google_drive",
        label: "Google Drive for media",
        help: "Optional. With these two values and the Google app (Social apps, Google), a team can switch on Google Drive for media and pick videos from a Drive account the team connects, without a public link. Leave both empty and Drive is not offered anywhere.",
    },
    Group {
        key: "monitoring",
        label: "Error tracking and updates",
        help: "Both are off unless you turn them on here: nothing is sent anywhere. With a Sentry address, crashes and server errors are reported to your own Sentry project (sentry.io, or a Sentry-compatible server) so you hear about problems before your users do. The update check asks GitHub once a day which release is newest.",
    },
];

/// One setting.
pub struct Def {
    pub key: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    /// What it is for and where to find it, in a sentence or two a non-technical person follows.
    pub help: &'static str,
    /// Sealed at rest and never returned.
    pub secret: bool,
    /// The environment variable it replaces.
    pub env: &'static str,
    /// Only takes effect after the server restarts.
    pub restart: bool,
}

pub const DEFS: &[Def] = &[
    Def {
        key: "mail.resend_api_key",
        group: "email",
        label: "Resend API key",
        help: "The easiest way to send mail. Make a free account at resend.com, add your domain, create an API key and paste it here.",
        secret: true,
        env: "RESEND_API_KEY",
        restart: false,
    },
    Def {
        key: "mail.smtp_url",
        group: "email",
        label: "SMTP address",
        help: "Instead of Resend, any mail server. Paste its address in the form smtps://user:password@smtp.example.com. Used only when there is no Resend key.",
        secret: true,
        env: "SMTP_URL",
        restart: false,
    },
    Def {
        key: "mail.from",
        group: "email",
        label: "Send mail from",
        help: "The address mail comes from, for example SocialReins <hello@example.com>. It must be on the domain you set up with your mail provider.",
        secret: false,
        env: "MAIL_FROM",
        restart: false,
    },
    Def {
        key: "ai.anthropic_api_key",
        group: "ai",
        label: "Anthropic API key",
        help: "The server's own key for Claude. Make an account at console.anthropic.com, add some credit, create an API key and paste it here. Teams that use the server's key spend from it, up to the daily limit below.",
        secret: true,
        env: "ANTHROPIC_API_KEY",
        restart: false,
    },
    Def {
        key: "ai.daily_cap",
        group: "ai",
        label: "AI calls a team may use each day",
        help: "A number from 0 to 100000. It stops one team from spending your whole key. 0 means no limit. Leave empty for the default.",
        secret: false,
        env: "AI_DAILY_CAP",
        restart: false,
    },
    Def {
        key: "billing.enabled",
        group: "billing",
        label: "Charge for plans",
        help: "Type true to limit each team to the plan it pays for (Stripe is then needed). Leave empty for a server where nothing is limited or charged.",
        secret: false,
        env: "BILLING_ENABLED",
        restart: true,
    },
    Def {
        key: "billing.stripe_secret_key",
        group: "billing",
        label: "Stripe secret key",
        help: "In the Stripe dashboard: Developers, API keys. A key that starts with sk_ or rk_.",
        secret: true,
        env: "STRIPE_SECRET_KEY",
        restart: true,
    },
    Def {
        key: "billing.stripe_webhook_secret",
        group: "billing",
        label: "Stripe webhook signing secret",
        help: "Add a webhook endpoint in Stripe that points to your API address followed by /webhooks/stripe, then copy its signing secret (starts with whsec_).",
        secret: true,
        env: "STRIPE_WEBHOOK_SECRET",
        restart: true,
    },
    Def {
        key: "billing.price_scheduler",
        group: "billing",
        label: "Scheduler plan, monthly price",
        help: "The price ID from Stripe's product catalog (starts with price_). Each plan and period needs its own price.",
        secret: false,
        env: "STRIPE_PRICE_SCHEDULER",
        restart: true,
    },
    Def {
        key: "billing.price_scheduler_yearly",
        group: "billing",
        label: "Scheduler plan, yearly price",
        help: "The price ID for the yearly Scheduler price (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_SCHEDULER_YEARLY",
        restart: true,
    },
    Def {
        key: "billing.price_automation",
        group: "billing",
        label: "Automation plan, monthly price",
        help: "The price ID for the monthly Automation price (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_AUTOMATION",
        restart: true,
    },
    Def {
        key: "billing.price_automation_yearly",
        group: "billing",
        label: "Automation plan, yearly price",
        help: "The price ID for the yearly Automation price (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_AUTOMATION_YEARLY",
        restart: true,
    },
    Def {
        key: "billing.price_agency",
        group: "billing",
        label: "Agency plan, monthly price",
        help: "Optional. The Agency plan is offered once both its prices are set (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_AGENCY",
        restart: true,
    },
    Def {
        key: "billing.price_agency_yearly",
        group: "billing",
        label: "Agency plan, yearly price",
        help: "Optional. The yearly Agency price (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_AGENCY_YEARLY",
        restart: true,
    },
    Def {
        key: "billing.price_x100",
        group: "billing",
        label: "X credits, pack of 100",
        help: "Optional. A one-time price for 100 X post credits (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_X100",
        restart: true,
    },
    Def {
        key: "billing.price_x500",
        group: "billing",
        label: "X credits, pack of 500",
        help: "Optional. A one-time price for 500 X post credits (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_X500",
        restart: true,
    },
    Def {
        key: "site.turnstile_site_key",
        group: "site",
        label: "Turnstile site key",
        help: "In the Cloudflare dashboard: Turnstile, Add widget, add your site's domain. Copy the Site Key (public). Both keys go together; leave both empty to switch the check off.",
        secret: false,
        env: "TURNSTILE_SITE_KEY",
        restart: true,
    },
    Def {
        key: "site.turnstile_secret_key",
        group: "site",
        label: "Turnstile secret key",
        help: "The Secret Key of the same widget.",
        secret: true,
        env: "TURNSTILE_SECRET_KEY",
        restart: true,
    },
    Def {
        key: "site.contact_to",
        group: "site",
        label: "Contact address",
        help: "Where messages from your contact form are emailed, for example hello@example.com. Leave empty to switch the contact form off.",
        secret: false,
        env: "CONTACT_TO",
        restart: true,
    },
    Def {
        key: "storage.s3_bucket",
        group: "storage",
        label: "Bucket name",
        help: "The name of the bucket. Leave all five boxes empty to keep media on the server's own disk. Create the bucket first in your provider's dashboard (in Cloudflare R2: R2, Create bucket).",
        secret: false,
        env: "S3_BUCKET",
        restart: true,
    },
    Def {
        key: "storage.s3_endpoint",
        group: "storage",
        label: "Endpoint",
        help: "The address of the storage service, starting with https://. In Cloudflare R2 it is on the bucket's page, like https://<account id>.r2.cloudflarestorage.com. For Amazon S3 use https://s3.<region>.amazonaws.com.",
        secret: false,
        env: "S3_ENDPOINT",
        restart: true,
    },
    Def {
        key: "storage.s3_access_key_id",
        group: "storage",
        label: "Access key ID",
        help: "Made with the secret below: in Cloudflare R2, R2, Manage API tokens, Create API token with Object Read and Write. Copy the Access Key ID.",
        secret: true,
        env: "S3_ACCESS_KEY_ID",
        restart: true,
    },
    Def {
        key: "storage.s3_secret_access_key",
        group: "storage",
        label: "Secret access key",
        help: "Shown only once when you create the token above. Paste the Secret Access Key.",
        secret: true,
        env: "S3_SECRET_ACCESS_KEY",
        restart: true,
    },
    Def {
        key: "storage.s3_region",
        group: "storage",
        label: "Region",
        help: "Leave empty for Cloudflare R2 (it uses auto). For Amazon S3 enter the bucket's region, for example eu-west-1.",
        secret: false,
        env: "S3_REGION",
        restart: true,
    },
    Def {
        key: "google_drive.picker_api_key",
        group: "google_drive",
        label: "Google Picker API key",
        help: "In the Google Cloud console: APIs and Services, Credentials, Create credentials, API key. Under Application restrictions choose Websites and add your web address; under API restrictions allow only the Google Picker API. The key reaches the browser of anyone who opens the picker, so the restrictions are what protect it.",
        secret: true,
        env: "GOOGLE_PICKER_API_KEY",
        restart: false,
    },
    Def {
        key: "google_drive.app_id",
        group: "google_drive",
        label: "Google project number",
        help: "The Cloud project's number (a long number, shown on the project's Dashboard and in IAM and Admin, Settings). The Picker needs it so a person picks only files this app may open.",
        secret: false,
        env: "GOOGLE_APP_ID",
        restart: false,
    },
    Def {
        key: "monitoring.sentry_dsn",
        group: "monitoring",
        label: "Sentry DSN",
        help: "In Sentry: Settings, Projects, your project, Client Keys (DSN). Copy the DSN, an address like https://abc123@o1.ingest.sentry.io/2, and paste it here. It is made to be public, so it is shown back to you. Leave empty to keep error tracking off.",
        secret: false,
        // Legacy fallback for SocialReins Cloud's existing deployment: deliberately not documented for self-hosters,
        // who set the DSN here in the panel. A saved value wins.
        env: "SENTRY_DSN",
        restart: true,
    },
    Def {
        key: "monitoring.update_check",
        group: "monitoring",
        label: "Look for new releases",
        help: "Off by default. On, once a day SocialReins asks GitHub for the newest release (one GET to api.github.com/repos/socialreins/socialreins/releases/latest) and the admin overview says when a newer one is out. Only that one request is made: nothing about your install is sent.",
        secret: false,
        env: "UPDATE_CHECK",
        restart: false,
    },
];

/// The bucket media is kept in (`storage.*`).
#[derive(Clone, PartialEq, Eq)]
pub struct S3Params {
    pub bucket: String,
    pub endpoint: String,
    pub key_id: String,
    pub secret: String,
    /// `auto` when none is set (what Cloudflare R2 takes).
    pub region: String,
}

impl S3Params {
    /// From the effective values: `None` when no bucket is named (media stays on disk),
    /// `storage_incomplete` when a bucket is named without what is needed to reach it.
    pub fn from_values(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, &'static str> {
        let Some(bucket) = get("storage.s3_bucket") else {
            return Ok(None);
        };
        let need = |key: &str| get(key).ok_or("storage_incomplete");
        Ok(Some(Self {
            bucket,
            endpoint: need("storage.s3_endpoint")?,
            key_id: need("storage.s3_access_key_id")?,
            secret: need("storage.s3_secret_access_key")?,
            region: get("storage.s3_region").unwrap_or_else(|| "auto".into()),
        }))
    }
}

/// Stripe as the effective billing values make it, or `invalid_value` when they do not hold
/// together (a key or a price of the wrong shape, an Agency plan with one price, a price used
/// twice).
pub fn stripe_from(
    get: impl Fn(&str) -> Option<String>,
) -> Result<crate::services::stripe::Stripe, &'static str> {
    crate::services::stripe::Stripe::new(
        get("billing.stripe_secret_key"),
        get("billing.stripe_webhook_secret"),
        [
            ("scheduler", "month", get("billing.price_scheduler")),
            ("automation", "month", get("billing.price_automation")),
            ("scheduler", "year", get("billing.price_scheduler_yearly")),
            ("automation", "year", get("billing.price_automation_yearly")),
        ],
        [
            ("x100", get("billing.price_x100")),
            ("x500", get("billing.price_x500")),
        ],
    )
    .and_then(|s| {
        s.with_agency(
            get("billing.price_agency"),
            get("billing.price_agency_yearly"),
        )
    })
    .map_err(|_| "invalid_value")
}

/// Turnstile as the effective values make it: both keys or neither.
pub fn turnstile_from(
    get: impl Fn(&str) -> Option<String>,
) -> Result<Option<crate::services::turnstile::Turnstile>, &'static str> {
    match (
        get("site.turnstile_site_key"),
        get("site.turnstile_secret_key"),
    ) {
        (Some(site), Some(secret)) => crate::services::turnstile::Turnstile::new(&site, &secret)
            .map(Some)
            .map_err(|_| "invalid_value"),
        (None, None) => Ok(None),
        _ => Err("invalid_value"),
    }
}

/// The contact address, normalized.
pub fn contact_from(get: impl Fn(&str) -> Option<String>) -> Result<Option<String>, &'static str> {
    get("site.contact_to")
        .map(|e| socialreins_core::email::normalize(&e).ok_or("invalid_value"))
        .transpose()
}

pub fn def(key: &str) -> Option<&'static Def> {
    DEFS.iter().find(|d| d.key == key)
}

/// Where a setting's value comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Saved,
    Env,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Saved => "saved",
            Source::Env => "env",
        }
    }
}

/// A setting as the console shows it.
pub struct Status {
    pub def: &'static Def,
    pub source: Option<Source>,
    /// The value, for a setting that is not a secret.
    pub value: Option<String>,
    /// What a secret shows of itself (`mask`), never the value. `None` for a setting that is not a
    /// secret or has no value.
    pub masked: Option<String>,
    pub has_value: bool,
}

/// What the console shows of a secret `def` whose value is `value`: the address of a mail server
/// with its password hidden, else dots and the last four characters.
fn mask(def: &Def, value: &str) -> String {
    match def.key {
        "mail.smtp_url" => socialreins_core::mask::url_password(value),
        _ => socialreins_core::mask::tail(value),
    }
}

#[derive(Debug)]
pub enum SaveError {
    Unknown,
    /// A code the console explains.
    Invalid(&'static str),
    Db(DbErr),
}

impl From<DbErr> for SaveError {
    fn from(e: DbErr) -> Self {
        Self::Db(e)
    }
}

/// Longest value saved.
const MAX_VALUE: usize = 2000;

/// A saved row: `(key, plain value, sealed value)`, exactly one of the last two set.
type SettingRow = (String, Option<String>, Option<Vec<u8>>);

struct Inner {
    cipher: Arc<Cipher>,
    env: HashMap<String, String>,
    saved: Live<HashMap<String, String>>,
    /// The mailer the environment built: in force while no mail setting is saved.
    base: Mailer,
    mailer: Live<Arc<Mailer>>,
    resend_endpoint: String,
    ai: Live<crate::services::ai::AiOver>,
    /// The storage in force when the server started: a change since needs a restart.
    storage_at_start: Mutex<Option<Option<S3Params>>>,
    /// The values of every other group with `restart` settings, at start.
    at_start: Mutex<HashMap<&'static str, Vec<Option<String>>>>,
    lock: tokio::sync::Mutex<()>,
    unreadable: Mutex<HashSet<String>>,
}

#[derive(Clone)]
pub struct AppSettings(Arc<Inner>);

impl AppSettings {
    pub fn new(
        cipher: Arc<Cipher>,
        env: HashMap<String, String>,
        base: Mailer,
        mailer: Live<Arc<Mailer>>,
        resend_endpoint: String,
        ai: Live<crate::services::ai::AiOver>,
    ) -> Self {
        Self(Arc::new(Inner {
            cipher,
            env,
            saved: Live::new(HashMap::new()),
            base,
            mailer,
            resend_endpoint,
            ai,
            storage_at_start: Mutex::new(None),
            at_start: Mutex::new(HashMap::new()),
            lock: tokio::sync::Mutex::new(()),
            unreadable: Mutex::new(HashSet::new()),
        }))
    }

    /// The value in force: what is saved, else the environment's.
    pub fn get(&self, key: &str) -> Option<(String, Source)> {
        Self::get_in(&self.0.saved.get(), &self.0.env, key)
    }

    fn get_in(
        saved: &HashMap<String, String>,
        env: &HashMap<String, String>,
        key: &str,
    ) -> Option<(String, Source)> {
        saved
            .get(key)
            .map(|v| (v.clone(), Source::Saved))
            .or_else(|| env.get(key).map(|v| (v.clone(), Source::Env)))
    }

    /// The bucket the values in force name, or `None` for the server's own disk.
    pub fn storage(&self) -> Result<Option<S3Params>, &'static str> {
        S3Params::from_values(|k| self.get(k).map(|(v, _)| v))
    }

    fn group_values(&self, group: &str) -> Vec<Option<String>> {
        DEFS.iter()
            .filter(|d| d.group == group)
            .map(|d| self.get(d.key).map(|(v, _)| v))
            .collect()
    }

    /// Notes what is in force as what the server runs with, once it has been built from it.
    pub fn mark_started(&self) {
        *self
            .0
            .storage_at_start
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(self.storage().ok().flatten());
        let mut at_start = self.0.at_start.lock().unwrap_or_else(|e| e.into_inner());
        for g in GROUPS.iter().filter(|g| g.key != "storage") {
            if DEFS.iter().any(|d| d.group == g.key && d.restart) {
                at_start.insert(g.key, self.group_values(g.key));
            }
        }
    }

    /// Whether the settings of `group` changed since the server started, so a restart is due.
    /// Storage compares the bucket in use, not every value (a bucket taken away leaves its keys).
    pub fn restart_pending(&self, group: &str) -> bool {
        if group == "storage" {
            return self
                .0
                .storage_at_start
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|at_start| *at_start != self.storage().ok().flatten());
        }
        self.0
            .at_start
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(group)
            .is_some_and(|at_start| *at_start != self.group_values(group))
    }

    /// Whether any setting of `group` is saved here.
    pub fn group_saved(&self, group: &str) -> bool {
        let saved = self.0.saved.get();
        DEFS.iter()
            .any(|d| d.group == group && saved.contains_key(d.key))
    }

    /// The Sentry DSN in force and where it comes from, `None` while error tracking is off. An
    /// environment value that is not a DSN counts as none, as it did before it could be saved.
    pub fn error_tracking(&self) -> Option<(String, Source)> {
        self.get("monitoring.sentry_dsn")
            .filter(|(dsn, _)| crate::services::error_tracking::valid_dsn(dsn))
    }

    /// Whether the once-a-day look for a newer release is switched on (off unless saved or
    /// `UPDATE_CHECK=true`). Nothing is requested while it is off.
    pub fn update_check_on(&self) -> bool {
        self.get("monitoring.update_check")
            .is_some_and(|(v, _)| v == "true")
    }

    /// Whether billing is on in the values in force.
    pub fn billing_on(&self) -> bool {
        self.get("billing.enabled")
            .is_some_and(|(v, _)| v == "true")
    }

    /// Turnstile and the contact address as the values in force make them.
    pub fn site(
        &self,
    ) -> Result<
        (
            Option<crate::services::turnstile::Turnstile>,
            Option<String>,
        ),
        &'static str,
    > {
        let get = |k: &str| self.get(k).map(|(v, _)| v);
        Ok((turnstile_from(get)?, contact_from(get)?))
    }

    /// The Picker API key and project number of Google Drive for media, when both are set.
    /// Without them Drive is not offered (`team_drive::offered`).
    pub fn drive_picker(&self) -> Option<(String, String)> {
        let get = |k: &str| self.get(k).map(|(v, _)| v);
        Some((
            get("google_drive.picker_api_key")?,
            get("google_drive.app_id")?,
        ))
    }

    /// Stripe as the values in force make it.
    pub fn stripe(&self) -> Result<crate::services::stripe::Stripe, &'static str> {
        stripe_from(|k| self.get(k).map(|(v, _)| v))
    }

    /// The mail provider in force: `resend`, `smtp`, `log` or `none`.
    pub fn mail_provider(&self) -> &'static str {
        self.0.mailer.get().kind()
    }

    /// Whether sign-in links and notices are really emailed (a provider is in force), as the
    /// sign-in page needs to know: not when they only go to the log, or nowhere.
    pub fn mail_sends(&self) -> bool {
        self.0.mailer.get().sends()
    }

    /// The mailer the given values make, or `None` when they name no provider (the one the
    /// environment built stays).
    fn build_mail(
        &self,
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Mailer>, &'static str> {
        let from = || get("mail.from").ok_or("mail_from_required");
        if let Some(key) = get("mail.resend_api_key") {
            let from = from()?;
            return Mailer::resend_at(&self.0.resend_endpoint, &key, &from)
                .map(Some)
                .map_err(|_| "invalid_value");
        }
        if let Some(url) = get("mail.smtp_url") {
            let from = from()?;
            return Mailer::smtp(&url, &from)
                .map(Some)
                .map_err(|_| "invalid_value");
        }
        Ok(None)
    }

    /// Puts what the values in force make in place: the mailer and the AI key.
    fn apply(&self) {
        let saved = self.0.saved.get();
        self.apply_ai(&saved);
        if saved.is_empty() {
            self.0.mailer.set(Arc::new(self.0.base.clone()));
            return;
        }
        match self.build_mail(|k| Self::get_in(&saved, &self.0.env, k).map(|(v, _)| v)) {
            Ok(Some(mail)) => self.0.mailer.set(Arc::new(mail)),
            Ok(None) => self.0.mailer.set(Arc::new(self.0.base.clone())),
            Err(code) => tracing::warn!(
                code,
                "the saved mail settings do not make a mailer: keeping the last one"
            ),
        }
    }

    /// Only what is saved is put over the environment's values, which `Ai` keeps itself.
    fn apply_ai(&self, saved: &HashMap<String, String>) {
        self.0.ai.set(crate::services::ai::AiOver {
            key: saved.get("ai.anthropic_api_key").cloned(),
            cap: saved.get("ai.daily_cap").and_then(|v| v.parse().ok()),
        });
    }

    async fn rows(db: &impl ConnectionTrait) -> Result<Vec<SettingRow>, DbErr> {
        let sql = "SELECT key, value, sealed FROM app_settings ORDER BY key";
        let rows = db
            .query_all_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push((
                row.try_get("", "key")?,
                row.try_get("", "value")?,
                row.try_get("", "sealed")?,
            ));
        }
        Ok(out)
    }

    /// Seals a secret that is in the plain column: a row of a secret setting that has a `value`
    /// and no `sealed`. `save` has always sealed them, so this finds nothing unless a row was put
    /// there by hand or by a build that did not. It runs on every load and is safe to repeat and
    /// to race with another replica: a row is changed only while it is still plain, in one
    /// statement that fills `sealed` and empties `value` together, so a sealed value is never
    /// sealed again. Returns how many rows it sealed.
    async fn seal_legacy(
        &self,
        db: &DatabaseConnection,
        rows: &[SettingRow],
    ) -> Result<usize, DbErr> {
        let mut sealed_now = 0;
        for (key, value, _) in rows {
            let Some(plain) = value else { continue };
            if !def(key).is_some_and(|d| d.secret) {
                continue;
            }
            let stmt = Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE app_settings SET sealed = $2, value = NULL \
                 WHERE key = $1 AND value IS NOT NULL AND sealed IS NULL",
                [
                    key.as_str().into(),
                    self.0.cipher.encrypt(plain.as_bytes()).into(),
                ],
            );
            sealed_now += usize::try_from(db.execute_raw(stmt).await?.rows_affected()).unwrap_or(0);
        }
        Ok(sealed_now)
    }

    /// Reads what is saved, at start and every minute, and applies it.
    pub async fn load(&self, db: &DatabaseConnection) -> Result<(), DbErr> {
        let _held = self.0.lock.lock().await;
        let mut saved = HashMap::new();
        let mut bad = HashSet::new();
        let rows = Self::rows(db).await?;
        let sealed_now = self.seal_legacy(db, &rows).await?;
        if sealed_now > 0 {
            tracing::info!(
                count = sealed_now,
                "sealed secret settings that were saved in the clear"
            );
        }
        for (key, value, sealed) in rows {
            let value = match (value, sealed) {
                (Some(v), _) => Some(v),
                (None, Some(s)) => self
                    .0
                    .cipher
                    .decrypt(&s)
                    .and_then(|b| String::from_utf8(b).ok()),
                (None, None) => None,
            };
            match value {
                Some(v) => {
                    saved.insert(key, v);
                }
                None => {
                    bad.insert(key);
                }
            }
        }
        // Said once, not every minute, for as long as the row stays unreadable.
        let mut unreadable = self.0.unreadable.lock().unwrap_or_else(|e| e.into_inner());
        for key in &bad {
            if unreadable.insert(key.clone()) {
                tracing::warn!(
                    key,
                    "a saved setting cannot be read (was ENCRYPTION_KEY changed?): using the server's"
                );
            }
        }
        unreadable.retain(|k| bad.contains(k));
        drop(unreadable);
        self.0.saved.set(saved);
        self.apply();
        Ok(())
    }

    /// Every setting of `group`, with where its value comes from.
    pub fn statuses(&self, group: &str) -> Vec<Status> {
        let saved = self.0.saved.get();
        DEFS.iter()
            .filter(|d| d.group == group)
            .map(|def| {
                let found = Self::get_in(&saved, &self.0.env, def.key);
                Status {
                    def,
                    source: found.as_ref().map(|(_, s)| *s),
                    has_value: found.is_some(),
                    masked: found
                        .as_ref()
                        .filter(|_| def.secret)
                        .map(|(v, _)| mask(def, v)),
                    value: found.filter(|_| !def.secret).map(|(v, _)| v),
                }
            })
            .collect()
    }

    /// Saves `values` together: all or none. A blank value clears a setting that is not a
    /// secret and leaves a secret as it is (the console never shows one, so a blank box means
    /// "keep it").
    pub async fn save(
        &self,
        db: &DatabaseConnection,
        by: Uuid,
        values: BTreeMap<String, String>,
    ) -> Result<(), SaveError> {
        let _held = self.0.lock.lock().await;
        let mut set = Vec::new();
        let mut clear = Vec::new();
        for (key, value) in values {
            let def = def(&key).ok_or(SaveError::Unknown)?;
            let value = value.trim().to_owned();
            if value.is_empty() {
                if !def.secret {
                    clear.push(key);
                }
                continue;
            }
            check(def, &value)?;
            set.push((def, value));
        }
        let mut next = self.0.saved.get();
        for key in &clear {
            next.remove(key);
        }
        for (def, value) in &set {
            next.insert(def.key.to_owned(), value.clone());
        }
        self.validate(&next)?;
        let txn = db.begin().await?;
        for key in &clear {
            delete(&txn, key).await?;
        }
        for (def, value) in &set {
            let (plain, sealed) = if def.secret {
                (None, Some(self.0.cipher.encrypt(value.as_bytes())))
            } else {
                (Some(value.clone()), None)
            };
            let sql = "INSERT INTO app_settings (key, value, sealed, updated_by) \
                       VALUES ($1, $2, $3, $4) ON CONFLICT (key) DO UPDATE SET \
                       value = $2, sealed = $3, updated_at = now(), updated_by = $4";
            let stmt = Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [def.key.into(), plain.into(), sealed.into(), by.into()],
            );
            txn.execute_raw(stmt).await?;
        }
        txn.commit().await?;
        self.0.saved.set(next);
        self.apply();
        Ok(())
    }

    /// Takes a saved setting away: the environment's value applies again.
    pub async fn remove(&self, db: &DatabaseConnection, key: &str) -> Result<(), SaveError> {
        let _held = self.0.lock.lock().await;
        def(key).ok_or(SaveError::Unknown)?;
        let mut next = self.0.saved.get();
        next.remove(key);
        self.validate(&next)?;
        delete(db, key).await?;
        self.0.saved.set(next);
        self.apply();
        Ok(())
    }

    /// Whether the settings `saved` (over the environment's) hold together.
    fn validate(&self, saved: &HashMap<String, String>) -> Result<(), SaveError> {
        let get = |k: &str| Self::get_in(saved, &self.0.env, k).map(|(v, _)| v);
        self.build_mail(get).map_err(SaveError::Invalid)?;
        S3Params::from_values(get).map_err(SaveError::Invalid)?;
        stripe_from(get).map_err(SaveError::Invalid)?;
        turnstile_from(get).map_err(SaveError::Invalid)?;
        contact_from(get).map_err(SaveError::Invalid)?;
        // Both or neither, like Turnstile's keys.
        let picker = (
            get("google_drive.picker_api_key"),
            get("google_drive.app_id"),
        );
        if picker.0.is_some() != picker.1.is_some() {
            return Err(SaveError::Invalid("google_drive_incomplete"));
        }
        Ok(())
    }
}

async fn delete(db: &impl ConnectionTrait, key: &str) -> Result<(), DbErr> {
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM app_settings WHERE key = $1",
        [key.into()],
    );
    db.execute_raw(stmt).await.map(|_| ())
}

/// One value, before it is saved: one line, not too long, and what its kind needs.
fn check(def: &Def, value: &str) -> Result<(), SaveError> {
    let one_line = !value.chars().any(char::is_control);
    if !one_line || value.len() > MAX_VALUE {
        return Err(SaveError::Invalid("invalid_value"));
    }
    let ok = match def.key {
        "mail.resend_api_key" => !value.contains(char::is_whitespace),
        "mail.smtp_url" => {
            !value.contains(char::is_whitespace)
                && (value.starts_with("smtp://") || value.starts_with("smtps://"))
        }
        "mail.from" => crate::mail::valid_from(value),
        "billing.enabled" | "monitoring.update_check" => value == "true" || value == "false",
        "billing.stripe_secret_key" | "billing.stripe_webhook_secret" => {
            !value.contains(char::is_whitespace)
        }
        k if k.starts_with("billing.price_") => !value.contains(char::is_whitespace),
        "site.turnstile_site_key" | "site.turnstile_secret_key" => {
            !value.contains(char::is_whitespace)
        }
        "site.contact_to" => socialreins_core::email::normalize(value).is_some(),
        "ai.anthropic_api_key" => !value.contains(char::is_whitespace),
        "ai.daily_cap" => value
            .parse::<i64>()
            .is_ok_and(|n| (0..=100_000).contains(&n)),
        "storage.s3_bucket" | "storage.s3_access_key_id" | "storage.s3_secret_access_key" => {
            !value.contains(char::is_whitespace)
        }
        "storage.s3_endpoint" => {
            !value.contains(char::is_whitespace) && value.starts_with("https://")
        }
        "storage.s3_region" => value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "monitoring.sentry_dsn" => crate::services::error_tracking::valid_dsn(value),
        "google_drive.picker_api_key" => {
            (20..=100).contains(&value.len())
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        }
        "google_drive.app_id" => {
            (4..=30).contains(&value.len()) && value.chars().all(|c| c.is_ascii_digit())
        }
        _ => true,
    };
    if ok {
        Ok(())
    } else {
        Err(SaveError::Invalid("invalid_value"))
    }
}
