//! Outgoing mail through the framework's `laravel::mail` (decision 0051, stage 5): Resend, any SMTP
//! server, or the log (`MAIL_LOG=true`, single-user self-host).
//!
//! The mails brain writes are `Mailable`s (`notice`), the transport behind them is `Mailer`
//! (`transport`), registered under the driver name `brain` (`provider`) and chosen as the default
//! mailer by `config::mail`. `send`, `send_list` and `send_reply_to` are what the handlers and jobs
//! call: they run inside the application, as every handler and job does.
pub mod inbox_mail;
pub mod notice;
pub mod operator_digest;
pub mod post_mail;
pub mod task_mail;
pub mod transport;

use std::time::Duration;

use laravel::container::Registrar;

pub(crate) use notice::escape;
pub use notice::List;
pub use transport::{transient, valid_from, Mailer, RESEND_API};

/// The name of brain's mail driver, and of the mailer that uses it.
pub const DRIVER: &str = "brain";

/// Waits before the two more tries of `send`.
const RETRY_WAITS: [Duration; 2] = [Duration::from_millis(500), Duration::from_millis(1500)];

/// What a send answers when no mail is set up (`Mailer::Off`). Said in the log where a sign-in
/// link could not go out, so whoever reads it knows what to do.
pub const NOT_SET_UP: &str = "no mail is set up: save a provider in Admin > Settings > Email, \
     or set MAIL_LOG=true to write mail to the log";

/// The `rate_limit_hits` bucket counting sign-in mails that could not be sent (after the
/// tries of `send`), which the operator digest reports.
pub const SIGNIN_FAILED: &str = "signin-mail-failed";

/// Mails being sent by a task nobody waits for (a sign-in link, answered before it is sent):
/// `drain` lets a shutdown wait for them.
static SENDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Held by such a task until it ends.
pub struct Sending;

impl Sending {
    pub fn begin() -> Self {
        SENDING.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Sending
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        SENDING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Waits until no `Sending` is held, at most `limit`.
pub async fn drain(limit: Duration) {
    let end = tokio::time::Instant::now() + limit;
    while SENDING.load(std::sync::atomic::Ordering::SeqCst) > 0 && tokio::time::Instant::now() < end
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Registers the transport: the framework asks for it on the first send.
pub fn provider(app: &mut Registrar, mailer: &Mailer) {
    let mailer = mailer.clone();
    app.mail().extend(DRIVER, move |_, _| {
        let mailer = mailer.clone();
        async move { Ok(mailer) }
    });
}

/// Errors name the failure kind and status code only, never the recipient, body or key.
/// The plain text is also sent as a branded HTML version, for mail we write; `web_url` is the web
/// app, which serves its logo.
pub async fn send(to: &str, subject: &str, body: String, web_url: &str) -> Result<(), String> {
    // Mail we write (sign-in links, notices) is safe to send twice, so a provider that is
    // slow or briefly down gets another try; newsletters and contact mail do not (below).
    let mut waits = RETRY_WAITS.into_iter();
    loop {
        let notice = notice::Notice {
            subject: subject.to_owned(),
            body: body.clone(),
            web_url: web_url.to_owned(),
        };
        let sent = deliver(to, notice).await;
        match (sent, waits.next()) {
            (Err(e), Some(wait)) if transient(&e) && !e.ends_with("timeout") => {
                tracing::warn!(error = %e, "mail not sent, trying again");
                tokio::time::sleep(wait).await;
            }
            (sent, _) => return sent,
        }
    }
}

/// A newsletter: the caller's own text and HTML, from `list.from_name`, with the
/// `List-Unsubscribe` and `List-Unsubscribe-Post` headers.
pub async fn send_list(
    to: &str,
    list: List<'_>,
    subject: &str,
    text: String,
    html: String,
) -> Result<(), String> {
    let newsletter = notice::Newsletter {
        from_name: list.from_name.to_owned(),
        unsubscribe: list.unsubscribe.to_owned(),
        subject: subject.to_owned(),
        text,
        html,
    };
    deliver(to, newsletter).await
}

/// Plain text only, with a `Reply-To` address: a contact form message, whose text a stranger
/// wrote.
pub async fn send_reply_to(
    to: &str,
    reply_to: Option<&str>,
    subject: &str,
    body: String,
) -> Result<(), String> {
    let contact = notice::Contact {
        reply_to: reply_to.map(str::to_owned),
        subject: subject.to_owned(),
        body,
    };
    deliver(to, contact).await
}

/// One mail to one address through the default mailer.
async fn deliver(to: &str, mailable: impl laravel::mail::Mailable) -> Result<(), String> {
    laravel::mail::to(to)
        .send(mailable)
        .await
        .map(drop)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
