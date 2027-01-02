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
    sync::{atomic::Ordering, Arc, Mutex},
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
        key: "modules",
        label: "Modules",
        help: "Optional parts of SocialReins, off until you turn one on. Billing is switched on its own page. When the server sets MODULES, that list decides and nothing can be switched here.",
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
    Group {
        key: "server",
        label: "Server",
        help: "How this server treats the people who sign up and the files they add: whether they must accept Terms and a Privacy Policy (and where yours are), how long inbox items are kept, and how large uploads may be.",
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
        key: "module.docs",
        group: "modules",
        label: "Documentation",
        help: "Serve the documentation from your own server. While it is off, documentation links open the pages on socialreins.com.",
        secret: false,
        env: "MODULES",
        restart: false,
    },
    Def {
        key: "billing.enabled",
        group: "billing",
        label: "Charge for plans",
        help: "Limits each team to the plan it pays for. It needs the Stripe values below. While it is off, nothing is limited or charged.",
        secret: false,
        env: "BILLING_ENABLED",
        restart: false,
    },
    Def {
        key: "billing.stripe_secret_key",
        group: "billing",
        label: "Stripe secret key",
        help: "In the Stripe dashboard: Developers, API keys. A key that starts with sk_ or rk_.",
        secret: true,
        env: "STRIPE_SECRET_KEY",
        restart: false,
    },
    Def {
        key: "billing.stripe_webhook_secret",
        group: "billing",
        label: "Stripe webhook signing secret",
        help: "Add a webhook endpoint in Stripe that points to your API address followed by /webhooks/stripe, then copy its signing secret (starts with whsec_).",
        secret: true,
        env: "STRIPE_WEBHOOK_SECRET",
        restart: false,
    },
    Def {
        key: "billing.price_scheduler",
        group: "billing",
        label: "Scheduler plan, monthly price",
        help: "The price ID from Stripe's product catalog (starts with price_). Each plan and period needs its own price.",
        secret: false,
        env: "STRIPE_PRICE_SCHEDULER",
        restart: false,
    },
    Def {
        key: "billing.price_scheduler_yearly",
        group: "billing",
        label: "Scheduler plan, yearly price",
        help: "The price ID for the yearly Scheduler price (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_SCHEDULER_YEARLY",
        restart: false,
    },
    Def {
        key: "billing.price_automation",
        group: "billing",
        label: "Automation plan, monthly price",
        help: "The price ID for the monthly Automation price (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_AUTOMATION",
        restart: false,
    },
    Def {
        key: "billing.price_automation_yearly",
        group: "billing",
        label: "Automation plan, yearly price",
        help: "The price ID for the yearly Automation price (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_AUTOMATION_YEARLY",
        restart: false,
    },
    Def {
        key: "billing.price_agency",
        group: "billing",
        label: "Agency plan, monthly price",
        help: "Optional. The Agency plan is offered once both its prices are set (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_AGENCY",
        restart: false,
    },
    Def {
        key: "billing.price_agency_yearly",
        group: "billing",
        label: "Agency plan, yearly price",
        help: "Optional. The yearly Agency price (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_AGENCY_YEARLY",
        restart: false,
    },
    Def {
        key: "billing.price_x100",
        group: "billing",
        label: "X credits, pack of 100",
        help: "Optional. A one-time price for 100 X post credits (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_X100",
        restart: false,
    },
    Def {
        key: "billing.price_x500",
        group: "billing",
        label: "X credits, pack of 500",
        help: "Optional. A one-time price for 500 X post credits (starts with price_).",
        secret: false,
        env: "STRIPE_PRICE_X500",
        restart: false,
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
    Def {
        key: "server.terms_required",
        group: "server",
        label: "Ask people to accept Terms and Privacy Policy when they sign up",
        help: "On: each person must accept a Terms of Service and a Privacy Policy before using the app. Add the addresses of your own below, or they are shown the hosted SocialReins texts, which are not yours. Off: nobody is asked, which suits a server only your own team uses.",
        secret: false,
        env: "TERMS_REQUIRED",
        restart: false,
    },
    Def {
        key: "server.terms_url",
        group: "server",
        label: "Your Terms of Service address",
        help: "The full address, starting with https://, of your own Terms of Service. The sign-up page, the accept screen and the footer link to it instead of the hosted SocialReins page. SocialReins does not write these texts for you. Leave empty to keep the hosted one.",
        secret: false,
        env: "TERMS_URL",
        restart: false,
    },
    Def {
        key: "server.privacy_url",
        group: "server",
        label: "Your Privacy Policy address",
        help: "The full address, starting with https://, of your own Privacy Policy. The sign-up page, the accept screen and the footer link to it instead of the hosted SocialReins page. Leave empty to keep the hosted one.",
        secret: false,
        env: "PRIVACY_URL",
        restart: false,
    },
    Def {
        key: "server.inbox_retention_days",
        group: "server",
        label: "Keep inbox items for this many days",
        help: "A number from 1 to 3650, or 0 to keep everything. Once a day, comments and messages in the inbox older than this are deleted for good, with their replies. Lowering it deletes the older items at the next daily run. Contacts, posts and media stay. Leave empty for the default.",
        secret: false,
        env: "INBOX_RETENTION_DAYS",
        restart: false,
    },
    Def {
        key: "server.team_storage_bytes",
        group: "server",
        label: "Upload storage each team may use",
        help: "How much a team may keep in uploads (files added from a computer or phone). 0 means no limit; the most is 1 TB. A team an admin gave its own limit keeps that one. Lowering it deletes nothing: only new uploads are refused once a team is over. Leave empty for the default.",
        secret: false,
        env: "TEAM_STORAGE_BYTES",
        restart: false,
    },
    Def {
        key: "server.media_max_bytes",
        group: "server",
        label: "Largest video a post may carry",
        help: "From 1 byte to 1 GB (the most this server takes). Videos are streamed to your storage, so this is disk or bucket space, not memory. Images and PDFs stay at 100 MB whatever you set here. SocialReins's own web app passes uploads on without a limit, but a reverse proxy or CDN in front of the server can refuse a bigger one before it arrives (nginx allows 1 MB unless told otherwise, Cloudflare's free plan 100 MB): raise its request limit to match, or keep this one lower. Leave empty for the default.",
        secret: false,
        env: "MEDIA_MAX_BYTES",
        restart: true,
    },
];

