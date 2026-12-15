//! Media that stays where it is (decision 0047). A post names a file in someone's cloud
//! storage, and brain reads it with `Range` requests when it publishes, never keeping a copy:
//! `Blob::Remote` has the same `range` and `body` as a stored file, so no connector changes.
//!
//! A file is named by a `Ref` (provider, the team's connection, the provider's file id). It sits
//! in a post's `media` as brain's own URL (`Media::remote_url`), so saving, groups, threads and
//! the API stay as they are. Everything is checked against the post's team: a connection of
//! another team reads as gone.
//!
//! `Provider` is the only list of providers; another one is a new variant and a new `Source`
//! (`drive` is the first), with no change to the schema or the post. The same `Source` serves
//! a short-lived signed address for networks that fetch media themselves (`signed`).
use std::{collections::HashMap, fmt, ops::Range, sync::Arc};

use async_trait::async_trait;
use uuid::Uuid;

pub mod drive;
pub mod signed;

/// Where a remote file lives. The text is what the URL path holds (`as_str`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    Drive,
}

impl Provider {
    pub const ALL: [Provider; 1] = [Provider::Drive];

    pub const fn as_str(self) -> &'static str {
        match self {
            Provider::Drive => "drive",
        }
    }

    /// How a person reads the provider's name.
    pub const fn label(self) -> &'static str {
        match self {
            Provider::Drive => "Google Drive",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == text)
    }

    /// Whether `id` can be one of this provider's file ids. The id goes into a request path, so
    /// only plain characters pass.
    pub fn valid_id(self, id: &str) -> bool {
        match self {
            Provider::Drive => {
                (1..=128).contains(&id.len())
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            }
        }
    }
}

/// One file in a team's connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ref {
    pub provider: Provider,
    pub connection: Uuid,
    pub file_id: String,
}

impl Ref {
    /// `drive/<connection>/<file id>`: the part of a reference URL after `/media/remote/`.
    pub fn path(&self) -> String {
        format!(
            "{}/{}/{}",
            self.provider.as_str(),
            self.connection,
            self.file_id
        )
    }

    /// The file a post's media URL names (`.../media/remote/<provider>/<connection>/<file id>`),
    /// whatever host the URL has: only its shape is read, so a warning can be made without the
    /// media store. A URL that is not one of ours is `None`.
    pub fn in_url(url: &str) -> Option<Self> {
        let path = reqwest::Url::parse(url).ok()?.path().to_owned();
        let at = path.find("/media/remote/")?;
        Self::parse_path(&path[at + "/media/remote/".len()..])
    }

    pub fn parse_path(path: &str) -> Option<Self> {
        let mut parts = path.split('/');
        let provider = Provider::parse(parts.next()?)?;
        let connection: Uuid = parts.next()?.parse().ok()?;
        let file_id = parts.next()?;
        if parts.next().is_some() || !provider.valid_id(file_id) {
            return None;
        }
        Some(Self {
            provider,
            connection,
            file_id: file_id.to_owned(),
        })
    }
}

/// What a source says of a file when a post is saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub size: u64,
    /// A type brain posts as a video (`video/mp4` or `video/quicktime`).
    pub content_type: &'static str,
    /// Only where the provider knows it.
    pub duration_ms: Option<u64>,
}

/// Why a remote file could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceError {
    /// No working connection: never made, removed, of another team, or the provider refused its
    /// token. The connection is shown as broken to its owners and the post is flagged.
    Gone,
    /// The file is not there for the connection: deleted, in the trash, or its access removed.
    NoFile,
    /// The provider gave no size (a document, say), so it cannot be sent in parts.
    NoSize,
    /// The provider would not answer `Range` requests.
    NoRange,
    /// Not an MP4 or MOV video.
    NotVideo,
    /// The provider will not hand the file out for now (too many downloads).
    Quota,
    /// The provider could not be reached or answered with an error; nothing was posted.
    Down,
    /// The file changed or an answer made no sense.
    Failed,
}

impl SourceError {
    /// A sentence for a person, naming the provider.
    pub fn message(self, provider: Provider) -> String {
        let name = provider.label();
        match self {
            SourceError::Gone => format!(
                "The {name} connection for this video is gone. Ask an owner or admin of the team \
                 to connect {name} again, then pick the video again."
            ),
            SourceError::NoFile => format!(
                "{name} no longer has this video for this team: it was deleted, moved to the trash \
                 or its access was removed. Pick the video again."
            ),
            SourceError::NoSize => format!(
                "{name} did not say how large this video is, so it cannot be read in parts. Pick \
                 an MP4 or MOV video file."
            ),
            SourceError::NoRange => format!(
                "{name} would not give this video in parts, so it cannot be posted from there. \
                 Upload the file or use a link instead."
            ),
            SourceError::NotVideo => {
                format!("Only MP4 and MOV videos can be posted from {name}.")
            }
            SourceError::Quota => format!(
                "{name} will not hand out this video for now, because it was downloaded too often. \
                 Try again later."
            ),
            SourceError::Down => format!("{name} could not be reached."),
            SourceError::Failed => format!("{name} sent something unexpected for this video."),
        }
    }

    /// Whether the same call may work a little later: nothing else changes the answer.
    pub fn temporary(self) -> bool {
        matches!(self, SourceError::Down | SourceError::Quota)
    }
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

/// The account a provider's access token belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    /// The provider's stable id for the account.
    pub id: String,
    pub email: Option<String>,
}

