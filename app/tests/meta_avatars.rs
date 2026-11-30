//! The daily Meta picture refresh against a mock Graph API: an expired Facebook Page or
//! Instagram picture link is replaced by the one Meta gives now, and an account that needs a
//! reconnect or that Meta refuses keeps its link. Needs `DATABASE_URL` like the request tests.
use axum::{
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::json;
use serial_test::serial;
use socialreins_brain::{config::Config, connect, meta_avatars, state::AppState};
use uuid::Uuid;

async fn graph(uri: Uri) -> Response {
    let id = uri.path().rsplit('/').next().unwrap_or_default().to_owned();
    let q = uri.query().unwrap_or_default();
    match id.as_str() {
        i if i.starts_with("fb-") && q.contains("picture") => {
            Json(json!({"picture": {"data": {"url": format!("https://scontent.new/{i}.jpg")}}}))
                .into_response()
        }
        i if i.starts_with("ig-") && q.contains("profile_picture_url") => {
            Json(json!({"profile_picture_url": format!("https://cdninstagram.new/{i}.jpg")}))
                .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": "Invalid OAuth access token", "code": 190}})),
        )
            .into_response(),
    }
}

#[tokio::test]
#[serial]
async fn expired_meta_pictures_are_asked_for_again() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, Router::new().fallback(graph)).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.meta.graph_url = base;
    let db = connect(&config).await.expect("database reachable");
    let state = AppState::new(db.clone(), &config);
    let team = Uuid::now_v7();
    let code: String = team
        .as_u128()
        .to_string()
        .bytes()
        .rev()
        .take(6)
        .map(|d| (b'p' + d % 10) as char)
        .collect();
    db.execute_unprepared(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{team}', 't', '{code}')"
    ))
    .await
    .unwrap();
    let n = Uuid::now_v7().simple().to_string();
    // (external id, provider, meta)
    let rows = [
        (format!("fb-{n}"), "facebook", "{}"),
        (format!("ig-{n}"), "instagram", "{\"page_id\": \"p\"}"),
        (format!("fb-gone-{n}"), "facebook", "{\"reconnect\": true}"),
        (format!("refused-{n}"), "instagram", "{}"),
    ];
    for (ext, provider, meta) in &rows {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO social_accounts (id, team_id, provider, external_id, access_token, \
             avatar_url, meta, created_at) VALUES ($1, $2, $3, $4, $5, \
             'https://scontent.old/expired.jpg', $6::jsonb, now())",
            vec![
                Uuid::now_v7().into(),
                team.into(),
                (*provider).into(),
                ext.clone().into(),
                state.cipher.encrypt(b"page-token").into(),
                (*meta).into(),
            ],
        ))
        .await
        .unwrap();
    }
    meta_avatars::refresh(&state).await.unwrap();
    let r = db
        .query_all_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "SELECT external_id, avatar_url FROM social_accounts WHERE team_id = '{team}' \
                 ORDER BY external_id"
            ),
        ))
        .await
        .unwrap();
    let mut got: Vec<(String, String)> = r
        .iter()
        .map(|r| {
            (
                r.try_get("", "external_id").unwrap(),
                r.try_get("", "avatar_url").unwrap(),
            )
        })
        .collect();
    got.sort();
    let old = "https://scontent.old/expired.jpg".to_owned();
    let mut want = vec![
        (format!("fb-gone-{n}"), old.clone()),
        (
            format!("fb-{n}"),
            format!("https://scontent.new/fb-{n}.jpg"),
        ),
        (
            format!("ig-{n}"),
            format!("https://cdninstagram.new/ig-{n}.jpg"),
        ),
        (format!("refused-{n}"), old),
    ];
    want.sort();
    assert_eq!(got, want);
}
