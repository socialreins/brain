//! Pictures brain keeps its own small copy of, because the network only lends them out.
//! Facebook, Instagram and Threads hand out signed CDN links (`...&oe=<hex unix time>`) that stop
//! answering a few days later, and a post under comments is read once ever (`inbox::captions_due`),
//! so the picture on the Comments page died with its link. Now the sync fetches the picture once
//! through the image proxy's guarded client (`Media::network_image`: public https only, an image by header
//! and by its bytes, 5 MB, 8 s), shrinks it to a JPEG (`media::fit`) and stores it under
//! `pictures/<random name>` in the media store, a prefix no sweep of post media touches. Brain
//! serves it at `/pictures/<name>` (`http::handlers::media`), and the image proxy reads that link
//! from the store.
//!
//! `kept_pictures` is the record: one row per account, kind and remote id.
//! - `post`: the picture of a post comments sit under. `posts` copies the ones not copied yet,
//!   at most `A_ROUND` a pass and only for posts with a comment in the last `DAYS` days. A link
//!   that is past its `oe` time, or that the CDN refuses, or that is not a picture, has the post
//!   read again from its network (one call) for a fresh link, so rows from before this existed
//!   heal by themselves. A failure is tried again later, `ATTEMPTS` times in all.
//! - `avatar`: a Facebook commenter's profile photo (`avatars`, `avatar_later`), read with the Page
//!   token by the person's Page-scoped id and written to their comments and contact. Asked for
//!   again every `AVATAR_DAYS` while the person still comments.
use std::{
    future::Future,
    sync::LazyLock,
    time::{Duration, Instant},
};

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use object_store::{path::Path, ObjectStoreExt};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{models::SocialAccount, state::AppState};

use crate::services::connectors::bluesky::InboxError;

use crate::services::inbox;

use crate::services::media::{self, ImageFail};

use crate::services::places::{self, Places};

/// Post pictures copied in one pass of one account.
pub const A_ROUND: i64 = 10;
/// Commenters whose photo is asked for in one pass of one account: one Graph call each.
pub const AVATARS_A_ROUND: i64 = 20;
/// Only posts and people with a comment in the last this many days get a copy made.
const DAYS: i32 = 30;
/// A copy that failed is tried again after this many minutes, longer each time.
const RETRY_MINUTES: i32 = 60;
/// Attempts after which a picture is left alone.
const ATTEMPTS: i32 = 4;
/// A kept profile photo is asked for again after this many days, as is a person who had none.
const AVATAR_DAYS: i32 = 30;
/// The longest one pass spends on pictures, so a slow CDN never holds an account's sync.
const BUDGET: Duration = Duration::from_secs(20);
/// A post's copy: at most this many bytes, its longest side this many pixels.
const POST: (usize, u32) = (120 * 1024, 640);
/// A profile photo's copy, and the size asked of Graph.
const AVATAR: (usize, u32) = (40 * 1024, 160);
/// A picture that cannot be shrunk (a GIF, an animation) is kept as fetched up to this size.
const RAW_MAX: usize = 2 * 1024 * 1024;

/// Why no copy was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyFail {
    /// The link is past its time or the host refuses it: only a fresh link helps.
    Gone,
    /// The link answers with something that is not a picture (a video file).
    NotImage,
    /// Anything that may pass: a timeout, a host that is down, storage.
    Other(&'static str),
}

impl CopyFail {
    fn why(self) -> &'static str {
        match self {
            Self::Gone => "gone",
            Self::NotImage => "not_image",
            Self::Other(why) => why,
        }
    }
}

/// Whether a signed CDN link says it is past its time: Meta's carry `oe`, a unix time in hex.
pub fn expired(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let time = url
        .query_pairs()
        .find(|(k, _)| k == "oe")
        .and_then(|(_, v)| i64::from_str_radix(&v, 16).ok());
    time.is_some_and(|t| t <= chrono::Utc::now().timestamp())
}

