//! What `labels` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use socialreins_core::team::name_up_to;
use utoipa::ToSchema;
use uuid::Uuid;

use super::Invalid;

const MAX_NAME: usize = 30;
/// The colours a label can have. Names, not values: the web app draws each in both themes.
pub const COLORS: [&str; 8] = [
    "gray", "red", "orange", "yellow", "green", "teal", "blue", "purple",
];

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct LabelInput {
    /// Required: trimmed, 1 to 30 characters, no control characters.
    #[serde(default)]
    pub name: String,
    /// One of `gray` (the default), `red`, `orange`, `yellow`, `green`, `teal`, `blue` or
    /// `purple`.
    pub color: Option<String>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct PostLabels {
    /// Every label the post carries from now on: up to 10 labels of the team, each once. `[]`
    /// takes them all off.
    #[serde(default)]
    pub label_ids: Vec<Uuid>,
}

impl LabelInput {
    /// The name and the colour (`None`: not sent), or the field that is wrong.
    pub fn validated(self) -> Result<(String, Option<String>), Invalid> {
        let name =
            name_up_to(&self.name, MAX_NAME).ok_or(Invalid::field("invalid_label", "name"))?;
        match self.color {
            Some(c) if !COLORS.contains(&c.as_str()) => {
                Err(Invalid::field("invalid_label", "color"))
            }
            c => Ok((name, c)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str, color: Option<&str>) -> LabelInput {
        LabelInput {
            name: name.into(),
            color: color.map(str::to_owned),
        }
    }

    #[test]
    fn a_label_needs_a_name_of_up_to_30_characters() {
        let ok = input("  Launch ", None).validated().unwrap();
        assert_eq!(ok, ("Launch".to_owned(), None));
        let bad = Invalid::field("invalid_label", "name");
        assert_eq!(input("", None).validated().err(), Some(bad.clone()));
        assert_eq!(
            input(&"x".repeat(31), None).validated().err(),
            Some(bad.clone())
        );
        assert!(input(&"x".repeat(30), None).validated().is_ok());
    }

    #[test]
    fn the_colour_is_one_of_the_eight_names() {
        for c in COLORS {
            assert!(input("a", Some(c)).validated().is_ok());
        }
        assert_eq!(
            input("a", Some("pink")).validated().err(),
            Some(Invalid::field("invalid_label", "color"))
        );
    }
}
