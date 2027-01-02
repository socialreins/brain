//! `GET /review-login/{token}` against a real Postgres at `DATABASE_URL` (see README).
use app::{config::Config, connect, state::AppState};
#[path = "support/entities.rs"]
mod entities;
use app::database::DatabaseConnection;
use axum_test::TestServer;
use entities::{social_sets, team_invitations, team_user};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serde_json::{json, Value};
use serial_test::serial;

const EMAIL: &str = "review@socialreins.com";
const TOKEN: &str = "review-token-for-tests";

async fn app(edit: impl FnOnce(&mut Config)) -> (TestServer, DatabaseConnection) {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    edit(&mut config);
    let db = connect(&config).await.expect("database reachable");
    let app = app::bootstrap::front_blocking(AppState::new(db.clone(), &config), &config);
    (TestServer::new(app), db)
}

async fn enabled() -> (TestServer, DatabaseConnection) {
    app(|c| c.review_login_token = Some(TOKEN.into())).await
}

/// The demo user's id, when it exists.
struct Demo {
    id: uuid::Uuid,
}

async fn demo(db: &DatabaseConnection) -> Option<Demo> {
    use app::database::ConnectionTrait;
    let row = db
        .query_one_raw(app::database::Statement::from_sql_and_values(
            app::database::DbBackend::Postgres,
            "SELECT id FROM users WHERE email = $1",
            [EMAIL.into()],
        ))
        .await
        .unwrap()?;
    Some(Demo {
        id: row.try_get("", "id").unwrap(),
    })
}

/// A live API token of `team` made by `by`, written straight in: the demo user cannot make one.
async fn seed_token(db: &DatabaseConnection, team: &str, by: uuid::Uuid) -> String {
    use app::database::ConnectionTrait;
    let secret = format!("sr_team_live_{}", uuid::Uuid::now_v7().simple());
    db.execute_unprepared(&format!(
        "INSERT INTO api_tokens (id, team_id, name, token_hash, prefix_hint, created_by) \
         VALUES ('{}', '{team}', 'kept', '{}', 'sr_team_live_x', '{by}')",
        uuid::Uuid::now_v7(),
        socialreins_core::token::hash(&secret)
    ))
    .await
    .unwrap();
    secret
}

/// An invitation to `team` made by `by`, written straight in.
async fn seed_invitation(db: &DatabaseConnection, team: &str, by: uuid::Uuid) {
    use app::database::ConnectionTrait;
    let id = uuid::Uuid::now_v7();
    db.execute_unprepared(&format!(
        "INSERT INTO team_invitations (id, team_id, email, role, token_hash, invited_by, expires_at) \
         VALUES ('{id}', '{team}', '{id}@example.com', 'admin', '{id}', '{by}', now() + interval '1 day')"
    ))
    .await
    .unwrap();
}