/// The storage key and type of the kept picture `name` (`<uuid>.<ext>`), when it is one's name.
pub fn stored(name: &str) -> Option<(String, &'static str)> {
    let (id, ext) = name.split_once('.')?;
    if id.len() != 36 || Uuid::try_parse(id).is_err() {
        return None;
    }
    let content_type = match ext {
        "jpg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };
    Some((format!("pictures/{name}"), content_type))
}

/// Fetches the picture at `url` and stores brain's copy of it, at most `max` bytes and `side`
/// pixels: the name of the stored file. A link past its `oe` time is not even asked for.
pub async fn copy(
    app: &AppState,
    url: &str,
    (max, side): (usize, u32),
) -> Result<String, CopyFail> {
    if expired(url) {
        return Err(CopyFail::Gone);
    }
    let image = app
        .media
        .network_image(url)
        .await
        .map_err(|fail| match fail {
            ImageFail::Http(401 | 403 | 404 | 410) => CopyFail::Gone,
            ImageFail::NotImage => CopyFail::NotImage,
            ImageFail::Blocked => CopyFail::Other("blocked"),
            ImageFail::TooLarge => CopyFail::Other("too_large"),
            ImageFail::TimedOut => CopyFail::Other("timeout"),
            ImageFail::Http(_) => CopyFail::Other("http"),
            ImageFail::Unreachable => CopyFail::Other("unreachable"),
        })?;
    let raw = image.bytes;
    let (bytes, ext) = match app.media.shrunk(raw.to_vec(), max, side).await {
        Some(jpeg) => (bytes::Bytes::from(jpeg), "jpg"),
        // A GIF, an animation or a file the decoder will not read: kept as it came when small.
        None => {
            let ext = match media::sniff(&raw) {
                Some("image/jpeg") => "jpg",
                Some("image/png") => "png",
                Some("image/gif") => "gif",
                Some("image/webp") => "webp",
                _ => return Err(CopyFail::NotImage),
            };
            if raw.len() > RAW_MAX {
                return Err(CopyFail::Other("too_large"));
            }
            (raw, ext)
        }
    };
    let name = format!("{}.{ext}", Uuid::new_v4());
    let key = Path::from(format!("pictures/{name}"));
    app.media.store.put(&key, bytes.into()).await.map_err(|e| {
        tracing::warn!(error = %e, "kept picture not stored");
        CopyFail::Other("storage")
    })?;
    Ok(name)
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Records the copy `name` of (`account`, `kind`, `remote`) with brain's link to it. `again` is
/// in how many days it is asked for again (an avatar); a post's copy never is.
async fn keep(
    app: &AppState,
    (account, kind, remote): (Uuid, &str, &str),
    name: &str,
    again: Option<i32>,
) -> Result<(), DbErr> {
    let url = app.media.picture_link(name);
    app.db
        .execute_raw(sql(
            "INSERT INTO kept_pictures (social_account_id, kind, remote_id, name, url, attempts, \
             next_try_at, last_error, copied_at) VALUES ($1, $2, $3, $4, $5, 0, \
             now() + make_interval(days => $6::int), NULL, now()) \
             ON CONFLICT (social_account_id, kind, remote_id) DO UPDATE SET name = EXCLUDED.name, \
             url = EXCLUDED.url, attempts = 0, next_try_at = EXCLUDED.next_try_at, \
             last_error = NULL, copied_at = now()",
            vec![
                account.into(),
                kind.into(),
                remote.into(),
                name.into(),
                url.into(),
                again.into(),
            ],
        ))
        .await
        .map(|_| ())
}

/// Notes a copy that failed: tried again later, left alone after `ATTEMPTS`. A copy made before
/// stays as it is.
async fn failed(
    db: &impl ConnectionTrait,
    (account, kind, remote): (Uuid, &str, &str),
    why: &str,
) -> Result<(), DbErr> {
    db.execute_raw(sql(
        "INSERT INTO kept_pictures (social_account_id, kind, remote_id, attempts, next_try_at, \
         last_error) VALUES ($1, $2, $3, 1, now() + make_interval(mins => $5), $4) \
         ON CONFLICT (social_account_id, kind, remote_id) DO UPDATE SET \
         attempts = kept_pictures.attempts + 1, \
         next_try_at = CASE WHEN kept_pictures.attempts + 1 >= $6 THEN NULL \
           ELSE now() + make_interval(mins => $5 * (kept_pictures.attempts + 1)) END, \
         last_error = $4",
        vec![
            account.into(),
            kind.into(),
            remote.into(),
            why.into(),
            RETRY_MINUTES.into(),
            ATTEMPTS.into(),
        ],
    ))
    .await
    .map(|_| ())
}

/// What a network said when a post was read again for a fresh picture link.
pub(crate) enum Read {
    Post(inbox::Caption),
    /// This post could not be read; the next may.
    Failed,
    /// The token is dead or the network says to slow down: no further post is asked for in
    /// this pass.
    Stop,
}

/// The posts of `account` whose picture has no copy yet and is due one: their id and the link
/// the network gave. Newest read first.
async fn posts_due(
    db: &impl ConnectionTrait,
    account: Uuid,
) -> Result<Vec<(String, String)>, DbErr> {
    let rows = db
        .query_all_raw(sql(
            "SELECT p.remote_id, p.media_url FROM inbox_posts p \
             LEFT JOIN kept_pictures k ON k.social_account_id = p.social_account_id \
               AND k.kind = 'post' AND k.remote_id = p.remote_id \
             WHERE p.social_account_id = $1 AND p.media_url IS NOT NULL \
               AND (k.remote_id IS NULL OR (k.name IS NULL AND k.next_try_at IS NOT NULL \
                 AND k.next_try_at <= now())) \
               AND EXISTS (SELECT 1 FROM inbox_items i \
                 WHERE i.social_account_id = p.social_account_id \
                 AND i.root_remote_id = p.remote_id AND i.kind IN ('comment', 'mention') \
                 AND i.received_at > now() - make_interval(days => $2)) \
             ORDER BY p.fetched_at DESC, p.remote_id LIMIT $3",
            vec![account.into(), DAYS.into(), A_ROUND.into()],
        ))
        .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("", "remote_id")?, r.try_get("", "media_url")?)))
        .collect()
}

