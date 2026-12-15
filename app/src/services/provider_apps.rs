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
    /// An optional extra value kept sealed beside the secret: `(name, label)`.
    pub extra: Option<(&'static str, &'static str)>,
}

const WEBHOOK_TOKEN: Option<(&str, &str)> =
    Some(("webhook_verify_token", "Webhook verify token (optional)"));

/// In the order the console lists them.
pub const NETWORKS: [Network; 7] = [
    Network {
        key: "meta",
        name: "Facebook and Instagram",
        id_label: "App ID",
        secret_label: "App secret",
        docs_url: "https://developers.facebook.com/apps/",
        callbacks: &["/connect/meta/callback"],
        extra: WEBHOOK_TOKEN,
    },
    Network {
        key: "threads",
        name: "Threads",
        id_label: "Threads app ID",
        secret_label: "Threads app secret",
        docs_url: "https://developers.facebook.com/apps/",
        callbacks: &["/connect/threads/callback"],
        extra: WEBHOOK_TOKEN,
    },
    Network {
        key: "linkedin",
        name: "LinkedIn",
        id_label: "Client ID",
        secret_label: "Client secret",
        docs_url: "https://www.linkedin.com/developers/apps",
        callbacks: &["/connect/linkedin/callback"],
        extra: None,
    },
    Network {
        key: "x",
        name: "X",
        id_label: "Client ID",
        secret_label: "Client secret",
        docs_url: "https://developer.x.com/en/portal/dashboard",
        callbacks: &["/connect/x/callback"],
        extra: None,
    },
    Network {
        key: "tiktok",
        name: "TikTok",
        id_label: "Client key",
        secret_label: "Client secret",
        docs_url: "https://developers.tiktok.com/apps/",
        callbacks: &["/connect/tiktok/callback"],
        extra: None,
    },
    Network {
        key: "pinterest",
        name: "Pinterest",
        id_label: "App ID",
        secret_label: "App secret",
        docs_url: "https://developers.pinterest.com/apps/",
        callbacks: &["/connect/pinterest/callback"],
        extra: None,
    },
    Network {
        key: "google",
        name: "Google (YouTube and sign-in)",
        id_label: "Client ID",
        secret_label: "Client secret",
        docs_url: "https://console.cloud.google.com/apis/credentials",
        callbacks: &["/connect/youtube/callback", "/auth/google/callback"],
        extra: None,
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
    /// Whether the server's settings (environment) give this network an app, and its id.
    env_id: Option<String>,
    /// What that app's secret shows of itself (`mask::tail`), so the console can tell which it is.
    env_mask: Option<String>,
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
}

/// The cells of every connector that has an app, for `ProviderApps::new`.
pub struct Wiring {
    pub meta: (Creds, Word),
    pub threads: (Creds, Word),
    pub linkedin: Creds,
    pub x: Creds,
    pub tiktok: Creds,
    pub pinterest: Creds,
    /// The YouTube connector's cell and Google sign-in, which the one Google app serves.
    pub youtube: Creds,
    pub google: Live<Option<Google>>,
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
        let make = |key: &str, targets: Vec<Target>, extra: Option<Word>| {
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
                extra,
                env_id,
                env_mask,
            }
        };
        let entries = vec![
            make("meta", vec![creds(&w.meta.0)], Some(w.meta.1)),
            make("threads", vec![creds(&w.threads.0)], Some(w.threads.1)),
            make("linkedin", vec![creds(&w.linkedin)], None),
            make("x", vec![creds(&w.x)], None),
            make("tiktok", vec![creds(&w.tiktok)], None),
            make("pinterest", vec![creds(&w.pinterest)], None),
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
        Ok(())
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
        match row {
            Some((client_id, secret, extra)) => Status {
                network: entry.network,
                source: Source::Saved,
                client_id: Some(client_id.clone()),
                secret_masked: mask(secret),
                extra_set: extra.is_some(),
                extra_masked: extra.as_deref().and_then(mask),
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

    #[test]
    fn a_live_cell_is_shared_by_its_clones() {
        let a = Live::new(None::<String>);
        let b = a.clone();
        b.set(Some("x".into()));
        assert_eq!(a.get().as_deref(), Some("x"));
    }
}
