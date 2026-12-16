//! Boot warnings about `BRAIN_URL` and `WEB_URL`, the commonest reason sign-in and OAuth fail on a
//! self-hosted install: the emailed link and every redirect URI are built from `BRAIN_URL`, and the
//! session cookie is shared by the two addresses only when they are one site. Warnings only, never
//! a failed boot (a lab or an unusual layout may be right).
//!
//! No Public Suffix List is vendored: `registrable` is a small, conservative rule (the usual
//! `co.uk` style endings plus the hosting suffixes self-hosters really meet) and the one check
//! that needs it warns only when the two hosts clearly differ.
use std::net::IpAddr;

use webauthn_rs::prelude::Url;

use super::warning::ConfigWarning;

/// Hosting domains where each customer gets a label of their own under a shared name: their
/// registrable domain is one label more than the suffix, so `a.up.railway.app` and
/// `b.up.railway.app` are different sites. Longest match wins.
const HOSTING_SUFFIXES: &[&str] = &[
    "up.railway.app",
    "railway.app",
    "vercel.app",
    "netlify.app",
    "onrender.com",
    "fly.dev",
    "herokuapp.com",
    "pages.dev",
    "workers.dev",
    "github.io",
    "web.app",
    "firebaseapp.com",
    "run.app",
    "appspot.com",
    "azurewebsites.net",
    "ngrok.app",
    "ngrok-free.app",
    "ngrok.io",
    "trycloudflare.com",
    "loca.lt",
];

/// Second-level labels that make a two-letter ending a suffix of its own (`co.uk`, `com.au`).
const SECOND_LEVEL: &[&str] = &[
    "co", "com", "org", "net", "gov", "edu", "ac", "ne", "or", "go",
];

/// The lowercase host of `url` without port, userinfo or IPv6 brackets.
pub fn host(url: &str) -> Option<String> {
    let host = Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    Some(host.trim_matches(['[', ']']).to_owned())
}

/// Whether `host` is the machine itself, the default of an unset `BRAIN_URL` or `WEB_URL`
/// (`localhost`, `127.0.0.0/8`, `::1`, `0.0.0.0`). A private address such as `192.168.1.5` is a
/// real choice and not local in this sense.
pub fn is_local(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified(),
        Err(_) => host == "localhost" || host.ends_with(".localhost"),
    }
}

/// The registrable domain of `host`: the name a cookie domain or an organisation stops at.
/// An address or a one-label name is its own.
pub fn registrable(host: &str) -> String {
    if host.parse::<IpAddr>().is_ok() {
        return host.to_owned();
    }
    let labels: Vec<&str> = host.split('.').collect();
    let suffix = HOSTING_SUFFIXES
        .iter()
        .filter(|s| host == **s || host.ends_with(&format!(".{s}")))
        .max_by_key(|s| s.len());
    let keep = if let Some(suffix) = suffix {
        suffix.split('.').count() + 1
    } else {
        let n = labels.len();
        if n >= 3 && labels[n - 1].len() == 2 && SECOND_LEVEL.contains(&labels[n - 2]) {
            3
        } else {
            2
        }
    };
    labels[labels.len().saturating_sub(keep)..].join(".")
}

/// Whether two hosts are one site: the same host, one a subdomain of the other, or one
/// registrable domain.
pub fn same_site(a: &str, b: &str) -> bool {
    a == b
        || a.ends_with(&format!(".{b}"))
        || b.ends_with(&format!(".{a}"))
        || registrable(a) == registrable(b)
}

