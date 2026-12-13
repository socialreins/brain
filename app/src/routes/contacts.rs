//! Routes of `contacts`.
use crate::http::{handlers::contacts, middleware::flow::Flow};

super::endpoints! {
    get "/v1/contacts", Flow::V1, crate::http::limits::MAX_CONTACTS_BODY_BYTES => contacts::list;
    get "/v1/contacts/{id}", Flow::V1, crate::http::limits::MAX_CONTACTS_BODY_BYTES => contacts::show;
    get "/v1/contact-tags", Flow::V1, crate::http::limits::MAX_CONTACTS_BODY_BYTES => contacts::tags;
    patch "/v1/contacts/{id}", Flow::V1, crate::http::limits::MAX_CONTACTS_BODY_BYTES => contacts::change;
    delete "/v1/contacts/{id}", Flow::V1, crate::http::limits::MAX_CONTACTS_BODY_BYTES => contacts::destroy;
    post "/v1/contacts/import", Flow::V1, crate::http::limits::MAX_CONTACTS_BODY_BYTES => contacts::import;
}
