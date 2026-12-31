//! Settles a Threads, Bluesky, Mastodon, Facebook or Instagram post whose outcome is unknown
//! ("may have posted": a deploy or crash cut it off, it timed out, or the call got no answer) by
//! looking at the account. Each lists the account's own posts by time (`posts`), so a post made
//! between the attempt's start (the post's planned time) and the moment it was called failed is
//! the attempt's, if any:
//! - one with the text that was sent (links tagged and shortened, `publish::sent_body`): it went out, so the target is published with its link;
//! - none at all: it did not go out, so the target fails as retryable (nothing is resent here);
//! - anything else (other posts, a post with no text, a full page, a failed call): left as it is
//!   for the owner, and looked at again next round.
//!
//! A thread (Threads, Bluesky) is looked up by the one post that is in doubt: its first, or the
//! part after those that are saved, which is a reply to the last one saved (`posts`). Found, it is
//! saved like any other and the parts after it, which were never sent, wait for Retry; not there,
//! Retry sends it and what follows. On Threads an account's replies need `threads_read_replies`,
//! so without it a part is left to the owner.
//!
//! A Facebook Reel and an Instagram trial reel may be up without being listed, so an empty list
//! says nothing about them (`may_be_unlisted`): they are only ever found, never called unsent.
//!
//! A post left as it is is looked at every round for `WITHIN_DAYS`, a few cheap calls per account.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};
use chrono::{DateTime, FixedOffset};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    models::{Post, SocialAccount},
    state::AppState,
};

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

/// What a thread fails with once it is known that its part `n` of `total` is not up. As
/// `not_posted`, Retry is offered, and goes on from that part.
pub fn part_not_posted(network: &str, n: usize, total: usize) -> String {
    format!(
        "Thread post {n} of {total} did not go out: publishing stopped midway, and SocialReins \
         checked {network}. The posts before it are up."
    )
}

/// The change that makes a found target published: a first comment never went out, and says so.
const PUBLISHED: &str = "status = 'published', error = NULL, \
    comment_status = CASE WHEN EXISTS (SELECT 1 FROM posts WHERE \
      id = post_targets.post_id AND first_comment IS NOT NULL) THEN 'failed' END, \
    comment_error = CASE WHEN EXISTS (SELECT 1 FROM posts WHERE \
      id = post_targets.post_id AND first_comment IS NOT NULL) \
      THEN 'Not posted: publishing stopped before the first comment went out.' END";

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
/// sure back to the start of the window. With `parent`, only its replies to that post, for a part
/// of a thread; without, only posts that answer nothing where the list tells them apart.
async fn posts(
    app: &AppState,
    acc: &SocialAccount,
    window: (i64, i64),
    parent: Option<&str>,
) -> Option<Value> {
    let token = inbox::secret(app, acc)?;
    let failed =
        |e: String| tracing::warn!(error = %e, account = %acc.id, "unknown outcome check failed");
    let at = |unix: i64| DateTime::from_timestamp(unix, 0).map(|t| t.to_rfc3339());
    match (acc.provider.as_str(), parent) {
        ("threads", Some(parent)) => {
            let threads = &app.connectors.threads;
            let own = threads
                .replies_between(&acc.external_id, &token, window)
                .await;
            replies_to(&own.map_err(|e| failed(format!("{e:?}"))).ok()?, parent)
        }
        ("threads", None) => app
            .connectors
            .threads
            .posts_between(&acc.external_id, &token, window)
            .await
            .map_err(|e| failed(format!("{e:?}")))
            .ok(),
        ("bluesky", _) => {
            let creds = publish::creds(acc, &token);
            let own = app.connectors.bluesky.posts_since(&creds, window.0).await;
            let own = own.map_err(|e| failed(format!("{e:?}"))).ok()??;
            let data: Vec<Value> = own
                .iter()
                .filter(|p| p.at <= window.1 && p.parent.as_deref() == parent)
                .map(|p| {
                    json!({"id": p.uri, "cid": p.cid, "text": p.text, "timestamp": at(p.at),
                        "permalink": bluesky::post_url(&p.uri)})
                })
                .collect();
            Some(json!({ "data": data }))
        }
        ("mastodon", None) => {
            let (host, me) = mastodon_inbox::place(acc)?;
            let own = app.connectors.mastodon.statuses(host, &token, me).await;
            let own = own.map_err(|e| failed(format!("{e:?}"))).ok()?;
            statuses_in(&own, window)
        }
        ("facebook", None) => {
            let (since, until) = (window.0.to_string(), window.1.to_string());
            let q = [
                ("fields", "id,message,created_time,permalink_url,from{id}"),
                ("since", since.as_str()),
                ("until", until.as_str()),
                ("limit", "50"),
            ];
            let path = format!("{}/feed", acc.external_id);
            let got = app.connectors.meta.history(&token, &path, &q).await;
            page_posts(
                &got.map_err(|e| failed(format!("{e:?}"))).ok()?,
                &acc.external_id,
            )
        }
        ("instagram", None) => {
            let (since, until) = (window.0.to_string(), window.1.to_string());
            let q = [
                ("fields", "id,caption,timestamp,permalink"),
                ("since", since.as_str()),
                ("until", until.as_str()),
                ("limit", "50"),
            ];
            let path = format!("{}/media", acc.external_id);
            let got = app.connectors.meta.history(&token, &path, &q).await;
            instagram_media(&got.map_err(|e| failed(format!("{e:?}"))).ok()?)
        }
        _ => None,
    }
}

