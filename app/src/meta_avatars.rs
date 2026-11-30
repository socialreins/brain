//! Keeps Facebook Page and Instagram pictures loading. Meta hands out signed CDN links that
//! expire after some days (then 403), so the link saved at connect time breaks. Once a day
//! (`scheduler`, the tokens job, which also runs at start) each account's picture is asked for
//! again with its Page token and saved when it changed. An account Meta refuses is left as it
//! is; the web shows the initial when a picture does not load.
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter, Statement,
};

use crate::{inbox, models::social_accounts, state::AppState};

/// Most accounts looked at in one run.
const BATCH: u64 = 1000;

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

/// Accounts whose picture changed.
pub async fn refresh(app: &AppState) -> Result<u64, DbErr> {
    use sea_orm::QuerySelect;
    let accounts = social_accounts::Entity::find()
        .filter(social_accounts::Column::Provider.is_in(["facebook", "instagram"]))
        .limit(BATCH)
        .all(&app.db)
        .await?;
    let mut changed = 0;
    for a in accounts {
        if a.meta.get("reconnect") == Some(&serde_json::Value::Bool(true)) {
            continue;
        }
        let Some(token) = inbox::secret(app, &a) else {
            continue;
        };
        let fields = match a.provider.as_str() {
            "facebook" => "picture{url}",
            _ => "profile_picture_url",
        };
        let Ok(v) = app.meta.counts(&token, &a.external_id, fields).await else {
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
