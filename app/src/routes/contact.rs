//! The contact form.
use crate::{
    controllers::MAX_CONTACT_BODY_BYTES,
    http::{handlers::contact, middleware::flow::Flow},
};

super::endpoints! {
    post "/v1/contact", Flow::V1, MAX_CONTACT_BODY_BYTES => contact::send;
}
