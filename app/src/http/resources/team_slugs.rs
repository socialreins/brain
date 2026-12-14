//! What `team_slugs` answers: the shapes its handlers serialise.
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct SlugCheck {
    /// The slug as it would be stored.
    pub slug: String,
    pub available: bool,
    /// Why not: `reserved`, `length`, `characters`, `blocked`, `taken`, or `current` (it is
    /// already the team's slug). `null` when available.
    pub reason: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct SlugAddress {
    /// What the retired slug's team is called now: its current slug, or its code.
    pub address: String,
}