/// A post whose link is not a picture at all (a video file kept by an older read) shows none.
async fn forget_link(db: &impl ConnectionTrait, account: Uuid, post: &str) -> Result<(), DbErr> {
    db.execute_raw(sql(
        "UPDATE inbox_posts SET media_url = NULL WHERE social_account_id = $1 AND remote_id = $2",
        vec![account.into(), post.into()],
    ))
    .await
    .map(|_| ())
}

/// Copies the pictures of `account`'s posts that have none yet (`posts_due`), and returns how
/// many it kept. A link that is dead or not a picture has the post read again with `read`, one
/// call, and the fresh link copied; rate budgets are safe because a pass asks for at most
/// `A_ROUND` posts and a post at most `ATTEMPTS` times.
pub(crate) async fn posts<F, Fut>(app: &AppState, account: Uuid, read: F) -> Result<usize, DbErr>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Read>,
{
    let started = Instant::now();
    let mut kept = 0;
    for (post, url) in posts_due(&app.db, account).await? {
        if started.elapsed() >= BUDGET {
            break;
        }
        let row = (account, "post", post.as_str());
        let fail = match copy(app, &url, POST).await {
            Ok(name) => {
                keep(app, row, &name, None).await?;
                kept += 1;
                continue;
            }
            Err(fail) => fail,
        };
        let why = match fail {
            CopyFail::Other(why) => why,
            CopyFail::Gone | CopyFail::NotImage => match read(post.clone()).await {
                Read::Stop => break,
                Read::Failed => "read_failed",
                Read::Post(caption) => {
                    inbox::keep_caption(&app.db, account, &post, &caption).await?;
                    match caption.media_url.as_deref() {
                        // The post has no picture now: nothing is shown, nothing is due.
                        None => continue,
                        Some(fresh) if fresh == url => {
                            if fail == CopyFail::NotImage {
                                forget_link(&app.db, account, &post).await?;
                                continue;
                            }
                            fail.why()
                        }
                        Some(fresh) => match copy(app, fresh, POST).await {
                            Ok(name) => {
                                keep(app, row, &name, None).await?;
                                kept += 1;
                                continue;
                            }
                            Err(CopyFail::NotImage) => {
                                forget_link(&app.db, account, &post).await?;
                                continue;
                            }
                            Err(fail) => fail.why(),
                        },
                    }
                }
            },
        };
        tracing::warn!(account = %account, post = %post, why, "post picture not kept");
        failed(&app.db, row, why).await?;
    }
    Ok(kept)
}