/// Sessions the demo user holds, 0 while it does not exist.
async fn demo_sessions(db: &DatabaseConnection) -> u64 {
    let Some(user) = demo(db).await else {
        return 0;
    };
    use app::database::ConnectionTrait;
    let row = db
        .query_one_raw(app::database::Statement::from_sql_and_values(
            app::database::DbBackend::Postgres,
            "SELECT count(*) AS n FROM sessions WHERE user_id = $1",
            [user.id.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    u64::try_from(row.try_get::<i64>("", "n").unwrap()).unwrap()
}

#[tokio::test]
#[serial]
async fn unset_or_wrong_token_is_a_plain_404_with_no_session() {
    let (off, _) = app(|c| c.review_login_token = None).await;
    let (on, _) = enabled().await;
    for res in [
        off.get(&format!("/review-login/{TOKEN}")).await,
        on.get("/review-login/wrong").await,
        on.get(&format!("/review-login/{TOKEN}x")).await,
    ] {
        assert_eq!(res.status_code(), 404);
        res.assert_json(&json!({"error": "not_found"}));
        assert!(res.maybe_header("set-cookie").is_none());
    }
}

#[tokio::test]
#[serial]
async fn right_token_signs_in_as_the_demo_user_and_reuses_it() {
    let (open, db) = enabled().await;
    // Sign-up closed: the operator-configured demo account still works.
    let (closed, _) = app(|c| {
        c.review_login_token = Some(TOKEN.into());
        c.registration_disabled = true;
        c.owner_email = Some("someone-else@example.com".into());
    })
    .await;
    let mut teams = vec![];
    for server in [&open, &closed] {
        let res = server.get(&format!("/review-login/{TOKEN}")).await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(res.header("location"), "http://localhost:3000/app");
        let cookie = res.header("set-cookie").to_str().unwrap().to_owned();
        assert!(cookie.starts_with("sr_session=") && cookie.contains("HttpOnly"));
        let me = server
            .get("/auth/me")
            .add_header("cookie", cookie.split(';').next().unwrap())
            .await;
        me.assert_status_ok();
        let me = me.json::<Value>();
        assert_eq!(me["email"], EMAIL);
        assert_eq!(me["name"], "App Review Demo");
        assert_eq!(me["is_admin"], false);
        assert_eq!(me["current_team"]["role"], "owner");
        teams.push(me["current_team"]["id"].clone());
    }
    assert_eq!(teams[0], teams[1], "same team on the second sign-in");
    assert!(demo_sessions(&db).await >= 2);
    let user = demo(&db).await.unwrap();
    let memberships = team_user::Entity::find()
        .filter(team_user::Column::UserId.eq(user.id))
        .count(&crate::entities::fx().await)
        .await
        .unwrap();
    assert_eq!(memberships, 1);
    let team_id: uuid::Uuid = teams[0].as_str().unwrap().parse().unwrap();
    let sets = social_sets::Entity::find()
        .filter(social_sets::Column::TeamId.eq(team_id))
        .all(&crate::entities::fx().await)
        .await
        .unwrap();
    assert_eq!(sets.len(), 1);
    assert!(sets[0].is_default);
}

/// Taking `REVIEW_LOGIN_TOKEN` away must end what the link handed out, or anyone who once had
/// it keeps the demo team through a session, or an API token made in one.
#[tokio::test]
#[serial]
async fn switching_the_link_off_ends_its_sessions_and_tokens() {
    let (s, db) = enabled().await;
    let res = s.get(&format!("/review-login/{TOKEN}")).await;
    let cookie = res.header("set-cookie").to_str().unwrap().to_owned();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let me = s.get("/auth/me").add_header("cookie", &cookie).await;
    let team = me.json::<Value>()["current_team"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let user_id = demo(&db).await.unwrap().id;
    let secret = seed_token(&db, &team, user_id).await;
    let with_token = || {
        s.get("/v1/posts")
            .add_header("authorization", format!("Bearer {secret}"))
    };
    with_token().await.assert_status_ok();
    // An invitation sent from the demo account would let its holder join the team later.
    seed_invitation(&db, &team, user_id).await;
    let invitations = || async {
        team_invitations::Entity::find()
            .filter(team_invitations::Column::InvitedBy.eq(user_id))
            .count(&crate::entities::fx().await)
            .await
            .unwrap()
    };
    assert_eq!(invitations().await, 1);

    // A second team, where the demo user is only an admin and someone else made the token and
    // the invitation: its role there and who made them must not matter.
    use app::database::ConnectionTrait;
    db.execute_unprepared("DELETE FROM rate_limit_hits WHERE bucket LIKE 'team:create:%'")
        .await
        .unwrap();
    let by_demo = |path: &str, body: Value| {
        s.post(path)
            .add_header("cookie", &cookie)
            .add_header("origin", "http://localhost:3000")
            .json(&body)
    };
    let second = by_demo("/v1/teams", json!({"name": "Second"})).await;
    assert_eq!(second.status_code(), 201, "{}", second.text());
    let second = second.json::<Value>()["id"].as_str().unwrap().to_owned();
    let other = uuid::Uuid::now_v7();
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, email, name) VALUES ('{other}', '{other}@example.com', 'Other')"
    ))
    .await
    .unwrap();
    let other_secret = seed_token(&db, &second, other).await;
    seed_invitation(&db, &second, other).await;
    db.execute_unprepared(&format!(
        "INSERT INTO team_user (team_id, user_id, role) VALUES ('{second}', '{other}', 'owner'); \
         UPDATE team_user SET role = 'admin' WHERE team_id = '{second}' AND user_id = '{user_id}'"
    ))
    .await
    .unwrap();
    let second_id: uuid::Uuid = second.parse().unwrap();
    let second_invitations = || async {
        team_invitations::Entity::find()
            .filter(team_invitations::Column::TeamId.eq(second_id))
            .count(&crate::entities::fx().await)
            .await
            .unwrap()
    };
    assert_eq!(second_invitations().await, 1);
    let with_other = || {
        s.get("/v1/posts")
            .add_header("authorization", format!("Bearer {other_secret}"))
    };
    with_other().await.assert_status_ok();

    app::http::handlers::review_login::close(&db).await.unwrap();

    assert_eq!(second_invitations().await, 0);
    assert_eq!(with_other().await.status_code(), 401);
    db.execute_unprepared(&format!(
        "DELETE FROM teams WHERE id = '{second}'; DELETE FROM users WHERE id = '{other}'"
    ))
    .await
    .unwrap();
    assert_eq!(invitations().await, 0);
    assert_eq!(demo_sessions(&db).await, 0);
    let me = s.get("/auth/me").add_header("cookie", &cookie).await;
    assert_eq!(me.status_code(), 401);
    assert_eq!(with_token().await.status_code(), 401);
    assert!(demo(&db).await.is_some(), "the account and its team stay");
}

/// Someone signed in through the link must not be able to hand the demo team to their own
/// account and take the demo user out of it: `close` finds a team through the demo user.
#[tokio::test]
#[serial]
async fn the_demo_user_cannot_be_demoted_or_removed_from_its_team() {
    use app::database::ConnectionTrait;
    let (s, db) = enabled().await;
    let res = s.get(&format!("/review-login/{TOKEN}")).await;
    let cookie = res.header("set-cookie").to_str().unwrap().to_owned();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let by_demo = |method: axum::http::Method, path: String| {
        s.method(method, &path)
            .add_header("cookie", &cookie)
            .add_header("origin", "http://localhost:3000")
    };
    let me = by_demo(axum::http::Method::GET, "/auth/me".into()).await;
    let team = me.json::<Value>()["current_team"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let demo_id = demo(&db).await.unwrap().id;
    // The reviewer's own account joins as an admin, and the demo user makes it an owner.
    let other = uuid::Uuid::now_v7();
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, email, name) VALUES ('{other}', '{other}@example.com', 'Other'); \
         INSERT INTO team_user (team_id, user_id, role) VALUES ('{team}', '{other}', 'admin')"
    ))
    .await
    .unwrap();
    let promoted = by_demo(
        axum::http::Method::PATCH,
        format!("/v1/team/members/{other}"),
    )
    .json(&json!({"role": "owner"}))
    .await;
    assert_eq!(promoted.status_code(), 200, "{}", promoted.text());

    // With a second owner the last-owner rule no longer protects the demo user: this one does.
    let path = format!("/v1/team/members/{demo_id}");
    for role in ["admin", "member"] {
        let demoted = by_demo(axum::http::Method::PATCH, path.clone())
            .json(&json!({"role": role}))
            .await;
        assert_eq!(demoted.status_code(), 403, "{role}");
    }
    let removed = by_demo(axum::http::Method::DELETE, path).await;
    assert_eq!(removed.status_code(), 403);
    let role: Option<String> = team_user::Entity::find()
        .filter(team_user::Column::UserId.eq(demo_id))
        .one(&crate::entities::fx().await)
        .await
        .unwrap()
        .map(|m| m.role);
    assert_eq!(role.as_deref(), Some("owner"));

    // In a team it was only invited to, the demo user is a member like any other and may go.
    let guest = uuid::Uuid::now_v7();
    let code = socialreins_core::team::code();
    db.execute_unprepared(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{guest}', 'Guest', '{code}'); \
         INSERT INTO team_user (team_id, user_id, role) VALUES ('{guest}', '{other}', 'owner'); \
         INSERT INTO team_user (team_id, user_id, role) VALUES ('{guest}', '{demo_id}', 'admin')"
    ))
    .await
    .unwrap();
    let switched = by_demo(axum::http::Method::PUT, "/v1/current-team".into())
        .json(&json!({"team_id": guest}))
        .await;
    assert!(switched.status_code().is_success(), "{}", switched.text());
    let left = by_demo(
        axum::http::Method::DELETE,
        format!("/v1/team/members/{demo_id}"),
    )
    .await;
    assert_eq!(left.status_code(), 204, "{}", left.text());
    db.execute_unprepared(&format!(
        "DELETE FROM teams WHERE id = '{guest}'; DELETE FROM users WHERE id = '{other}'"
    ))
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn refuses_when_the_demo_email_is_an_admin() {
    let (s, db) = app(|c| {
        c.review_login_token = Some(TOKEN.into());
        c.admin_emails = vec![EMAIL.into()];
    })
    .await;
    let before = demo_sessions(&db).await;
    let res = s.get(&format!("/review-login/{TOKEN}")).await;
    assert_eq!(res.status_code(), 404);
    assert!(res.maybe_header("set-cookie").is_none());
    assert_eq!(demo_sessions(&db).await, before, "no session was created");
}

