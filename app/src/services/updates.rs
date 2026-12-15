//! The look for a newer release, switched on by an admin (`monitoring.update_check`, off by
//! default). Once a day brain makes one plain `GET` to GitHub's "latest release" address and keeps
//! the tag it names, so the admin overview can say when a newer release is out. Nothing about the
//! install goes in the request (no id, no version, no address of its own): only a fixed user agent,
//! which GitHub requires. While the switch is off nothing is requested at all.
use chrono::{DateTime, Duration, Utc};

use crate::database::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use crate::state::AppState;

/// The one address asked, once a day.
pub const URL: &str = "https://api.github.com/repos/socialreins/socialreins/releases/latest";

/// The newest release tag and when it was read, kept in `app_settings` so every replica shares the
/// day's one request.
const KEY: &str = "updates.latest";
/// When the address was last asked, answered or not: a failed answer is not asked for again
/// before the day is out either.
const ATTEMPT_KEY: &str = "updates.attempt";
const EVERY: Duration = Duration::hours(24);
const WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub struct Latest {
    pub tag: String,
    pub checked_at: DateTime<Utc>,
}

/// A release tag as `v0.4.1` or `0.4.1`, with an optional suffix such as `-rc.1`, short enough to
/// show and store.
pub fn valid_tag(tag: &str) -> bool {
    let core = tag.strip_prefix('v').unwrap_or(tag);
    let (nums, suffix) = core
        .split_once('-')
        .map_or((core, None), |(n, s)| (n, Some(s)));
    let parts: Vec<&str> = nums.split('.').collect();
    tag.len() <= 40
        && parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
        && suffix.is_none_or(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
}

/// The tag a "latest release" answer names, `None` for anything else.
pub fn tag_of(body: &serde_json::Value) -> Option<String> {
    let tag = body.get("tag_name")?.as_str()?;
    valid_tag(tag).then(|| tag.to_owned())
}

fn triple(tag: &str) -> Option<(u64, u64, u64)> {
    if !valid_tag(tag) {
        return None;
    }
    let core = tag.strip_prefix('v').unwrap_or(tag);
    let nums = core.split('-').next()?;
    let mut it = nums.split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

/// Whether `latest` is a newer release than `running`. A build that is not a release (`dev`) or a
/// tag that is not a version never counts as behind.
pub fn is_newer(running: &str, latest: &str) -> bool {
    match (triple(running), triple(latest)) {
        (Some(a), Some(b)) => b > a,
        _ => false,
    }
}

/// Whether a day has passed since the last read (or there is none).
pub fn due(last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    last.is_none_or(|t| now - t >= EVERY || t > now + Duration::hours(1))
}

pub async fn stored(db: &impl ConnectionTrait) -> Result<Option<Latest>, DbErr> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT value FROM app_settings WHERE key = $1",
            [KEY.into()],
        ))
        .await?;
    let value: Option<String> = match row {
        Some(r) => r.try_get("", "value")?,
        None => None,
    };
    Ok(value.and_then(|v| {
        let (tag, at) = v.split_once('|')?;
        valid_tag(tag).then_some(())?;
        Some(Latest {
            tag: tag.to_owned(),
            checked_at: DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc),
        })
    }))
}

async fn put(db: &DatabaseConnection, key: &str, value: String) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO app_settings (key, value, sealed) VALUES ($1, $2, NULL) \
         ON CONFLICT (key) DO UPDATE SET value = $2, sealed = NULL, updated_at = now()",
        [key.into(), value.into()],
    ))
    .await?;
    Ok(())
}

async fn store(db: &DatabaseConnection, tag: &str, now: DateTime<Utc>) -> Result<(), DbErr> {
    put(db, KEY, format!("{tag}|{}", now.to_rfc3339())).await
}

