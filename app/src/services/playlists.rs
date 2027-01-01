//! A list's playlists on the networks. A list has one playlist per connected account of a
//! network that has playlists (`SUPPORTED`: YouTube today), made as soon as a post of the list is
//! scheduled to publish there (or, failing that, when one publishes), with the list's name,
//! description and privacy. Every published video of
//! the list is then put in it in list order, and a renamed or edited list is sent again. Nothing
//! here is part of publishing: a round (`tick`, every minute) reads what is missing from the
//! tables, so a failure never fails a post, is kept on the playlist row and is tried again with a
//! back-off. A round leases the rows it takes (`retry_at`), so two instances never work on the
//! same playlist; a create whose answer was lost is looked up before it is sent again, and a video
//! is looked up in the playlist before it is added, so nothing is made twice. A list or a post
//! taken out of SocialReins never removes anything on the network.
use crate::database::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement, Value};
use serde::Serialize;
use serde_json::json;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{models::SocialAccount, state::AppState};

use crate::services::connectors::{
    bluesky::PostError,
    youtube::{playlist_url, PlaylistError},
    UNSENT,
};

/// The networks a list gets a playlist on.
pub const SUPPORTED: [&str; 1] = ["youtube"];
/// Playlists one round works on.
const PER_TICK: i64 = 20;
/// How long a round holds the playlists it took; a round cut off is taken up after it.
const LEASE_MINUTES: i64 = 10;
/// The longest wait between tries of a failing playlist.
const MAX_WAIT_MINUTES: i64 = 6 * 60;
/// YouTube quota units one write call costs (a create, an update or a video added).
const WRITE_UNITS: i32 = 50;
/// Units a team's playlists may write in a day: 10 calls.
pub const TEAM_UNITS: i64 = 500;
/// Units every team's playlists together may write in a day, of the project's 10,000: the rest
/// stays with the inbox, comments and numbers, whatever lists are renamed or filled. A
/// playlist with no budget left waits for the reset, which is no failure.
pub const PROJECT_UNITS: i64 = 1500;
/// A playlist's title, description and privacy are sent at most this often, so a run of renames
/// goes out as one update with the latest values.
const UPDATE_EVERY_MINUTES: i32 = 15;
/// When the day began: midnight Pacific time, when YouTube's quota resets.
const DAY: &str = "(date_trunc('day', now() AT TIME ZONE 'America/Los_Angeles') \
                   AT TIME ZONE 'America/Los_Angeles')";
/// Longest description, in characters (YouTube takes 5,000 bytes).
pub const MAX_DESCRIPTION_CHARS: usize = 1000;
pub const PRIVACIES: [&str; 3] = ["public", "unlisted", "private"];

pub const GONE: &str = "The playlist was deleted on YouTube. Retry makes a new one.";
pub const VIDEO_GONE: &str = "The video is no longer on YouTube.";
const NOT_FOUND_YET: &str = "YouTube does not find the playlist yet. It is tried again by itself.";
/// How long after a playlist was made "not found" is never taken as deleted: YouTube can answer
/// that for a playlist it has only just made (seen live on 2026-12-01).
const NEW_MINUTES: i32 = 30;
const RECONNECT: &str = "Reconnect this YouTube channel to keep its playlist up to date.";
const DENIED: &str = "YouTube refused the permission for playlists. Reconnect the channel and \
                      allow every permission.";

/// Minutes to wait after the `attempts`-th failure in a row: 5, doubling, up to 6 hours.
fn wait_minutes(attempts: i32) -> i64 {
    (5i64 << (attempts.clamp(1, 12) - 1)).min(MAX_WAIT_MINUTES)
}

fn sql(text: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, text, values)
}

