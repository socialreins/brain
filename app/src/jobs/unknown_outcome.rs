//! Settles a Threads, Bluesky or Mastodon post whose outcome is unknown ("may have posted": a
//! deploy or crash cut it off, it timed out, or the call got no answer) by looking at the
//! account. Each lists the account's own posts by time (`posts`), so a post made between the attempt's start (the post's planned time) and the moment it
//! was called failed is the attempt's, if any:
//! - one with the same text: it went out, so the target is published with its link;
//! - none at all: it did not go out, so the target fails as retryable (nothing is resent here);
//! - anything else (other posts, a post with no text, a full page, a failed call): left as it is
//!   for the owner, and looked at again next round.
//!
//! shortcut: Facebook and Instagram could be listed the same way. A post
//! left as it is is looked at every round for `WITHIN_DAYS`, a few cheap calls per account.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};
use chrono::{DateTime, FixedOffset};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{models::SocialAccount, state::AppState};

use crate::services::{connectors::bluesky, inbox, mastodon_inbox};

use crate::services::post_events;

use crate::services::publish;

/// What a target fails with once `network` shows nothing went out. It holds none of
/// `publish::MAY_HAVE_POSTED`, so Retry is offered.
pub fn not_posted(network: &str) -> String {
    format!(
        "Did not go out: publishing stopped midway, and SocialReins checked {network} and found \
         no post from the account at that time."
    )
}

/// A failure this fresh is left for the next round: the platform may still be taking the post.
const SETTLE_SECONDS: i32 = 120;
/// Fewer statuses than this is all a Mastodon account has: no server's page is shorter.
const SHORT_PAGE: usize = 20;
/// Unknown outcomes this old are left to the owner.
const WITHIN_DAYS: i32 = 7;
/// Room for clocks: a post's planned time and Threads' timestamps.
const SKEW_SECONDS: i64 = 120;
const BATCH: i64 = 50;

/// What a look at the account found.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    /// The post is up: its id and link.
    Posted(String, Option<String>),
    NotPosted,
    Unsure,
}

/// Judges the account's posts in the window against the text that was sent.
pub fn judge(posts: &Value, body: &str, window: (i64, i64)) -> Found {
    let Some(list) = posts["data"].as_array() else {
        return Found::Unsure;
    };
    if list.len() >= 50 {
        return Found::Unsure;
    }
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let want = norm(body);
    let inside: Vec<&Value> = list
        .iter()
        .filter(|p| {
            time(&p["timestamp"]).is_some_and(|t| (window.0..=window.1).contains(&t.timestamp()))
        })
        .collect();
    if inside.is_empty() {
        return Found::NotPosted;
    }
    let same = inside
        .iter()
        .filter(|p| !want.is_empty() && p["text"].as_str().is_some_and(|t| norm(t) == want))
        .collect::<Vec<_>>();
    match same.as_slice() {
        [one] => match one["id"].as_str() {
            Some(id) => Found::Posted(id.to_owned(), one["permalink"].as_str().map(Into::into)),
            None => Found::Unsure,
        },
        _ => Found::Unsure,
    }
}

fn time(v: &Value) -> Option<DateTime<FixedOffset>> {
    let s = v.as_str()?;
    DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%z")
        .or_else(|_| DateTime::parse_from_rfc3339(s))
        .ok()
}

/// The account's own posts in `window`, as Threads lists them (`data` of `id`, `text`,
/// `permalink`, `timestamp`, and Bluesky's `cid`); `None` when they could not be read, or not for
/// sure back to the start of the window.
async fn posts(app: &AppState, acc: &SocialAccount, window: (i64, i64)) -> Option<Value> {
    let token = inbox::secret(app, acc)?;
    let failed =
        |e: String| tracing::warn!(error = %e, account = %acc.id, "unknown outcome check failed");
    let at = |unix: i64| DateTime::from_timestamp(unix, 0).map(|t| t.to_rfc3339());
    match acc.provider.as_str() {
        "threads" => app
            .connectors
            .threads
            .posts_between(&acc.external_id, &token, window)
            .await
            .map_err(|e| failed(format!("{e:?}")))
            .ok(),
        "bluesky" => {
            let creds = publish::creds(acc, &token);
            let own = app.connectors.bluesky.posts_since(&creds, window.0).await;
            let own = own.map_err(|e| failed(format!("{e:?}"))).ok()??;
            let data: Vec<Value> = own
                .iter()
                .filter(|p| p.at <= window.1)
                .map(|p| {
                    json!({"id": p.uri, "cid": p.cid, "text": p.text, "timestamp": at(p.at),
                        "permalink": bluesky::post_url(&p.uri)})
                })
                .collect();
            Some(json!({ "data": data }))
        }
        "mastodon" => {
            let (host, me) = mastodon_inbox::place(acc)?;
            let own = app.connectors.mastodon.statuses(host, &token, me).await;
            let own = own.map_err(|e| failed(format!("{e:?}"))).ok()?;
            statuses_in(&own, window)
        }
        _ => None,
    }
}

