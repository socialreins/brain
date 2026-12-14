//! What `team_slugs` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

#[derive(Deserialize, ToSchema)]
pub struct SlugChange {
    /// The new slug: 3 to 32 of `a-z`, `0-9` and `-` after trimming and lowercasing, a letter
    /// or digit at both ends, no `--`. `null` goes back to the team's code. Required.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub slug: Option<String>,
    /// The code, slug (any case) or id of the team the change is meant for. Required.
    pub team: String,
}

#[derive(Deserialize, IntoParams)]
pub struct CheckQuery {
    /// The slug to check, as typed: it is trimmed and lowercased first.
    pub slug: String,
    /// The team (code or slug) the slug is for, one the caller belongs to, so that its own
    /// current slug and the ones it gave up read right. Absent: a team not made yet.
    pub for_team: Option<String>,
}
