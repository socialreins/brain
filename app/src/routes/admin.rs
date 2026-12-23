//! Routes of `admin`.
use crate::http::{handlers::admin, middleware::flow::Flow};

super::endpoints! {
    get "/v1/admin/overview", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::overview;
    get "/v1/admin/users", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::users;
    get "/v1/admin/teams", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::teams;
    get "/v1/admin/failed-posts", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::failed_posts;
    get "/v1/admin/waitlist-invites", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::invite_preview;
    get "/v1/admin/page-reports", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::page_reports;
    get "/v1/admin/settings/signup", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::signup_settings;
    get "/v1/admin/settings/apps", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::social_apps;
    get "/v1/admin/setup", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::setup_state;
    put "/v1/admin/setup", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::save_setup_state;
    put "/v1/admin/config-warnings/{id}", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::hide_config_warning;
    get "/v1/admin/admins", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::admins;
    get "/v1/admin/server-settings", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::server_settings_list;
    post "/v1/admin/waitlist/{id}/approve", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::approve;
    post "/v1/admin/waitlist/{id}/resend-invite", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::resend_invite;
    post "/v1/admin/waitlist-invites", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::invite;
    delete "/v1/admin/waitlist/{id}", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::remove;
    put "/v1/admin/pages/{code}/takedown", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::take_down;
    get "/v1/admin/short-links/{code}", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::short_link;
    put "/v1/admin/short-links/{code}", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::disable_short_link;
    put "/v1/admin/walls/{team}/takedown", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::hide_wall;
    put "/v1/admin/bio/{handle}/takedown", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::take_down_bio;
    put "/v1/admin/teams/{id}/short-links", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::disable_team_short_links;
    put "/v1/admin/teams/{id}/plan", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::comp_plan;
    delete "/v1/admin/teams/{id}/plan", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::end_comp_plan;
    post "/v1/admin/teams/{id}/credits", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::grant_credits;
    put "/v1/admin/settings/signup", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::save_signup_settings;
    put "/v1/admin/settings/apps/{provider}", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::save_social_app;
    put "/v1/admin/settings/apps/{provider}/flag", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::save_social_app_flag;
    delete "/v1/admin/settings/apps/{provider}", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::remove_social_app;
    post "/v1/admin/admins", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::add_admin;
    delete "/v1/admin/admins/{email}", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::remove_admin;
    put "/v1/admin/server-settings", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::save_server_settings;
    delete "/v1/admin/server-settings/{key}", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::remove_server_setting;
    post "/v1/admin/server-settings/email/test", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::send_test_mail;
    post "/v1/admin/server-settings/storage/test", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::test_storage;
    post "/v1/admin/server-settings/monitoring/test", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::test_error_tracking;
    post "/v1/admin/diagnostics", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::diagnostics;
    put "/v1/admin/teams/{id}/storage-budget", Flow::V1, crate::http::limits::MAX_ADMIN_BODY_BYTES => admin::storage_budget;
}