/// The value in force while nothing is saved and the environment names none, for a setting that
/// has one the console should show (`Status::default`).
pub fn default_of(key: &str) -> Option<String> {
    match key {
        "module.docs" => Some("false".into()),
        "server.terms_required" => Some("true".into()),
        "server.inbox_retention_days" => {
            Some(crate::config::DEFAULT_INBOX_RETENTION_DAYS.to_string())
        }
        "server.team_storage_bytes" => Some(crate::config::DEFAULT_TEAM_STORAGE_BYTES.to_string()),
        "server.media_max_bytes" => Some(crate::services::media::MAX_BYTES.to_string()),
        _ => None,
    }
}

/// Whether `value` is an address a person can be sent to for a legal text: `http://` or
/// `https://` with a host, no spaces. Nothing else (`javascript:`, `data:`, a bare domain) is a
/// link the sign-up page may point at.
pub fn valid_legal_url(value: &str) -> bool {
    // The address parser reads `http:///privacy` as the host `privacy`: a host must follow the
    // slashes at once.
    let after_scheme = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"));
    !value.contains(char::is_whitespace)
        && after_scheme.is_some_and(|rest| !rest.starts_with(['/', '\\', '?', '#']))
        && crate::config::urls::host(value).is_some_and(|h| !h.is_empty())
}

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

/// Whether the effective values switch billing on.
fn billing_on(get: impl Fn(&str) -> Option<String>) -> bool {
    get("billing.enabled").is_some_and(|v| v == "true")
}