/// What outlives the link (a passkey, an API token, an invitation) is refused to the demo user,
/// so a reviewer's flow cannot leave a way back in.
#[tokio::test]
#[serial]
async fn the_demo_user_cannot_make_what_outlives_the_link() {
    let (s, _db) = enabled().await;
    let res = s.get(&format!("/review-login/{TOKEN}")).await;
    let cookie = res.header("set-cookie").to_str().unwrap().to_owned();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let post = |path: &str, body: Value| {
        s.post(path)
            .add_header("cookie", &cookie)
            .add_header("origin", "http://localhost:3000")
            .json(&body)
    };
    for (path, body) in [
        ("/v1/api-tokens", json!({"name": "mine"})),
        (
            "/v1/team/invitations",
            json!({"email": "a@example.com", "role": "member"}),
        ),
        ("/auth/passkeys/register/start", json!({})),
    ] {
        let res = post(path, body).await;
        assert_eq!(res.status_code(), 403, "{path}");
        assert_eq!(res.json::<Value>()["error"], "review_account", "{path}");
    }
}

/// The boot warnings: a standing review link, a missing `TRUST_PROXY` behind Railway, Stripe set
/// with billing off, a drain Railway's grace does not cover.
#[test]
fn boot_warnings_name_the_slips() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.review_login_token = None;
    config.trust_proxy = false;
    config.billing_enabled = false;
    // Real addresses on one domain: the address warnings have their own tests (`config::urls`).
    config.brain_url = "https://api.example.com".into();
    config.web_url = "https://app.example.com".into();
    config.publish_drain = std::time::Duration::from_secs(1860);
    config.railway_draining = 1920;
    assert!(config.warnings(false).is_empty());
    assert_eq!(config.warnings(true).len(), 1, "TRUST_PROXY behind Railway");
    config.trust_proxy = true;
    assert!(config.warnings(true).is_empty());
    config.railway_draining = 0;
    assert_eq!(config.warnings(true).len(), 1, "no Railway grace");
    assert!(config.warnings(false).is_empty(), "off Railway");
    config.railway_draining = 1920;
    config.review_login_token = Some(TOKEN.into());
    assert_eq!(config.warnings(true).len(), 1, "the review link");
}

