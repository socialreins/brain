//! Routes of `telegram_webhook`.
use crate::http::{handlers::telegram_webhook, middleware::flow::Flow};

super::endpoints! {
    post "/webhooks/telegram/{account_id}", Flow::Plain, telegram_webhook::MAX_BODY_BYTES => telegram_webhook::receive;
}