/// A published video of a list on a supported network: `i`, `l`, `p`, `s`, `t` and `a` joined.
const VIDEOS: &str = "FROM post_list_items i \
    JOIN post_lists l ON l.id = i.list_id AND l.deleted_at IS NULL \
    JOIN posts p ON p.id = i.post_id AND p.status <> 'deleted' \
      AND (l.social_set_id IS NULL OR l.social_set_id = p.social_set_id) \
    JOIN social_sets s ON s.id = p.social_set_id AND s.deleted_at IS NULL \
    JOIN post_targets t ON t.post_id = p.id AND t.status = 'published' AND t.remote_id IS NOT NULL \
    JOIN social_accounts a ON a.id = t.social_account_id AND a.team_id = l.team_id \
      AND a.provider = 'youtube'";

/// A YouTube post of a list that is waiting to publish: `i`, `l`, `p`, `s` and `a` joined like
/// `VIDEOS`, but for the accounts the post will publish on, found as publishing finds them (the
/// team's YouTube accounts in the post's set, narrowed to the post's `account_ids` when it names
/// some): a post has no target until it is queued, so none can be read. Its list gets its
/// playlist now, so the playlist is there to open before the first video goes out. A post that
/// waits for approval writes nothing to YouTube, so its list's playlist waits with it.
const SCHEDULED: &str = "FROM post_list_items i \
    JOIN post_lists l ON l.id = i.list_id AND l.deleted_at IS NULL \
    JOIN posts p ON p.id = i.post_id AND p.status IN ('scheduled', 'queued') \
      AND p.platform = 'youtube' AND (p.approval IS NULL OR p.approval = 'approved') \
      AND (l.social_set_id IS NULL OR l.social_set_id = p.social_set_id) \
    JOIN social_sets s ON s.id = p.social_set_id AND s.deleted_at IS NULL \
    JOIN social_account_social_set m ON m.social_set_id = p.social_set_id \
    JOIN social_accounts a ON a.id = m.social_account_id AND a.team_id = l.team_id \
      AND a.provider = 'youtube' \
      AND (p.account_ids IS NULL OR p.account_ids::jsonb @> to_jsonb(a.id::text))";

/// The playlist of a list on one account, as the list shows it.
#[derive(Serialize, ToSchema, Debug, PartialEq, Eq)]
pub struct Playlist {
    pub social_account_id: Uuid,
    pub platform: String,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    /// `created` (the playlist exists, see `url`), `pending` (it is made within a minute of a post of
    /// the list being scheduled on this account, or a video is waiting to be added), `failed` (see
    /// `error`; it is tried again by itself, and `POST .../retry` tries now) or `unsupported`
    /// (the network has no playlists: the list still orders the posts in SocialReins).
    pub status: String,
    pub url: Option<String>,
    pub error: Option<String>,
    /// Videos of the list in the playlist.
    pub videos: i64,
}

/// A post's place in one playlist of a list it is in.
#[derive(Serialize, ToSchema, Debug, PartialEq, Eq, Clone)]
pub struct InPlaylist {
    pub social_account_id: Uuid,
    pub platform: String,
    /// `added`, `pending` or `failed`.
    pub status: String,
    /// The playlist, once it exists.
    pub url: Option<String>,
    pub error: Option<String>,
}

