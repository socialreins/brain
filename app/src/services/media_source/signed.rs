//! The short-lived address of a remote file, for the networks that fetch media themselves
//! (Threads, Facebook, Instagram, TikTok, Pinterest). `GET /media/src/<name>` streams the file
//! from its source with `Range`, so the network never needs a public URL and brain keeps no copy.
//!
//! The name is the claim (post, team, file, size, type, end time) sealed with `ENCRYPTION_KEY`:
//! unguessable, good for one post, and over within `TTL` whatever happens. The handler also
//! checks that the post is still publishing, so the address stops working once it settles.
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Provider, Ref, RemoteFile};

/// How long an address lasts.
pub const TTL: Duration = Duration::from_secs(3600);

#[derive(Serialize, Deserialize)]
struct Claim {
    /// A version, so the format can change.
    v: u8,
    post: Uuid,
    team: Uuid,
    provider: String,
    connection: Uuid,
    file: String,
    size: u64,
    content_type: String,
    /// Unix seconds it ends.
    until: i64,
}

/// What a name says, once it opens and has not ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claimed {
    pub post: Uuid,
    pub team: Uuid,
    pub file: Ref,
    pub size: u64,
    pub content_type: String,
}

/// The `<sealed>.<ext>` name of `file`'s address, good until `now` plus `TTL` (unix seconds).
pub fn name(cipher: &socialreins_core::crypto::Cipher, file: &RemoteFile, now: i64) -> String {
    let claim = Claim {
        v: 1,
        post: file.post,
        team: file.team,
        provider: file.file.provider.as_str().to_owned(),
        connection: file.file.connection,
        file: file.file.file_id.clone(),
        size: file.size,
        content_type: file.content_type.clone(),
        until: now + TTL.as_secs() as i64,
    };
    let json = serde_json::to_vec(&claim).unwrap_or_default();
    let ext = if file.content_type == "video/quicktime" {
        "mov"
    } else {
        "mp4"
    };
    format!("{}.{ext}", URL_SAFE_NO_PAD.encode(cipher.encrypt(&json)))
}

/// What `name` says at `now`; `None` for a name that is not brain's, is altered, or has ended.
pub fn claimed(cipher: &socialreins_core::crypto::Cipher, name: &str, now: i64) -> Option<Claimed> {
    let sealed = URL_SAFE_NO_PAD.decode(name.split('.').next()?).ok()?;
    let claim: Claim = serde_json::from_slice(&cipher.decrypt(&sealed)?).ok()?;
    let provider = Provider::parse(&claim.provider)?;
    if claim.v != 1 || claim.until <= now || !provider.valid_id(&claim.file) {
        return None;
    }
    Some(Claimed {
        post: claim.post,
        team: claim.team,
        file: Ref {
            provider,
            connection: claim.connection,
            file_id: claim.file,
        },
        size: claim.size,
        content_type: claim.content_type,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use socialreins_core::crypto::Cipher;

    use super::*;
    use crate::services::media_source::{Facts, Source, SourceError};

    struct Nothing;

    #[async_trait::async_trait]
    impl Source for Nothing {
        async fn describe(&self, _: Uuid, _: &Ref) -> Result<Facts, SourceError> {
            Err(SourceError::Gone)
        }

        async fn open(
            &self,
            _: Uuid,
            _: &Ref,
            _: std::ops::Range<u64>,
        ) -> Result<reqwest::Response, SourceError> {
            Err(SourceError::Gone)
        }
    }

    fn file() -> RemoteFile {
        RemoteFile {
            source: Arc::new(Nothing),
            team: Uuid::from_u128(1),
            post: Uuid::from_u128(2),
            file: Ref {
                provider: Provider::Drive,
                connection: Uuid::from_u128(3),
                file_id: "abc-DEF_1".into(),
            },
            size: 1234,
            content_type: "video/quicktime".into(),
        }
    }

    fn cipher(key: u8) -> Cipher {
        let raw = [key; 32];
        Cipher::from_base64(&base64::engine::general_purpose::STANDARD.encode(raw)).unwrap()
    }

    #[test]
    fn a_name_opens_for_an_hour_and_not_after() {
        let (file, c) = (file(), cipher(1));
        let n = name(&c, &file, 1_000);
        assert!(n.ends_with(".mov"), "{n}");
        let got = claimed(&c, &n, 1_000 + 3599).expect("still good");
        assert_eq!(got.post, file.post);
        assert_eq!(got.team, file.team);
        assert_eq!(got.file, file.file);
        assert_eq!(
            (got.size, got.content_type.as_str()),
            (1234, "video/quicktime")
        );
        assert_eq!(claimed(&c, &n, 1_000 + 3600), None);
        assert_eq!(claimed(&c, &n, 1_000 + 86_400), None);
    }

    #[test]
    fn a_name_of_another_key_or_altered_or_made_up_is_nothing() {
        let (file, c) = (file(), cipher(1));
        let n = name(&c, &file, 0);
        assert_eq!(claimed(&cipher(2), &n, 1), None);
        let cut = &n[..n.len() - 6];
        assert_eq!(claimed(&c, cut, 1), None);
        let flipped = n.replacen(&n[10..11], if &n[10..11] == "A" { "B" } else { "A" }, 1);
        assert_eq!(claimed(&c, &flipped, 1), None);
        for bad in ["", ".mp4", "abc", "uploads/x", "!!!"] {
            assert_eq!(claimed(&c, bad, 1), None, "{bad}");
        }
    }
}
