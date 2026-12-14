//! What `lists` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use socialreins_core::team;
use utoipa::ToSchema;
use uuid::Uuid;

use super::Invalid;
use crate::services::playlists;

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct ListInput {
    /// 1 to 60 characters.
    pub name: String,
    /// A live set of the team; absent for a team-wide list, or a set token's own set.
    pub social_set_id: Option<Uuid>,
    /// The description of the list's playlists, at most 1000 characters; absent is none.
    pub description: Option<String>,
    /// `public` (the default), `unlisted` or `private`.
    pub privacy: Option<String>,
}

/// Any of the three; an absent one keeps its value. Playlists that exist are updated to match.
#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct ListEdit {
    pub name: Option<String>,
    pub description: Option<String>,
    pub privacy: Option<String>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct AddPost {
    pub post_id: Uuid,
    /// 1-based; absent or past the end appends. A post already in the list moves.
    pub position: Option<i32>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct Order {
    /// Every post of the list the caller sees, each once, in the new order.
    pub post_ids: Vec<Uuid>,
}

/// A playlist description: trimmed, at most `MAX_DESCRIPTION_CHARS`, no `<` or `>` (YouTube
/// refuses them) and no control character but a line break.
fn description(raw: &str) -> Option<String> {
    let d = raw.trim();
    let ok = d.chars().count() <= playlists::MAX_DESCRIPTION_CHARS
        && !d
            .chars()
            .any(|c| "<>".contains(c) || (c.is_control() && c != '\n'));
    ok.then(|| d.to_owned())
}

/// A list name the networks take as a playlist title too.
fn list_name(raw: &str) -> Option<String> {
    team::name(raw).filter(|n| !n.contains(['<', '>']))
}

fn privacy(raw: &str) -> Option<String> {
    playlists::PRIVACIES.contains(&raw).then(|| raw.to_owned())
}

/// A list's name, description and privacy, cleaned.
pub struct Clean {
    pub name: String,
    pub description: String,
    pub privacy: String,
}

impl ListInput {
    /// The name, description and privacy, cleaned, or the rule that broke.
    pub fn validated(&self) -> Result<Clean, Invalid> {
        Ok(Clean {
            name: list_name(&self.name).ok_or(Invalid::code("invalid_name"))?,
            description: description(self.description.as_deref().unwrap_or_default())
                .ok_or(Invalid::code("invalid_description"))?,
            privacy: privacy(self.privacy.as_deref().unwrap_or("public"))
                .ok_or(Invalid::code("invalid_privacy"))?,
        })
    }
}

/// What an edit sets, cleaned; what it leaves out stays as it is.
pub struct Edited {
    pub name: Option<String>,
    pub description: Option<String>,
    pub privacy: Option<String>,
}

impl ListEdit {
    /// What the edit sets, cleaned, or the rule that broke.
    pub fn validated(&self) -> Result<Edited, Invalid> {
        Ok(Edited {
            name: self
                .name
                .as_deref()
                .map(|n| list_name(n).ok_or(Invalid::code("invalid_name")))
                .transpose()?,
            description: self
                .description
                .as_deref()
                .map(|d| description(d).ok_or(Invalid::code("invalid_description")))
                .transpose()?,
            privacy: self
                .privacy
                .as_deref()
                .map(|p| privacy(p).ok_or(Invalid::code("invalid_privacy")))
                .transpose()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str, about: Option<&str>, privacy: Option<&str>) -> ListInput {
        ListInput {
            name: name.into(),
            social_set_id: None,
            description: about.map(str::to_owned),
            privacy: privacy.map(str::to_owned),
        }
    }

    #[test]
    fn a_new_list_defaults_to_a_public_one_without_a_description() {
        let clean = input(" Launch ", None, None).validated().unwrap();
        assert_eq!(
            (
                clean.name.as_str(),
                clean.description.as_str(),
                clean.privacy.as_str()
            ),
            ("Launch", "", "public")
        );
    }

    #[test]
    fn the_name_description_and_privacy_each_name_their_rule() {
        assert_eq!(
            input("", None, None).validated().err(),
            Some(Invalid::code("invalid_name"))
        );
        assert_eq!(
            input("a<b", None, None).validated().err(),
            Some(Invalid::code("invalid_name"))
        );
        assert_eq!(
            input("x", Some("a > b"), None).validated().err(),
            Some(Invalid::code("invalid_description"))
        );
        assert_eq!(
            input("x", Some("line\nbreak is fine"), None)
                .validated()
                .map(|c| c.description)
                .ok(),
            Some("line\nbreak is fine".to_owned())
        );
        assert_eq!(
            input("x", None, Some("secret")).validated().err(),
            Some(Invalid::code("invalid_privacy"))
        );
        assert!(input("x", None, Some("unlisted")).validated().is_ok());
    }

    #[test]
    fn an_edit_checks_only_what_it_sets() {
        let edit = ListEdit {
            name: None,
            description: None,
            privacy: Some("private".into()),
        };
        let ok = edit.validated().unwrap();
        assert!(ok.name.is_none() && ok.description.is_none());
        assert_eq!(ok.privacy.as_deref(), Some("private"));
        let bad = ListEdit {
            name: Some("  ".into()),
            description: None,
            privacy: None,
        };
        assert_eq!(bad.validated().err(), Some(Invalid::code("invalid_name")));
    }
}