/// A short-lived access token handed to the browser, for the provider's own file picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerToken {
    pub access_token: String,
    /// Seconds it still works.
    pub expires_in: u64,
}

/// A provider's files, read for one team. Implemented once a provider (`drive::Drive`).
#[async_trait]
pub trait Source: Send + Sync {
    /// Who `access_token` belongs to, asked when a connection is made.
    async fn account(&self, _access_token: &str) -> Result<Account, SourceError> {
        Err(SourceError::Failed)
    }

    /// A working access token of the team's connection for the provider's picker. Never the
    /// refresh token.
    async fn picker_token(
        &self,
        _team: Uuid,
        _connection: Uuid,
    ) -> Result<PickerToken, SourceError> {
        Err(SourceError::Failed)
    }

    /// Size, type and duration of the file, and proof that it can be read in parts: the first
    /// bytes came back as `206` for a `Range` request and say what the metadata says.
    async fn describe(&self, team: Uuid, file: &Ref) -> Result<Facts, SourceError>;

    /// The answer to a GET of bytes `range` of the file (`206`), its body not yet read. A new
    /// request every time: a retry opens the file again.
    async fn open(
        &self,
        team: Uuid,
        file: &Ref,
        range: Range<u64>,
    ) -> Result<reqwest::Response, SourceError>;

    /// Bytes `range` of the file, read whole. Short or long answers are an error, never a
    /// truncated upload.
    async fn range(
        &self,
        team: Uuid,
        file: &Ref,
        range: Range<u64>,
    ) -> Result<bytes::Bytes, SourceError> {
        let want = range.end.saturating_sub(range.start);
        if want == 0 {
            return Ok(bytes::Bytes::new());
        }
        let res = self.open(team, file, range).await?;
        let got = res.bytes().await.map_err(|e| {
            tracing::warn!(error = %e.without_url(), "remote media read failed");
            SourceError::Down
        })?;
        if got.len() as u64 == want {
            Ok(got)
        } else {
            tracing::warn!(
                want,
                got = got.len(),
                "remote media answered the wrong length"
            );
            Err(SourceError::Failed)
        }
    }
}

/// The sources brain can read, by provider. A provider with none is not offered: its files read
/// as gone.
#[derive(Clone, Default)]
pub struct Sources {
    by: HashMap<Provider, Arc<dyn Source>>,
}

impl Sources {
    pub fn with(mut self, provider: Provider, source: Arc<dyn Source>) -> Self {
        self.by.insert(provider, source);
        self
    }

    pub fn get(&self, provider: Provider) -> Option<Arc<dyn Source>> {
        self.by.get(&provider).cloned()
    }
}

/// A remote file ready to be read for `team`, as a publisher sees it: `Blob::Remote`.
#[derive(Clone)]
pub struct RemoteFile {
    pub source: Arc<dyn Source>,
    pub team: Uuid,
    /// The post it is read for: a signed address (`signed`) serves only while it publishes.
    pub post: Uuid,
    pub file: Ref,
    pub size: u64,
    pub content_type: String,
}

impl fmt::Debug for RemoteFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteFile")
            .field("file", &self.file)
            .field("size", &self.size)
            .field("content_type", &self.content_type)
            .finish_non_exhaustive()
    }
}

impl RemoteFile {
    /// `range` (cut off at the end) read through the source.
    pub async fn read(&self, range: Range<u64>) -> Result<bytes::Bytes, SourceError> {
        self.source.range(self.team, &self.file, range).await
    }

    /// The whole file as a streamed request body: a fresh request, so a retry starts over. The
    /// answer must be as long as the size known, or the file changed under the post.
    pub async fn stream(&self) -> Result<reqwest::Body, SourceError> {
        let res = self
            .source
            .open(self.team, &self.file, 0..self.size)
            .await?;
        if res.content_length().is_some_and(|n| n != self.size) {
            tracing::warn!(size = self.size, "remote media is not the size it was");
            return Err(SourceError::Failed);
        }
        Ok(reqwest::Body::wrap_stream(res.bytes_stream()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_path_round_trips_and_refuses_anything_else() {
        let r = Ref {
            provider: Provider::Drive,
            connection: Uuid::from_u128(7),
            file_id: "1AbC-d_9".into(),
        };
        assert_eq!(Ref::parse_path(&r.path()).as_ref(), Some(&r));
        let c = Uuid::from_u128(7);
        for bad in [
            "".to_owned(),
            "drive".to_owned(),
            format!("drive/{c}"),
            format!("drive/{c}/"),
            format!("dropbox/{c}/abc"),
            "drive/not-a-uuid/abc".to_owned(),
            format!("drive/{c}/a/b"),
            format!("drive/{c}/a b"),
            format!("drive/{c}/a%2Fb"),
            format!("drive/{c}/../x"),
            format!("drive/{c}/{}", "a".repeat(129)),
        ] {
            assert_eq!(Ref::parse_path(&bad), None, "{bad}");
        }
    }

    #[test]
    fn every_error_has_a_plain_sentence_naming_the_provider() {
        for e in [
            SourceError::Gone,
            SourceError::NoFile,
            SourceError::NoSize,
            SourceError::NoRange,
            SourceError::NotVideo,
            SourceError::Quota,
            SourceError::Down,
            SourceError::Failed,
        ] {
            let m = e.message(Provider::Drive);
            assert!(m.contains("Google Drive"), "{e}: {m}");
            assert!(!m.contains('\u{2014}'), "{e}: {m}");
        }
        assert!(SourceError::Down.temporary() && !SourceError::Gone.temporary());
    }
}