/// The playlists of list `list` on the team's accounts (those of `set` when given), one per
/// account, supported or not.
pub async fn of_list(
    db: &impl ConnectionTrait,
    team: Uuid,
    list: Uuid,
    set: Option<Uuid>,
) -> Result<Vec<Playlist>, DbErr> {
    let text = "SELECT a.id, a.provider, a.handle, a.display_name, pl.remote_id, pl.error, \
           (SELECT count(*) FROM list_playlist_items x WHERE x.list_id = $2 \
              AND x.social_account_id = a.id AND x.remote_id IS NOT NULL) AS videos \
         FROM social_accounts a \
         LEFT JOIN list_playlists pl ON pl.list_id = $2 AND pl.social_account_id = a.id \
         WHERE a.team_id = $1 AND ($3::uuid IS NULL OR EXISTS (SELECT 1 \
           FROM social_account_social_set m WHERE m.social_account_id = a.id \
             AND m.social_set_id = $3)) \
         ORDER BY a.provider, a.created_at, a.id";
    let rows = db
        .query_all_raw(sql(text, vec![team.into(), list.into(), set.into()]))
        .await?;
    rows.iter()
        .map(|r| {
            let platform: String = r.try_get("", "provider")?;
            let remote: Option<String> = r.try_get("", "remote_id")?;
            let error: Option<String> = r.try_get("", "error")?;
            let status = match (SUPPORTED.contains(&platform.as_str()), &error, &remote) {
                (false, ..) => "unsupported",
                (_, Some(_), _) => "failed",
                (_, _, Some(_)) => "created",
                _ => "pending",
            };
            Ok(Playlist {
                social_account_id: r.try_get("", "id")?,
                handle: r.try_get("", "handle")?,
                display_name: r.try_get("", "display_name")?,
                status: status.into(),
                url: remote.as_deref().map(playlist_url),
                error: error.filter(|_| status == "failed"),
                videos: r.try_get("", "videos")?,
                platform,
            })
        })
        .collect()
}

/// For each of `posts`, by `(list, post)`: its place in the list's playlists, one entry per
/// account it is published on that has playlists.
pub async fn of_posts(
    db: &impl ConnectionTrait,
    posts: &[Uuid],
) -> Result<Vec<((Uuid, Uuid), InPlaylist)>, DbErr> {
    let text = format!(
        "SELECT i.list_id, t.post_id, a.id AS account, a.provider, pl.remote_id, pl.error, \
           x.remote_id AS item, x.post_target_id IS NOT NULL AS done {VIDEOS} \
         LEFT JOIN list_playlists pl ON pl.list_id = i.list_id AND pl.social_account_id = a.id \
         LEFT JOIN list_playlist_items x ON x.list_id = i.list_id \
           AND x.social_account_id = a.id AND x.post_target_id = t.id \
         WHERE i.post_id IN (SELECT jsonb_array_elements_text($1)::uuid) ORDER BY a.created_at"
    );
    let rows = db
        .query_all_raw(sql(&text, vec![json!(posts).into()]))
        .await?;
    rows.iter()
        .map(|r| {
            let remote: Option<String> = r.try_get("", "remote_id")?;
            let error: Option<String> = r.try_get("", "error")?;
            let item: Option<String> = r.try_get("", "item")?;
            let done: bool = r.try_get("", "done")?;
            let (status, error) = match (done, item, error) {
                (true, Some(_), _) => ("added", None),
                (true, None, _) => ("failed", Some(VIDEO_GONE.to_owned())),
                (false, _, Some(e)) => ("failed", Some(e)),
                (false, _, None) => ("pending", None),
            };
            Ok((
                (r.try_get("", "list_id")?, r.try_get("", "post_id")?),
                InPlaylist {
                    social_account_id: r.try_get("", "account")?,
                    platform: r.try_get("", "provider")?,
                    status: status.into(),
                    url: remote.as_deref().map(playlist_url),
                    error,
                },
            ))
        })
        .collect()
}

