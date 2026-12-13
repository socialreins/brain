//! Routes of `passkeys`.
use crate::http::{handlers::passkeys, middleware::flow::Flow};

super::endpoints! {
    get "/auth/passkeys", Flow::Plain, crate::http::limits::MAX_PASSKEY_BODY_BYTES => passkeys::list;
    delete "/auth/passkeys/{id}", Flow::Plain, crate::http::limits::MAX_PASSKEY_BODY_BYTES => passkeys::remove;
    post "/auth/passkeys/register/start", Flow::Plain, crate::http::limits::MAX_PASSKEY_BODY_BYTES => passkeys::register_start;
    post "/auth/passkeys/register/finish", Flow::Plain, crate::http::limits::MAX_PASSKEY_BODY_BYTES => passkeys::register_finish;
    post "/auth/passkeys/login/start", Flow::Plain, crate::http::limits::MAX_PASSKEY_BODY_BYTES => passkeys::login_start;
    post "/auth/passkeys/login/finish", Flow::Plain, crate::http::limits::MAX_PASSKEY_BODY_BYTES => passkeys::login_finish;
}
