//! Link in bio: what a page and its buttons may hold. Pure checks; `controllers::bio` saves.

use crate::{post::https_url, team};

/// Buttons on one page.
pub const MAX_LINKS: usize = 30;
pub const MAX_TITLE: usize = 80;
pub const MAX_BIO: usize = 300;
pub const MAX_LABEL: usize = 80;

/// A handle: the team slug rules (3 to 32 of `a-z`, `0-9` and `-`, not reserved, no blocked
/// word, nothing with `socialreins` in it), as `/l/<handle>`. The error is `team::slug`'s
/// reason: `reserved`, `length`, `characters` or `blocked`.
pub fn handle(raw: &str) -> Result<String, &'static str> {
    team::slug(raw)
}

/// `raw` trimmed, one line, 1 to `max` characters (0 when `blank_ok`), no control characters.
pub fn line(raw: &str, max: usize, blank_ok: bool) -> Option<String> {
    let text = raw.trim();
    let n = text.chars().count();
    let fits = n <= max && (n > 0 || blank_ok);
    (fits && !text.chars().any(char::is_control)).then(|| text.to_owned())
}

/// The about text: like `line`, but line breaks may stay.
pub fn about(raw: &str) -> Option<String> {
    let text = raw.trim();
    let ok = text.chars().count() <= MAX_BIO
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r'));
    ok.then(|| text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// Whether a request with this `User-Agent` is a person's click: not empty, and no crawler or
/// link-preview fetcher (a chat app unfurling the page, a search bot), which would otherwise
/// count every time a link is pasted.
pub fn is_visit(user_agent: Option<&str>) -> bool {
    const BOTS: &[&str] = &[
        "bot",
        "crawl",
        "spider",
        "slurp",
        "preview",
        "unfurl",
        "fetch",
        "scan",
        "monitor",
        "facebookexternalhit",
        "whatsapp",
        "telegram",
        "slack",
        "discord",
        "skype",
        "embedly",
        "curl",
        "wget",
        "python-requests",
        "go-http-client",
        "okhttp",
        "headless",
        "lighthouse",
    ];
    let ua = user_agent.unwrap_or_default().trim().to_ascii_lowercase();
    !ua.is_empty() && !BOTS.iter().any(|b| ua.contains(b))
}

/// A destination or picture: a public `https` link, at most 2048 bytes. A host that is not on the
/// public web (`localhost`, an address, a name without a dot or ending `.local`, `.internal`,
/// `.localhost`) is refused, so a page cannot aim a visitor's browser at their own network.
pub fn public_https(url: &str) -> bool {
    if !https_url(url) {
        return false;
    }
    let rest = &url["https://".len()..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once(':').map_or(authority, |(h, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            authority
        }
    });
    let host = host.to_ascii_lowercase();
    let internal = [
        "localhost",
        "local",
        "internal",
        "localdomain",
        "home",
        "lan",
    ];
    // Letters, digits, hyphens and dots only: a `\` (a browser reads it as `/`), `%2e`, an
    // IPv6 bracket or a non-ASCII dot is not a name this check can vouch for. The last label
    // must be a word (or `xn--`), which also refuses `0x7f.0.0.1` and `127.0.0.1`.
    let plain = host
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
    let tld = host.rsplit('.').next().unwrap_or_default();
    let word =
        tld.len() >= 2 && (tld.bytes().all(|b| b.is_ascii_lowercase()) || tld.starts_with("xn--"));
    plain
        && word
        && host.contains('.')
        && !host.starts_with('.')
        && !host.contains("..")
        && !internal.contains(&tld)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_follow_the_slug_rules_and_the_reserved_list() {
        assert_eq!(handle(" Acme-Coffee "), Ok("acme-coffee".into()));
        assert_eq!(handle("admin"), Err("reserved"));
        assert_eq!(handle("my-socialreins"), Err("reserved"));
        assert_eq!(handle("ab"), Err("length"));
        assert_eq!(handle("a_b_c"), Err("characters"));
        assert_eq!(handle("-abc"), Err("characters"));
        assert!(handle("l").is_err());
    }

    #[test]
    fn only_a_browser_counts_as_a_visit() {
        for ua in [
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148 Safari/604.1",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) Gecko/20100101 Firefox/121.0",
        ] {
            assert!(is_visit(Some(ua)), "{ua}");
        }
        for ua in [
            "Slackbot-LinkExpanding 1.0 (+https://api.slack.com/robots)",
            "facebookexternalhit/1.1 (+http://www.facebook.com/externalhit_uatext.php)",
            "WhatsApp/2.23.20.0 A",
            "TelegramBot (like TwitterBot)",
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
            "Twitterbot/1.0",
            "Discordbot/2.0",
            "LinkedInBot/1.0",
            "curl/8.4.0",
            "Mozilla/5.0 (compatible; bingbot/2.0)",
            "   ",
        ] {
            assert!(!is_visit(Some(ua)), "{ua}");
        }
        assert!(!is_visit(None));
    }

    #[test]
    fn text_is_trimmed_one_line_and_bounded() {
        assert_eq!(line("  Shop  ", 80, false).as_deref(), Some("Shop"));
        assert_eq!(line("  ", 80, false), None);
        assert_eq!(line("  ", 80, true).as_deref(), Some(""));
        assert_eq!(line("a\nb", 80, false), None);
        assert_eq!(line(&"a".repeat(81), 80, false), None);
        assert!(line(&"é".repeat(80), 80, false).is_some());
        assert_eq!(about("a\r\nb").as_deref(), Some("a\nb"));
        assert_eq!(about("a\u{7}b"), None);
        assert_eq!(about(&"a".repeat(301)), None);
    }

    #[test]
    fn only_public_https_links_are_taken() {
        for ok in [
            "https://example.com",
            "https://shop.example.co.uk/a?b=1#c",
            "https://example.com:8443/x",
        ] {
            assert!(public_https(ok), "{ok}");
        }
        for bad in [
            "http://example.com",
            "javascript:alert(1)",
            "data:text/html,x",
            "https://",
            "https://localhost/x",
            "https://127.0.0.1/x",
            "https://10.0.0.5",
            "https://[::1]/x",
            "https://intranet/x",
            "https://printer.local/x",
            "https://user:pw@example.com",
            "https://example.com/a b",
            "https://example.",
            "//example.com",
            // What a browser reads as an address although the check's slicing does not:
            "https://127.0.0.1\\.example.com/",
            "https://0x7f.0.0.1/",
            "https://127%2e0.0.1/",
            "https://2130706433.com.0/",
            "https://[::1]:8080/x",
            "https://exam\u{ff0e}ple.com/",
            "https://example..com/",
            "https://.example.com/",
        ] {
            assert!(!public_https(bad), "{bad}");
        }
        assert!(!public_https(&format!(
            "https://example.com/{}",
            "a".repeat(2100)
        )));
    }
}
