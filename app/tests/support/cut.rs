//! An answer that breaks off: a 200 and the start of its body, then the connection closes.
use std::{io, time::Duration};

use axum::{
    body::{Body, Bytes},
    response::Response,
};
use futures_util::{stream, StreamExt};

pub fn cut() -> Response {
    let start = stream::iter([Ok(Bytes::from_static(b"{\"data\": ["))]);
    let end = stream::once(async {
        // The first part is on its way by then, so the caller has the status.
        tokio::time::sleep(Duration::from_millis(50)).await;
        Err(io::Error::other("cut"))
    });
    Response::builder()
        .header("content-type", "application/json")
        .body(Body::from_stream(start.chain(end)))
        .unwrap()
}