/// Mastodon's newest statuses as `posts` gives them, those in `window` only; `None` when they do
/// not reach back to its start.
fn statuses_in(own: &[Value], window: (i64, i64)) -> Option<Value> {
    let made: Vec<i64> = own
        .iter()
        .map(|s| time(&s["created_at"]).map(|t| t.timestamp()))
        .collect::<Option<_>>()?;
    if own.len() >= SHORT_PAGE && made.last().is_none_or(|oldest| *oldest >= window.0) {
        return None;
    }
    let data: Vec<Value> = own
        .iter()
        .zip(made)
        .filter(|(_, at)| (window.0..=window.1).contains(at))
        .map(|(s, _)| {
            let link = s["url"].as_str().filter(|u| u.starts_with("https://"));
            json!({"id": s["id"], "timestamp": s["created_at"], "permalink": link,
                "text": mastodon_inbox::plain(s["content"].as_str().unwrap_or_default())})
        })
        .collect();
    Some(json!({ "data": data }))
}

/// One round: (published, not posted) targets settled.
pub async fn tick(app: &AppState) -> Result<(u64, u64), DbErr> {
    app.within(tick_in_scope(app)).await
}

async fn tick_in_scope(app: &AppState) -> Result<(u64, u64), DbErr> {
    let rows = app
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT t.id, t.post_id, t.social_account_id, t.error, p.body, \
             extract(epoch FROM COALESCE(p.scheduled_at, p.created_at))::bigint AS since, \
             extract(epoch FROM t.updated_at)::bigint AS until \
             FROM post_targets t JOIN posts p ON p.id = t.post_id \
             WHERE p.platform IN ('threads', 'bluesky', 'mastodon') AND t.status = 'failed' AND t.remote_id IS NULL \
             AND t.parts = '[]'::jsonb AND jsonb_array_length(p.thread) = 0 \
             AND t.social_account_id IS NOT NULL AND t.error LIKE '%may have posted%' \
             AND t.updated_at > now() - make_interval(days => $1) \
             AND t.updated_at < now() - make_interval(secs => $3) \
             ORDER BY t.updated_at DESC LIMIT $2",
            vec![
                WITHIN_DAYS.into(),
                BATCH.into(),
                f64::from(SETTLE_SECONDS).into(),
            ],
        ))
        .await?;
    let (mut up, mut down) = (0, 0);
    for row in rows {
        let (id, post, account): (Uuid, Uuid, Uuid) = (
            row.try_get("", "id")?,
            row.try_get("", "post_id")?,
            row.try_get("", "social_account_id")?,
        );
        let (error, body): (String, String) = (row.try_get("", "error")?, row.try_get("", "body")?);
        if !publish::outcome_unknown(Some(&error)) {
            continue;
        }
        let window: (i64, i64) = (row.try_get("", "since")?, row.try_get("", "until")?);
        let window = (window.0 - SKEW_SECONDS, window.1 + SKEW_SECONDS);
        let Some(acc) = SocialAccount::find(account)
            .await
            .map_err(crate::models::db_err)?
        else {
            continue;
        };
        let network = match acc.provider.as_str() {
            "bluesky" => "Bluesky",
            "mastodon" => "Mastodon",
            _ => "Threads",
        };
        let Some(posts) = posts(app, &acc, window).await else {
            continue;
        };
        let changed = match judge(&posts, &body, window) {
            Found::Posted(remote, url) => {
                let made = posts["data"]
                    .as_array()
                    .and_then(|l| l.iter().find(|p| p["id"] == remote.as_str()));
                let at = made.and_then(|p| time(&p["timestamp"]));
                let cid = made.and_then(|p| p["cid"].as_str()).map(str::to_owned);
                let n = update(
                    app,
                    "UPDATE post_targets SET status = 'published', remote_id = $3, \
                     remote_url = $4, remote_cid = COALESCE($6, remote_cid), error = NULL, published_at = COALESCE($5, now()), \
                     comment_status = CASE WHEN EXISTS (SELECT 1 FROM posts WHERE \
                       id = post_targets.post_id AND first_comment IS NOT NULL) THEN 'failed' END, \
                     comment_error = CASE WHEN EXISTS (SELECT 1 FROM posts WHERE \
                       id = post_targets.post_id AND first_comment IS NOT NULL) \
                       THEN 'Not posted: publishing stopped before the first comment went out.' END, \
                     updated_at = now() WHERE id = $1 AND status = 'failed' AND error = $2 \
                     AND remote_id IS NULL",
                    vec![id.into(), error.into(), remote.into(), url.into(), at.into(), cid.into()],
                )
                .await?;
                if n {
                    up += 1;
                    post_events::note_target(
                        &app.db,
                        id,
                        "published",
                        Some(&format!("Found on {network}")),
                    )
                    .await;
                }
                n
            }
            Found::NotPosted => {
                let why = not_posted(network);
                let n = update(
                    app,
                    "UPDATE post_targets SET error = $3, updated_at = now() \
                     WHERE id = $1 AND status = 'failed' AND error = $2 AND remote_id IS NULL",
                    vec![id.into(), error.into(), why.clone().into()],
                )
                .await?;
                if n {
                    down += 1;
                    post_events::note_target(&app.db, id, "failed", Some(&why)).await;
                }
                n
            }
            Found::Unsure => false,
        };
        if changed {
            publish::resettle(&app.db, post).await?;
        }
    }
    Ok((up, down))
}

