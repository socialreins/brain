//! Keeps Facebook Page and Instagram pictures loading. Meta hands out signed CDN links that
//! expire after some days (then 403), so the link saved at connect time breaks. Once a day
//! (`scheduler`, the tokens job, which also runs at start) each account's picture is asked for
//! again with its Page token and saved when it changed. People who sent a DM in the last
//! `AUTHOR_DAYS` are asked for again too (Messenger and Instagram `profile_pic`, which "will
//! expire in a few days"), newest first, at most `AUTHORS` a run, onto their items and contact.
//! An account or person Meta refuses is left as it is; the web shows the initial when a picture
//! does not load. People who commented on a Page are not refreshed here: brain keeps its own
//! copy of their photo, which does not expire (`pictures::avatars`).
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};

use crate::{models::SocialAccount, services::inbox, state::AppState};

/// Most accounts looked at in one run.
const BATCH: u64 = 1000;
/// Most DM authors asked about in one run, newest first.
const AUTHORS: i64 = 500;
/// DM authors who wrote within this many days keep a picture that loads.
const AUTHOR_DAYS: i64 = 30;

/// The picture link in a Graph answer for `provider`.
pub fn picture(provider: &str, v: &serde_json::Value) -> Option<String> {
    let url = match provider {
        "facebook" => &v["picture"]["data"]["url"],
        _ => &v["profile_picture_url"],
    };
    url.as_str()
        .filter(|u| u.starts_with("https://"))
        .map(Into::into)
}

/// Accounts and DM authors whose picture changed.
pub async fn refresh(app: &AppState) -> Result<u64, DbErr> {
    app.within(refresh_in_scope(app)).await
}

async fn refresh_in_scope(app: &AppState) -> Result<u64, DbErr> {
    let accounts = SocialAccount::query()
        .filter(SocialAccount::provider.is_in(["facebook", "instagram"]))
        .limit(BATCH)
        .get()
        .await
        .map_err(crate::models::db_err)?;
    let mut changed = 0;
    let mut live = Vec::new();
    for a in accounts {
        if a.meta.get("reconnect") == Some(&serde_json::Value::Bool(true)) {
            continue;
        }
        let Some(token) = inbox::secret(app, &a) else {
            continue;
        };
        live.push((a.clone(), token.clone()));
        let fields = match a.provider.as_str() {
            "facebook" => "picture{url}",
            _ => "profile_picture_url",
        };
        let Ok(v) = app
            .connectors
            .meta
            .counts(&token, &a.external_id, fields)
            .await
        else {
            continue;
        };
        let Some(url) = picture(&a.provider, &v) else {
            continue;
        };
        if a.avatar_url.as_deref() == Some(url.as_str()) {
            continue;
        }
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE social_accounts SET avatar_url = $2 WHERE id = $1",
            vec![a.id.into(), url.into()],
        );
        changed += app.db.execute_raw(stmt).await?.rows_affected();
    }
    Ok(changed + authors(app, &live).await?)
}

/// DM authors whose picture changed: each person's newest DM per account, newest first.
async fn authors(app: &AppState, live: &[(SocialAccount, String)]) -> Result<u64, DbErr> {
    if live.is_empty() {
        return Ok(0);
    }
    let ids: Vec<uuid::Uuid> = live.iter().map(|(a, _)| a.id).collect();
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT social_account_id, author_id FROM (SELECT DISTINCT ON (social_account_id, \
         author_id) social_account_id, author_id, received_at FROM inbox_items \
         WHERE kind = 'dm' AND social_account_id = ANY($1) \
         AND received_at > now() - make_interval(days => $2) \
         ORDER BY social_account_id, author_id, received_at DESC) d \
         ORDER BY received_at DESC LIMIT $3",
        vec![ids.into(), (AUTHOR_DAYS as i32).into(), AUTHORS.into()],
    );
    let mut changed = 0;
    for r in app.db.query_all_raw(stmt).await? {
        let account: uuid::Uuid = r.try_get("", "social_account_id")?;
        let author: String = r.try_get("", "author_id")?;
        let Some((a, token)) = live.iter().find(|(a, _)| a.id == account) else {
            continue;
        };
        let instagram = a.provider == "instagram";
        let Some(url) = app
            .connectors
            .meta
            .profile(instagram, token, &author)
            .await
            .and_then(|p| p.avatar)
            .filter(|u| u.starts_with("https://"))
        else {
            continue;
        };
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "WITH c AS (UPDATE contacts SET avatar_url = $3 WHERE id IN (SELECT contact_id \
             FROM inbox_items WHERE social_account_id = $1 AND author_id = $2 AND kind = 'dm') \
             AND avatar_url IS DISTINCT FROM $3) UPDATE inbox_items SET author_avatar = $3 \
             WHERE social_account_id = $1 AND author_id = $2 AND kind = 'dm' \
             AND author_avatar IS DISTINCT FROM $3",
            vec![account.into(), author.into(), url.into()],
        );
        if app.db.execute_raw(stmt).await?.rows_affected() > 0 {
            changed += 1;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn reads_the_picture_link() {
        let fb = json!({"picture": {"data": {"url": "https://scontent.x/p.jpg"}}});
        assert_eq!(
            super::picture("facebook", &fb).as_deref(),
            Some("https://scontent.x/p.jpg")
        );
        let ig = json!({"profile_picture_url": "https://cdninstagram.x/p.jpg"});
        assert_eq!(
            super::picture("instagram", &ig).as_deref(),
            Some("https://cdninstagram.x/p.jpg")
        );
        assert_eq!(
            super::picture("instagram", &json!({"profile_picture_url": "http://x"})),
            None
        );
        assert_eq!(super::picture("facebook", &json!({})), None);
    }
}
