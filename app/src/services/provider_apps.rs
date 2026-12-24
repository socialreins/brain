//! The apps registered at each network. Connecting an account needs the credentials of an app
//! its owner made at Meta, X, LinkedIn, TikTok, Pinterest or Google: a self-hosted install makes
//! its own. They come from the environment (`config.rs`) or, replacing it, from the admin
//! console (`http/handlers/admin.rs`), which saves them in `provider_apps` with the secret sealed
//! like the account tokens.
//!
//! Every connector holds its credentials in a `Live` cell shared with `ProviderApps`, so a save
//! (or a removal) takes effect at once on this process, and `load` (at start, then every minute
//! from the scheduler) brings the cells of the other replicas to what the database says.
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, RwLock},
};

use crate::database::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use socialreins_core::crypto::Cipher;
use uuid::Uuid;

use crate::services::connectors::google::Google;

/// A value the connectors share with the registry and the console can swap while the server runs.
/// No `Debug`: it holds credentials. A lock is never held across an `await`: `get` clones.
pub struct Live<T>(Arc<RwLock<T>>);

impl<T> Clone for Live<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Clone> Live<T> {
    pub fn new(value: T) -> Self {
        Self(Arc::new(RwLock::new(value)))
    }

    pub fn get(&self) -> T {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, value: T) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = value;
    }
}

/// A saved yes or no that replaces what the environment says (`None`: nothing saved).
pub type Tick = Live<Option<bool>>;

/// `(client id, client secret)` of one app, when it is set up.
pub type Creds = Live<Option<(String, String)>>;
/// A single optional value, such as a webhook verify token.
pub type Word = Live<Option<String>>;

/// One network that needs an app of its own, and what the console tells an admin about it.
pub struct Network {
    /// The key of `/v1/admin/settings/apps/{provider}` and of the `provider_apps` row.
    pub key: &'static str,
    pub name: &'static str,
    pub id_label: &'static str,
    pub secret_label: &'static str,
    /// The network's developer console, where the app is made.
    pub docs_url: &'static str,
    /// What the app must allow as redirect URIs, after `BRAIN_URL`. Google's one app serves both
    /// the YouTube connect and sign-in.
    pub callbacks: &'static [&'static str],
    /// An extra value kept sealed beside the secret.
    pub extra: Option<ExtraDef>,
    /// Where the network posts events to, after `BRAIN_URL`: the address to paste into the app's
    /// webhook settings. Empty when the network has no webhook.
    pub webhooks: &'static [&'static str],
    /// The permissions the app must be given, as the connector asks for them.
    pub scopes: &'static [&'static str],
    /// What the console says about review and limits, one sentence each.
    pub notes: &'static [&'static str],
    /// A tick for an approval the network grants the app, saved beside the app.
    pub flag: Option<FlagDef>,
}

/// An extra sealed value of an app: the webhook verify token.
pub struct ExtraDef {
    pub name: &'static str,
    pub label: &'static str,
    /// Comments and messages reach the install only through the webhook it opens, so without the
    /// token they never arrive (Meta). Not enforced on save: the app is saved first and the
    /// token after.
    pub required: bool,
    /// What it is for and what happens without it.
    pub help: &'static str,
}

/// A yes or no the admin ticks once the network approved the app for something. It replaces an
/// environment variable of the same meaning and applies at once.
pub struct FlagDef {
    /// The key in `app_settings`.
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
}

const META_TOKEN: ExtraDef = ExtraDef {
    name: "webhook_verify_token",
    label: "Webhook verify token",
    required: true,
    help: "Required for the Inbox and automations: Facebook and Instagram comments and messages reach SocialReins only through this webhook. Make up a long random word (Generate makes one), save it here and type the same word in Meta's webhook settings. Publishing works without it.",
};

const THREADS_TOKEN: ExtraDef = ExtraDef {
    name: "webhook_verify_token",
    label: "Webhook verify token (optional)",
    required: false,
    help: "Only for the replies and mentions webhook, which Threads delivers to an approved app. Without it SocialReins reads replies and mentions about every 5 minutes. Make up a long random word, save it here and type the same word in the app's webhook settings.",
};

