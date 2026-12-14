//! What `uploads` answers: the shapes its handlers serialise.
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

/// A stored upload.
#[derive(Serialize, ToSchema)]
pub struct Upload {
    pub id: Uuid,
    /// Brain's link to the file: put it in a post's `media` (or `cover`). It serves the file
    /// while it is kept.
    pub url: String,
    /// `image/jpeg`, `image/png`, `image/webp`, `image/gif`, `video/mp4`, `video/quicktime` or
    /// `application/pdf`, from the file's bytes.
    pub content_type: String,
    pub size: i64,
}