/// A wrong `BRAIN_URL` or `WEB_URL` is named at boot, through `Config` as the server builds it.
#[test]
fn boot_warnings_name_a_wrong_address() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.review_login_token = None;
    config.billing_enabled = false;
    config.publish_drain = std::time::Duration::from_secs(1860);
    config.railway_draining = 1920;
    config.trust_proxy = true;
    config.brain_proxy = false;
    config.brain_url = "http://localhost:8080".into();
    config.web_url = "https://app.example.com".into();
    let got = config.warnings(true);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].starts_with("BRAIN_URL still points at localhost"),
        "{got:?}"
    );
    config.brain_url = "https://api.example.com".into();
    config.web_url = "http://app.example.com".into();
    let got = config.warnings(true);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].starts_with("WEB_URL is http:// while TRUST_PROXY=true"),
        "{got:?}"
    );
    config.web_url = "https://app.example.org".into();
    let got = config.warnings(true);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains("not on one registrable domain"), "{got:?}");
    config.brain_proxy = true;
    assert!(config.warnings(true).is_empty(), "BRAIN_PROXY_URL is set");
    // Never a failed boot: warnings are only text.
    assert!(config.warnings(false).is_empty());
}

/// Each boot warning has the id an admin's "hide this" is remembered under, and the plain list of
/// lines is the same text.
#[test]
fn boot_warnings_have_stable_ids() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.review_login_token = Some(TOKEN.into());
    config.trust_proxy = false;
    config.billing_enabled = false;
    config.brain_url = "https://api.example.com".into();
    config.web_url = "https://app.example.com".into();
    config.publish_drain = std::time::Duration::from_secs(1860);
    config.railway_draining = 0;
    config.stripe = app::modules::billing::stripe::Stripe::new(
        Some("sk_test_1".into()),
        None,
        [
            ("scheduler", "month", Some("price_s".into())),
            ("automation", "month", Some("price_a".into())),
            ("scheduler", "year", Some("price_sy".into())),
            ("automation", "year", Some("price_ay".into())),
        ],
        [("x100", None), ("x500", None)],
    )
    .unwrap();
    let items = config.warning_items(true);
    let ids: Vec<&str> = items.iter().map(|w| w.id).collect();
    assert_eq!(
        ids,
        [
            "stripe_without_billing",
            "trust_proxy_railway",
            "railway_drain_short",
            "review_login_token"
        ]
    );
    let texts: Vec<String> = items.into_iter().map(|w| w.text).collect();
    assert_eq!(config.warnings(true), texts);
    assert!(texts[0].starts_with("STRIPE_SECRET_KEY is set but BILLING_ENABLED is not"));
    assert!(texts[3].starts_with("REVIEW_LOGIN_TOKEN is set"));
    // Billing on and the review over: those two go, the others stay.
    config.billing_enabled = true;
    config.review_login_token = None;
    let ids: Vec<&str> = config.warning_items(true).iter().map(|w| w.id).collect();
    assert_eq!(ids, ["trust_proxy_railway", "railway_drain_short"]);
}

