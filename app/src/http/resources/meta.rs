//! What `meta` answers: the shapes its handlers serialise.
use serde::Serialize;
use utoipa::ToSchema;

/// One Page or Instagram account to choose.
#[derive(Serialize, ToSchema)]
pub struct Choice {
    /// The Page's or Instagram account's id.
    pub id: String,
    /// The Page's name, or the Instagram username.
    pub name: String,
    pub picture_url: Option<String>,
}

/// What a Meta login granted that the team does not have yet.
#[derive(Serialize, ToSchema)]
pub struct Choices {
    pub facebook: Vec<Choice>,
    pub instagram: Vec<Choice>,
}
