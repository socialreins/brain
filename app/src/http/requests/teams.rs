//! What `teams` accepts: the bodies and queries its handlers read.
use serde::{Deserialize, Serialize};
use socialreins_core::team;
use utoipa::ToSchema;
use uuid::Uuid;

use super::Invalid;
use crate::services::utm::Template;

#[derive(Deserialize, ToSchema)]
pub struct TeamName {
    /// 1 to 60 characters after trimming, no control characters.
    pub name: String,
    /// The team's slug from the start, with the rules of `PATCH /team/slug`. Absent, `null` or
    /// empty: none, and the team is at its code.
    pub slug: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct TeamChange {
    /// 1 to 60 characters after trimming, no control characters. Absent: unchanged.
    pub name: Option<String>,
    /// Whether posts may have a public page. Absent: unchanged.
    pub public_pages: Option<bool>,
    /// Whether public pages offer a newsletter sign-up. Absent: unchanged.
    pub newsletter: Option<bool>,
    /// Whether a member's scheduled posts need an owner's or admin's approval before they
    /// publish. Switching it off releases the posts still waiting. Absent: unchanged.
    pub require_approval: Option<bool>,
    /// Pauses (`true`) or resumes every automation of the team. Absent: unchanged.
    pub automations_paused: Option<bool>,
    /// Whether a like (or reaction) on a reply the team sent answers the comment it answers, as
    /// a reply written on the network does. An answer the comment already has stays. Absent:
    /// unchanged.
    pub likes_answer: Option<bool>,
    /// Whether the sidebar shows the number of waiting comments on its Comments entry. Absent:
    /// unchanged.
    pub nav_counts: Option<bool>,
    /// How often owners and admins are mailed the comments and mentions still waiting: `off`,
    /// `daily` or `weekly`. Anything else is `422 invalid_comment_digest`. Absent: unchanged.
    pub comment_digest: Option<String>,
    /// The team's UTM template, `on` and the defaults of `source`, `medium` and `campaign`
    /// (saved in lower case with dashes); `null` clears it. A value no tag can carry is `422
    /// invalid_utm` with the `field`. Absent: unchanged.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<crate::services::utm::Template>)]
    pub utm: Option<Option<crate::services::utm::Template>>,
    /// Whether new posts publish their links as short links with click counts (`short_links` of
    /// `POST /posts`). Posts already made keep the setting they were made with. Absent:
    /// unchanged.
    pub short_links: Option<bool>,
    /// Who the team's newsletters are from, with the postal address. `null` clears it. Absent:
    /// unchanged.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<Sender>)]
    pub newsletter_sender: Option<Option<Sender>>,
}

#[derive(Deserialize, ToSchema)]
pub struct SwitchTeam {
    pub team_id: Uuid,
}

#[derive(Deserialize, ToSchema)]
pub struct RoleChange {
    /// `owner`, `admin` or `member`. Only an owner grants or takes away `owner`.
    pub role: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewInvitation {
    pub email: String,
    /// `admin` or `member`.
    pub role: String,
    /// The Turnstile widget's token; required when `GET /auth/providers` gives a
    /// `turnstile_site_key`, else ignored.
    pub turnstile_token: Option<String>,
}

#[derive(Deserialize)]
pub struct NamedTeam {
    pub team: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct UtmPreviewInput {
    /// The text to show tagged, at most 20000 characters.
    pub text: String,
    /// The networks to show it for (up to 12).
    #[serde(default)]
    pub platforms: Vec<String>,
    /// A post's own template over the team's, as in `POST /posts`.
    pub utm: Option<crate::services::utm::Template>,
    /// A list of the team whose name is the campaign when no template names one.
    pub list_id: Option<Uuid>,
}

/// The team a destructive call is meant for, said in the body as well as by `X-Team`.
#[derive(Deserialize, ToSchema)]
pub struct TeamNamed {
    /// The code, slug (any case) or id of the team the call is meant for. Required.
    pub team: String,
}

/// A field that was sent, `null` included (an absent one stays `None` through `default`).
pub fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Deserialize::deserialize(d).map(Some)
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct Sender {
    /// The From name of the team's newsletters: 1 to 80 characters after trimming, one line,
    /// without `@`, `<`, `>`, `:` or `/` (so it cannot pass as an address or a link).
    pub name: String,
    /// The sender's postal address, shown under every newsletter as the law requires: 10 to
    /// 300 characters after trimming; it may have line breaks.
    pub address: String,
    /// The team's logo, shown above every newsletter in place of the name: a public `https`
    /// image link of at most 2000 characters, with a host and without a user name or password.
    /// `null`, an empty string or no `logo` at all means none. It is never fetched here, only
    /// put in the mail.
    pub logo: Option<String>,
}

/// The logo link as stored (the parsed URL written out, so it holds no white space or control
/// character), or `None` for one that is not a public `https` link.
fn logo(input: &str) -> Option<String> {
    let url = reqwest::Url::parse(input).ok()?;
    let public = url.scheme() == "https"
        && url.host_str().is_some_and(|h| !h.is_empty())
        && url.username().is_empty()
        && url.password().is_none();
    let url = String::from(url);
    (public && url.len() <= 2000).then_some(url)
}

/// The sender details as stored, or the field `422 invalid_sender` names.
fn sender(input: Sender) -> Result<Sender, &'static str> {
    let name = input.name.trim();
    let bad = |c: char| c.is_control() || "@<>:/".contains(c);
    if !(1..=80).contains(&name.chars().count()) || name.chars().any(bad) {
        return Err("name");
    }
    let address = input.address.replace("\r\n", "\n");
    let address = address.trim();
    if !(10..=300).contains(&address.chars().count())
        || address.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err("address");
    }
    let logo = match input.logo.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(link) => Some(logo(link).ok_or("logo")?),
    };
    Ok(Sender {
        name: name.to_owned(),
        address: address.to_owned(),
        logo,
    })
}