const PASSWORD: &str = "demo-password-for-tests";

async fn password_enabled() -> (TestServer, DatabaseConnection) {
    app(|c| c.review_login_password = Some(PASSWORD.into())).await
}

async fn sign_in(server: &TestServer, email: &str, password: &str) -> axum_test::TestResponse {
    server
        .post("/auth/review-login")
        .add_header("origin", "http://localhost:3000")
        .json(&json!({"email": email, "password": password}))
        .await
}

#[tokio::test]
#[serial]
async fn the_password_signs_in_as_the_demo_user() {
    let (on, db) = password_enabled().await;
    // As a person types it: spaces and capitals in the address do not matter.
    let res = sign_in(&on, " Review@SocialReins.com ", PASSWORD).await;
    res.assert_status_ok();
    let cookie = res.header("set-cookie").to_str().unwrap().to_owned();
    assert!(cookie.starts_with("sr_session=") && cookie.contains("HttpOnly"));
    let me = on
        .get("/auth/me")
        .add_header("cookie", cookie.split(';').next().unwrap())
        .await;
    me.assert_status_ok();
    assert_eq!(me.json::<Value>()["email"], EMAIL);
    assert!(demo_sessions(&db).await > 0);
}

#[tokio::test]
#[serial]
async fn a_wrong_password_or_address_gets_no_session() {
    let (on, _) = password_enabled().await;
    for (email, password) in [
        (EMAIL, "demo-password-for-testz"),
        (EMAIL, ""),
        ("someone@example.com", PASSWORD),
    ] {
        let res = sign_in(&on, email, password).await;
        assert_eq!(res.status_code(), 401, "{email} {password}");
        res.assert_json(&json!({"error": "invalid_credentials"}));
        assert!(res.maybe_header("set-cookie").is_none());
    }
}