/// Writes the kept photos of `account`'s commenters onto their comments and contacts: `author`'s
/// on every comment of theirs, or everyone's on the comments of the last `DAYS` days (the ones
/// that came since the photo was kept).
async fn show_avatars(
    db: &impl ConnectionTrait,
    account: Uuid,
    author: Option<&str>,
) -> Result<(), DbErr> {
    db.execute_raw(sql(
        "WITH k AS (SELECT remote_id, url FROM kept_pictures WHERE social_account_id = $1 \
           AND kind = 'avatar' AND url IS NOT NULL AND ($2::text IS NULL OR remote_id = $2)), \
         due AS (SELECT i.id, i.contact_id, k.url FROM inbox_items i JOIN k \
           ON k.remote_id = i.author_id WHERE i.social_account_id = $1 AND i.kind = 'comment' \
           AND i.author_avatar IS DISTINCT FROM k.url \
           AND ($2::text IS NOT NULL OR i.received_at > now() - make_interval(days => $3))), \
         c AS (UPDATE contacts c SET avatar_url = d.url FROM (SELECT DISTINCT contact_id, url \
           FROM due WHERE contact_id IS NOT NULL) d WHERE c.id = d.contact_id) \
         UPDATE inbox_items i SET author_avatar = due.url FROM due WHERE i.id = due.id",
        vec![
            account.into(),
            author.map(str::to_owned).into(),
            DAYS.into(),
        ],
    ))
    .await
    .map(|_| ())
}

/// Asks Graph for `author`'s profile photo with the Page token and keeps a copy: true when one
/// was kept. `Err(())` when the token is dead or Graph says to slow down.
async fn keep_avatar(
    app: &AppState,
    account: &SocialAccount,
    token: &str,
    author: &str,
) -> Result<Result<bool, ()>, DbErr> {
    let row = (account.id, "avatar", author);
    let side = AVATAR.1.to_string();
    let query = [
        ("redirect", "false"),
        ("height", side.as_str()),
        ("width", side.as_str()),
    ];
    let path = format!("{author}/picture");
    let why = match app.connectors.meta.history(token, &path, &query).await {
        // A dead token or a spent budget: nobody else is asked in this pass.
        Err(InboxError::MetaReconnect | InboxError::RateLimited) => return Ok(Err(())),
        Err(e) => e.code(),
        Ok(v) => {
            let data = &v["data"];
            let url = data["url"].as_str().filter(|u| !u.is_empty());
            match url.filter(|_| data["is_silhouette"] != true) {
                // No photo of their own: asked again in a while, never counted as a failure.
                None => {
                    app.db
                        .execute_raw(sql(
                            "INSERT INTO kept_pictures (social_account_id, kind, remote_id, \
                             next_try_at, last_error) VALUES ($1, 'avatar', $2, \
                             now() + make_interval(days => $3), 'no_picture') \
                             ON CONFLICT (social_account_id, kind, remote_id) DO UPDATE SET \
                             attempts = 0, next_try_at = EXCLUDED.next_try_at, \
                             last_error = 'no_picture'",
                            vec![account.id.into(), author.into(), AVATAR_DAYS.into()],
                        ))
                        .await?;
                    return Ok(Ok(false));
                }
                Some(url) => match copy(app, url, AVATAR).await {
                    Ok(name) => {
                        keep(app, row, &name, Some(AVATAR_DAYS)).await?;
                        show_avatars(&app.db, account.id, Some(author)).await?;
                        return Ok(Ok(true));
                    }
                    Err(fail) => fail.why(),
                },
            }
        }
    };
    tracing::warn!(account = %account.id, why, "commenter photo not kept");
    failed(&app.db, row, why).await?;
    Ok(Ok(false))
}

