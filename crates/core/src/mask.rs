//! How a saved secret is shown back to an admin: never in full, only enough to tell which one is
//! in use. Two shapes, both fixed in length so the mask does not say how long the secret is.
//!
//! - `tail`: eight dots and the last four characters (`••••••••ab12`). A secret shorter than 12
//!   characters shows only the dots, because four characters would be too much of it.
//! - `url_password`: a URL with the password part replaced (`smtps://user:••••@host:465`), for a
//!   value such as an SMTP address that holds a secret inside something readable.

/// Eight dots: what a secret shows instead of itself.
pub const DOTS: &str = "••••••••";

/// The password stand-in inside a URL: four dots, always.
const URL_DOTS: &str = "••••";

/// Shortest secret that shows its last four characters.
const MIN_FOR_TAIL: usize = 12;

/// `••••••••ab12`: the dots and the last four characters of `secret`, or only the dots when it has
/// fewer than 12 characters.
pub fn tail(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() < MIN_FOR_TAIL {
        return DOTS.to_owned();
    }
    let last: String = chars[chars.len() - 4..].iter().collect();
    format!("{DOTS}{last}")
}

/// `url` with its secret part hidden: `smtps://user:pw@host:465` becomes `smtps://user:••••@host:465`.
/// A user with no password (`smtps://key@host`) is taken as the secret itself and hidden too
/// (`smtps://••••@host`). A URL with no user part is returned as it is, and a text that is not a URL
/// at all shows only the dots.
pub fn url_password(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return DOTS.to_owned();
    };
    if scheme.is_empty() {
        return DOTS.to_owned();
    }
    // The authority ends at the first `/`, `?` or `#`; the user part ends at its last `@`.
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, after) = rest.split_at(end);
    let Some((userinfo, host)) = authority.rsplit_once('@') else {
        return url.to_owned();
    };
    let user = match userinfo.split_once(':') {
        Some((user, _)) => format!("{user}:{URL_DOTS}"),
        None => URL_DOTS.to_owned(),
    };
    format!("{scheme}://{user}@{host}{after}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_secret_shows_dots_and_its_last_four() {
        assert_eq!(tail("sk_live_0123456789ab12"), "••••••••ab12");
        assert_eq!(tail("123456789012"), "••••••••9012");
    }

    #[test]
    fn a_short_secret_shows_only_the_dots() {
        assert_eq!(tail(""), DOTS);
        assert_eq!(tail("abc"), DOTS);
        assert_eq!(tail("12345678901"), DOTS, "11 characters");
    }

    #[test]
    fn the_mask_is_the_same_length_for_every_long_secret() {
        let a = tail("a".repeat(12).as_str());
        let b = tail("a".repeat(300).as_str());
        assert_eq!(a.chars().count(), 12);
        assert_eq!(b.chars().count(), 12);
    }

    #[test]
    fn it_counts_characters_not_bytes() {
        assert_eq!(tail("ééééééééééééé1234"), "••••••••1234");
        assert_eq!(tail("éééééééééé"), DOTS, "10 characters, 20 bytes");
    }

    #[test]
    fn the_password_of_a_url_is_hidden_and_the_rest_stays() {
        assert_eq!(
            url_password("smtps://user:hunter2@smtp.example.com:465"),
            "smtps://user:••••@smtp.example.com:465"
        );
        assert_eq!(
            url_password("smtp://u:p%40ss:word@mail.example.com/path?x=1"),
            "smtp://u:••••@mail.example.com/path?x=1"
        );
    }

    #[test]
    fn a_user_without_a_password_is_the_secret_and_is_hidden() {
        assert_eq!(
            url_password("smtps://AKIAEXAMPLE@smtp.example.com"),
            "smtps://••••@smtp.example.com"
        );
    }

    #[test]
    fn a_url_with_no_user_has_nothing_to_hide() {
        assert_eq!(
            url_password("smtp://smtp.example.com:25"),
            "smtp://smtp.example.com:25"
        );
    }

    #[test]
    fn an_at_sign_in_the_path_is_not_a_user() {
        assert_eq!(
            url_password("smtp://smtp.example.com/a@b"),
            "smtp://smtp.example.com/a@b"
        );
    }

    #[test]
    fn what_is_not_a_url_shows_only_the_dots() {
        assert_eq!(url_password("not a url"), DOTS);
        assert_eq!(url_password("://x"), DOTS);
    }

    #[test]
    fn the_password_never_appears_whatever_its_shape() {
        for pw in [
            "zq9",
            "pass:with:colons",
            "p@ss",
            "日本語",
            "0123456789abcdef",
        ] {
            let masked = url_password(&format!("smtps://user:{pw}@host:465"));
            assert!(!masked.contains(pw), "{masked}");
            assert!(masked.starts_with("smtps://user:••••@"), "{masked}");
        }
    }
}