/// What a team change sets, cleaned: the fields it leaves out are `None`.
pub struct Cleaned {
    pub name: Option<String>,
    pub utm: Option<Option<Template>>,
    pub newsletter_sender: Option<Option<Sender>>,
}

impl TeamChange {
    /// The name, the comment digest, the UTM template and the newsletter sender, checked in that
    /// order, or the first rule broken.
    pub fn validated(&self) -> Result<Cleaned, Invalid> {
        let name = match &self.name {
            Some(n) => Some(team::name(n).ok_or(Invalid::code("invalid_name"))?),
            None => None,
        };
        if let Some(how) = &self.comment_digest {
            if !["off", "daily", "weekly"].contains(&how.as_str()) {
                return Err(Invalid::code("invalid_comment_digest"));
            }
        }
        let utm = match &self.utm {
            None => None,
            Some(u) => Some(
                u.as_ref()
                    .map(Template::normal)
                    .transpose()
                    .map_err(|field| Invalid::field("invalid_utm", field))?,
            ),
        };
        let newsletter_sender = match &self.newsletter_sender {
            None => None,
            Some(s) => Some(
                s.clone()
                    .map(sender)
                    .transpose()
                    .map_err(|field| Invalid::field("invalid_sender", field))?,
            ),
        };
        Ok(Cleaned {
            name,
            utm,
            newsletter_sender,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sender(name: &str, address: &str, logo: Option<&str>) -> Sender {
        Sender {
            name: name.into(),
            address: address.into(),
            logo: logo.map(str::to_owned),
        }
    }

    fn change() -> TeamChange {
        TeamChange {
            name: None,
            public_pages: None,
            newsletter: None,
            require_approval: None,
            automations_paused: None,
            likes_answer: None,
            nav_counts: None,
            comment_digest: None,
            utm: None,
            short_links: None,
            newsletter_sender: None,
        }
    }

    #[test]
    fn a_logo_is_a_public_https_link_with_a_host() {
        assert_eq!(
            logo("https://a.example/l.png"),
            Some("https://a.example/l.png".into())
        );
        assert_eq!(logo("http://a.example/l.png"), None);
        assert_eq!(logo("https://u:p@a.example/l.png"), None);
        assert_eq!(logo("https://u@a.example/l.png"), None);
        assert_eq!(logo("not a link"), None);
        assert_eq!(
            logo(&format!("https://a.example/{}", "x".repeat(2000))),
            None
        );
    }

    #[test]
    fn a_sender_is_cleaned_or_names_its_field() {
        let ok = super::sender(sender(" Acme ", " 1 Main Street\r\nTown ", Some(" "))).unwrap();
        assert_eq!(ok.name, "Acme");
        assert_eq!(ok.address, "1 Main Street\nTown");
        assert_eq!(ok.logo, None);
        let field = |s: Sender| super::sender(s).err();
        let addr = "10 Long Road, Town";
        assert_eq!(field(sender("", addr, None)), Some("name"));
        assert_eq!(field(sender("a@b", addr, None)), Some("name"));
        assert_eq!(field(sender("a/b", addr, None)), Some("name"));
        assert_eq!(field(sender("ok", "short", None)), Some("address"));
        assert_eq!(
            field(sender("ok", "ten chars\u{7}bad", None)),
            Some("address")
        );
        assert_eq!(
            field(sender("ok", addr, Some("http://x.example"))),
            Some("logo")
        );
    }

    #[test]
    fn a_change_is_checked_in_order_and_names_the_first_broken_rule() {
        assert!(change().validated().is_ok());
        let mut c = change();
        c.name = Some(" ".into());
        c.comment_digest = Some("never".into());
        assert_eq!(c.validated().err(), Some(Invalid::code("invalid_name")));
        c.name = Some("Team".into());
        assert_eq!(
            c.validated().err(),
            Some(Invalid::code("invalid_comment_digest"))
        );
        c.comment_digest = Some("weekly".into());
        c.newsletter_sender = Some(Some(sender("", "10 Long Road, Town", None)));
        assert_eq!(
            c.validated().err(),
            Some(Invalid::field("invalid_sender", "name"))
        );
        c.newsletter_sender = Some(None);
        let ok = c.validated().unwrap();
        assert_eq!(ok.name.as_deref(), Some("Team"));
        assert!(matches!(ok.newsletter_sender, Some(None)));
    }
}
