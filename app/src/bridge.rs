//! Bits of the front router that Laravel's kernel needs a hand with.
/// The `X-Forwarded-For` values a request came with. Laravel's kernel removes the forwarded
/// headers from a request whose peer it does not know (a request with no socket address, as in
/// brain's tests; a real connection always has one, and a trusted peer keeps them), while brain's own
/// `ClientIp` decides for itself whether to believe them (`TRUST_PROXY`). The front router
/// (`app::compose`) keeps them here and [`KeepForwarded`] puts them back.
#[derive(Clone)]
pub struct ForwardedFor(pub Vec<axum::http::HeaderValue>);

/// Puts back what [`ForwardedFor`] kept.
pub struct KeepForwarded;

impl laravel::http::Middleware for KeepForwarded {
    async fn handle(
        &self,
        request: laravel::http::Request,
        next: laravel::http::Next,
    ) -> laravel::Result<laravel::http::Response> {
        let Some(kept) = request.extension::<ForwardedFor>().cloned() else {
            return Ok(next.run(request).await);
        };
        let mut request = request.into_http();
        if !request.headers().contains_key("x-forwarded-for") {
            for value in kept.0 {
                request.headers_mut().append("x-forwarded-for", value);
            }
        }
        Ok(next.run(laravel::http::Request::from_http(request)).await)
    }
}