/// In the order the console lists them. The scopes are what each connector asks for (a test holds
/// them to it), the notes what the install's own docs already say about review and limits.
pub const NETWORKS: [Network; 8] = [
    Network {
        key: "meta",
        name: "Facebook and Instagram",
        id_label: "App ID",
        secret_label: "App secret",
        docs_url: "https://developers.facebook.com/apps/",
        callbacks: &["/connect/meta/callback"],
        extra: Some(META_TOKEN),
        webhooks: &["/webhooks/meta"],
        scopes: &[
            "pages_show_list",
            "pages_read_engagement",
            "pages_manage_posts",
            "business_management",
            "instagram_basic",
            "instagram_content_publish",
            "instagram_manage_contents",
            "pages_manage_metadata",
            "pages_messaging",
            "pages_manage_engagement",
            "pages_read_user_content",
            "instagram_manage_comments",
            "instagram_manage_messages",
            "instagram_manage_engagement",
        ],
        notes: &[
            "Until Meta approves these permissions through App Review, and the app is in Live mode, only people with a role on the app (admin, developer or tester) can connect.",
            "Instagram accounts must be professional accounts linked to a Facebook Page.",
            "Agencies: the person who owns a client's Page has no role on your Meta app, so until the app is through App Review a client cannot connect their own Page to it.",
        ],
        flag: Some(FlagDef {
            key: "apps.meta.human_agent",
            label: "Meta approved the Human Agent feature",
            help: "Tick it once Meta approved your app for Human Agent. A person's reply to a message can then go out up to 7 days after the last message instead of 24 hours.",
        }),
    },
    Network {
        key: "threads",
        name: "Threads",
        id_label: "Threads app ID",
        secret_label: "Threads app secret",
        docs_url: "https://developers.facebook.com/apps/",
        callbacks: &["/connect/threads/callback"],
        extra: Some(THREADS_TOKEN),
        webhooks: &["/webhooks/threads"],
        scopes: &[
            "threads_basic",
            "threads_content_publish",
            "threads_manage_replies",
            "threads_delete",
            "threads_read_replies",
            "threads_manage_mentions",
            "threads_manage_insights",
        ],
        notes: &[
            "While the app is in development, add your Threads account as a Threads tester and accept the invite in Threads.",
            "Threads has its own app ID and secret, separate from the Facebook and Instagram app.",
        ],
        flag: None,
    },
    Network {
        key: "linkedin",
        name: "LinkedIn profiles",
        id_label: "Client ID",
        secret_label: "Client secret",
        docs_url: "https://www.linkedin.com/developers/apps",
        callbacks: &["/connect/linkedin/callback"],
        extra: None,
        webhooks: &[],
        scopes: &[
            "openid",
            "profile",
            "email",
            "w_member_social",
        ],
        notes: &[
            "This connects a personal profile. LinkedIn tokens last about 60 days and only approved partner apps get a refresh token, so you reconnect when SocialReins shows the account as expiring.",
            "Company Pages need a second LinkedIn app: see LinkedIn Pages.",
        ],
        flag: None,
    },
    Network {
        key: "linkedin-pages",
        name: "LinkedIn Pages",
        id_label: "Client ID",
        secret_label: "Client secret",
        docs_url: "https://www.linkedin.com/developers/apps",
        callbacks: &["/connect/linkedin-pages/callback"],
        extra: None,
        webhooks: &[],
        scopes: &[
            "rw_organization_admin",
            "r_organization_social_feed",
            "w_organization_social_feed",
            "w_organization_social",
        ],
        notes: &[
            "A second LinkedIn app, for Company Pages. LinkedIn approves its Community Management API only for a new app with no other product, so the app for profiles cannot be used here.",
            "Save the app, then tick the approval below once LinkedIn granted it. Until then no Page can be connected.",
            "A new approval is the Development tier: LinkedIn allows 500 calls a day for the app and 100 for each member.",
        ],
        flag: Some(FlagDef {
            key: "apps.linkedin.community_api",
            label: "LinkedIn approved the Community Management API",
            help: "Tick it only after LinkedIn approved this app for the Community Management API. Add account then offers LinkedIn Pages, which adds the Pages the signed-in member administers, posts as them, shows and answers their comments, and reads their post stats. Left off, no Page can be connected and no Page call is made.",
        }),
    },
    Network {
        key: "x",
        name: "X",
        id_label: "Client ID",
        secret_label: "Client secret",
        docs_url: "https://developer.x.com/en/portal/dashboard",
        callbacks: &["/connect/x/callback"],
        extra: None,
        webhooks: &[],
        scopes: &[
            "tweet.read",
            "tweet.write",
            "users.read",
            "offline.access",
            "media",
            "dm.read",
            "dm.write",
            "like.write",
            "tweet.moderate.write",
        ],
        notes: &[
            "Choose the Web App type so X gives you a Client ID and Secret. New OAuth 2.0 apps have no permission menu: SocialReins asks for the scopes below when an account connects, and a person may untick the inbox four and still publish.",
            "X charges for API use under its own plans, and reading counts: each post, user and DM it returns is billed.",
        ],
        flag: Some(FlagDef {
            key: "apps.x.post_stats",
            label: "Read post stats from X, which X bills",
            help: "Reads the likes, replies, reposts and views of X posts published here: once a day for a post's first 7 days, and when someone presses Refresh stats. X bills about $0.005 for each post read. All accounts together stop at 1,000 reads a month, about $5, unless X_STATS_MONTHLY_READS on the server says otherwise. Left off, no post is read for its stats.",
        }),
    },
    Network {
        key: "tiktok",
        name: "TikTok",
        id_label: "Client key",
        secret_label: "Client secret",
        docs_url: "https://developers.tiktok.com/apps/",
        callbacks: &["/connect/tiktok/callback"],
        extra: None,
        webhooks: &[],
        scopes: &[
            "user.info.basic",
            "video.upload",
            "video.publish",
            "video.list",
        ],
        notes: &[
            "Until TikTok approves your app, an unaudited app can only post to an account whose own privacy is set to private in TikTok, and every post it makes stays private.",
            "Add your own TikTok account as a target user while the app is in the sandbox.",
            "video.list is only for post stats and is asked for only after the tick below.",
        ],
        flag: Some(FlagDef {
            key: "apps.tiktok.video_list",
            label: "TikTok approved the Display API (video.list)",
            help: "Tick it only after TikTok approved your app for video.list. SocialReins then asks for it when an account connects and reads the likes, comments, shares and views of its public videos. Accounts connected before need to connect again. Ticked too early, TikTok refuses every connect.",
        }),
    },
    Network {
        key: "pinterest",
        name: "Pinterest",
        id_label: "App ID",
        secret_label: "App secret",
        docs_url: "https://developers.pinterest.com/apps/",
        callbacks: &["/connect/pinterest/callback"],
        extra: None,
        webhooks: &[],
        scopes: &[
            "boards:read",
            "boards:write",
            "pins:read",
            "pins:write",
            "user_accounts:read",
        ],
        notes: &[
            "A new app gets Trial access first: every pin and board it makes is visible only to the account that made it. Ask for Standard access on the app's card to make pins public.",
        ],
        flag: None,
    },
    Network {
        key: "google",
        name: "Google (YouTube, sign-in and Drive)",
        id_label: "Client ID",
        secret_label: "Client secret",
        docs_url: "https://console.cloud.google.com/apis/credentials",
        callbacks: &[
            "/connect/youtube/callback",
            "/auth/google/callback",
            "/connect/drive/callback",
        ],
        extra: None,
        webhooks: &[],
        scopes: &[
            "youtube.upload",
            "youtube.readonly",
            "youtube.force-ssl",
            "drive.file",
        ],
        notes: &[
            "Google Drive for media (optional) uses this same app: enable the Google Drive API and the Google Picker API in the project, add the scope drive.file to the consent screen and the Drive redirect address below to the OAuth client, then set the Picker API key and project number under Google Drive for media. Without them Drive is not offered.",
            "While the consent screen is in Testing, only your listed test users can connect and Google ends their access after 7 days. Publish the app, and finish Google's verification for these scopes, to lift that.",
        ],
        flag: None,
    },
];

