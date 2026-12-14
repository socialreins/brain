//! `POST /v1/contact`: the socialreins.com contact form, mailed to `CONTACT_TO`.
use axum::{
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use laravel::prelude::*;

use crate::{
    bridge::Old,
    http::{reply::error, request, requests::contact::NewMessage},
    state::AppState,
};

use crate::services::rate_limit::ClientIp;

use crate::services::turnstile;

/// `202 {}` once the message is mailed. Each client IP gets 5 an hour.
#[utoipa::path(post, path = "/contact", tag = "contact", request_body = NewMessage,
    responses((status = 202, body = serde_json::Value), (status = 400, body = crate::http::resources::waitlist::Error),
        (status = 413, body = crate::http::resources::waitlist::Error), (status = 415, body = crate::http::resources::waitlist::Error),
        (status = 422, body = crate::http::resources::waitlist::Error), (status = 429, body = crate::http::resources::waitlist::Error),
        (status = 500, body = crate::http::resources::waitlist::Error), (status = 503, body = crate::http::resources::waitlist::Error)))]
pub async fn send(
    app: Inject<AppState>,
    Old(ClientIp(ip)): Old<ClientIp>,
    req: Request,
) -> Response {
    let Some(to) = app.site.contact_to.clone() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "contact_unavailable").into_response();
    };
    if !app.limiters.contact.allow(&app.db, ip).await {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited").into_response();
    }
    let body = match request::json::<NewMessage>(req).await {
        Ok(body) => body,
        Err(r) => return r.into_response(),
    };
    let message = match body.validate() {
        Ok(message) => message,
        Err(r) => return r.into_response(),
    };
    let token = message.turnstile_token.as_deref();
    if let Err(r) = turnstile::check(app.site.turnstile.as_ref(), token, ip).await {
        return r.into_response();
    }
    let text = format!(
        "Name: {}\nEmail: {}\n\n{}\n",
        message.name, message.email, message.message
    );
    let subject = format!("Contact form: {}", message.name);
    let sent = app
        .mailer
        .send_reply_to(&to, Some(&message.email), &subject, text);
    if let Err(e) = sent.await {
        tracing::error!(error = %e, "contact message not sent");
        return error(StatusCode::INTERNAL_SERVER_ERROR, "internal").into_response();
    }
    (StatusCode::ACCEPTED, Json(serde_json::json!({}))).into_response()
}