/// Makes a failed playlist due now. `false` when the list has no failed playlist on the account,
/// or the account is outside `set` (a set token's set), as `of_list` shows it.
pub async fn retry(
    db: &impl ConnectionTrait,
    list: Uuid,
    account: Uuid,
    set: Option<Uuid>,
) -> Result<bool, DbErr> {
    let text = "UPDATE list_playlists SET error = NULL, attempts = 0, retry_at = NULL, \
                updated_at = now() WHERE list_id = $1 AND social_account_id = $2 \
                AND error IS NOT NULL AND ($3::uuid IS NULL OR EXISTS (SELECT 1 \
                FROM social_account_social_set m WHERE m.social_account_id = $2 \
                  AND m.social_set_id = $3))";
    let done = db
        .execute_raw(sql(text, vec![list.into(), account.into(), set.into()]))
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Why a round stopped on one playlist.
enum Stop {
    /// The day's write budget is used up: the playlist waits for the reset.
    Capped,
    /// The playlist is gone from the network: nothing is tried until a person asks.
    Gone,
    Failed(String),
    Db(DbErr),
}

impl From<DbErr> for Stop {
    fn from(e: DbErr) -> Self {
        Self::Db(e)
    }
}

impl From<PostError> for Stop {
    fn from(e: PostError) -> Self {
        Self::Failed(match e {
            PostError::Reconnect => RECONNECT.into(),
            PostError::Denied => DENIED.into(),
            PostError::Failed(m) => m.replace(&format!(" {UNSENT}"), ""),
        })
    }
}

impl From<PlaylistError> for Stop {
    fn from(e: PlaylistError) -> Self {
        match e {
            PlaylistError::Gone => Self::Gone,
            PlaylistError::VideoGone => Self::Failed(VIDEO_GONE.into()),
            PlaylistError::Other(e) => e.into(),
        }
    }
}

/// Takes the playlists with something to do, leasing each: a published video of the list that is
/// not in its playlist yet, or a list whose name, description or privacy is not what was sent.
async fn take(db: &DatabaseConnection) -> Result<Vec<(Uuid, Uuid)>, DbErr> {
    let text = format!(
        "WITH due AS ( \
           SELECT DISTINCT i.list_id, a.id AS social_account_id {VIDEOS} \
           WHERE NOT EXISTS (SELECT 1 FROM list_playlist_items x WHERE x.list_id = i.list_id \
             AND x.social_account_id = a.id AND x.post_target_id = t.id) \
           UNION \
           SELECT DISTINCT i.list_id, a.id AS social_account_id {SCHEDULED} \
           WHERE NOT EXISTS (SELECT 1 FROM list_playlists pl WHERE pl.list_id = i.list_id \
             AND pl.social_account_id = a.id AND pl.remote_id IS NOT NULL) \
           UNION \
           SELECT pl.list_id, pl.social_account_id FROM list_playlists pl \
           JOIN post_lists l ON l.id = pl.list_id AND l.deleted_at IS NULL \
           WHERE pl.remote_id IS NOT NULL AND pl.synced IS DISTINCT FROM jsonb_build_object( \
             'title', l.name, 'description', l.description, 'privacy', l.privacy) \
             AND (pl.synced_at IS NULL \
               OR pl.synced_at <= now() - make_interval(mins => $3))) \
         INSERT INTO list_playlists (list_id, social_account_id, retry_at) \
         SELECT d.list_id, d.social_account_id, now() + make_interval(mins => $1) FROM due d \
         LEFT JOIN list_playlists pl USING (list_id, social_account_id) \
         WHERE pl.retry_at IS NULL OR pl.retry_at <= now() \
         ORDER BY pl.retry_at NULLS FIRST LIMIT $2 \
         ON CONFLICT (list_id, social_account_id) DO UPDATE SET retry_at = EXCLUDED.retry_at \
           WHERE list_playlists.retry_at IS NULL OR list_playlists.retry_at <= now() \
         RETURNING list_id, social_account_id"
    );
    let values = vec![
        (LEASE_MINUTES as i32).into(),
        PER_TICK.into(),
        UPDATE_EVERY_MINUTES.into(),
    ];
    let rows = db.query_all_raw(sql(&text, values)).await?;
    rows.iter()
        .map(|r| {
            Ok((
                r.try_get("", "list_id")?,
                r.try_get("", "social_account_id")?,
            ))
        })
        .collect()
}

/// Whether `team` may make one more write call today, within its own budget and the project's.
/// `take` also records the call, in the same statement, so two rounds never both fit the last
/// one. A call that then fails keeps its units: Google counts it too.
async fn room(db: &impl ConnectionTrait, team: Uuid, take: bool) -> Result<bool, DbErr> {
    let fits = format!(
        "(SELECT COALESCE(sum(units), 0) FROM playlist_writes WHERE team_id = $1 \
            AND created_at >= {DAY}) + $2 <= $3 \
         AND (SELECT COALESCE(sum(units), 0) FROM playlist_writes \
            WHERE created_at >= {DAY}) + $2 <= $4"
    );
    let values = vec![
        team.into(),
        WRITE_UNITS.into(),
        TEAM_UNITS.into(),
        PROJECT_UNITS.into(),
    ];
    if take {
        let text =
            format!("INSERT INTO playlist_writes (team_id, units) SELECT $1, $2 WHERE {fits}");
        return Ok(db.execute_raw(sql(&text, values)).await?.rows_affected() > 0);
    }
    let text = format!("SELECT {fits} AS ok");
    match db.query_one_raw(sql(&text, values)).await? {
        Some(r) => r.try_get("", "ok"),
        None => Ok(false),
    }
}

/// Takes one write call from the day's budgets, or stops the round on this playlist.
async fn spend(db: &impl ConnectionTrait, team: Uuid) -> Result<(), Stop> {
    if room(db, team, true).await? {
        Ok(())
    } else {
        Err(Stop::Capped)
    }
}

/// Brings one playlist up to date: makes it, sends a changed list, adds the videos waiting.
async fn sync(app: &AppState, list: Uuid, account: Uuid) -> Result<(), Stop> {
    let db = &app.db;
    let key = || vec![list.into(), account.into()];
    let text = "SELECT pl.remote_id, pl.synced, pl.started_at, l.name, l.description, l.privacy, \
                  (pl.synced_at IS NULL OR pl.synced_at <= now() - make_interval(mins => $3)) \
                    AS settled \
                FROM list_playlists pl JOIN post_lists l ON l.id = pl.list_id \
                WHERE pl.list_id = $1 AND pl.social_account_id = $2 AND l.deleted_at IS NULL";
    let mut with_wait = key();
    with_wait.push(UPDATE_EVERY_MINUTES.into());
    let (Some(row), Some(acct)) = (
        db.query_one_raw(sql(text, with_wait)).await?,
        SocialAccount::find(account)
            .await
            .map_err(crate::models::db_err)?,
    ) else {
        return Ok(());
    };
    let remote: Option<String> = row.try_get("", "remote_id")?;
    let synced: Option<serde_json::Value> = row.try_get("", "synced")?;
    let started: Option<chrono::DateTime<chrono::FixedOffset>> = row.try_get("", "started_at")?;
    let (title, description, privacy): (String, String, String) = (
        row.try_get("", "name")?,
        row.try_get("", "description")?,
        row.try_get("", "privacy")?,
    );
    let want = json!({"title": title, "description": description, "privacy": privacy});
    let settled: bool = row.try_get("", "settled")?;
    let team = acct.team_id;
    // Nothing is asked of Google, a token included, for a playlist that cannot write today.
    if !room(db, team, false).await? {
        return Err(Stop::Capped);
    }
    let token = crate::http::handlers::youtube::fresh_token(app, &acct).await?;
    let yt = &app.connectors.youtube;
    let save = "UPDATE list_playlists SET remote_id = $3, synced = $4, synced_at = now(), \
                updated_at = now() \
                WHERE list_id = $1 AND social_account_id = $2";
    let saved = |id: &str| {
        let mut v = key();
        v.extend([id.into(), want.clone().into()]);
        sql(save, v)
    };
    let playlist = match remote {
        Some(id) => {
            if settled && synced.as_ref() != Some(&want) {
                spend(db, team).await?;
                yt.update_playlist(&token, &id, &title, &description, &privacy)
                    .await?;
                db.execute_raw(saved(&id)).await?;
            }
            id
        }
        None => {
            // An earlier create may have gone through without its answer reaching us.
            // shortcut: found by title among the 50 newest, so a list renamed in between gets a
            // second playlist; store the title sent if that ever happens.
            let lost = match started {
                Some(at) => {
                    let since = at.to_utc() - chrono::Duration::minutes(2);
                    yt.find_playlist(&token, &title, since).await?
                }
                None => None,
            };
            // Another list of the same name may hold the playlist that was found.
            let taken = "SELECT 1 AS x FROM list_playlists WHERE social_account_id = $1 \
                         AND remote_id = $2";
            let lost = match lost {
                Some(id) => {
                    let held = sql(taken, vec![account.into(), id.clone().into()]);
                    db.query_one_raw(held).await?.is_none().then_some(id)
                }
                None => None,
            };
            let id = match lost {
                Some(id) => id,
                None => {
                    let mark = "UPDATE list_playlists SET started_at = COALESCE(started_at, \
                                now()) WHERE list_id = $1 AND social_account_id = $2";
                    db.execute_raw(sql(mark, key())).await?;
                    spend(db, team).await?;
                    yt.create_playlist(&token, &title, &description, &privacy)
                        .await?
                }
            };
            db.execute_raw(saved(&id)).await?;
            let made = "UPDATE list_playlists SET made_at = now() WHERE list_id = $1 \
                        AND social_account_id = $2";
            db.execute_raw(sql(made, key())).await?;
            id
        }
    };
    let waiting = format!(
        "SELECT t.id, t.remote_id, i.position {VIDEOS} \
         WHERE i.list_id = $1 AND a.id = $2 AND NOT EXISTS (SELECT 1 FROM list_playlist_items x \
           WHERE x.list_id = i.list_id AND x.social_account_id = a.id AND x.post_target_id = t.id) \
         ORDER BY i.position"
    );
    // The videos of the list already in the playlist that come before this one in the list.
    let before = "SELECT count(*) AS n FROM list_playlist_items x \
                  JOIN post_targets t ON t.id = x.post_target_id \
                  JOIN post_list_items i ON i.list_id = x.list_id AND i.post_id = t.post_id \
                  WHERE x.list_id = $1 AND x.social_account_id = $2 AND x.remote_id IS NOT NULL \
                    AND i.position < $3";
    let add = "INSERT INTO list_playlist_items (list_id, social_account_id, post_target_id, \
               remote_id) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING";
    for r in db.query_all_raw(sql(&waiting, key())).await? {
        let target: Uuid = r.try_get("", "id")?;
        let video: String = r.try_get("", "remote_id")?;
        let position: i32 = r.try_get("", "position")?;
        let mut v = key();
        v.push(position.into());
        let n: i64 = match db.query_one_raw(sql(before, v)).await? {
            Some(r) => r.try_get("", "n")?,
            None => 0,
        };
        let held = match yt.playlist_item(&token, &playlist, &video).await {
            Ok(Some(item)) => Ok(item),
            // "Playlist not found" on this read is no news: YouTube says it for a playlist it
            // has just made (seen live). Only the write below can say the playlist is gone.
            Ok(None) | Err(PlaylistError::Gone) => {
                spend(db, team).await?;
                yt.add_to_playlist(&token, &playlist, &video, Some(n as u32))
                    .await
            }
            Err(e) => Err(e),
        };
        let item = match held {
            Ok(item) => Some(item),
            // The video was deleted on YouTube: it is left out and the others go on.
            Err(PlaylistError::VideoGone) => None,
            Err(e) => return Err(e.into()),
        };
        let mut v = key();
        v.extend([target.into(), item.into()]);
        db.execute_raw(sql(add, v)).await?;
    }
    Ok(())
}

/// What "playlist not found" means: deleted only when the playlist is not new and YouTube, asked
/// for the playlist itself, has none. Anything else keeps the playlist and is tried again.
async fn gone(app: &AppState, list: Uuid, account: Uuid) -> Result<(), Stop> {
    let text = "SELECT remote_id, made_at > now() - make_interval(mins => $3) AS fresh \
                FROM list_playlists WHERE list_id = $1 AND social_account_id = $2";
    let values = vec![list.into(), account.into(), NEW_MINUTES.into()];
    let (Some(row), Some(acct)) = (
        app.db.query_one_raw(sql(text, values)).await?,
        SocialAccount::find(account)
            .await
            .map_err(crate::models::db_err)?,
    ) else {
        return Err(Stop::Gone);
    };
    let Some(id) = row.try_get::<Option<String>>("", "remote_id")? else {
        return Err(Stop::Gone);
    };
    if row.try_get::<Option<bool>>("", "fresh")?.unwrap_or(false) {
        return Err(Stop::Failed(NOT_FOUND_YET.into()));
    }
    let token = crate::http::handlers::youtube::fresh_token(app, &acct).await?;
    if app.connectors.youtube.playlist_exists(&token, &id).await? {
        Err(Stop::Failed(NOT_FOUND_YET.into()))
    } else {
        Err(Stop::Gone)
    }
}

/// Records how `sync` ended and when the playlist is next due.
async fn settle(db: &DatabaseConnection, list: Uuid, account: Uuid, end: Result<(), Stop>) {
    let key = vec![list.into(), account.into()];
    let done = match end {
        Ok(()) => {
            let text = "UPDATE list_playlists SET error = NULL, attempts = 0, retry_at = NULL, \
                        updated_at = now() WHERE list_id = $1 AND social_account_id = $2";
            db.execute_raw(sql(text, key)).await
        }
        Err(Stop::Capped) => {
            let text = format!(
                "UPDATE list_playlists SET retry_at = {DAY} + interval '1 day', \
                 updated_at = now() WHERE list_id = $1 AND social_account_id = $2"
            );
            db.execute_raw(sql(&text, key)).await
        }
        Err(Stop::Gone) => {
            // The videos are due again once a person asks for a new playlist.
            let text = "WITH gone AS (DELETE FROM list_playlist_items WHERE list_id = $1 \
                          AND social_account_id = $2) \
                        UPDATE list_playlists SET remote_id = NULL, synced = NULL, \
                          started_at = NULL, made_at = NULL, error = $3, retry_at = 'infinity', \
                          updated_at = now() WHERE list_id = $1 AND social_account_id = $2";
            let mut v = key;
            v.push(GONE.into());
            db.execute_raw(sql(text, v)).await
        }
        Err(Stop::Failed(why)) => {
            tracing::warn!(%list, %account, why, "playlist sync failed");
            let attempts = "SELECT attempts FROM list_playlists WHERE list_id = $1 \
                            AND social_account_id = $2";
            let n: i32 = match db.query_one_raw(sql(attempts, key.clone())).await {
                Ok(Some(r)) => r.try_get("", "attempts").unwrap_or(0),
                _ => 0,
            };
            let text = "UPDATE list_playlists SET error = $3, attempts = $4, \
                        retry_at = now() + make_interval(mins => $5), updated_at = now() \
                        WHERE list_id = $1 AND social_account_id = $2";
            let mut v = key;
            v.extend([
                why.into(),
                (n + 1).into(),
                (wait_minutes(n + 1) as i32).into(),
            ]);
            db.execute_raw(sql(text, v)).await
        }
        // The lease runs out and the playlist is taken up again.
        Err(Stop::Db(e)) => Err(e),
    };
    if let Err(e) = done {
        tracing::warn!(error = %e, %list, %account, "playlist state not saved");
    }
}

/// One round: every playlist with something to do, one after the other.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    app.within(tick_in_scope(app)).await
}

async fn tick_in_scope(app: &AppState) -> Result<(), DbErr> {
    let old = "DELETE FROM playlist_writes WHERE created_at < now() - interval '7 days'";
    app.db.execute_raw(sql(old, vec![])).await?;
    for (list, account) in take(&app.db).await? {
        let end = match sync(app, list, account).await {
            Err(Stop::Gone) => gone(app, list, account).await,
            end => end,
        };
        settle(&app.db, list, account, end).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_doubles_up_to_six_hours() {
        let waits: Vec<i64> = [1, 2, 3, 7, 8, 40].map(wait_minutes).to_vec();
        assert_eq!(waits, [5, 10, 20, 320, 360, 360]);
    }
}
