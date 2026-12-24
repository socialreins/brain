//! What `chat_channels` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

use super::Invalid;
use crate::services::chat::{self, EVENTS};

#[derive(Deserialize, ToSchema)]
pub struct NewChannel {
    /// `slack` (a `https://hooks.slack.com/services/...` URL), `discord` (a
    /// `https://discord.com/api/webhooks/...` URL) or `telegram` (your own bot's
    /// `https://api.telegram.org/bot<token>/sendMessage?chat_id=<chat>`).
    pub kind: String,
    /// A label for the list, 1 to 60 characters.
    pub name: String,
    /// The channel's incoming webhook URL, at most 2000 characters.
    pub url: String,
    pub events: Vec<String>,
    #[serde(default)]
    pub snippets: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct ChannelPatch {
    pub name: Option<String>,
    pub events: Option<Vec<String>>,
    pub snippets: Option<bool>,
}

/// The picked events, each known, once, in the API's order; `None` when one is not known.
fn events_of(picked: &[String]) -> Option<Vec<String>> {
    if picked.iter().any(|e| !EVENTS.contains(&e.as_str())) {
        return None;
    }
    Some(
        EVENTS
            .iter()
            .filter(|e| picked.iter().any(|p| p == *e))
            .map(|e| (*e).to_owned())
            .collect(),
    )
}

/// A label: 1 to 60 characters, one line.
fn name_of(raw: &str) -> Option<String> {
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (1..=60).contains(&name.chars().count()).then_some(name)
}

const INVALID_BODY: Invalid = Invalid::code("invalid_body");

impl NewChannel {
    /// The cleaned name and events, once the kind is known and both are right. The URL is
    /// checked by the handler: it depends on the webhook settings.
    pub fn validated(&self) -> Result<(String, Vec<String>), Invalid> {
        if !chat::valid_kind(&self.kind) {
            return Err(Invalid::code("invalid_kind"));
        }
        match (name_of(&self.name), events_of(&self.events)) {
            (Some(name), Some(events)) => Ok((name, events)),
            _ => Err(INVALID_BODY),
        }
    }
}

impl ChannelPatch {
    /// The cleaned name and events that were sent (`None`: not sent).
    pub fn validated(&self) -> Result<(Option<String>, Option<Vec<String>>), Invalid> {
        let name = self
            .name
            .as_deref()
            .map(|n| name_of(n).ok_or(INVALID_BODY))
            .transpose()?;
        let events = self
            .events
            .as_deref()
            .map(|e| events_of(e).ok_or(INVALID_BODY))
            .transpose()?;
        Ok((name, events))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(kind: &str, name: &str, events: &[&str]) -> NewChannel {
        NewChannel {
            kind: kind.into(),
            name: name.into(),
            url: String::new(),
            events: events.iter().map(|e| (*e).to_owned()).collect(),
            snippets: false,
        }
    }

    #[test]
    fn a_name_is_one_line_of_up_to_60_characters() {
        assert_eq!(name_of("  Team \n  alerts "), Some("Team alerts".into()));
        assert_eq!(name_of("   "), None);
        assert_eq!(name_of(&"x".repeat(61)), None);
        assert!(name_of(&"x".repeat(60)).is_some());
    }

    #[test]
    fn events_come_back_once_each_in_the_apis_order() {
        let known: Vec<String> = EVENTS.iter().rev().map(|e| (*e).to_owned()).collect();
        let doubled = [known.clone(), known].concat();
        let got = events_of(&doubled).unwrap();
        let want: Vec<String> = EVENTS.iter().map(|e| (*e).to_owned()).collect();
        assert_eq!(got, want);
        assert_eq!(events_of(&["nope".to_owned()]), None);
        assert_eq!(events_of(&[]), Some(vec![]));
    }

    #[test]
    fn a_new_channel_names_the_kind_before_the_body() {
        assert_eq!(
            channel("sms", "", &[]).validated().err(),
            Some(Invalid::code("invalid_kind"))
        );
        assert_eq!(
            channel("slack", "", &[]).validated().err(),
            Some(INVALID_BODY)
        );
        assert_eq!(
            channel("slack", "ok", &["nope"]).validated().err(),
            Some(INVALID_BODY)
        );
        let (name, events) = channel("discord", " ok ", &[]).validated().unwrap();
        assert_eq!((name.as_str(), events.len()), ("ok", 0));
    }

    #[test]
    fn a_patch_checks_only_what_it_sends() {
        let none = ChannelPatch {
            name: None,
            events: None,
            snippets: Some(true),
        };
        assert_eq!(none.validated(), Ok((None, None)));
        let bad = ChannelPatch {
            name: Some(" ".into()),
            events: None,
            snippets: None,
        };
        assert_eq!(bad.validated(), Err(INVALID_BODY));
        let bad_events = ChannelPatch {
            name: None,
            events: Some(vec!["nope".into()]),
            snippets: None,
        };
        assert_eq!(bad_events.validated(), Err(INVALID_BODY));
    }
}
