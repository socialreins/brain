//! `POST /v1/contact`: what the contact form sends and what is checked, in the order brain has
//! always checked it (name, email, message).
use axum::http::StatusCode;
use serde::Deserialize;
use utoipa::ToSchema;

use crate::http::reply::{error, Reply};

const MAX_NAME_LEN: usize = 100;
const MAX_MESSAGE_LEN: usize = 5000;

#[derive(Deserialize, ToSchema)]
pub struct NewMessage {
    /// 1 to 100 characters, one line.
    pub name: String,
    /// Where the reply goes: the mail's `Reply-To`.
    pub email: String,
    /// 1 to 5000 characters.
    pub message: String,
    /// The Turnstile widget's token; required when `GET /auth/providers` gives a
    /// `turnstile_site_key`, else ignored.
    pub turnstile_token: Option<String>,
}

/// A message that passed every check.
pub struct Checked {
    pub name: String,
    pub email: String,
    pub message: String,
    pub turnstile_token: Option<String>,
}

impl NewMessage {
    /// `422 invalid_name`, `invalid_email` or `invalid_message`, the first that applies.
    pub fn validate(self) -> Result<Checked, Reply> {
        let invalid = |code| error(StatusCode::UNPROCESSABLE_ENTITY, code);
        let name = self.name.trim();
        // No CR or LF: the name goes into the subject header.
        if name.is_empty() || name.chars().count() > MAX_NAME_LEN || name.contains(['\r', '\n']) {
            return Err(invalid("invalid_name"));
        }
        let email = (!self.email.contains(['\r', '\n']))
            .then(|| socialreins_core::email::normalize(&self.email))
            .flatten();
        let Some(email) = email else {
            return Err(invalid("invalid_email"));
        };
        let message = self.message.trim();
        if message.is_empty() || message.chars().count() > MAX_MESSAGE_LEN {
            return Err(invalid("invalid_message"));
        }
        Ok(Checked {
            name: name.to_owned(),
            email,
            message: message.to_owned(),
            turnstile_token: self.turnstile_token,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(name: &str, email: &str, message: &str) -> NewMessage {
        NewMessage {
            name: name.into(),
            email: email.into(),
            message: message.into(),
            turnstile_token: None,
        }
    }

    fn code(r: Result<Checked, Reply>) -> String {
        let (status, axum::Json(body)) = r.err().expect("rejected");
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        body["error"].as_str().expect("code").to_owned()
    }

    #[test]
    fn a_good_message_is_trimmed() {
        let ok = message("  Ada ", "Ada@Example.com", " hi \n")
            .validate()
            .unwrap_or_else(|_| panic!("valid"));
        assert_eq!(
            (ok.name.as_str(), ok.email.as_str(), ok.message.as_str()),
            ("Ada", "ada@example.com", "hi")
        );
    }

    #[test]
    fn the_name_is_one_line_of_1_to_100_characters() {
        assert_eq!(code(message("", "a@b.co", "x").validate()), "invalid_name");
        assert_eq!(
            code(message("  ", "a@b.co", "x").validate()),
            "invalid_name"
        );
        assert_eq!(
            code(message("a\nb", "a@b.co", "x").validate()),
            "invalid_name"
        );
        assert_eq!(
            code(message("a\rb", "a@b.co", "x").validate()),
            "invalid_name"
        );
        assert_eq!(
            code(message(&"a".repeat(101), "a@b.co", "x").validate()),
            "invalid_name"
        );
        assert!(message(&"é".repeat(100), "a@b.co", "x").validate().is_ok());
    }

    #[test]
    fn the_email_is_normalised_and_has_no_line_breaks() {
        assert_eq!(code(message("a", "nope", "x").validate()), "invalid_email");
        assert_eq!(
            code(message("a", "a@b.co\nbcc: c@d.co", "x").validate()),
            "invalid_email"
        );
    }

    #[test]
    fn the_message_is_1_to_5000_characters() {
        assert_eq!(
            code(message("a", "a@b.co", " ").validate()),
            "invalid_message"
        );
        assert_eq!(
            code(message("a", "a@b.co", &"m".repeat(5001)).validate()),
            "invalid_message"
        );
        assert!(message("a", "a@b.co", &"m".repeat(5000)).validate().is_ok());
    }

    #[test]
    fn the_first_failing_check_wins() {
        assert_eq!(code(message("", "nope", "").validate()), "invalid_name");
        assert_eq!(code(message("a", "nope", "").validate()), "invalid_email");
    }
}