/// The Facebook commenters of the last `DAYS` days whose photo is due: never asked for, a failed
/// read due again, or kept `AVATAR_DAYS` ago. Newest comment first; never the Page itself.
async fn avatars_due(
    db: &impl ConnectionTrait,
    account: &SocialAccount,
) -> Result<Vec<String>, DbErr> {
    let rows = db
        .query_all_raw(sql(
            "SELECT author_id FROM (SELECT DISTINCT ON (i.author_id) i.author_id, i.received_at \
             FROM inbox_items i LEFT JOIN kept_pictures k \
               ON k.social_account_id = i.social_account_id AND k.kind = 'avatar' \
               AND k.remote_id = i.author_id \
             WHERE i.social_account_id = $1 AND i.kind = 'comment' AND i.author_id <> $2 \
               AND i.received_at > now() - make_interval(days => $3) \
               AND (k.remote_id IS NULL OR (k.next_try_at IS NOT NULL AND k.next_try_at <= now())) \
             ORDER BY i.author_id, i.received_at DESC) d \
             ORDER BY received_at DESC, author_id LIMIT $4",
            vec![
                account.id.into(),
                account.external_id.clone().into(),
                DAYS.into(),
                AVATARS_A_ROUND.into(),
            ],
        ))
        .await?;
    rows.iter().map(|r| r.try_get("", "author_id")).collect()
}

/// The profile photos of the people who commented on a Facebook Page lately: kept photos go onto
/// the comments that came since, and at most `AVATARS_A_ROUND` people who are due one are asked
/// for with the Page token. Instagram gives no commenter photo, so only Facebook is read.
/// Returns how many photos were kept.
pub async fn avatars(app: &AppState, account: &SocialAccount, token: &str) -> Result<usize, DbErr> {
    if account.provider != "facebook" {
        return Ok(0);
    }
    show_avatars(&app.db, account.id, None).await?;
    let started = Instant::now();
    let mut kept = 0;
    for author in avatars_due(&app.db, account).await? {
        if started.elapsed() >= BUDGET {
            break;
        }
        match keep_avatar(app, account, token, &author).await? {
            Ok(true) => kept += 1,
            Ok(false) => {}
            Err(()) => break,
        }
    }
    Ok(kept)
}

/// The photo of the person who wrote one new Facebook comment (the webhook's follow-up): the
/// kept one, else asked for now if the person was never asked about.
async fn avatar(
    app: &AppState,
    account: &SocialAccount,
    token: &str,
    author: &str,
) -> Result<(), DbErr> {
    if account.provider != "facebook" || author == account.external_id {
        return Ok(());
    }
    let known = app
        .db
        .query_one_raw(sql(
            "SELECT 1 AS ok FROM kept_pictures WHERE social_account_id = $1 AND kind = 'avatar' \
             AND remote_id = $2",
            vec![account.id.into(), author.into()],
        ))
        .await?;
    match known {
        Some(_) => show_avatars(&app.db, account.id, Some(author)).await,
        None => keep_avatar(app, account, token, author).await.map(|_| ()),
    }
}

/// Where photos of new commenters are read: a few at once, never all of them for one account.
static PHOTOS: LazyLock<Places> = LazyLock::new(Places::default);
/// Commenters whose photo waits there at most. One over that, or lost at a restart, is asked for
/// at the person's next comment or by the hourly round (`avatars`).
static WAITING: Semaphore = Semaphore::const_new(1000);

