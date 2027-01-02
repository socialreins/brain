//! What the configuration says about the site: its addresses, its switches and its keys, read
//! once from `Config` and shared (`providers::site`). The admin console's saved settings change a
//! few of them before the server starts (`AppState::use_saved_settings`).
use axum::http::HeaderValue;

use super::warning::ConfigWarning;
use super::Config;

#[derive(Clone)]
pub struct Site {
    pub git_commit: String,
    /// `APP_VERSION`: the release this build was made from, `dev` when it is not a release image.
    pub release: String,
    pub update_url: String,
    /// `TRUST_PROXY`: take the client IP from `X-Forwarded-For` (see `rate_limit::ClientIp`).
    pub trust_proxy: bool,
    /// `TERMS_REQUIRED`: whether sign-in asks for the Terms (`Config::terms_required`).
    pub terms_required: bool,
    /// `TEAM_STORAGE_BYTES`: the upload bytes a team with no `teams.storage_budget_bytes` may
    /// keep, 0 for unlimited (`http::handlers::uploads`).
    pub team_storage_bytes: i64,
    pub brain_url: String,
    pub web_url: String,
    /// `SHORT_LINK_BASE`: a short link is `<this>/l/<code>` (`short_links.rs`).
    pub short_link_base: String,
    /// `CORS_ORIGINS`: the web app's origins, the only ones that may call its state-changing
    /// `/auth` endpoints.
    pub web_origins: Vec<HeaderValue>,
    pub registration_disabled: bool,
    /// `INBOX_RETENTION_DAYS`: how long inbox items are kept, 0 keeps everything
    /// (`jobs::purges::purge_old_inbox_items`).
    pub inbox_retention_days: i64,
    pub owner_email: Option<String>,
    pub signup_domains: Vec<String>,
    /// `REGISTRATION_DISABLED` or `SIGNUP_DOMAINS` is in the env, whatever its value
    /// (`Config::signup_env_set`).
    pub signup_env_set: bool,
    /// `WEB_SERVER_KEY`: the web server's key for `X-Web-Key` (`is_web_server`).
    pub web_server_key: Option<String>,
    pub contact_to: Option<String>,
    /// `ADMIN_EMAILS`: users who may read `/v1/admin/*`.
    pub admin_emails: Vec<String>,
    /// `REVIEW_LOGIN_TOKEN`: `GET /review-login/{token}`.
    pub review_login_token: Option<String>,
    pub review_login_password: Option<String>,
    pub turnstile: Option<crate::services::turnstile::Turnstile>,
    /// What `Config::warning_items` said at start (the same lines the boot log has), each with
    /// the stable id an admin's "hide this" is kept under (`services::config_warnings`); the
    /// admin overview shows them so a wrong address is found without the log.
    pub warning_items: Vec<ConfigWarning>,
}

impl Site {
    pub fn new(config: &Config) -> Self {
        let warning_items = config.warning_items(std::env::var_os("RAILWAY_ENVIRONMENT").is_some());
        Self {
            git_commit: config.git_commit.clone(),
            release: config.app_version.clone(),
            update_url: config.update_url.clone(),
            trust_proxy: config.trust_proxy,
            terms_required: config.terms_required,
            team_storage_bytes: config.team_storage_bytes,
            brain_url: config.brain_url.clone(),
            web_url: config.web_url.clone(),
            short_link_base: config.short_link_base.clone(),
            web_origins: config.cors_origins.clone(),
            registration_disabled: config.registration_disabled,
            inbox_retention_days: config.inbox_retention_days,
            owner_email: config.owner_email.clone(),
            signup_domains: config.signup_domains.clone(),
            signup_env_set: config.signup_env_set,
            web_server_key: config.web_server_key.clone(),
            contact_to: config.contact_to.clone(),
            admin_emails: config.admin_emails.clone(),
            review_login_token: config.review_login_token.clone(),
            review_login_password: config.review_login_password.clone(),
            turnstile: config.turnstile.clone(),
            warning_items,
        }
    }

    /// Whether this is the hosted service (socialreins.com), whose Terms and Privacy Policy are the
    /// ones people are asked to accept. A server on any other address is somebody else's.
    pub fn hosted(&self) -> bool {
        super::urls::host(&self.web_url).is_some_and(|h| hosted_host(&h))
    }

    /// Whether a request carries the web server's own key (`WEB_SERVER_KEY`, `X-Web-Key`). Only
    /// the web server's reads of a public page send it, to be left out of the per-IP limit.
    pub fn is_web_server(&self, headers: &axum::http::HeaderMap) -> bool {
        use socialreins_core::token::{hash, same};
        let (Some(want), Some(got)) = (
            &self.web_server_key,
            headers.get("x-web-key").and_then(|v| v.to_str().ok()),
        ) else {
            return false;
        };
        same(&hash(got), &hash(want))
    }
}

/// Whether `host` is the hosted service's own: `socialreins.com` or a name under it, never
/// another domain that merely ends the same way.
fn hosted_host(host: &str) -> bool {
    host == "socialreins.com" || host.ends_with(".socialreins.com")
}

#[cfg(test)]
mod tests {
    use super::hosted_host;

    #[test]
    fn only_socialreins_com_and_its_subdomains_are_the_hosted_service() {
        assert!(hosted_host("socialreins.com"));
        assert!(hosted_host("app.socialreins.com"));
        assert!(!hosted_host("notsocialreins.com"));
        assert!(!hosted_host("socialreins.com.evil.example"));
        assert!(!hosted_host("localhost"));
        assert!(!hosted_host("social.example.org"));
    }
}
