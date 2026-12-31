//! Platform connectors: the outbound HTTP each provider needs, free of request handling.
pub mod bluesky;
pub mod google;
pub mod linkedin;
pub mod mastodon;
pub mod meta;
pub mod pinterest;
pub mod telegram;
pub mod threads;
pub mod tiktok;
pub mod x;
pub mod youtube;

use crate::config::Config;
use crate::services::provider_apps::{Live, ProviderApps, Wiring};

/// Every provider an account can be connected to, built once from the configuration and
/// registered in the container (`providers::connectors`). The apps saved in the admin console are
/// applied to them while the server runs (`provider_apps`).
#[derive(Clone)]
pub struct Connectors {
    pub bluesky: bluesky::Bluesky,
    /// Google sign-in: the Google app, which the admin console can swap while the server runs.
    pub google: Live<Option<google::Google>>,
    /// The apps saved in the admin console, applied to the connectors (`provider_apps.rs`).
    pub provider_apps: ProviderApps,
    pub threads: threads::Threads,
    pub linkedin: linkedin::LinkedIn,
    pub youtube: youtube::YouTube,
    pub x: x::X,
    pub tiktok: tiktok::TikTok,
    pub telegram: telegram::Telegram,
    pub pinterest: pinterest::Pinterest,
    pub mastodon: mastodon::Mastodon,
    /// The Meta app for connecting, and its two publishers.
    pub meta: meta::Meta,
    pub facebook: meta::Facebook,
    pub instagram: meta::Instagram,
}

impl Connectors {
    pub fn new(config: &Config) -> Self {
        let google = Live::new(config.google.clone());
        let provider_apps = ProviderApps::new(
            config.cipher.clone(),
            Wiring {
                meta: (config.meta.app_cell(), config.meta.webhook_cell()),
                threads: (config.threads.app_cell(), config.threads.webhook_cell()),
                linkedin: config.linkedin.app_cell(),
                linkedin_pages: config.linkedin.pages_app_cell(),
                x: config.x.app_cell(),
                tiktok: config.tiktok.app_cell(),
                pinterest: config.pinterest.app_cell(),
                youtube: config.youtube.app_cell(),
                google: google.clone(),
                meta_env_token: config.meta.webhook_token.is_some(),
                threads_env_token: config.threads.webhook_token.is_some(),
                meta_human_agent: (config.meta.human_agent_cell(), config.meta.human_agent),
                linkedin_community_api: (
                    config.linkedin.community_api_cell(),
                    config.linkedin.community_api,
                ),
                x_post_stats: (config.x.post_stats_cell(), config.x.post_stats),
                tiktok_video_list: (config.tiktok.video_list_cell(), config.tiktok.video_list),
            },
        );
        Self {
            bluesky: config.bluesky.clone(),
            google,
            provider_apps,
            threads: config.threads.clone(),
            linkedin: config.linkedin.clone(),
            youtube: config.youtube.clone(),
            x: config.x.clone(),
            tiktok: config.tiktok.clone(),
            telegram: config.telegram.clone(),
            pinterest: config.pinterest.clone(),
            mastodon: config.mastodon.clone(),
            meta: config.meta.clone(),
            facebook: meta::Facebook(config.meta.clone()),
            instagram: meta::Instagram(config.meta.clone()),
        }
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
            ("linkedin", self.linkedin.configured(linkedin::App::Profile)),
            (
                "linkedin-pages",
                self.linkedin.configured(linkedin::App::Pages),
            ),
            ("x", self.x.configured()),
            ("tiktok", self.tiktok.configured()),
            ("youtube", self.youtube.configured()),
            ("pinterest", self.pinterest.configured()),
            ("mastodon", true),
            ("telegram", true),
        ]
    }
}

tokio::task_local! {
    /// The slots the target publishing in this task holds (`publish::publish_target_held`).
    pub static SLOTS: std::sync::Arc<Slots>;
}

/// The places a post holds while it publishes (its team's, its network's and the shared one),
/// given back when every one of its targets is waiting or done: a post that is only waiting for
/// its platform needs none, and a post not yet started still queues for them, so a stopping
/// process hands those back as before.
pub struct PostHold {
    held: std::sync::Mutex<Option<Box<dyn Send>>>,
    active: std::sync::atomic::AtomicUsize,
}

impl PostHold {
    /// `held` is the post's permits, given back by dropping them.
    pub fn new(held: impl Send + 'static, targets: usize) -> Self {
        Self {
            held: std::sync::Mutex::new(Some(Box::new(held))),
            active: std::sync::atomic::AtomicUsize::new(targets),
        }
    }

