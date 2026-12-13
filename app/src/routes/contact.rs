//! The contact form.
use crate::http::{handlers::contact, limits::MAX_CONTACT_BODY_BYTES, middleware::flow::Flow};

super::endpoints! {
    post "/v1/contact", Flow::V1, MAX_CONTACT_BODY_BYTES => contact::send;
}