pub fn network(key: &str) -> Option<&'static Network> {
    NETWORKS.iter().find(|n| n.key == key)
}

const MAX_ID: usize = 200;
const MAX_SECRET: usize = 500;
const MAX_EXTRA: usize = 200;

/// What a person sends to save an app. `client_secret` left out or blank keeps the saved one;
/// `extra` left out keeps the saved one and an empty one clears it.
pub struct Input {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub extra: Option<String>,
}

pub enum SaveError {
    /// Not one of `NETWORKS`.
    Unknown,
    /// A `422` code for the answer.
    Invalid(&'static str),
    Db(DbErr),
}

impl From<DbErr> for SaveError {
    fn from(e: DbErr) -> Self {
        Self::Db(e)
    }
}

enum Extra {
    Keep,
    Clear,
    Set(String),
}

struct Clean {
    id: String,
    secret: Option<String>,
    extra: Extra,
}

/// A credential is one visible word: no spaces or control characters, which no network's ids or
/// secrets have and which would break a header or a link.
fn word(raw: &str, max: usize) -> Option<&str> {
    let s = raw.trim();
    let ok = !s.is_empty()
        && s.chars().count() <= max
        && !s.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then_some(s)
}

fn clean(network: &Network, input: Input) -> Result<Clean, SaveError> {
    let invalid = |code| SaveError::Invalid(code);
    let id = word(&input.client_id, MAX_ID)
        .ok_or_else(|| invalid("invalid_client_id"))?
        .to_owned();
    let secret = match input.client_secret.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) => Some(
            word(s, MAX_SECRET)
                .ok_or_else(|| invalid("invalid_client_secret"))?
                .to_owned(),
        ),
    };
    let extra = match input.extra.as_deref().map(str::trim) {
        None => Extra::Keep,
        Some("") => Extra::Clear,
        Some(_) if network.extra.is_none() => return Err(invalid("invalid_extra")),
        Some(e) => Extra::Set(
            word(e, MAX_EXTRA)
                .ok_or_else(|| invalid("invalid_extra"))?
                .to_owned(),
        ),
    };
    Ok(Clean { id, secret, extra })
}