async fn update(
    app: &AppState,
    q: &str,
    values: Vec<crate::database::Value>,
) -> Result<bool, DbErr> {
    let stmt = Statement::from_sql_and_values(DbBackend::Postgres, q, values);
    Ok(app.db.execute_raw(stmt).await?.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: (i64, i64) = (1_000_000, 1_000_600);
    // 1_000_300 is 1970-01-12T13:51:40Z.
    fn post(id: &str, text: &str, at: &str) -> Value {
        json!({"id": id, "text": text, "timestamp": at, "permalink": format!("https://t/{id}")})
    }

    #[test]
    fn statuses_count_only_when_they_reach_back_to_the_window() {
        let status = |id: &str, at: &str| {
            json!({"id": id, "created_at": at, "url": format!("https://m.test/@a/{id}"),
                "content": "<p>hi <a href=\"https://x.test/\"><span class=\"invisible\">https://</span>\
                    <span>x.test/</span></a></p>"})
        };
        let (inside, before) = ("1970-01-12T13:51:40.000Z", "1970-01-12T13:00:00.000Z");
        let got = statuses_in(&[status("1", inside), status("0", before)], W).unwrap();
        assert_eq!(
            judge(&got, "hi https://x.test/", W),
            Found::Posted("1".into(), Some("https://m.test/@a/1".into()))
        );
        assert_eq!(
            statuses_in(&[status("0", before)], W).map(|p| judge(&p, "hi", W)),
            Some(Found::NotPosted)
        );
        assert!(statuses_in(&[], W).is_some());
        // A full page of newer statuses says nothing about the window; one that reaches past
        // its start does.
        let mut page = vec![status("9", "1970-01-13T00:00:00.000Z"); 40];
        assert!(statuses_in(&page, W).is_none());
        page.push(status("0", before));
        assert!(statuses_in(&page, W).is_some());
        assert!(statuses_in(&[json!({"id": "1"})], W).is_none());
    }

    #[test]
    fn judges_the_window() {
        let inside = "1970-01-12T13:51:40+0000";
        let before = "1970-01-12T13:00:00+0000";
        let empty = json!({"data": []});
        assert_eq!(judge(&empty, "hi", W), Found::NotPosted);
        // A post outside the window (the owner's copy, made later) is not this attempt.
        let later = json!({"data": [post("9", "hi", before)]});
        assert_eq!(judge(&later, "hi", W), Found::NotPosted);
        let same = json!({"data": [post("1", "hi  there\n", inside)]});
        assert_eq!(
            judge(&same, "hi there", W),
            Found::Posted("1".into(), Some("https://t/1".into()))
        );
        let other = json!({"data": [post("2", "something else", inside)]});
        assert_eq!(judge(&other, "hi there", W), Found::Unsure);
        assert_eq!(judge(&same, "", W), Found::Unsure);
        assert_eq!(judge(&json!({"error": {}}), "hi", W), Found::Unsure);
        let full = json!({"data": vec![post("3", "x", before); 50]});
        assert_eq!(judge(&full, "hi", W), Found::Unsure);
    }
}