/// Of the account's replies on Threads, those to `parent`; `None` when the page is full (it may
/// not reach back to the window) or a reply does not say what it answers.
fn replies_to(got: &Value, parent: &str) -> Option<Value> {
    let list = got["data"].as_array().filter(|l| l.len() < 50)?;
    let mut data = Vec::new();
    for r in list {
        if r["replied_to"]["id"].as_str()? == parent {
            data.push(r.clone());
        }
    }
    Some(json!({ "data": data }))
}

/// A link the network gave, when it is one to show.
fn https(v: &Value) -> Option<&str> {
    v.as_str().filter(|u| u.starts_with("https://"))
}

/// A Page's feed as `posts` gives it, without what visitors wrote there; `None` when the page of
/// posts is full (it may not reach back to the window) or a post has no time.
fn page_posts(got: &Value, page: &str) -> Option<Value> {
    let list = got["data"].as_array().filter(|l| l.len() < 50)?;
    let mut data = Vec::new();
    for p in list {
        time(&p["created_time"])?;
        if p["from"]["id"].as_str().is_some_and(|from| from != page) {
            continue;
        }
        data.push(
            json!({"id": p["id"], "text": p["message"], "timestamp": p["created_time"],
            "permalink": https(&p["permalink_url"])}),
        );
    }
    Some(json!({ "data": data }))
}

/// Instagram's media as `posts` gives them; `None` as for `page_posts`.
fn instagram_media(got: &Value) -> Option<Value> {
    let list = got["data"].as_array().filter(|l| l.len() < 50)?;
    let mut data = Vec::new();
    for m in list {
        time(&m["timestamp"])?;
        data.push(
            json!({"id": m["id"], "text": m["caption"], "timestamp": m["timestamp"],
            "permalink": https(&m["permalink"])}),
        );
    }
    Some(json!({ "data": data }))
}