    /// One target stopped working (it waits or it ended); the last one gives the places back.
    fn one_less(&self) {
        if self
            .active
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst)
            == 1
        {
            self.held.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}

/// The permits of the shared publish slots a target holds. `idle` hands them back for good once
/// the target only has light calls left, so a platform's processing wait (Threads' 30 seconds, a
/// video's status polls) never keeps a slot from a target that can send.
// shortcut: no slot is taken again after the wait; what follows is a status poll and the final
// publish call, a few small requests. Take them again if a connector ever uploads after a wait
// (a thread whose later parts carry media does: see `idle`'s callers).
pub struct Slots {
    permits: std::sync::Mutex<Vec<tokio::sync::OwnedSemaphorePermit>>,
    post: std::sync::Arc<PostHold>,
    counted: std::sync::atomic::AtomicBool,
}

impl Slots {
    pub fn new(
        permits: Vec<tokio::sync::OwnedSemaphorePermit>,
        post: std::sync::Arc<PostHold>,
    ) -> Self {
        Self {
            permits: std::sync::Mutex::new(permits),
            post,
            counted: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn release(&self) {
        self.permits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.count_out();
    }

    /// This target no longer counts as working for its post, once.
    fn count_out(&self) {
        if !self.counted.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.post.one_less();
        }
    }
}

impl Drop for Slots {
    fn drop(&mut self) {
        self.count_out();
    }
}

/// Waits `time` for the platform to process what was sent, holding no publish slot while it does
/// (see `Slots`). Only for waits after which no large transfer follows. Outside a publish it is
/// a plain sleep. The wait is never followed by a repeat of a call that may have been sent: this
/// changes who holds a slot, nothing about what is sent or when.
pub async fn idle(time: std::time::Duration) {
    if let Ok(slots) = SLOTS.try_with(std::sync::Arc::clone) {
        slots.release();
    }
    tokio::time::sleep(time).await;
}

tokio::task_local! {
    /// Extra processing checks for the publish running in this task: `publish::send` sets it
    /// from the size of the post's videos, so no connector call has to carry it.
    pub static PATIENCE: u32;
}

tokio::task_local! {
    /// What the publish running in this task could not do for the post's images' alt text, one
    /// line each: `publish::send` collects them for the target's `alt_error`. An alt text step
    /// that fails never fails the post.
    pub static ALT_NOTES: std::cell::RefCell<Vec<String>>;
}

tokio::task_local! {
    /// Set by a connector when the network kept the post more private than asked:
    /// `publish::send` saves it as the target's `visibility_note`.
    pub static VISIBILITY: std::cell::RefCell<Option<String>>;
}

tokio::task_local! {
    /// The publish target being sent in this task (`publish::publish_claimed` sets it for the
    /// root post): a platform that takes an idempotency key (Mastodon) sends one made from it,
    /// so a repeat of the same target cannot post twice.
    pub static TARGET: uuid::Uuid;
}

/// The idempotency key of the target publishing in this task; a fresh one outside a publish.
pub fn target_key() -> String {
    TARGET
        .try_with(|t| format!("socialreins-{t}"))
        .unwrap_or_else(|_| format!("socialreins-{}", uuid::Uuid::now_v7()))
}

/// Records that the network kept the post more private than asked, and how.
pub fn kept_private(note: &str) {
    let _ = VISIBILITY.try_with(|n| *n.borrow_mut() = Some(note.to_owned()));
}

/// How many pictures of one album go up at the same time, on Facebook and LinkedIn. Not on X, where
/// each upload holds a copy of its piece, nor on Instagram, whose wait for the items only starts
/// earlier.
const UPLOADS_AT_ONCE: usize = 3;

/// Runs the uploads of one album, `UPLOADS_AT_ONCE` at a time, and answers their results in the
/// album's order, never the order they finished in. The first picture that fails, in that same
/// order, ends it: its error is the answer, no other upload starts and those under way are
/// dropped. Only for calls that prepare a post, never for the one that makes it.
pub(super) async fn in_order<T, F>(uploads: Vec<F>) -> Result<Vec<T>, bluesky::PostError>
where
    F: std::future::Future<Output = Result<T, bluesky::PostError>>,
{
    use futures_util::{StreamExt, TryStreamExt};
    futures_util::stream::iter(uploads)
        .buffered(UPLOADS_AT_ONCE)
        .try_collect()
        .await
}

/// Records that the alt text of image `n` (1-based) was not sent, and `why`.
pub fn alt_note(n: usize, why: &bluesky::PostError) {
    let why = match why {
        bluesky::PostError::Failed(msg) => msg.replace(&format!(" {UNSENT}"), ""),
        bluesky::PostError::Reconnect => "the account needs to be reconnected.".to_owned(),
        bluesky::PostError::Denied => "the platform denied it.".to_owned(),
    };
    let note = format!("Alt text of image {n} was not added: {why}");
    let _ = ALT_NOTES.try_with(|notes| notes.borrow_mut().push(note));
}

/// Status checks a processing poll adds to its own for a large video (`publish::patience`: one
/// per 100 MB, at most 10); none outside a publish and for a small file.
pub fn extra_polls() -> u32 {
    PATIENCE.try_with(|n| *n).unwrap_or(0)
}

/// Ends a publish failure that certainly made nothing on the platform: the call was refused for
/// a rate limit, its connection never opened, or it got no answer or a 5xx and only
/// prepared the post (`before_post`, `server_trouble`). Only the connectors add it (`unsent`), and only on calls that come before the
/// one that creates the post or are that call, so `publish::retry_safe` can send such a target
/// once more. Every other failure, a 5xx or a dropped call that creates the post included, may
/// have posted and is never retried.
pub const UNSENT: &str = "Nothing was posted.";

/// `msg`, marked `UNSENT` when `sure` says nothing was posted.
pub fn unsent(msg: String, sure: bool) -> String {
    if sure {
        // A platform's own words often come without a full stop.
        let stop = if msg.ends_with(['.', '!', '?']) {
            ""
        } else {
            "."
        };
        format!("{msg}{stop} {UNSENT}")
    } else {
        msg
    }
}

/// `e` without the `UNSENT` mark: for a failure once the platform may already hold the post,
/// such as a token renewal after the last bytes of an upload went out.
pub fn maybe_sent(e: bluesky::PostError) -> bluesky::PostError {
    match e {
        bluesky::PostError::Failed(msg) => {
            bluesky::PostError::Failed(msg.replace(&format!(" {UNSENT}"), ""))
        }
        other => other,
    }
}

/// `e` of a call that comes before the one that creates the post (a sign-in, an upload, a
/// container, a status check): when it got no answer, nothing was posted, so it is marked
/// `UNSENT`. A refusal is left as it is. Never for the call that creates the post, or after it.
pub fn before_post(e: bluesky::PostError) -> bluesky::PostError {
    match e {
        bluesky::PostError::Failed(msg) if msg.ends_with("could not be reached.") => {
            bluesky::PostError::Failed(unsent(msg, true))
        }
        other => other,
    }
}

/// How long one read for the inbox may take, where the network's client allows more (publishing
/// needs minutes): a read that hangs holds one of its round's few places all that time. Nothing is
/// lost with a read cut short, the next round asks again. Never on a call that changes something:
/// one cut short may have gone out.
pub const INBOX_READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Whether a call that only reads got a 2xx whose body broke off or was no JSON (the clients give
/// `Null` for both). It is a failed read: taken for an empty list, it would move a cursor past what
/// nobody saw. Never asked of a call that changes something: its 2xx says that it went through.
pub fn unread(status: reqwest::StatusCode, body: &serde_json::Value) -> bool {
    status.is_success() && body.is_null()
}

/// The body of a read's 2xx, or a failed read when it broke off (`unread`). For a client whose
/// `send` gives only the body.
fn whole(body: serde_json::Value, step: &str) -> Result<serde_json::Value, bluesky::PostError> {
    if body.is_null() {
        let msg = format!("{step}: the answer could not be read.");
        return Err(bluesky::PostError::Failed(msg));
    }
    Ok(body)
}

/// Whether a Graph answer (Facebook, Instagram, Threads) is a rate limit: a `429`, the codes of an
/// app, a user or a call rate (4, 17, 32, 613), or those of a product's own limit (80000 to 80014).
pub fn graph_rate_limited(status: reqwest::StatusCode, body: &serde_json::Value) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || matches!(
            body["error"]["code"].as_i64(),
            Some(4 | 17 | 32 | 613 | 80_000..=80_014)
        )
}

/// Steps that only prepare a post: the platform holds no post while one runs. A connector never
/// names the call that creates the post, or one after it, by any of these unless it takes the
/// mark off again (`maybe_sent`).
const PREPARING: [&str; 7] = [
    "Account", "Create", "Media", "Reel", "Status", "Upload", "Video",
];

/// Whether `step` answered with a server error while the post was still being prepared: nothing
/// was posted, and the platform may be well again in five minutes.
pub fn server_trouble(step: &str, status: reqwest::StatusCode) -> bool {
    status.is_server_error() && PREPARING.contains(&step)
}

/// Steps that make the post or the reply itself: the platform may hold it whatever it answers.
const CREATING: [&str; 4] = ["Photo", "Post", "Publish", "Reply"];

/// Ends a failure of the call that makes the post when the platform's answer does not say
/// whether it did: a server error, or a success that names no post. It holds one of
/// `publish::MAY_HAVE_POSTED`, so a retry leaves it alone and `unknown_outcome` looks for it.
pub const IN_DOUBT: &str = "It may have posted, check the account.";

/// `msg`, marked `IN_DOUBT`.
pub fn in_doubt(msg: impl Into<String>) -> String {
    let msg = msg.into();
    let stop = if msg.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    format!("{msg}{stop} {IN_DOUBT}")
}

/// `msg` without the `IN_DOUBT` mark, for a caller that says it in its own words.
pub fn without_doubt(msg: &str) -> String {
    msg.replace(&format!(" {IN_DOUBT}"), "")
}

/// What a call the platform answered with an error `status` fails with: `UNSENT` when it was
/// `refused` outright (a rate limit) or only prepared the post (`server_trouble`), `IN_DOUBT`
/// for a server error on the call that makes the post, else `msg` as it is.
pub fn answered(msg: String, step: &str, status: reqwest::StatusCode, refused: bool) -> String {
    if refused || server_trouble(step, status) {
        unsent(msg, true)
    } else if status.is_server_error() && CREATING.contains(&step) {
        in_doubt(msg)
    } else {
        msg
    }
}

/// Whether a failed reply may have gone out all the same: the platform answered with a server
/// error or no id (`IN_DOUBT`), or the call was cut off after its connection opened.
pub fn reply_in_doubt(why: &str) -> bool {
    !why.contains(UNSENT) && (why.contains(IN_DOUBT) || why.ends_with("could not be reached."))
}

/// A request that failed before its connection opened sent nothing.
pub fn never_sent(e: &reqwest::Error) -> bool {
    e.is_connect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use super::*;

    /// The clock stands still while something runs and jumps to the next timer when all wait, so
    /// a server that never answers shows each call's limit at once.
    #[tokio::test(start_paused = true)]
    async fn an_inbox_read_that_hangs_is_given_up_and_a_write_keeps_its_time() {
        // Connections open, and nobody ever answers one.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", silent.local_addr().unwrap());
        let mut threads = threads::Threads::new(None).unwrap();
        threads.graph_url = base.clone();
        let mut x = x::X::new(None).unwrap();
        x.api_url = base.clone();
        let mut youtube = youtube::YouTube::new(None).unwrap();
        youtube.api_url = base.clone();
        let mut linkedin = linkedin::LinkedIn::new(None).unwrap();
        linkedin.api_url = base;
        async fn took(call: impl std::future::Future<Output = bool>) -> u64 {
            let began = tokio::time::Instant::now();
            assert!(call.await, "nothing answered");
            began.elapsed().as_secs()
        }
        let limit = INBOX_READ_LIMIT.as_secs();
        let post = "urn:li:share:1";
        assert_eq!(
            took(async { threads.conversation("t", "1", None).await.is_err() }).await,
            limit
        );
        assert_eq!(
            took(async {
                x.mentions("t", "1", (Some("1"), None), 5, None)
                    .await
                    .is_err()
            })
            .await,
            limit
        );
        assert_eq!(
            took(async { x.dm_events("t", 1, None).await.is_err() }).await,
            limit
        );
        assert_eq!(
            took(async { youtube.threads("t", "c", None).await.is_err() }).await,
            limit
        );
        assert_eq!(
            took(async { linkedin.comments("t", post).await.is_err() }).await,
            limit
        );
        assert_eq!(
            took(async { linkedin.post("t", post).await.is_err() }).await,
            limit
        );
        assert_eq!(
            took(async { threads.manage_reply("t", "1", true).await.is_err() }).await,
            60
        );
        assert_eq!(
            took(async { x.reply("t", "hi", "1").await.is_err() }).await,
            120
        );
        assert_eq!(
            took(async { youtube.reply("t", "1", "hi").await.is_err() }).await,
            60
        );
    }

    /// Answers every call with `status` and half a body, then closes the connection or, with
    /// `stalls`, sends no more. Its address, and how many calls came.
    async fn half(status: u16, stalls: bool) -> (String, std::sync::Arc<AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        crate::http::task::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                count.fetch_add(1, SeqCst);
                crate::http::task::spawn(async move {
                    let mut asked = [0; 8192];
                    let _ = socket.read(&mut asked).await;
                    let head = "content-type: application/json\r\ncontent-length: 1000";
                    let answer = format!("HTTP/1.1 {status} X\r\n{head}\r\n\r\n{{\"data\": [");
                    socket.write_all(answer.as_bytes()).await.unwrap();
                    if !stalls {
                        socket.shutdown().await.unwrap();
                    }
                    while socket.read(&mut asked).await.is_ok_and(|n| n > 0) {}
                });
            }
        });
        (base, calls)
    }

    #[tokio::test(start_paused = true)]
    async fn half_an_answer_to_a_read_is_a_failed_read_and_a_write_goes_out_once() {
        let post = "urn:li:share:1";
        for stalls in [false, true] {
            let (base, calls) = half(200, stalls).await;
            let mut threads = threads::Threads::new(None).unwrap();
            threads.graph_url = base.clone();
            let mut x = x::X::new(None).unwrap();
            x.api_url = base.clone();
            let mut youtube = youtube::YouTube::new(None).unwrap();
            youtube.api_url = base.clone();
            let mut linkedin = linkedin::LinkedIn::new(None).unwrap();
            linkedin.api_url = base.clone();
            let mut meta = meta::Meta::new(None, "v26.0").unwrap();
            meta.graph_url = base.clone();
            let mut mastodon = mastodon::Mastodon::new().unwrap();
            mastodon.test_origin = Some(base.clone());
            let mut tiktok = tiktok::TikTok::new(None).unwrap();
            tiktok.api_url = base.clone();
            let mut pinterest = pinterest::Pinterest::new(None).unwrap();
            pinterest.api_url = base;
            let since = (Some("1"), None);
            let reads = [
                (
                    "threads mentions",
                    threads.mentions("1", "t", 0, None).await.is_err(),
                ),
                (
                    "threads posts",
                    threads.my_posts("1", "t", "", None).await.is_err(),
                ),
                (
                    "threads replies",
                    threads.conversation("t", "1", None).await.is_err(),
                ),
                ("threads post", threads.post("t", "1").await.is_err()),
                (
                    "x mentions",
                    x.mentions("t", "1", since, 5, None).await.is_err(),
                ),
                ("x dms", x.dm_events("t", 1, None).await.is_err()),
                ("youtube", youtube.threads("t", "c", None).await.is_err()),
                (
                    "youtube replies",
                    youtube.replies("t", "1", None).await.is_err(),
                ),
                (
                    "linkedin comments",
                    linkedin.comments("t", post).await.is_err(),
                ),
                ("linkedin post", linkedin.post("t", post).await.is_err()),
                // Read as empty, these flag a reconnect, make a second playlist or item, close a
                // playlist, or save a post's numbers as none or as gone.
                ("youtube channel", youtube.channel("t").await.is_err()),
                (
                    "youtube numbers",
                    youtube.statistics("t", &["v"]).await.is_err(),
                ),
                (
                    "youtube playlist by title",
                    youtube
                        .find_playlist("t", "a", chrono::Utc::now())
                        .await
                        .is_err(),
                ),
                (
                    "youtube playlist by id",
                    youtube.playlist_exists("t", "p").await.is_err(),
                ),
                (
                    "youtube playlist item",
                    youtube.playlist_item("t", "p", "v").await.is_err(),
                ),
                ("threads numbers", threads.insights("t", "1").await.is_err()),
                ("x numbers", x.statistics("t", &["1"]).await.is_err()),
                (
                    "linkedin numbers",
                    linkedin
                        .member_statistic("t", post, "REACTION")
                        .await
                        .is_err(),
                ),
                (
                    "meta numbers",
                    meta.counts("t", "1", "like_count").await.is_err(),
                ),
                (
                    "tiktok numbers",
                    tiktok.statistics("t", &["1"]).await.is_err(),
                ),
                (
                    "pinterest numbers",
                    pinterest.metrics("t", "1").await.is_err(),
                ),
                (
                    "meta history",
                    meta.history("t", "1/feed", &[]).await.is_err(),
                ),
                (
                    "mastodon",
                    mastodon
                        .notifications("h", "t", mastodon::Page::Newest)
                        .await
                        .is_err(),
                ),
            ];
            let wrong: Vec<_> = reads.iter().filter(|(_, failed)| !failed).collect();
            assert!(
                wrong.is_empty(),
                "half an answer taken for a whole: {wrong:?}"
            );
            // X may bill what it began to answer, but not a call that never reached it.
            let page = x.mentions("t", "1", since, 5, None).await;
            assert_eq!(page.unwrap_err(), x::inbox::ApiError::Unread);
            let nobody = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let closed = format!("http://{}", nobody.local_addr().unwrap());
            drop(nobody);
            let mut away = x::X::new(None).unwrap();
            away.api_url = closed;
            let page = away.mentions("t", "1", since, 5, None).await;
            assert_eq!(page.unwrap_err(), x::inbox::ApiError::NeverSent);
            // A write's status says it went through: what it says does not change.
            let before = calls.load(SeqCst);
            assert!(threads.manage_reply("t", "1", true).await.is_ok());
            let x_reply = x.reply("t", "hi", "1").await;
            assert!(matches!(x_reply, Err(x::inbox::ApiError::Maybe(_))));
            match youtube.reply("t", "1", "hi").await {
                Err(bluesky::PostError::Failed(why)) => assert!(reply_in_doubt(&why), "{why}"),
                other => panic!("{other:?}"),
            }
            assert_eq!(calls.load(SeqCst) - before, 3);
        }
        // A refusal stays the refusal its status says.
        let (base, _) = half(401, false).await;
        let mut x = x::X::new(None).unwrap();
        x.api_url = base.clone();
        let mut threads = threads::Threads::new(None).unwrap();
        threads.graph_url = base;
        let x = x.mentions("t", "1", (Some("1"), None), 5, None).await;
        assert!(matches!(x, Err(x::inbox::ApiError::Reconnect)));
        let threads = threads.conversation("t", "1", None).await;
        assert!(matches!(
            threads,
            Err(bluesky::InboxError::ThreadsReconnect)
        ));
    }

    #[test]
    fn the_unsent_mark_comes_and_goes() {
        let marked = unsent("Publish: X could not be reached.".into(), true);
        assert_eq!(
            marked,
            "Publish: X could not be reached. Nothing was posted."
        );
        assert_eq!(unsent("Timed out.".into(), false), "Timed out.");
        assert_eq!(
            unsent("Upload: HTTP 502".into(), true),
            "Upload: HTTP 502. Nothing was posted."
        );
        let bluesky::PostError::Failed(kept) = maybe_sent(bluesky::PostError::Failed(marked))
        else {
            panic!("still a failure");
        };
        assert_eq!(kept, "Publish: X could not be reached.");
    }

    /// A server that takes each connection, reads the call and hangs up without an answer.
    pub(super) async fn hangs_up() -> String {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        crate::http::task::spawn(async move {
            while let Ok((mut call, _)) = listener.accept().await {
                let _ = call.read(&mut [0u8; 4096]).await;
            }
        });
        base
    }

    /// A server that answers every call with a `503`.
    pub(super) async fn in_trouble() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router =
            axum::Router::new().fallback(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE });
        crate::http::task::spawn(async move { axum::serve(listener, router).await });
        base
    }

    #[test]
    fn only_a_server_error_while_preparing_is_trouble_that_can_pass() {
        let status = |n| reqwest::StatusCode::from_u16(n).unwrap();
        assert!(server_trouble("Upload", status(503)));
        assert!(!server_trouble("Upload", status(400)));
        assert!(!server_trouble("Publish", status(503)));
        assert!(!server_trouble("Post", status(500)));
        assert!(!server_trouble("Photo", status(500)));
        // The same rule as words: prepared only, may be up, and a plain refusal.
        let said = |step: &str, code: u16| answered("Why".into(), step, status(code), false);
        assert_eq!(said("Upload", 502), "Why. Nothing was posted.");
        for step in CREATING {
            assert_eq!(said(step, 502), format!("Why. {IN_DOUBT}"));
            assert_eq!(said(step, 400), "Why");
        }
        assert_eq!(said("Delete", 502), "Why");
        assert_eq!(
            answered("Limited.".into(), "Post", status(429), true),
            "Limited. Nothing was posted."
        );
        let doubt = in_doubt("Post: HTTP 502");
        assert!(crate::services::publish::outcome_unknown(Some(&doubt)));
        assert_eq!(without_doubt(&doubt), "Post: HTTP 502.");
        assert!(reply_in_doubt(&doubt));
        assert!(reply_in_doubt("Reply: LinkedIn could not be reached."));
        assert!(!reply_in_doubt(
            "Reply: LinkedIn could not be reached. Nothing was posted."
        ));
        assert!(!reply_in_doubt("Reply: the comment is gone."));
    }

    /// Whether a publish that failed with `e` is sent again by itself.
    pub(super) fn again(e: bluesky::PostError) -> bool {
        let bluesky::PostError::Failed(msg) = e else {
            panic!("expected Failed");
        };
        crate::services::publish::retry_safe(&msg)
    }

    #[test]
    fn only_a_call_without_an_answer_is_marked_before_the_post() {
        let mark = |msg: &str| match before_post(bluesky::PostError::Failed(msg.into())) {
            bluesky::PostError::Failed(msg) => msg,
            _ => panic!("still a failure"),
        };
        let marked = "Upload: X could not be reached. Nothing was posted.";
        assert_eq!(mark("Upload: X could not be reached."), marked);
        assert_eq!(mark(marked), marked, "once");
        let refused = "Upload: the file is too large.";
        assert_eq!(mark(refused), refused);
        assert!(matches!(
            before_post(bluesky::PostError::Reconnect),
            bluesky::PostError::Reconnect
        ));
    }

    #[tokio::test]
    async fn a_dropped_call_before_the_post_is_sent_again_and_the_post_itself_never() {
        every_network(hangs_up().await).await;
    }

    #[tokio::test]
    async fn a_server_error_before_the_post_is_sent_again_and_at_the_post_itself_never() {
        every_network(in_trouble().await).await;
    }

    /// Publishes on every network whose server is `down`: a post with a step before it is sent
    /// again, one whose first call is the post itself is not.
    async fn every_network(down: String) {
        use crate::services::media::Blob;
        let png = Blob::Held(vec![1u8; 16].into());

        let mut c = linkedin::LinkedIn::new(None).unwrap();
        c.api_url = down.clone();
        for kind in ["image/png", "video/mp4", "application/pdf"] {
            let file = [linkedin::File {
                bytes: &png,
                content_type: kind,
                alt: "",
            }];
            let e = c.publish_post("urn:li:person:a", "t", "hi", &file).await;
            assert!(again(e.unwrap_err()), "linkedin {kind}");
        }
        let e = c.publish_post("urn:li:person:a", "t", "hi", &[]).await;
        assert!(!again(e.unwrap_err()), "linkedin text");

        let mut c = x::X::new(None).unwrap();
        c.api_url = down.clone();
        let file = [x::File {
            bytes: &png,
            content_type: "image/png",
            alt: "",
        }];
        let e = c.publish_post("t", "hi", &file, None).await;
        assert!(again(e.unwrap_err()), "x image");
        let e = c.publish_post("t", "hi", &[], None).await;
        assert!(!again(e.unwrap_err()), "x text");

        let mut c = meta::Meta::new(None, "v1.0").unwrap();
        c.graph_url = down.clone();
        c.rupload_url = down.clone();
        let item = |video, alt| threads::Item {
            url: "https://x.test/a",
            video,
            alt,
        };
        for one in [item(false, ""), item(false, "a cat"), item(true, "")] {
            let e = c.publish_instagram("1", "t", "hi", &[one], None).await;
            assert!(again(e.err().unwrap()), "instagram");
        }
        let album = [item(false, ""), item(false, "")];
        let e = c.publish_facebook("1", "t", "hi", &album).await;
        assert!(again(e.unwrap_err()), "facebook album");
        let e = c.publish_facebook("1", "t", "hi", &[item(true, "")]).await;
        assert!(again(e.unwrap_err()), "facebook reel");
        // One photo is posted by the call that sends it, like a text.
        let e = c.publish_facebook("1", "t", "hi", &[item(false, "")]).await;
        assert!(!again(e.unwrap_err()), "facebook photo");
        let e = c.publish_facebook("1", "t", "hi", &[]).await;
        assert!(!again(e.unwrap_err()), "facebook text");

        let mut c = threads::Threads::new(None).unwrap();
        c.graph_url = down.clone();
        let e = c.publish_post("1", "t", "hi", &[], None).await;
        assert!(again(e.err().unwrap()), "threads");

        let mut c = tiktok::TikTok::new(None).unwrap();
        c.api_url = down.clone();
        let media = tiktok::Media::Video("https://x.test/a.mp4");
        let e = c.post("t", "hi", &media, None).await;
        assert!(again(e.err().unwrap()), "tiktok");

        let mut c = youtube::YouTube::new(None).unwrap();
        c.api_url = down.clone();
        let e = c
            .upload("t", ("hi", ""), (&png, "video/mp4"), "public")
            .await;
        assert!(again(e.unwrap_err()), "youtube");

        let mut c = pinterest::Pinterest::new(None).unwrap();
        c.api_url = format!("{down}/v5");
        let pin = pinterest::Pin {
            board_id: "1",
            title: None,
            description: "",
            link: None,
            alt: None,
        };
        let video = pinterest::Media::Video(&png, "video/mp4");
        let e = c.post("t", &pin, &video).await;
        assert!(again(e.unwrap_err()), "pinterest video");
        let image = pinterest::Media::Image("https://x.test/a.png");
        let e = c.post("t", &pin, &image).await;
        assert!(!again(e.unwrap_err()), "pinterest image");

        let mut c = mastodon::Mastodon::new().unwrap();
        c.test_origin = Some(down);
        let file = [(&png, "image/png", "")];
        let e = c.post("m.test", "t", "hi", &file, "k", None).await;
        assert!(again(e.err().unwrap()), "mastodon image");
        let e = c.post("m.test", "t", "hi", &[], "k", None).await;
        assert!(!again(e.err().unwrap()), "mastodon text");
    }

    #[tokio::test]
    async fn idle_hands_the_slots_back_while_it_waits() {
        use std::{sync::Arc, time::Duration};
        use tokio::sync::Semaphore;
        let gate = Arc::new(Semaphore::new(8));
        static POSTS: std::sync::LazyLock<Semaphore> =
            std::sync::LazyLock::new(|| Semaphore::new(8));
        let post_gate = &*POSTS;
        // 40 publishes that each wait 100 ms for a platform, 8 slots: holding a slot while
        // waiting takes 5 rounds, giving it back takes about one.
        let run = |idle_wait: bool| {
            let gate = gate.clone();
            async move {
                let started = std::time::Instant::now();
                let mut all = Vec::new();
                for _ in 0..40 {
                    let permit = gate.clone().acquire_owned().await.unwrap();
                    let post =
                        Arc::new(super::PostHold::new(post_gate.acquire().await.unwrap(), 1));
                    let slots = Arc::new(super::Slots::new(vec![permit], post));
                    all.push(tokio::spawn(super::SLOTS.scope(
                        slots.clone(),
                        async move {
                            if idle_wait {
                                super::idle(Duration::from_millis(100)).await;
                            } else {
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                            drop(slots);
                        },
                    )));
                }
                for t in all {
                    t.await.unwrap();
                }
                started.elapsed()
            }
        };
        let held = run(false).await;
        let given = run(true).await;
        assert!(held >= Duration::from_millis(450), "{held:?}");
        assert!(given * 2 < held, "{given:?} against {held:?}");
        assert_eq!(post_gate.available_permits(), 8);
        assert_eq!(gate.available_permits(), 8);
        // Outside a publish it is a plain sleep.
        super::idle(Duration::from_millis(1)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_album_goes_up_three_at_a_time_in_its_own_order() {
        use super::bluesky::PostError;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;
        let (now, most, begun) = (
            AtomicUsize::new(0),
            AtomicUsize::new(0),
            AtomicUsize::new(0),
        );
        // Later pictures are quicker, so they finish out of order.
        let (now, most, begun) = (&now, &most, &begun);
        let upload = |i: usize, fails: bool| async move {
            begun.fetch_add(1, Ordering::SeqCst);
            let n = now.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(n, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(20 - i as u64)).await;
            now.fetch_sub(1, Ordering::SeqCst);
            if fails {
                return Err(PostError::Failed(format!("picture {i}")));
            }
            Ok(i)
        };
        let run = |bad: &'static [usize]| async move {
            let all = (1..=10).map(|i| upload(i, bad.contains(&i))).collect();
            super::in_order(all).await
        };
        let done = run(&[]).await;
        assert_eq!(done.ok().unwrap(), (1..=10).collect::<Vec<_>>());
        assert_eq!(most.load(Ordering::SeqCst), 3);
        // Picture 3 fails before 2 does: the error is still the one the album meets first, and
        // the rest never start.
        begun.store(0, Ordering::SeqCst);
        let done = run(&[2, 3]).await;
        assert!(matches!(done, Err(PostError::Failed(e)) if e == "picture 2"));
        assert!(begun.load(Ordering::SeqCst) <= 4);
    }
}