/// Stripe as the effective billing values make it, or `invalid_value` when they do not hold
/// together (a key or a price of the wrong shape, an Agency plan with one price, a price used
/// twice).
pub fn stripe_from(
    get: impl Fn(&str) -> Option<String>,
) -> Result<crate::modules::billing::stripe::Stripe, &'static str> {
    crate::modules::billing::stripe::Stripe::new(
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

/// The other half of a pair of keys that only work together: taking one away takes both, or
/// neither could ever be taken away (a server with half a pair is refused).
fn partner(key: &str) -> Option<&'static str> {
    match key {
        "site.turnstile_site_key" => Some("site.turnstile_secret_key"),
        "site.turnstile_secret_key" => Some("site.turnstile_site_key"),
        "google_drive.picker_api_key" => Some("google_drive.app_id"),
        "google_drive.app_id" => Some("google_drive.picker_api_key"),
        _ => None,
    }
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
    /// What applies while nothing is saved and the environment names nothing (`default_of`).
    pub default: Option<String>,
    /// What applies once no value is saved here: the environment's, else `default`. `None` for a
    /// secret.
    pub fallback: Option<String>,
    /// A module switch that `MODULES` decides: it cannot be saved here.
    pub locked: bool,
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
    billing: crate::modules::billing::Module,
    /// `MODULES` is set, so the module switches are the environment's alone.
    modules_locked: std::sync::atomic::AtomicBool,
    /// The billing values last put in force, so a round that finds the same ones keeps the prices
    /// already read from Stripe.
    billing_last: Mutex<Option<Vec<Option<String>>>>,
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
        billing: crate::modules::billing::Module,
    ) -> Self {
        Self(Arc::new(Inner {
            cipher,
            env,
            saved: Live::new(HashMap::new()),
            base,
            mailer,
            resend_endpoint,
            ai,
            billing,
            modules_locked: Default::default(),
            billing_last: Mutex::new(None),
            storage_at_start: Mutex::new(None),
            at_start: Mutex::new(HashMap::new()),
            lock: tokio::sync::Mutex::new(()),
            unreadable: Mutex::new(HashSet::new()),
        }))
    }

    /// Whether `key` is a module switch that `MODULES` decides.
    fn locked(&self, key: &str) -> bool {
        self.0.modules_locked.load(Ordering::Relaxed) && crate::modules::switches(key)
    }

    /// Leaves the module switches to the environment, for a server that sets `MODULES`.
    pub fn with_modules_locked(self, locked: bool) -> Self {
        self.0.modules_locked.store(locked, Ordering::Relaxed);
        self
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

    /// The values of the settings of `group` that need a restart to apply: a change to any other
    /// one is already in force and never makes a restart due.
    fn group_values(&self, group: &str) -> Vec<Option<String>> {
        DEFS.iter()
            .filter(|d| d.group == group && d.restart)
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

    /// Whether sign-up asks for the Terms and Privacy Policy: what is saved, else `base`, which is
    /// what the environment and the default say (`Site::terms_required`).
    pub fn terms_required(&self, base: bool) -> bool {
        self.saved_value("server.terms_required")
            .map_or(base, |v| v == "true")
    }

    /// The addresses of the operator's own Terms of Service and Privacy Policy, saved or from
    /// the environment. An environment value that is not an address counts as none.
    pub fn legal_urls(&self) -> (Option<String>, Option<String>) {
        let url = |key: &str| self.get(key).map(|(v, _)| v).filter(|v| valid_legal_url(v));
        (url("server.terms_url"), url("server.privacy_url"))
    }

    /// How long inbox items are kept (0 keeps everything): what is saved, else `base`.
    pub fn inbox_retention_days(&self, base: i64) -> i64 {
        self.saved_number("server.inbox_retention_days", base)
    }

    /// The upload bytes a team without a budget of its own may keep (0 is unlimited): what is
    /// saved, else `base`.
    pub fn team_storage_bytes(&self, base: i64) -> i64 {
        self.saved_number("server.team_storage_bytes", base)
    }

    /// The largest video, in bytes, a start with the saved value would run with, else `base`.
    pub fn media_max_bytes(&self, base: usize) -> usize {
        self.saved_value("server.media_max_bytes")
            .and_then(|v| v.parse().ok())
            .unwrap_or(base)
    }

    /// What is saved for `key` (never the environment's).
    fn saved_value(&self, key: &str) -> Option<String> {
        self.0.saved.get().get(key).cloned()
    }

    fn saved_number(&self, key: &str, base: i64) -> i64 {
        self.saved_value(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(base)
    }

    /// What an admin should know about the Terms and Privacy Policy people are asked to accept:
    /// while they are asked and an address of the operator's own is missing, the hosted SocialReins
    /// texts are the ones shown, and those are not the operator's. `hosted` is the hosted service
    /// itself, whose texts they are.
    pub fn legal_warning(&self, terms_required: bool, hosted: bool) -> Option<String> {
        if !terms_required || hosted {
            return None;
        }
        let (terms, privacy) = self.legal_urls();
        let missing = match (terms.is_some(), privacy.is_some()) {
            (true, true) => return None,
            (false, false) => "the address of your own Terms of Service or Privacy Policy",
            (false, true) => "the address of your own Terms of Service",
            (true, false) => "the address of your own Privacy Policy",
        };
        let which = if terms.is_none() && privacy.is_none() {
            "They are shown the hosted SocialReins texts, which are not yours."
        } else {
            "They are shown the hosted SocialReins text for it, which is not yours."
        };
        Some(format!(
            "People are asked to accept Terms and a Privacy Policy, but you have not set {missing}. {which} Add your own in Admin, Settings, Server, or turn the question off there."
        ))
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

    /// Puts what the values in force make in place: the mailer, the AI key and billing.
    fn apply(&self) {
        let saved = self.0.saved.get();
        self.apply_ai(&saved);
        self.apply_billing(&saved);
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

    /// Billing and its Stripe: what is saved over the environment's, or the environment's alone
    /// while nothing of the group is saved. Values that make no Stripe keep the last one.
    fn apply_billing(&self, saved: &HashMap<String, String>) {
        let group = || DEFS.iter().filter(|d| d.group == "billing");
        let get = |k: &str| Self::get_in(saved, &self.0.env, k).map(|(v, _)| v);
        let values = group()
            .any(|d| saved.contains_key(d.key))
            .then(|| group().map(|d| get(d.key)).collect::<Vec<_>>());
        let mut last = self
            .0
            .billing_last
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *last == values {
            return;
        }
        if values.is_none() {
            self.0.billing.reset();
        } else {
            match stripe_from(get) {
                Ok(stripe) => self.0.billing.set(billing_on(get), stripe),
                Err(code) => tracing::warn!(
                    code,
                    "the saved billing settings do not hold together: keeping the last ones"
                ),
            }
        }
        *last = values;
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
            // A switch saved before `MODULES` was set waits in the database until it is unset.
            if self.locked(&key) {
                continue;
            }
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
                    locked: self.locked(def.key),
                    source: found.as_ref().map(|(_, s)| *s),
                    has_value: found.is_some(),
                    default: default_of(def.key),
                    fallback: (!def.secret)
                        .then(|| self.0.env.get(def.key).cloned())
                        .flatten()
                        .or_else(|| default_of(def.key)),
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
    /// "keep it"). Clearing one of two keys that only work together (`partner`) clears the other,
    /// unless a new one came with it.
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
            if self.locked(def.key) {
                return Err(SaveError::Invalid("set_by_environment"));
            }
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
        let halves: Vec<String> = clear
            .iter()
            .filter(|k| next.contains_key(*k))
            .filter_map(|k| partner(k))
            .filter(|p| !set.iter().any(|(d, _)| d.key == *p))
            .map(str::to_owned)
            .collect();
        clear.extend(halves);
        for key in &clear {
            next.remove(key);
        }
        for (def, value) in &set {
            next.insert(def.key.to_owned(), value.clone());
        }
        self.validate(&next)?;
        if set.iter().any(|(d, _)| d.group == "billing")
            || clear.iter().any(|k| k.starts_with("billing."))
        {
            self.validate_billing(&next)?;
        }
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

    /// Takes a saved setting away, with the other half of its pair: the environment's value
    /// applies again.
    pub async fn remove(&self, db: &DatabaseConnection, key: &str) -> Result<(), SaveError> {
        let _held = self.0.lock.lock().await;
        def(key).ok_or(SaveError::Unknown)?;
        if self.locked(key) {
            return Err(SaveError::Invalid("set_by_environment"));
        }
        let mut next = self.0.saved.get();
        let gone: Vec<&str> = std::iter::once(key).chain(partner(key)).collect();
        for key in &gone {
            next.remove(*key);
        }
        self.validate(&next)?;
        if key.starts_with("billing.") {
            self.validate_billing(&next)?;
        }
        let txn = db.begin().await?;
        for key in &gone {
            delete(&txn, key).await?;
        }
        txn.commit().await?;
        self.0.saved.set(next);
        self.apply();
        Ok(())
    }

    /// Whether teams could pay: billing that is on without the key, the webhook's secret and the
    /// prices would hold every team to a plan it cannot buy. Asked only when billing is what
    /// changes, so an environment that says so already never blocks another page.
    fn validate_billing(&self, saved: &HashMap<String, String>) -> Result<(), SaveError> {
        let get = |k: &str| Self::get_in(saved, &self.0.env, k).map(|(v, _)| v);
        let stripe = stripe_from(get).map_err(SaveError::Invalid)?;
        if billing_on(get) && !(stripe.configured() && stripe.webhook_on()) {
            return Err(SaveError::Invalid("billing_incomplete"));
        }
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
        "billing.enabled" | "module.docs" | "monitoring.update_check" => {
            value == "true" || value == "false"
        }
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
        "server.terms_required" => value == "true" || value == "false",
        "server.terms_url" | "server.privacy_url" => valid_legal_url(value),
        "server.inbox_retention_days" => value
            .parse::<i64>()
            .is_ok_and(|n| (0..=crate::config::MAX_INBOX_RETENTION_DAYS).contains(&n)),
        "server.team_storage_bytes" => value
            .parse::<i64>()
            .is_ok_and(|n| (0..=crate::http::handlers::uploads::MAX_STORAGE_BYTES).contains(&n)),
        "server.media_max_bytes" => value
            .parse::<usize>()
            .is_ok_and(|n| (1..=crate::services::media::MAX_BYTES).contains(&n)),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn accepts(key: &str, value: &str) -> bool {
        check(def(key).unwrap(), value).is_ok()
    }

    #[test]
    fn a_legal_address_is_an_http_or_https_address_with_a_host() {
        for ok in [
            "https://example.com/terms",
            "http://localhost:3000/privacy",
            "https://example.com/legal?lang=en#privacy",
        ] {
            assert!(valid_legal_url(ok), "{ok}");
        }
        for bad in [
            "",
            "example.com/terms",
            "ftp://example.com/terms",
            "javascript:alert(1)",
            "data:text/html,hi",
            "https://",
            "http:///privacy",
            "https:///example.com/terms",
            "https://?x=1",
            "https://exa mple.com",
            "https://example.com/a b",
            "//example.com/terms",
        ] {
            assert!(!valid_legal_url(bad), "{bad}");
        }
    }

    #[test]
    fn the_server_numbers_stop_at_their_bounds() {
        let r = "server.inbox_retention_days";
        assert!(accepts(r, "0") && accepts(r, "1") && accepts(r, "3650"));
        assert!(!accepts(r, "-1") && !accepts(r, "3651") && !accepts(r, "7.5") && !accepts(r, "x"));
        let t = "server.team_storage_bytes";
        assert!(accepts(t, "0") && accepts(t, "1099511627776"));
        assert!(!accepts(t, "-5") && !accepts(t, "1099511627777") && !accepts(t, "2GB"));
        let m = "server.media_max_bytes";
        assert!(accepts(m, "1") && accepts(m, "1073741824"));
        assert!(!accepts(m, "0") && !accepts(m, "1073741825") && !accepts(m, "-1"));
        let s = "server.terms_required";
        assert!(accepts(s, "true") && accepts(s, "false"));
        assert!(!accepts(s, "yes") && !accepts(s, "TRUE") && !accepts(s, ""));
    }

    #[test]
    fn the_defaults_the_console_shows_are_the_ones_the_server_uses() {
        assert_eq!(default_of("server.terms_required").as_deref(), Some("true"));
        assert_eq!(
            default_of("server.inbox_retention_days").as_deref(),
            Some("365")
        );
        assert_eq!(
            default_of("server.team_storage_bytes").as_deref(),
            Some("5368709120")
        );
        assert_eq!(
            default_of("server.media_max_bytes").as_deref(),
            Some("1073741824")
        );
        assert_eq!(default_of("server.terms_url"), None);
        assert_eq!(default_of("mail.from"), None);
        // Each default is itself a value the setting accepts.
        for key in [
            "server.terms_required",
            "server.inbox_retention_days",
            "server.team_storage_bytes",
            "server.media_max_bytes",
        ] {
            assert!(accepts(key, &default_of(key).unwrap()), "{key}");
        }
    }

    #[test]
    fn only_media_waits_for_a_restart_in_the_server_group() {
        let waiting: Vec<&str> = DEFS
            .iter()
            .filter(|d| d.group == "server" && d.restart)
            .map(|d| d.key)
            .collect();
        assert_eq!(waiting, ["server.media_max_bytes"]);
    }
}