/// A saved app, decrypted, as the connectors use it.
struct Saved {
    id: String,
    secret: String,
    extra: Option<String>,
}

/// The cells a network's credentials are put in, and what to go back to when nothing is saved.
enum Target {
    Creds {
        cell: Creds,
        env: Option<(String, String)>,
    },
    /// Google sign-in: a `Google` made from the credentials, keeping its endpoints.
    Google {
        slot: Live<Option<Google>>,
        env: Option<Google>,
    },
}

struct Entry {
    network: &'static Network,
    targets: Vec<Target>,
    /// Where a saved `extra` goes (the webhook verify token).
    extra: Option<Word>,
    /// Whether the server's settings (environment) give the `extra` a value.
    extra_env: bool,
    /// Whether the server's settings (environment) give this network an app, and its id.
    env_id: Option<String>,
    /// What that app's secret shows of itself (`mask::tail`), so the console can tell which it is.
    env_mask: Option<String>,
    /// The tick of an approval (`Network::flag`): the saved value, and the one the environment gave.
    flag: Option<(Tick, bool)>,
}

impl Entry {
    fn apply(&self, saved: Option<&Saved>) {
        for target in &self.targets {
            match target {
                Target::Creds { cell, env } => {
                    let want = saved
                        .map(|s| (s.id.clone(), s.secret.clone()))
                        .or_else(|| env.clone());
                    if cell.get() != want {
                        cell.set(want);
                    }
                }
                Target::Google { slot, env } => {
                    let want = match saved {
                        Some(s) => match slot.get().or_else(|| env.clone()) {
                            Some(g) => Some(g.with_app(&s.id, &s.secret)),
                            None => match Google::new(&s.id, &s.secret) {
                                Ok(g) => Some(g),
                                Err(e) => {
                                    tracing::error!(error = %e, "google sign-in client not built");
                                    continue;
                                }
                            },
                        },
                        None => env.clone(),
                    };
                    let same = match (slot.get(), &want) {
                        (None, None) => true,
                        (Some(a), Some(b)) => a.same_app(b),
                        _ => false,
                    };
                    if !same {
                        slot.set(want);
                    }
                }
            }
        }
        if let Some(cell) = &self.extra {
            cell.set(saved.and_then(|s| s.extra.clone()));
        }
    }
}

/// Where an app's credentials come from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// Saved from the admin console: they replace the server's settings.
    Saved,
    /// The environment variables.
    Env,
    None,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Saved => "saved",
            Self::Env => "env",
            Self::None => "none",
        }
    }
}

/// What the console shows of one network. Never the secret.
pub struct Status {
    pub network: &'static Network,
    pub source: Source,
    pub client_id: Option<String>,
    /// What the secret in use shows of itself (`mask::tail`); `None` when there is none, or the
    /// saved one cannot be opened.
    pub secret_masked: Option<String>,
    /// A webhook verify token is saved here (one from the environment is not shown).
    pub extra_set: bool,
    /// What that token shows of itself, when it can be opened.
    pub extra_masked: Option<String>,
    /// A verify token is in force, saved here or from the environment, so the console can warn
    /// when a network that needs one has none.
    pub extra_in_use: bool,
    /// The approval tick in force and where it comes from; `None` for a network with none.
    pub flag: Option<FlagStatus>,
}

/// An approval tick as the console shows it.
pub struct FlagStatus {
    pub on: bool,
    /// `Saved` (ticked or unticked here), `Env` (the environment says yes) or `None` (off).
    pub source: Source,
}

/// The cells of every connector that has an app, for `ProviderApps::new`.
pub struct Wiring {
    pub meta: (Creds, Word),
    pub threads: (Creds, Word),
    pub linkedin: Creds,
    pub linkedin_pages: Creds,
    pub x: Creds,
    pub tiktok: Creds,
    pub pinterest: Creds,
    /// The YouTube connector's cell and Google sign-in, which the one Google app serves.
    pub youtube: Creds,
    pub google: Live<Option<Google>>,
    /// The Human Agent tick and what `META_HUMAN_AGENT` said.
    /// Whether the environment gave a webhook verify token (`META_WEBHOOK_TOKEN`).
    pub meta_env_token: bool,
    /// Whether the environment gave a Threads webhook verify token.
    pub threads_env_token: bool,
    pub meta_human_agent: (Tick, bool),
    /// The Community Management API tick and what `LINKEDIN_COMMUNITY_API` said.
    pub linkedin_community_api: (Tick, bool),
    /// The X post stats tick and what `X_POST_STATS` said.
    pub x_post_stats: (Tick, bool),
    /// The TikTok Display API tick and what `TIKTOK_VIDEO_LIST` said.
    pub tiktok_video_list: (Tick, bool),
}

