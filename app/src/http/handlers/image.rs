//! `GET /v1/public/image?url=<percent-encoded>`: a public page's image, fetched by brain for the
//! visitor. A post's media can link to any host, and a public page used to load it in the
//! reader's browser, so the author's host saw every visitor. Now the browser asks brain and brain
//! fetches the image through the same guarded client as a download (`Media::public_image`): a
//! public https URL only, at most 8 seconds, 5 MB, an image by header and by its first bytes, and
//! no cookie or auth header of anyone's on the way out. The type sent back is the one the bytes
//! show, never the other server's header. It is a proxy, not a store: nothing is
//! saved, the bytes go straight back. Limited per IP (`image_limiter`). For a picture uploaded to
//! brain, `w` asks for its small copy (`Media::small`), which is kept beside the upload.
use axum::{
    extract::Query,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};
use laravel::prelude::*;

use crate::{http::reply::error, http::resources::waitlist::Error, state::AppState};

use crate::services::media::{small_size, ImageFail};

use crate::http::requests::image::ImageQuery;
use crate::services::rate_limit::ClientIp;

/// Longest URL served: brain's own media links and the author's share links stay under it.
const MAX_URL_CHARS: usize = 2048;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn refuse(fail: ImageFail) -> Response {
    match fail {
        ImageFail::Blocked => reply(StatusCode::BAD_REQUEST, "invalid_url"),
        ImageFail::NotImage => reply(StatusCode::UNPROCESSABLE_ENTITY, "not_an_image"),
        ImageFail::TooLarge => reply(StatusCode::PAYLOAD_TOO_LARGE, "image_too_large"),
        // Not a 5xx: the other host failed, and every 5xx is reported as an error of brain's.
        ImageFail::TimedOut => reply(StatusCode::FAILED_DEPENDENCY, "upstream_timeout"),
        ImageFail::Http(_) | ImageFail::Unreachable => {
            reply(StatusCode::FAILED_DEPENDENCY, "upstream_unreachable")
        }
    }
}

/// Public: the image at `url`, fetched by brain and served from it. `400 invalid_url` for anything
/// but a public https URL (a redirect to one included), `422 not_an_image`, `413 image_too_large`,
/// `429 rate_limited`, `424` when the origin could not be read.
#[utoipa::path(get, path = "/public/image", tag = "posts",
    params(("url" = String, Query, description = "The image's public https URL, percent-encoded"),
        ("w" = Option<String>, Query, description = "`160`, `480` or `1200`: a small JPEG copy that covers a square of that many pixels, for a picture uploaded to brain. The picture itself comes back when it has no such copy, for a picture of another host and for any other value")),
    responses((status = 200, description = "The image's bytes, with the Content-Type its first bytes show",
            body = Vec<u8>, content_type = "image/png",
            headers(("Cache-Control" = String, description = "`public, max-age=3600, immutable`"),
                ("X-Content-Type-Options" = String, description = "`nosniff`"))),
        (status = 400, body = Error),
        (status = 413, body = Error),
        (status = 422, body = Error),
        (status = 429, body = Error),
        (status = 424, body = Error)))]
pub async fn image(
    app: Inject<AppState>,
    ClientIp(ip): ClientIp,
    Query(q): Query<ImageQuery>,
) -> Response {
    if q.url.chars().count() > MAX_URL_CHARS {
        return reply(StatusCode::BAD_REQUEST, "invalid_url");
    }
    if !app.limiters.image.allow(&app.db, ip).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    match app
        .media
        .public_image(&app.db, &q.url, small_size(q.w.as_deref()))
        .await
    {
        Ok(image) => (
            [
                (header::CONTENT_TYPE, image.content_type),
                (
                    header::CACHE_CONTROL,
                    "public, max-age=3600, immutable".to_owned(),
                ),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
                // Opened as a page of its own, it may load and run nothing.
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; sandbox".into(),
                ),
            ],
            image.bytes,
        )
            .into_response(),
        Err(fail) => refuse(fail),
    }
}