/// `avatar`, after the caller has gone on: a photo only decorates, and a slow one must not hold
/// the answer to the next comment.
pub fn avatar_later(app: &AppState, account: &SocialAccount, token: String, author: String) {
    let Ok(waiting) = WAITING.try_acquire() else {
        return;
    };
    let (app, account) = (app.clone(), account.clone());
    crate::http::task::spawn(async move {
        let _waiting = waiting;
        let read = || async {
            if let Err(e) = avatar(&app, &account, &token, &author).await {
                tracing::warn!(error = %e, account = %account.id, "facebook commenter photo not kept");
            }
            1
        };
        PHOTOS
            .run(account.id, || places::well(app.db.clone()), read)
            .await;
    });
}

/// Rows older than this many days past the inbox's own retention go, with their files: one
/// still needed (a post people still comment on, a person who still writes) is copied again.
const PAST_RETENTION_DAYS: i64 = 30;

/// The hourly sweep's part: forgets copies older than the inbox keeps items
/// (`INBOX_RETENTION_DAYS`; never when that is 0), then deletes stored pictures at least `older`
/// old that no row names (an account that was removed, a photo that was replaced, a copy whose
/// row was never written). Returns how many files went.
pub async fn sweep(app: &AppState, older: Duration) -> Result<u64, DbErr> {
    use futures_util::StreamExt;
    let retention = app
        .settings
        .inbox_retention_days(app.site.inbox_retention_days);
    if retention > 0 {
        let days = (retention + PAST_RETENTION_DAYS).min(i64::from(i32::MAX));
        app.db
            .execute_raw(sql(
                "DELETE FROM kept_pictures WHERE COALESCE(copied_at, created_at) \
                 < now() - make_interval(days => $1)",
                vec![(days as i32).into()],
            ))
            .await?;
    }
    let cutoff = chrono::Utc::now() - older;
    let mut old = Vec::new();
    {
        let mut listed = app.media.store.list(Some(&Path::from("pictures")));
        while let Some(meta) = listed.next().await {
            match meta {
                Ok(m) if m.last_modified <= cutoff => {
                    old.extend(m.location.filename().map(str::to_owned))
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "kept picture listing failed");
                    return Ok(0);
                }
            }
        }
    }
    let mut gone = 0;
    for names in old.chunks(500) {
        let known = app
            .db
            .query_all_raw(sql(
                "SELECT name FROM kept_pictures WHERE name = ANY($1)",
                vec![names.to_vec().into()],
            ))
            .await?
            .iter()
            .map(|r| r.try_get::<String>("", "name"))
            .collect::<Result<std::collections::HashSet<_>, _>>()?;
        for name in names.iter().filter(|n| !known.contains(*n)) {
            if app.media.delete(&format!("pictures/{name}")).await {
                gone += 1;
            }
        }
    }
    Ok(gone)
}

#[cfg(test)]
mod tests {
    use super::{expired, stored};

    #[test]
    fn a_signed_link_past_its_time_is_expired() {
        let past = format!("{:x}", chrono::Utc::now().timestamp() - 60);
        let ahead = format!("{:x}", chrono::Utc::now().timestamp() + 3600);
        let link = |oe: &str| format!("https://scontent.example/v/p.jpg?_nc_cat=1&oe={oe}&oh=00_x");
        assert!(expired(&link(&past)));
        assert!(!expired(&link(&ahead)));
        // No time, or one that is not hex: asked for, and the host says.
        assert!(!expired("https://i.example/p.jpg"));
        assert!(!expired("https://i.example/p.jpg?oe=soon"));
        assert!(!expired("not a link"));
    }

    #[test]
    fn only_a_picture_name_names_a_stored_file() {
        let id = "0190a8a0-7c1e-4b6f-8f43-2f6f1c1d2e3a";
        assert_eq!(
            stored(&format!("{id}.jpg")),
            Some((format!("pictures/{id}.jpg"), "image/jpeg"))
        );
        assert_eq!(
            stored(&format!("{id}.webp")).map(|s| s.1),
            Some("image/webp")
        );
        for bad in [
            format!("{id}.mp4"),
            id.to_owned(),
            format!("../{id}.jpg"),
            format!("{id}/x.jpg"),
            "posts.jpg".to_owned(),
            format!("{{{id}}}.jpg"),
        ] {
            assert_eq!(stored(&bad), None, "{bad}");
        }
    }
}