/// A saved row: `(id, sealed secret, sealed extra)`.
type Row = (String, Vec<u8>, Option<Vec<u8>>);

struct Inner {
    cipher: Arc<Cipher>,
    entries: Vec<Entry>,
    /// Networks whose saved row could not be opened, so the log says so once.
    unreadable: std::sync::Mutex<HashSet<&'static str>>,
    /// A save and a refresh from the database never run together, so a refresh that read the old
    /// row cannot undo a save that just landed.
    lock: tokio::sync::Mutex<()>,
}

/// The saved apps, applied to the connectors. Cheap to clone.
#[derive(Clone)]
pub struct ProviderApps(Arc<Inner>);

fn creds(cell: &Creds) -> Target {
    Target::Creds {
        cell: cell.clone(),
        env: cell.get(),
    }
}

impl ProviderApps {
    /// Takes the cells as they are now (what the environment gave) as the fallback for a network
    /// with nothing saved.
    pub fn new(cipher: Arc<Cipher>, w: Wiring) -> Self {
        let make = |key: &str,
                    targets: Vec<Target>,
                    extra: Option<(Word, bool)>,
                    flag: Option<(Tick, bool)>| {
            let env_id = targets.iter().find_map(|t| match t {
                Target::Creds { env, .. } => env.as_ref().map(|(id, _)| id.clone()),
                Target::Google { env, .. } => env.as_ref().map(|g| g.client_id.clone()),
            });
            // Google sign-in alone (no YouTube app in the environment) has no secret to read
            // back here: it shows only dots.
            let env_mask = env_id.as_ref().map(|_| {
                targets
                    .iter()
                    .find_map(|t| match t {
                        Target::Creds { env, .. } => env
                            .as_ref()
                            .map(|(_, secret)| socialreins_core::mask::tail(secret)),
                        Target::Google { .. } => None,
                    })
                    .unwrap_or_else(|| socialreins_core::mask::DOTS.to_owned())
            });
            Entry {
                network: network(key).expect("a known network"),
                targets,
                extra_env: extra.as_ref().is_some_and(|(_, env)| *env),
                extra: extra.map(|(cell, _)| cell),
                env_id,
                env_mask,
                flag,
            }
        };
        let entries = vec![
            make(
                "meta",
                vec![creds(&w.meta.0)],
                Some((w.meta.1, w.meta_env_token)),
                Some(w.meta_human_agent),
            ),
            make(
                "threads",
                vec![creds(&w.threads.0)],
                Some((w.threads.1, w.threads_env_token)),
                None,
            ),
            make("linkedin", vec![creds(&w.linkedin)], None, None),
            make(
                "linkedin-pages",
                vec![creds(&w.linkedin_pages)],
                None,
                Some(w.linkedin_community_api),
            ),
            make("x", vec![creds(&w.x)], None, Some(w.x_post_stats)),
            make(
                "tiktok",
                vec![creds(&w.tiktok)],
                None,
                Some(w.tiktok_video_list),
            ),
            make("pinterest", vec![creds(&w.pinterest)], None, None),
            make(
                "google",
                vec![
                    creds(&w.youtube),
                    Target::Google {
                        env: w.google.get(),
                        slot: w.google,
                    },
                ],
                None,
                None,
            ),
        ];
        Self(Arc::new(Inner {
            cipher,
            entries,
            unreadable: std::sync::Mutex::default(),
            lock: tokio::sync::Mutex::new(()),
        }))
    }

    fn entry(&self, key: &str) -> Option<&Entry> {
        self.0.entries.iter().find(|e| e.network.key == key)
    }

    fn open(&self, sealed: &[u8]) -> Option<String> {
        String::from_utf8(self.0.cipher.decrypt(sealed)?).ok()
    }

    /// Every saved row by provider: `(id, sealed secret, sealed extra)`. At most one per network.
    async fn all(db: &DatabaseConnection) -> Result<HashMap<String, Row>, DbErr> {
        let stmt = Statement::from_string(
            DbBackend::Postgres,
            "SELECT provider, client_id, client_secret, extra FROM provider_apps",
        );
        db.query_all_raw(stmt)
            .await?
            .iter()
            .map(|row| {
                Ok((
                    row.try_get("", "provider")?,
                    (
                        row.try_get("", "client_id")?,
                        row.try_get("", "client_secret")?,
                        row.try_get("", "extra")?,
                    ),
                ))
            })
            .collect()
    }

    fn saved(&self, row: &Row) -> Option<Saved> {
        Some(Saved {
            id: row.0.clone(),
            secret: self.open(&row.1)?,
            extra: row.2.as_deref().and_then(|e| self.open(e)),
        })
    }