/// What `Config::warnings` says about the two addresses. `on_railway` is `RAILWAY_ENVIRONMENT`
/// being set, `trust_proxy` is `TRUST_PROXY=true` and `brain_proxy` is `BRAIN_PROXY_URL` being set
/// (the web app then reaches brain through its own address, so the two need not share a domain).
pub fn warnings(
    brain_url: &str,
    web_url: &str,
    on_railway: bool,
    trust_proxy: bool,
    brain_proxy: bool,
) -> Vec<ConfigWarning> {
    let mut out = Vec::new();
    let brain = host(brain_url);
    let web = host(web_url);
    let local = |h: &Option<String>| h.as_deref().is_some_and(is_local);
    let away = |h: &Option<String>| h.as_deref().is_some_and(|h| !is_local(h));
    // Any sign this is not a laptop: a platform, a proxy in front, or the other address being real.
    let signs = on_railway || trust_proxy || away(&brain) || away(&web);
    if signs {
        for (name, h) in [("BRAIN_URL", &brain), ("WEB_URL", &web)] {
            if let (true, Some(host)) = (local(h), h) {
                out.push(ConfigWarning::new(
                    if name == "BRAIN_URL" {
                        "brain_url_local"
                    } else {
                        "web_url_local"
                    },
                    format!(
                        "{name} still points at {host}, the default, but this server is not running locally: emailed sign-in links and OAuth redirect URIs will point there. Set {name} to its public address"
                    ),
                ));
            }
        }
    }
    if trust_proxy && web_url.starts_with("http://") {
        out.push(ConfigWarning::new("web_url_http", "WEB_URL is http:// while TRUST_PROXY=true (a proxy is in front, which normally serves https): the session cookie is then not marked Secure and sign-in may fail in the browser. Use the https:// address"));
    }
    if let (Some(brain), Some(web)) = (&brain, &web) {
        if !brain_proxy && !is_local(brain) && !is_local(web) && !same_site(web, brain) {
            out.push(ConfigWarning::new(
                "urls_not_one_domain",
                format!(
                    "WEB_URL ({web}) and BRAIN_URL ({brain}) are not on one registrable domain and BRAIN_PROXY_URL is not set: the browser will not send the session cookie to both, so sign-in will not stick. Put both on one domain (app.example.com and api.example.com), or set BRAIN_PROXY_URL on the web app so it is the only public address"
                ),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(brain: &str, web: &str, rail: bool, trust: bool, proxy: bool) -> Vec<String> {
        warnings(brain, web, rail, trust, proxy)
            .into_iter()
            .map(|w| w.text)
            .collect()
    }

    #[test]
    fn hosts_are_read_without_port_userinfo_or_brackets() {
        assert_eq!(
            host("https://User:pw@API.Example.com:8443/x").as_deref(),
            Some("api.example.com")
        );
        assert_eq!(host("http://[::1]:8080").as_deref(), Some("::1"));
        assert_eq!(host("nonsense"), None);
    }

    #[test]
    fn local_is_the_machine_itself_not_a_private_network() {
        for h in [
            "localhost",
            "app.localhost",
            "127.0.0.1",
            "127.9.9.9",
            "::1",
            "0.0.0.0",
        ] {
            assert!(is_local(h), "{h}");
        }
        for h in [
            "192.168.1.5",
            "10.0.0.2",
            "example.com",
            "localhost.example.com",
            "mylocalhost",
        ] {
            assert!(!is_local(h), "{h}");
        }
    }

    #[test]
    fn the_registrable_domain_follows_a_conservative_rule() {
        for (host, want) in [
            ("app.example.com", "example.com"),
            ("example.com", "example.com"),
            ("a.b.example.com", "example.com"),
            ("shop.example.co.uk", "example.co.uk"),
            ("example.com.au", "example.com.au"),
            ("web-prod.up.railway.app", "web-prod.up.railway.app"),
            ("x.web-prod.up.railway.app", "web-prod.up.railway.app"),
            ("brain.up.railway.app", "brain.up.railway.app"),
            ("mine.vercel.app", "mine.vercel.app"),
            ("mine.fly.dev", "mine.fly.dev"),
            ("203.0.113.9", "203.0.113.9"),
            ("localhost", "localhost"),
        ] {
            assert_eq!(registrable(host), want, "{host}");
        }
    }

    #[test]
    fn two_hosts_are_one_site_when_one_contains_the_other_or_they_share_a_domain() {
        assert!(same_site("app.example.com", "api.example.com"));
        assert!(same_site("example.com", "api.example.com"));
        assert!(same_site("a.example.co.uk", "b.example.co.uk"));
        assert!(!same_site("a.example.com", "a.example.org"));
        assert!(!same_site("one.up.railway.app", "two.up.railway.app"));
        assert!(!same_site("one.vercel.app", "two.vercel.app"));
        assert!(same_site("203.0.113.9", "203.0.113.9"));
        assert!(!same_site("203.0.113.9", "203.0.113.10"));
    }

    #[test]
    fn a_laptop_install_has_no_warning() {
        assert!(w(
            "http://localhost:8080",
            "http://localhost:3000",
            false,
            false,
            false
        )
        .is_empty());
    }

    #[test]
    fn a_default_address_on_railway_is_named() {
        let got = w(
            "http://localhost:8080",
            "https://app.example.com",
            true,
            true,
            false,
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with("BRAIN_URL still points at localhost"),
            "{got:?}"
        );
        let got = w(
            "https://api.example.com",
            "http://localhost:3000",
            true,
            true,
            false,
        );
        assert!(
            got.iter()
                .any(|m| m.starts_with("WEB_URL still points at localhost")),
            "{got:?}"
        );
        // Both left at the default, behind a platform.
        let got = w(
            "http://localhost:8080",
            "http://localhost:3000",
            true,
            false,
            false,
        );
        assert_eq!(got.len(), 2, "{got:?}");
    }

    #[test]
    fn one_address_set_and_the_other_left_local_is_a_sign_without_any_platform() {
        let got = w(
            "http://localhost:8080",
            "https://app.example.com",
            false,
            false,
            false,
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].starts_with("BRAIN_URL"));
    }

    #[test]
    fn an_http_web_address_behind_a_proxy_is_named() {
        let got = w(
            "https://api.example.com",
            "http://app.example.com",
            false,
            true,
            false,
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].starts_with("WEB_URL is http:// while TRUST_PROXY=true"));
        // Without a proxy in front, http is a choice (a LAN install).
        assert!(w(
            "http://192.168.1.5:8080",
            "http://192.168.1.5:3000",
            false,
            false,
            false
        )
        .is_empty());
    }

    #[test]
    fn addresses_on_two_domains_are_named_unless_the_web_app_proxies_brain() {
        let (brain, web) = ("https://api.example.org", "https://app.example.com");
        let got = w(brain, web, false, true, false);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("not on one registrable domain"));
        assert!(
            w(brain, web, false, true, true).is_empty(),
            "BRAIN_PROXY_URL set"
        );
        // One domain, or one a subdomain of the other: fine.
        assert!(w(
            "https://api.example.com",
            "https://app.example.com",
            true,
            true,
            false
        )
        .is_empty());
        assert!(w(
            "https://api.example.com",
            "https://example.com",
            true,
            true,
            false
        )
        .is_empty());
    }

    #[test]
    fn railway_default_addresses_are_two_sites() {
        let got = w(
            "https://brain-prod.up.railway.app",
            "https://web-prod.up.railway.app",
            true,
            true,
            false,
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("BRAIN_PROXY_URL"));
        // Single-address mode: brain's address is the web app's.
        assert!(w(
            "https://web-prod.up.railway.app",
            "https://web-prod.up.railway.app",
            true,
            true,
            false
        )
        .is_empty());
    }

    #[test]
    fn a_warning_never_carries_a_password_from_a_url() {
        let got = w(
            "https://u:secret@api.example.org",
            "https://app.example.com",
            false,
            true,
            false,
        );
        assert!(!got.join(" ").contains("secret"));
    }
    #[test]
    fn each_warning_has_its_own_stable_id() {
        let ids = |brain, web, rail, trust, proxy| -> Vec<&'static str> {
            warnings(brain, web, rail, trust, proxy)
                .iter()
                .map(|w| w.id)
                .collect()
        };
        assert_eq!(
            ids(
                "http://localhost:8080",
                "http://localhost:3000",
                true,
                false,
                false
            ),
            ["brain_url_local", "web_url_local"]
        );
        assert_eq!(
            ids(
                "https://api.example.com",
                "http://app.example.com",
                false,
                true,
                false
            ),
            ["web_url_http"]
        );
        assert_eq!(
            ids(
                "https://api.one.example",
                "https://app.two.example",
                false,
                false,
                false
            ),
            ["urls_not_one_domain"]
        );
    }
}
