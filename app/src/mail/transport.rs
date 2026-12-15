//! The transport behind the framework's mail: Resend's HTTPS API, any SMTP server, or the log.
//!
//! `Mailer` is a `laravel::mail::Transport`: the application registers it under the driver name
//! `brain` (`mail::provider`), and `laravel::mail::to(..).send(..)` hands it each rendered email.
//! The framework's own Resend driver is not used because brain needs the failure kinds below
//! (`transient`), a provider that an admin can swap while the server runs (`Mailer::Shared`), a
//! 15 second timeout, and an endpoint tests can point at a local stand-in; SMTP, which the
//! framework does not offer, is lettre.
use std::{sync::Arc, time::Duration};

use laravel::mail::{Email, SentMessage, Transport};
use lettre::{
    message::{
        header::{HeaderName, HeaderValue},
        Mailbox, MultiPart,
    },
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
};

use crate::services::provider_apps::Live;

pub const RESEND_API: &str = "https://api.resend.com/emails";

/// Whether a `deliver` error is the provider being briefly down (no connection, a 429 or a 5xx),
/// which another try can fix, and not a refusal. A timeout is not retried in place (each
/// takes 15 seconds); the notice that was being sent is given back and tried later instead.
pub fn transient(error: &str) -> bool {
    let status = error.strip_prefix("resend status ");
    matches!(error, "resend timeout" | "resend connection")
        || status.is_some_and(|c| c == "429" || c.starts_with('5'))
        || ["smtp transient", "smtp timeout", "smtp connection"]
            .iter()
            .any(|p| error.starts_with(p))
}

/// One email as the transports send it.
struct Outgoing<'a> {
    to: &'a str,
    reply_to: Option<&'a str>,
    subject: &'a str,
    text: &'a str,
    html: Option<&'a str>,
    /// The sender's display name, for a newsletter (the address stays ours).
    from_name: Option<&'a str>,
    headers: &'a [(String, String)],
}

#[derive(Clone)]
pub enum Mailer {
    /// What the server's mail is now: swapped when an admin saves mail settings (`settings.rs`),
    /// so every clone follows.
    Shared(Live<Arc<Mailer>>),
    /// `MAIL_LOG=true`: each message, sign-in link included, is written to the log at info level.
    Log,
    /// No mail anywhere: no provider in the environment or saved in the admin panel, and no
    /// `MAIL_LOG=true`. Brain still starts (an admin can save a provider in Admin > Settings >
    /// Email, which swaps this out), but every send fails with `NOT_SET_UP`. Never the log:
    /// a lost `RESEND_API_KEY` must not quietly put sign-in links there.
    Off,
    Smtp {
        transport: AsyncSmtpTransport<Tokio1Executor>,
        from: Mailbox,
    },
    /// Resend's HTTPS API. Not its SMTP relay: hosts such as Railway block outbound SMTP.
    Resend {
        client: reqwest::Client,
        endpoint: String,
        api_key: String,
        from: Mailbox,
    },
}

impl Mailer {
    /// A mailer whose provider can be swapped while the server runs: it starts as `inner`, and
    /// the cell changes what every clone of it sends through.
    pub fn shared(inner: Mailer) -> (Self, Live<Arc<Mailer>>) {
        let cell = Live::new(Arc::new(inner));
        (Self::Shared(cell.clone()), cell)
    }

    /// Changes what this mailer sends through, for every clone of it (a test pointing the server
    /// at a stand-in). Only a shared mailer can change.
    pub fn swap(&self, inner: Mailer) {
        match self {
            Self::Shared(cell) => cell.set(Arc::new(inner)),
            _ => panic!("only a shared mailer can be swapped"),
        }
    }