    /// Reads every saved app and puts it (or, for a network with none, the server's settings) in
    /// the connectors. At start and every minute, so every replica follows a save.
    pub async fn load(&self, db: &DatabaseConnection) -> Result<(), DbErr> {
        let _held = self.0.lock.lock().await;
        let mut rows = Self::all(db).await?;
        for entry in &self.0.entries {
            let key = entry.network.key;
            let row = rows.remove(key);
            let saved = row.as_ref().and_then(|r| self.saved(r));
            // Said once, not every minute, for as long as the row stays unreadable.
            let mut unreadable = self.0.unreadable.lock().unwrap_or_else(|e| e.into_inner());
            if row.is_some() && saved.is_none() {
                if unreadable.insert(key) {
                    tracing::warn!(
                        provider = key,
                        "the saved app cannot be read (was ENCRYPTION_KEY changed?): using the \
                         server's settings"
                    );
                }
            } else {
                unreadable.remove(key);
            }
            drop(unreadable);
            entry.apply(saved.as_ref());
        }
        let ticks = Self::ticks(db).await?;
        for entry in &self.0.entries {
            if let (Some((cell, _)), Some(def)) = (&entry.flag, &entry.network.flag) {
                let want = ticks.get(def.key).map(|v| v == "true");
                if cell.get() != want {
                    cell.set(want);
                }
            }
        }
        Ok(())
    }

    /// The saved approval ticks by `app_settings` key.
    async fn ticks(db: &DatabaseConnection) -> Result<HashMap<String, String>, DbErr> {
        let stmt = Statement::from_string(
            DbBackend::Postgres,
            "SELECT key, value FROM app_settings WHERE key LIKE 'apps.%' AND value IS NOT NULL",
        );
        db.query_all_raw(stmt)
            .await?
            .iter()
            .map(|row| Ok((row.try_get("", "key")?, row.try_get("", "value")?)))
            .collect()
    }

    /// Every network, where its app comes from and its id.
    pub async fn statuses(&self, db: &DatabaseConnection) -> Result<Vec<Status>, DbErr> {
        let rows = Self::all(db).await?;
        Ok(self
            .0
            .entries
            .iter()
            .map(|entry| self.status_of(entry, rows.get(entry.network.key)))
            .collect())
    }

    fn status_of(&self, entry: &Entry, row: Option<&Row>) -> Status {
        let mask = |sealed: &[u8]| self.open(sealed).map(|v| socialreins_core::mask::tail(&v));
        let extra_in_use = entry
            .extra
            .as_ref()
            .is_some_and(|cell| cell.get().is_some())
            || entry.extra_env;
        let flag = entry.flag.as_ref().map(|(cell, env)| match cell.get() {
            Some(on) => FlagStatus {
                on,
                source: Source::Saved,
            },
            None => FlagStatus {
                on: *env,
                source: if *env { Source::Env } else { Source::None },
            },
        });
        match row {
            Some((client_id, secret, extra)) => Status {
                network: entry.network,
                source: Source::Saved,
                client_id: Some(client_id.clone()),
                secret_masked: mask(secret),
                extra_set: extra.is_some(),
                extra_masked: extra.as_deref().and_then(mask),
                extra_in_use,
                flag,
            },
            None => Status {
                network: entry.network,
                source: if entry.env_id.is_some() {
                    Source::Env
                } else {
                    Source::None
                },
                client_id: entry.env_id.clone(),
                secret_masked: entry.env_mask.clone(),
                extra_set: false,
                extra_masked: None,
                extra_in_use,
                flag,
            },
        }
    }

