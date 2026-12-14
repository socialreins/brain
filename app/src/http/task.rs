//! Spawning a task that keeps the application context.
//!
//! The Laravel database helpers and models need the context of the request (or command) they
//! run in, which a plain `tokio::spawn` loses. `spawn` carries it over when there is one, as
//! `laravel::task::spawn` does, and runs the task as `tokio::spawn` would when there is none (a
//! test that serves a bare router).
use std::future::Future;

use laravel::context::Context;
use tokio::task::JoinHandle;
use tracing::Instrument;

/// Spawns `future` with the caller's application context (when it has one) and tracing span.
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let span = tracing::Span::current();
    match Context::current() {
        Some(context) => tokio::spawn(context.scope(future).instrument(span)),
        None => tokio::spawn(future.instrument(span)),
    }
}

/// `future` with the caller's application context (when it has one), for a task a `JoinSet`
/// spawns: the handler's state is the container's, which has no way back to the application, so
/// a task that lost the context could not get it again (`AppState::within`).
pub fn keep<F>(future: F) -> std::pin::Pin<Box<dyn Future<Output = F::Output> + Send>>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let span = tracing::Span::current();
    match Context::current() {
        Some(context) => Box::pin(context.scope(future).instrument(span)),
        None => Box::pin(future.instrument(span)),
    }
}

#[cfg(test)]
mod tests {
    use super::spawn;

    #[tokio::test]
    async fn a_future_outside_the_application_runs_as_it_is() {
        assert_eq!(super::keep(async { 7 }).await, 7);
    }

    #[tokio::test]
    async fn a_task_outside_the_application_runs_like_a_tokio_task() {
        assert_eq!(spawn(async { 7 }).await.unwrap(), 7);
    }
}