    /// `resend`, `smtp`, `log` or `none`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Shared(cell) => cell.get().kind(),
            Self::Log => "log",
            Self::Off => "none",
            Self::Smtp { .. } => "smtp",
            Self::Resend { .. } => "resend",
        }
    }

    /// Whether this mail reaches people: a provider is set up (not the log, not nothing).
    pub fn sends(&self) -> bool {
        matches!(self.kind(), "resend" | "smtp")
    }

    /// `SMTP_URL`, e.g. `smtps://user:pass@smtp.example.com` (see lettre's `from_url`).
    pub fn smtp(url: &str, from: &str) -> Result<Self, String> {
        let transport = AsyncSmtpTransport::<Tokio1Executor>::from_url(url)
            .map_err(|_| "SMTP_URL: not a valid smtp:// or smtps:// URL")?
            .build();
        Ok(Self::Smtp {
            transport,
            from: parse_from(from)?,
        })
    }

    pub fn resend(api_key: &str, from: &str) -> Result<Self, String> {
        Self::resend_at(RESEND_API, api_key, from)
    }

    /// `resend` against another endpoint, for tests.
    pub fn resend_at(endpoint: &str, api_key: &str, from: &str) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        Ok(Self::Resend {
            client,
            endpoint: endpoint.into(),
            api_key: api_key.into(),
            from: parse_from(from)?,
        })
    }

    async fn deliver(&self, mail: Outgoing<'_>) -> Result<(), String> {
        if let Self::Shared(cell) = self {
            let inner = cell.get();
            return Box::pin(inner.deliver(mail)).await;
        }
        let named = |from: &Mailbox| match mail.from_name {
            Some(name) => Mailbox::new(Some(name.to_owned()), from.email.clone()),
            None => from.clone(),
        };
        let (transport, from) = match self {
            Self::Shared(_) => unreachable!("handled above"),
            Self::Log => {
                tracing::info!(
                    to = mail.to,
                    reply_to = mail.reply_to,
                    subject = mail.subject,
                    body = mail.text,
                    "MAIL_LOG: logging mail instead of sending"
                );
                return Ok(());
            }
            Self::Off => return Err(super::NOT_SET_UP.into()),
            Self::Smtp { transport, from } => (transport, named(from)),
            Self::Resend {
                client,
                endpoint,
                api_key,
                from,
            } => {
                let mut body = serde_json::json!({
                    "from": named(from).to_string(),
                    "to": [mail.to],
                    "subject": mail.subject,
                    "text": mail.text,
                });
                if !mail.headers.is_empty() {
                    let headers: serde_json::Map<String, serde_json::Value> = mail
                        .headers
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone().into()))
                        .collect();
                    body["headers"] = headers.into();
                }
                if let Some(r) = mail.reply_to {
                    body["reply_to"] = r.into();
                }
                if let Some(page) = mail.html {
                    body["html"] = page.into();
                }
                let res = client
                    .post(endpoint)
                    .bearer_auth(api_key)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| {
                        let kind = if e.is_timeout() {
                            "timeout"
                        } else {
                            "connection"
                        };
                        format!("resend {kind}")
                    })?;
                let status = res.status();
                return if status.is_success() {
                    Ok(())
                } else {
                    Err(format!("resend status {}", status.as_u16()))
                };
            }
        };
        let message = smtp_message(from, &mail)?;
        transport.send(message).await.map(|_| ()).map_err(|e| {
            let kind = if e.is_permanent() {
                "permanent"
            } else if e.is_transient() {
                "transient"
            } else if e.is_timeout() {
                "timeout"
            } else if e.is_tls() {
                "tls"
            } else {
                "connection"
            };
            let code = e.status().map(|c| c.to_string()).unwrap_or_default();
            format!("smtp {kind} {code}").trim_end().to_owned()
        })
    }
}

/// Errors name the failure kind and status code only, never the recipient, body or key.
impl Transport for Mailer {
    async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
        let to = email
            .to()
            .first()
            .ok_or_else(|| laravel::Error::msg("recipient is not a mailbox"))?;
        // A newsletter says who it is from; any other mail is from the address alone.
        let list = email
            .headers()
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("List-Unsubscribe"));
        self.deliver(Outgoing {
            to: to.email(),
            reply_to: email.reply_to().first().map(|a| a.email()),
            subject: email.subject(),
            text: email.text().unwrap_or_default(),
            html: email.html(),
            from_name: if list { email.from().name() } else { None },
            headers: email.headers(),
        })
        .await
        .map(|()| SentMessage::default())
        .map_err(laravel::Error::msg)
    }
}