    /// Saves the app of `provider` and applies it at once. A secret left out keeps the saved one
    /// (`client_secret_required` when none is saved).
    pub async fn save(
        &self,
        db: &DatabaseConnection,
        provider: &str,
        by: Uuid,
        input: Input,
    ) -> Result<Status, SaveError> {
        let entry = self.entry(provider).ok_or(SaveError::Unknown)?;
        let clean = clean(entry.network, input)?;
        let _held = self.0.lock.lock().await;
        let old = Self::all(db).await?.remove(provider);
        let (sealed_secret, secret) = match clean.secret {
            Some(s) => (self.0.cipher.encrypt(s.as_bytes()), s),
            None => {
                let kept = old.as_ref().and_then(|(_, sealed, _)| {
                    let plain = self.open(sealed)?;
                    Some((sealed.clone(), plain))
                });
                kept.ok_or(SaveError::Invalid("client_secret_required"))?
            }
        };
        let kept_extra = || {
            old.as_ref()
                .and_then(|(_, _, sealed)| sealed.as_ref())
                .and_then(|sealed| Some((sealed.clone(), self.open(sealed)?)))
        };
        let (sealed_extra, extra) = match clean.extra {
            Extra::Set(e) => (Some(self.0.cipher.encrypt(e.as_bytes())), Some(e)),
            Extra::Clear => (None, None),
            Extra::Keep => match kept_extra() {
                Some((sealed, plain)) => (Some(sealed), Some(plain)),
                None => (None, None),
            },
        };
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO provider_apps (provider, client_id, client_secret, extra, updated_by) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (provider) DO UPDATE SET client_id = EXCLUDED.client_id, \
               client_secret = EXCLUDED.client_secret, extra = EXCLUDED.extra, \
               updated_at = now(), updated_by = EXCLUDED.updated_by",
            [
                provider.into(),
                clean.id.clone().into(),
                sealed_secret.into(),
                sealed_extra.into(),
                by.into(),
            ],
        );
        db.execute_raw(stmt).await?;
        entry.apply(Some(&Saved {
            id: clean.id,
            secret,
            extra,
        }));
        let row = Self::all(db).await?.remove(provider);
        Ok(self.status_of(entry, row.as_ref()))
    }

    /// Ticks or unticks the approval of `provider` (`Network::flag`) and applies it at once, with
    /// no restart. A saved answer replaces the environment's, whichever way it goes.
    pub async fn save_flag(
        &self,
        db: &DatabaseConnection,
        provider: &str,
        by: Uuid,
        on: bool,
    ) -> Result<Status, SaveError> {
        let entry = self.entry(provider).ok_or(SaveError::Unknown)?;
        let (Some((cell, _)), Some(def)) = (&entry.flag, &entry.network.flag) else {
            return Err(SaveError::Unknown);
        };
        let _held = self.0.lock.lock().await;
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO app_settings (key, value, sealed, updated_by) \
             VALUES ($1, $2, NULL, $3) ON CONFLICT (key) DO UPDATE SET \
             value = $2, sealed = NULL, updated_at = now(), updated_by = $3",
            [def.key.into(), on.to_string().into(), by.into()],
        ))
        .await?;
        cell.set(Some(on));
        let row = Self::all(db).await?.remove(provider);
        Ok(self.status_of(entry, row.as_ref()))
    }

    /// Removes the saved app of `provider`, so the server's settings (or nothing) apply again.
    pub async fn remove(
        &self,
        db: &DatabaseConnection,
        provider: &str,
    ) -> Result<Status, SaveError> {
        let entry = self.entry(provider).ok_or(SaveError::Unknown)?;
        let _held = self.0.lock.lock().await;
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM provider_apps WHERE provider = $1",
            [provider.into()],
        ))
        .await?;
        entry.apply(None);
        Ok(self.status_of(entry, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(id: &str, secret: Option<&str>, extra: Option<&str>) -> Input {
        Input {
            client_id: id.into(),
            client_secret: secret.map(Into::into),
            extra: extra.map(Into::into),
        }
    }

    fn code(r: Result<Clean, SaveError>) -> Option<&'static str> {
        match r {
            Err(SaveError::Invalid(c)) => Some(c),
            _ => None,
        }
    }

    #[test]
    fn every_network_is_listed_once_with_https_docs_and_callbacks() {
        let keys: Vec<_> = NETWORKS.iter().map(|n| n.key).collect();
        assert_eq!(
            keys,
            [
                "meta",
                "threads",
                "linkedin",
                "linkedin-pages",
                "x",
                "tiktok",
                "pinterest",
                "google"
            ]
        );
        for n in &NETWORKS {
            assert!(n.docs_url.starts_with("https://"), "{}", n.key);
            assert!(!n.callbacks.is_empty() && n.callbacks.iter().all(|c| c.starts_with('/')));
            assert_eq!(network(n.key).map(|n| n.key), Some(n.key));
        }
        assert!(network("youtube").is_none() && network("bluesky").is_none());
    }

    #[test]
    fn credentials_are_trimmed_single_words_within_their_caps() {
        let x = network("x").unwrap();
        let ok = clean(x, input("  id  ", Some(" s "), None)).ok().unwrap();
        assert_eq!((ok.id.as_str(), ok.secret.as_deref()), ("id", Some("s")));
        assert!(matches!(ok.extra, Extra::Keep));
        assert_eq!(
            code(clean(x, input("", Some("s"), None))),
            Some("invalid_client_id")
        );
        assert_eq!(
            code(clean(x, input("a b", Some("s"), None))),
            Some("invalid_client_id")
        );
        assert_eq!(
            code(clean(x, input(&"a".repeat(MAX_ID + 1), Some("s"), None))),
            Some("invalid_client_id")
        );
        assert!(clean(x, input(&"a".repeat(MAX_ID), Some("s"), None)).is_ok());
        assert_eq!(
            code(clean(x, input("a", Some("a\tb"), None))),
            Some("invalid_client_secret")
        );
        assert_eq!(
            code(clean(
                x,
                input("a", Some(&"s".repeat(MAX_SECRET + 1)), None)
            )),
            Some("invalid_client_secret")
        );
        // Blank means keep the saved one.
        assert!(clean(x, input("a", Some("  "), None))
            .unwrap_or_else(|_| panic!())
            .secret
            .is_none());
    }

    #[test]
    fn the_extra_value_only_belongs_to_networks_that_have_one() {
        let meta = network("meta").unwrap();
        let x = network("x").unwrap();
        let set = clean(meta, input("a", None, Some(" tok "))).ok().unwrap();
        assert!(matches!(set.extra, Extra::Set(ref t) if t == "tok"));
        let cleared = clean(meta, input("a", None, Some(""))).ok().unwrap();
        assert!(matches!(cleared.extra, Extra::Clear));
        assert_eq!(
            code(clean(x, input("a", None, Some("tok")))),
            Some("invalid_extra")
        );
        assert_eq!(
            code(clean(meta, input("a", None, Some("two words")))),
            Some("invalid_extra")
        );
        // Clearing what a network does not have is harmless.
        assert!(clean(x, input("a", None, Some(""))).is_ok());
    }

    /// The permissions the console lists are the ones the connector asks for, no more, no fewer.
    #[test]
    fn the_listed_scopes_are_the_ones_each_connector_asks_for() {
        use crate::services::connectors::{linkedin, meta, pinterest, threads, tiktok, x, youtube};
        let words = |s: &str| -> Vec<String> {
            s.split(|c: char| c == ',' || c.is_whitespace())
                .filter(|w| !w.is_empty())
                .map(|w| w.rsplit('/').next().unwrap().to_owned())
                .collect()
        };
        let asked = |key: &str| -> Vec<String> {
            match key {
                "meta" => words(meta::SCOPES),
                "threads" => words(threads::SCOPES),
                "linkedin" => words(linkedin::SCOPES),
                "linkedin-pages" => words(linkedin::PAGE_SCOPES),
                "x" => words(&format!("{} {}", x::SCOPES, x::INBOX_SCOPES)),
                "tiktok" => words(&format!("{},{}", tiktok::SCOPES, tiktok::STATS_SCOPE)),
                "pinterest" => words(pinterest::SCOPES),
                "google" => words(&format!(
                    "{} {}",
                    youtube::SCOPES,
                    crate::services::media_source::drive::SCOPE
                )),
                other => panic!("{other}"),
            }
        };
        for n in &NETWORKS {
            let listed: Vec<String> = n.scopes.iter().map(|s| (*s).to_owned()).collect();
            assert_eq!(listed, asked(n.key), "{}", n.key);
        }
    }

    #[test]
    fn webhooks_and_ticks_are_listed_only_where_the_network_has_them() {
        let with_webhook: Vec<_> = NETWORKS
            .iter()
            .filter(|n| !n.webhooks.is_empty())
            .map(|n| n.key)
            .collect();
        assert_eq!(with_webhook, ["meta", "threads"]);
        let with_tick: Vec<_> = NETWORKS
            .iter()
            .filter(|n| n.flag.is_some())
            .map(|n| n.key)
            .collect();
        assert_eq!(with_tick, ["meta", "linkedin-pages", "x", "tiktok"]);
        let keys: HashSet<_> = NETWORKS
            .iter()
            .filter_map(|n| n.flag.as_ref().map(|f| f.key))
            .collect();
        assert_eq!(keys.len(), with_tick.len(), "each tick has its own key");
        assert!(keys.iter().all(|k| k.starts_with("apps.")));
        for n in &NETWORKS {
            assert!(
                n.webhooks.iter().all(|w| w.starts_with("/webhooks/")),
                "{}",
                n.key
            );
            assert!(!n.notes.is_empty(), "{} has notes", n.key);
        }
        // Where comments and messages come only through the webhook, the token is required.
        let required = |key: &str| network(key).unwrap().extra.as_ref().unwrap().required;
        assert!(required("meta"));
        assert!(!required("threads"));
    }

    #[test]
    fn no_text_the_console_shows_has_an_em_dash() {
        for n in &NETWORKS {
            let mut all: Vec<&str> = n.notes.to_vec();
            all.push(n.name);
            if let Some(e) = &n.extra {
                all.extend([e.label, e.help]);
            }
            if let Some(f) = &n.flag {
                all.extend([f.label, f.help]);
            }
            assert!(all.iter().all(|t| !t.contains('\u{2014}')), "{}", n.key);
        }
    }

    #[test]
    fn a_live_cell_is_shared_by_its_clones() {
        let a = Live::new(None::<String>);
        let b = a.clone();
        b.set(Some("x".into()));
        assert_eq!(a.get().as_deref(), Some("x"));
    }
}