/// When the address was last asked, `None` when never.
async fn attempted(db: &DatabaseConnection) -> Result<Option<DateTime<Utc>>, DbErr> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT value FROM app_settings WHERE key = $1",
            [ATTEMPT_KEY.into()],
        ))
        .await?;
    let value: Option<String> = match row {
        Some(r) => r.try_get("", "value")?,
        None => None,
    };
    Ok(value
        .and_then(|v| DateTime::parse_from_rfc3339(&v).ok())
        .map(|t| t.with_timezone(&Utc)))
}

/// One round: asks GitHub only when the switch is on and the last request is a day old. Returns
/// whether a request was made.
pub async fn check(app: &AppState) -> Result<bool, String> {
    if !app.settings.update_check_on() {
        return Ok(false);
    }
    let now = Utc::now();
    if !due(attempted(&app.db).await.map_err(|e| e.to_string())?, now) {
        return Ok(false);
    }
    // Written before the request: a day's one request, whether or not GitHub answers well.
    put(&app.db, ATTEMPT_KEY, now.to_rfc3339())
        .await
        .map_err(|e| e.to_string())?;
    let http = reqwest::Client::builder()
        .timeout(WAIT)
        .user_agent("socialreins-update-check")
        .build()
        .map_err(|e| e.to_string())?;
    let res = http
        .get(&app.site.update_url)
        .header("accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("the release address answered {}", res.status()));
    }
    let body: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;
    let tag = tag_of(&body).ok_or("the answer named no release tag")?;
    store(&app.db, &tag, now).await.map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_release_tag_is_three_numbers_with_an_optional_suffix() {
        for ok in ["v0.4.1", "0.4.1", "v10.20.30", "v1.0.0-rc.1"] {
            assert!(valid_tag(ok), "{ok}");
        }
        for bad in [
            "",
            "v1",
            "v1.2",
            "v1.2.3.4",
            "latest",
            "v1.x.3",
            "v1.2.3-",
            "v1.2.3 ",
            "v1.2.3\n",
            &format!("v1.2.{}", "9".repeat(40)),
        ] {
            assert!(!valid_tag(bad), "{bad:?}");
        }
    }

    #[test]
    fn only_a_valid_tag_in_the_answer_counts() {
        assert_eq!(
            tag_of(&json!({"tag_name": "v0.4.2"})).as_deref(),
            Some("v0.4.2")
        );
        assert_eq!(tag_of(&json!({"tag_name": "<script>"})), None);
        assert_eq!(tag_of(&json!({"name": "v0.4.2"})), None);
        assert_eq!(tag_of(&json!({"tag_name": 5})), None);
    }

    #[test]
    fn a_newer_release_is_found_by_its_numbers_not_its_text() {
        assert!(is_newer("v0.4.1", "v0.4.2"));
        assert!(is_newer("v0.4.9", "v0.5.0"));
        assert!(is_newer("v0.9.0", "v0.10.0"));
        assert!(is_newer("0.4.1", "v1.0.0"));
        assert!(!is_newer("v0.4.2", "v0.4.2"));
        assert!(!is_newer("v0.4.3", "v0.4.2"));
        assert!(
            !is_newer("dev", "v9.9.9"),
            "a build that is not a release is never behind"
        );
        assert!(!is_newer("v0.4.1", "garbage"));
    }

    #[test]
    fn a_read_is_due_after_a_day_and_never_sooner() {
        let now = Utc::now();
        assert!(due(None, now));
        assert!(!due(Some(now - Duration::hours(23)), now));
        assert!(due(Some(now - Duration::hours(24)), now));
        assert!(!due(Some(now), now));
        // A clock set back far enough to put the last read well ahead of now does not stop it for good.
        assert!(due(Some(now + Duration::days(3)), now));
    }

    #[test]
    fn the_address_asked_is_the_projects_one_release_page_and_nothing_else() {
        assert_eq!(
            URL,
            "https://api.github.com/repos/socialreins/socialreins/releases/latest"
        );
        assert!(
            !URL.contains('?'),
            "no query: nothing about the install goes in it"
        );
    }
}