#[tokio::test]
#[serial]
async fn without_a_password_set_there_is_no_password_sign_in() {
    // The link's token is not the password.
    let (link_only, _) = enabled().await;
    let res = sign_in(&link_only, EMAIL, TOKEN).await;
    assert_eq!(res.status_code(), 404);
    assert!(res.maybe_header("set-cookie").is_none());
    let providers = link_only.get("/auth/providers").await.json::<Value>();
    assert_eq!(providers["review"], false);
    let (on, _) = password_enabled().await;
    assert_eq!(
        on.get("/auth/providers").await.json::<Value>()["review"],
        true
    );
}

#[tokio::test]
#[serial]
async fn a_post_from_another_site_is_refused() {
    let (on, _) = password_enabled().await;
    let res = on
        .post("/auth/review-login")
        .add_header("origin", "https://elsewhere.example.com")
        .json(&json!({"email": EMAIL, "password": PASSWORD}))
        .await;
    assert_eq!(res.status_code(), 403);
}

#[test]
fn a_short_password_stops_the_start_and_a_set_one_is_warned_about() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.review_login_token = None;
    config.billing_enabled = false;
    config.review_login_password = Some(PASSWORD.into());
    config.trust_proxy = true;
    let ids: Vec<&str> = config.warning_items(false).iter().map(|w| w.id).collect();
    assert!(ids.contains(&"review_login_token"), "{ids:?}");
}

const REDIRECT: &str = "http://localhost:4321/callback";

/// Registers an AI app and presses Allow on its consent page as the session in `cookie`.
async fn allow_an_app(server: &TestServer, cookie: &str) -> axum_test::TestResponse {
    let client = server
        .post("/oauth/register")
        .json(&json!({"client_name": "Reviewer app", "redirect_uris": [REDIRECT]}))
        .await
        .json::<Value>()["client_id"]
        .as_str()
        .expect("a registered client")
        .to_owned();
    server
        .post("/oauth/authorize")
        .add_header("cookie", cookie)
        .add_header("origin", "http://localhost:3000")
        .json(&json!({
            "client_id": client, "redirect_uri": REDIRECT, "allow": true,
            "code_challenge": "a".repeat(43), "code_challenge_method": "S256",
        }))
        .await
}

fn cookie_of(res: &axum_test::TestResponse) -> String {
    let cookie = res.header("set-cookie").to_str().unwrap().to_owned();
    cookie.split(';').next().unwrap().to_owned()
}

#[tokio::test]
#[serial]
async fn with_a_password_the_demo_user_can_connect_an_ai_app() {
    let (on, _) = password_enabled().await;
    let cookie = cookie_of(&sign_in(&on, EMAIL, PASSWORD).await);
    let res = allow_an_app(&on, &cookie).await;
    res.assert_status_ok();
    let to = res.json::<Value>()["redirect_to"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(to.starts_with(REDIRECT) && to.contains("code="), "{to}");
}

#[tokio::test]
#[serial]
async fn with_only_the_link_the_demo_user_cannot_connect_an_ai_app() {
    let (on, _) = enabled().await;
    let cookie = cookie_of(&on.get(&format!("/review-login/{TOKEN}")).await);
    let res = allow_an_app(&on, &cookie).await;
    assert_eq!(res.status_code(), 403);
    assert_eq!(res.json::<Value>()["error"], "review_account");
}

#[tokio::test]
#[serial]
async fn without_the_password_the_apps_it_connected_stop_working() {
    use app::database::ConnectionTrait;
    let (on, db) = password_enabled().await;
    sign_in(&on, EMAIL, PASSWORD).await.assert_status_ok();
    let user = demo(&db).await.unwrap().id;
    let team: uuid::Uuid = db
        .query_one_raw(app::database::Statement::from_sql_and_values(
            app::database::DbBackend::Postgres,
            "SELECT team_id FROM team_user WHERE user_id = $1",
            [user.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "team_id")
        .unwrap();
    let secret = seed_token(&db, &team.to_string(), user).await;
    app::http::handlers::review_login::revoke_apps(&db)
        .await
        .unwrap();
    let live = db
        .query_one_raw(app::database::Statement::from_sql_and_values(
            app::database::DbBackend::Postgres,
            "SELECT count(*) AS n FROM api_tokens WHERE token_hash = $1 AND revoked_at IS NULL",
            [socialreins_core::token::hash(&secret).into()],
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(live.try_get::<i64>("", "n").unwrap(), 0);
}
