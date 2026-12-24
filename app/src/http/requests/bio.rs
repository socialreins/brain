//! What `bio` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use socialreins_core::bio;
use std::collections::HashSet;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::Invalid;

#[derive(Deserialize, IntoParams)]
pub struct SetQuery {
    /// The set whose page it is; absent: the team's default set.
    pub social_set_id: Option<Uuid>,
}

#[derive(Deserialize, ToSchema)]
pub struct BioLinkInput {
    /// A button already on the page keeps its count when its `id` is sent back; any other id,
    /// or none, makes a new one.
    pub id: Option<Uuid>,
    /// 1 to 80 characters on one line.
    pub label: String,
    /// A public `https` link of at most 2048 bytes: not `http`, not an address, not `localhost`.
    pub url: String,
    pub image_url: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct BioInput {
    /// A live set of the team; absent: its default set.
    pub social_set_id: Option<Uuid>,
    /// The address, 3 to 32 of `a-z`, `0-9` and `-`, saved in lower case. A reserved or blocked
    /// word is `422 invalid_handle` (`reason`: `reserved`, `length`, `characters`, `blocked`);
    /// one another page has is `409 handle_taken`.
    pub handle: String,
    /// The brand name, 1 to 80 characters on one line.
    pub title: String,
    /// A line or two about the brand, up to 300 characters.
    #[serde(default)]
    pub bio: String,
    /// A public `https` picture.
    pub avatar_url: Option<String>,
    /// `true` puts the page on the web.
    #[serde(default)]
    pub enabled: bool,
    /// `true` lists the set's latest published posts under the buttons. Absent: as it was (off
    /// on a new page).
    pub latest_posts: Option<bool>,
    /// At most 30, in the order they show. The whole list is replaced: a button left out is
    /// deleted with its count.
    #[serde(default)]
    pub links: Vec<BioLinkInput>,
}

fn yes() -> bool {
    true
}

/// A button as saved: its id (when it has one), label, link, picture and switch.
pub type Button = (Option<Uuid>, String, String, Option<String>, bool);

/// What a valid input is saved as.
pub struct Clean {
    pub handle: String,
    pub title: String,
    pub bio: String,
    pub avatar: Option<String>,
    pub links: Vec<Button>,
}

fn bad(field: &str) -> Invalid {
    Invalid::at("invalid_bio", field.to_owned())
}

fn picture(url: &Option<String>, field: &str) -> Result<Option<String>, Invalid> {
    match url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        None => Ok(None),
        Some(u) if bio::public_https(u) => Ok(Some(u.to_owned())),
        Some(_) => Err(bad(field)),
    }
}

impl BioInput {
    /// The page as it is saved, or the rule broken: `invalid_handle` with its `reason`, else
    /// `invalid_bio` with the `field` (a button's as `links.<n>.<field>`).
    pub fn validated(&self) -> Result<Clean, Invalid> {
        let handle = bio::handle(&self.handle).map_err(|r| Invalid::reason("invalid_handle", r))?;
        let title = bio::line(&self.title, bio::MAX_TITLE, false).ok_or_else(|| bad("title"))?;
        let about = bio::about(&self.bio).ok_or_else(|| bad("bio"))?;
        let avatar = picture(&self.avatar_url, "avatar_url")?;
        if self.links.len() > bio::MAX_LINKS {
            return Err(bad("links"));
        }
        let mut seen = HashSet::new();
        let mut links = Vec::new();
        for (i, l) in self.links.iter().enumerate() {
            let at = |f: &str| format!("links.{}.{f}", i + 1);
            if l.id.is_some_and(|id| !seen.insert(id)) {
                return Err(bad(&at("id")));
            }
            let label =
                bio::line(&l.label, bio::MAX_LABEL, false).ok_or_else(|| bad(&at("label")))?;
            let url = l.url.trim();
            if !bio::public_https(url) {
                return Err(bad(&at("url")));
            }
            let image = picture(&l.image_url, &at("image_url"))?;
            links.push((l.id, label, url.to_owned(), image, l.enabled));
        }
        Ok(Clean {
            handle,
            title,
            bio: about,
            avatar,
            links,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(label: &str, url: &str) -> BioLinkInput {
        BioLinkInput {
            id: None,
            label: label.into(),
            url: url.into(),
            image_url: None,
            enabled: true,
        }
    }

    fn page(links: Vec<BioLinkInput>) -> BioInput {
        BioInput {
            social_set_id: None,
            handle: "Acme-Co".into(),
            title: " Acme ".into(),
            bio: "About us".into(),
            avatar_url: None,
            enabled: true,
            latest_posts: None,
            links,
        }
    }

    fn field(i: Invalid) -> String {
        i.field.map(str::to_owned).or(i.at).unwrap_or_default()
    }

    #[test]
    fn a_page_is_saved_with_a_lower_case_handle_and_trimmed_buttons() {
        let ok = page(vec![link(" Shop ", " https://shop.example/x ")])
            .validated()
            .unwrap();
        assert_eq!((ok.handle.as_str(), ok.title.as_str()), ("acme-co", "Acme"));
        assert_eq!(ok.links[0].1, "Shop");
        assert_eq!(ok.links[0].2, "https://shop.example/x");
    }

    #[test]
    fn a_bad_handle_gives_its_reason() {
        let mut p = page(vec![]);
        p.handle = "a".into();
        let err = p.validated().err().unwrap();
        assert_eq!(err.code, "invalid_handle");
        assert!(err.reason.is_some());
    }

    #[test]
    fn a_button_is_named_by_its_position() {
        let bad_url = page(vec![
            link("ok", "https://a.example"),
            link("x", "http://a.example"),
        ]);
        assert_eq!(field(bad_url.validated().err().unwrap()), "links.2.url");
        let bad_label = page(vec![link("", "https://a.example")]);
        assert_eq!(field(bad_label.validated().err().unwrap()), "links.1.label");
        let id = Uuid::nil();
        let mut twice = page(vec![
            link("a", "https://a.example"),
            link("b", "https://b.example"),
        ]);
        twice.links[0].id = Some(id);
        twice.links[1].id = Some(id);
        assert_eq!(field(twice.validated().err().unwrap()), "links.2.id");
        let mut pic = page(vec![link("a", "https://a.example")]);
        pic.links[0].image_url = Some("http://x.example/p.png".into());
        assert_eq!(field(pic.validated().err().unwrap()), "links.1.image_url");
    }

    #[test]
    fn the_title_the_bio_the_avatar_and_the_count_have_their_own_rules() {
        let mut p = page(vec![]);
        p.title = " ".into();
        assert_eq!(field(p.validated().err().unwrap()), "title");
        let mut p = page(vec![]);
        p.bio = "x".repeat(301);
        assert_eq!(field(p.validated().err().unwrap()), "bio");
        let mut p = page(vec![]);
        p.avatar_url = Some("ftp://x.example/a.png".into());
        assert_eq!(field(p.validated().err().unwrap()), "avatar_url");
        let many = (0..=bio::MAX_LINKS)
            .map(|i| link("a", &format!("https://a.example/{i}")))
            .collect();
        assert_eq!(field(page(many).validated().err().unwrap()), "links");
    }
}