/// The message the SMTP transport sends.
fn smtp_message(from: Mailbox, mail: &Outgoing<'_>) -> Result<Message, String> {
    let to = mail.to.parse().map_err(|_| "recipient is not a mailbox")?;
    let mut message = Message::builder().from(from).to(to).subject(mail.subject);
    if let Some(r) = mail.reply_to {
        message = message.reply_to(r.parse().map_err(|_| "reply-to is not a mailbox")?);
    }
    for (name, value) in mail.headers {
        let name = HeaderName::new_from_ascii(name.clone()).map_err(|_| "header name")?;
        message = message.raw_header(HeaderValue::new(name, value.clone()));
    }
    let text = mail.text.to_owned();
    let message = match mail.html {
        Some(page) => message.multipart(MultiPart::alternative_plain_html(text, page.to_owned())),
        None => message.body(text),
    };
    message.map_err(|_| "message did not build".to_owned())
}

/// Whether `from` is a sender address (`hello@example.com` or `Name <hello@example.com>`).
pub fn valid_from(from: &str) -> bool {
    from.parse::<Mailbox>().is_ok()
}

fn parse_from(from: &str) -> Result<Mailbox, String> {
    from.parse()
        .map_err(|_| format!("MAIL_FROM: not a mailbox: {from}"))
}

#[cfg(test)]
mod tests {
    use lettre::message::Mailbox;

    use super::{smtp_message, Outgoing};

    fn mail<'a>(headers: &'a [(String, String)], html: Option<&'a str>) -> Outgoing<'a> {
        Outgoing {
            to: "a@example.com",
            reply_to: None,
            subject: "Hi",
            text: "T",
            html,
            from_name: None,
            headers,
        }
    }

    #[test]
    fn a_name_cannot_leave_its_quotes_whatever_it_holds() {
        let from: Mailbox = "login@example.com".parse().unwrap();
        let tricky = "Ann \"x\" \\ <evil@example.com>, Bob";
        let named = Mailbox::new(Some(tricky.to_owned()), from.email.clone());
        // What Resend gets: the quotes and the backslash escaped inside one quoted name.
        assert_eq!(
            named.to_string(),
            "\"Ann \\\"x\\\" \\\\ <evil@example.com>, Bob\" <login@example.com>"
        );
        // Over SMTP the name is one encoded word, so the header holds our address alone.
        let m = smtp_message(named, &mail(&[], None));
        let raw = String::from_utf8(m.unwrap().formatted()).unwrap();
        let header = raw.lines().find(|l| l.starts_with("From: ")).unwrap();
        assert_eq!(
            header,
            "From: =?utf-8?b?QW5uICJ4IiBcIDxldmlsQGV4YW1wbGUuY29tPiwgQm9i?= <login@example.com>"
        );
    }

    #[test]
    fn over_smtp_a_newsletter_has_the_one_click_headers_on_unbroken_lines() {
        let link = format!(
            "https://brain.test/v1/public/newsletter/unsubscribe?token={}",
            "a".repeat(64)
        );
        let headers = [
            ("List-Unsubscribe".to_owned(), format!("<{link}>")),
            (
                "List-Unsubscribe-Post".to_owned(),
                "List-Unsubscribe=One-Click".to_owned(),
            ),
        ];
        let from: Mailbox = "login@example.com".parse().unwrap();
        let message = smtp_message(from, &mail(&headers, Some("<p>T</p>")));
        let raw = String::from_utf8(message.unwrap().formatted()).unwrap();
        let unfolded = raw.replace("\r\n ", " ");
        assert!(
            unfolded.contains(&format!("List-Unsubscribe: <{link}>\r\n")),
            "{raw}"
        );
        assert!(raw.contains("List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n"));
        assert!(raw.contains("multipart/alternative"), "text and html");
    }

    #[test]
    fn a_recipient_that_is_not_a_mailbox_does_not_build() {
        let from: Mailbox = "login@example.com".parse().unwrap();
        let mut bad = mail(&[], None);
        bad.to = "not an address";
        assert_eq!(
            smtp_message(from, &bad).unwrap_err(),
            "recipient is not a mailbox"
        );
    }
}