/// Whether the network may hold this post without listing it: Meta lists a Page's Reels apart
/// from its feed, and does not say whether a trial reel is listed. One file that is not plainly
/// an image counts as a video.
fn may_be_unlisted(provider: &str, media: &Value, instagram: Option<&Value>) -> bool {
    match provider {
        "facebook" => match media.as_array().map(Vec::as_slice) {
            Some([one]) => {
                let url = one.as_str().unwrap_or_default().to_ascii_lowercase();
                let path = url.split(['?', '#']).next().unwrap_or_default();
                ![".jpg", ".jpeg", ".png", ".gif"]
                    .iter()
                    .any(|e| path.ends_with(e))
            }
            _ => false,
        },
        "instagram" => instagram.is_some_and(|i| !i["trial_reel"].is_null()),
        _ => false,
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
            "SELECT t.id, t.post_id, t.social_account_id, t.error, t.remote_id, t.parts, \
             p.media, p.instagram, \
             extract(epoch FROM COALESCE(p.scheduled_at, p.created_at))::bigint AS since, \
             extract(epoch FROM t.updated_at)::bigint AS until \
             FROM post_targets t JOIN posts p ON p.id = t.post_id \
             WHERE p.platform IN ('threads', 'bluesky', 'mastodon', 'facebook', 'instagram') \
             AND t.status = 'failed' AND ((t.remote_id IS NULL AND t.parts = '[]'::jsonb) \
               OR (t.remote_id IS NOT NULL \
                 AND jsonb_array_length(t.parts) < jsonb_array_length(p.thread))) \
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
        let error: String = row.try_get("", "error")?;
        let media: Value = row.try_get("", "media")?;
        let instagram: Option<Value> = row.try_get("", "instagram")?;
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
        let Some(sent) = Post::find(post).await.map_err(crate::models::db_err)? else {
            continue;
        };
        // The post in doubt: the first (`parent` is none), or the part after those saved.
        let root: Option<String> = row.try_get("", "remote_id")?;
        let parts: Value = row.try_get("", "parts")?;
        let parts = parts.as_array().cloned().unwrap_or_default();
        let thread = sent.thread.as_array().cloned().unwrap_or_default();
        let parent = match (&root, parts.last()) {
            (Some(_), Some(last)) => match last["remote_id"].as_str() {
                Some(id) => Some(id.to_owned()),
                None => continue,
            },
            _ => root.clone(),
        };
        // A post that is only a mention has no words to know it by: any empty post would do.
        let mentions = !socialreins_core::post::mentions(&sent.body).is_empty();
        let bare = socialreins_core::post::without_mentions(&sent.body)
            .trim()
            .is_empty();
        if parent.is_none() && mentions && bare && media.as_array().is_none_or(Vec::is_empty) {
            continue;
        }
        // On Facebook a mention may have added a link that `sent_body` cannot know.
        if parent.is_none() && mentions && acc.provider == "facebook" {
            continue;
        }
        let body = match &parent {
            None => publish::sent_body(app, &sent).await?,
            Some(_) => {
                let text = thread.get(parts.len()).and_then(|p| p["body"].as_str());
                publish::sent_text(app, &sent, text.unwrap_or_default()).await?
            }
        };
        let network = match acc.provider.as_str() {
            "bluesky" => "Bluesky",
            "mastodon" => "Mastodon",
            "facebook" => "Facebook",
            "instagram" => "Instagram",
            _ => "Threads",
        };
        let Some(posts) = posts(app, &acc, window, parent.as_deref()).await else {
            continue;
        };
        let changed = match judge(&posts, &body, window) {
            Found::Posted(remote, url) => {
                let made = posts["data"]
                    .as_array()
                    .and_then(|l| l.iter().find(|p| p["id"] == remote.as_str()));
                let at = made.and_then(|p| time(&p["timestamp"]));
                let cid = made.and_then(|p| p["cid"].as_str()).map(str::to_owned);
                // How many parts are up with this one, and what the next one fails with.
                let done = parts.len() + usize::from(parent.is_some());
                let next =
                    (done < thread.len()).then(|| part_not_posted(network, done + 1, thread.len()));
                let state = if next.is_some() {
                    "error = $3"
                } else {
                    PUBLISHED
                };
                let (what, mut values) = if parent.is_none() {
                    let set = "remote_id = $4, remote_url = $5, \
                        remote_cid = COALESCE($6, remote_cid), published_at = COALESCE($7, now())";
                    (set, vec![remote.into(), url.into(), cid.into(), at.into()])
                } else {
                    // As `publish::part_saved` keeps one.
                    let part = json!([{"remote_id": remote, "cid": cid.unwrap_or_default(),
                        "remote_url": url,
                        "published_at": at.unwrap_or_else(|| chrono::Utc::now().fixed_offset())}]);
                    ("parts = parts || $4", vec![part.into()])
                };
                let mut all = vec![id.into(), error.into(), next.clone().into()];
                all.append(&mut values);
                // $3 is named even when nothing is left to say: every value needs its place.
                let q = format!(
                    "UPDATE post_targets SET {state}, {what}, updated_at = now() \
                     WHERE id = $1 AND status = 'failed' AND error = $2 \
                     AND ($3::text IS NULL OR $3 <> '') \
                     AND (remote_id IS NOT NULL) = {} AND jsonb_array_length(parts) = {}",
                    parent.is_some(),
                    parts.len()
                );
                let n = update(app, &q, all).await?;
                if n {
                    up += 1;
                    let found = format!("Found on {network}");
                    let (event, note) = match &next {
                        Some(why) => ("failed", why),
                        None => ("published", &found),
                    };
                    post_events::note_target(&app.db, id, event, Some(note)).await;
                }
                n
            }
            Found::NotPosted if may_be_unlisted(&acc.provider, &media, instagram.as_ref()) => false,
            Found::NotPosted => {
                let why = match parent {
                    None => not_posted(network),
                    Some(_) => part_not_posted(network, parts.len() + 1, thread.len()),
                };
                let n = update(
                    app,
                    "UPDATE post_targets SET error = $3, updated_at = now() \
                     WHERE id = $1 AND status = 'failed' AND error = $2 \
                     AND (remote_id IS NOT NULL) = $4 AND jsonb_array_length(parts) = $5",
                    vec![
                        id.into(),
                        error.into(),
                        why.clone().into(),
                        parent.is_some().into(),
                        (parts.len() as i32).into(),
                    ],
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
    fn a_page_lists_its_own_posts_and_a_full_page_says_nothing() {
        let at = "1970-01-12T13:51:40+0000";
        let by = |id: &str, from: &str| {
            json!({"id": id, "message": "hi", "created_time": at, "from": {"id": from},
                "permalink_url": format!("https://f.test/{id}")})
        };
        // A visitor wrote the same words on the Page: not the Page's post.
        let got = page_posts(&json!({"data": [by("1_2", "7")]}), "1").unwrap();
        assert_eq!(judge(&got, "hi", W), Found::NotPosted);
        let got = page_posts(&json!({"data": [by("1_2", "7"), by("1_3", "1")]}), "1").unwrap();
        let up = Found::Posted("1_3".into(), Some("https://f.test/1_3".into()));
        assert_eq!(judge(&got, "hi", W), up);
        // Fifty visitors' posts are a full page, though none counts.
        assert!(page_posts(&json!({"data": vec![by("1_2", "7"); 50]}), "1").is_none());
        assert!(page_posts(&json!({"data": [{"id": "1_2"}]}), "1").is_none());
        assert!(page_posts(&json!({"error": {}}), "1").is_none());
        assert!(instagram_media(&json!({"data": [{"id": "2"}]})).is_none());
        assert!(instagram_media(&json!({"error": {}})).is_none());
    }

    #[test]
    fn a_part_is_looked_for_among_the_replies_to_the_post_before_it() {
        let at = "1970-01-12T13:51:40+0000";
        let reply = |id: &str, to: &str| json!({"id": id, "text": "two", "timestamp": at, "replied_to": {"id": to}});
        // The same words under another post are not the part.
        let got = replies_to(&json!({"data": [reply("5", "3"), reply("6", "4")]}), "4").unwrap();
        assert_eq!(judge(&got, "two", W), Found::Posted("6".into(), None));
        let got = replies_to(&json!({"data": [reply("5", "3")]}), "4").unwrap();
        assert_eq!(judge(&got, "two", W), Found::NotPosted);
        // What it answers is not told, or the page is full: nothing is known.
        let mut unsaid = reply("5", "3");
        unsaid["replied_to"] = Value::Null;
        assert!(replies_to(&json!({"data": [unsaid]}), "4").is_none());
        assert!(replies_to(&json!({"data": vec![reply("5", "3"); 50]}), "4").is_none());
        assert!(replies_to(&json!({"error": {}}), "4").is_none());
        let why = part_not_posted("Threads", 2, 3);
        assert!(!publish::outcome_unknown(Some(&why)) && !publish::retry_safe(&why));
    }

    #[test]
    fn reels_that_may_not_be_listed_are_never_called_unsent() {
        let one = |url: &str| json!([url]);
        for (url, unlisted) in [
            ("https://a.test/x.JPG?v=1", false),
            ("https://a.test/x.png", false),
            ("https://a.test/x.mp4", true),
            ("https://a.test/x", true),
            ("https://a.test/x?f=.jpg", true),
        ] {
            assert_eq!(
                may_be_unlisted("facebook", &one(url), None),
                unlisted,
                "{url}"
            );
        }
        assert!(!may_be_unlisted("facebook", &json!([]), None));
        let (video, trial) = (one("https://a.test/x.mp4"), json!({"trial_reel": "MANUAL"}));
        assert!(!may_be_unlisted("instagram", &video, None));
        assert!(may_be_unlisted("instagram", &video, Some(&trial)));
        assert!(!may_be_unlisted("threads", &video, None));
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
