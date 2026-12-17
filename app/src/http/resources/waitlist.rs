//! What `waitlist` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Status {
    /// Always `ok`: the response never says whether the email was already on the list.
    pub status: String,
}

#[derive(Serialize, ToSchema)]
pub struct Joined {
    /// Always `ok`: the response never says whether the email was already on the list.
    pub status: String,
    /// Lets the browser that just joined add a name with `POST /v1/waitlist/name` within an
    /// hour. Always present and shaped the same; for an email already on the list it opens
    /// nothing, so no one can change another person's name.
    pub name_token: String,
}

#[derive(Serialize, ToSchema)]
pub struct Error {
    /// A machine-readable code. Every route may answer `invalid_json`, `invalid_body`,
    /// `unsupported_media_type`, `payload_too_large` or `internal`; the others are per route,
    /// e.g. `invalid_email`, `invalid_source`, `invalid_query`, `rate_limited`, `unauthorized`, `forbidden`,
    /// `forbidden_origin`, `not_found`, and `captcha_failed` or `captcha_unavailable` on `/contact`.
    pub error: String,
}

#[derive(Serialize, ToSchema)]
pub struct Verified {
    /// Always `verified`, also when the email already was.
    pub status: String,
}

#[derive(Serialize, ToSchema)]
pub struct Count {
    /// Every signup, verified or not. Up to 30 seconds old.
    pub count: u64,
}

#[derive(Serialize, ToSchema)]
pub struct AdminSignup {
    pub id: Uuid,
    pub email: String,
    pub source: Option<String>,
    /// What the person asked to be called, if they said.
    pub name: Option<String>,
    pub created_at: DateTime<FixedOffset>,
    pub verified_at: Option<DateTime<FixedOffset>>,
    /// When an admin approved the email for sign-up.
    pub approved_at: Option<DateTime<FixedOffset>>,
    /// When the invite mail last went out. Empty for an approved email means it was not sent (or
    /// not confirmed): `POST /admin/waitlist/{id}/resend-invite` sends it. Approvals from before
    /// this field count as sent at their approval.
    pub invite_sent_at: Option<DateTime<FixedOffset>>,
    /// When the invite mail may have gone out although nobody could confirm it (the provider did
    /// not answer in time). Empty once a later mail went out or when it was never unsure.
    pub invite_unsure_at: Option<DateTime<FixedOffset>>,
}

#[derive(Serialize, ToSchema)]
pub struct AdminWaitlist {
    /// Every signup, whatever the filter.
    pub total: u64,
    /// Verified signups, whatever the filter.
    pub verified: u64,
    /// Signups matching the current filters and search, whether shown or not: the page holds
    /// `limit` of them (the newest 1000 without one), so this says what that leaves out and
    /// how many pages there are.
    pub matched: u64,
    /// Newest first: the page asked for with `limit` and `offset`, at most 1000.
    pub signups: Vec<AdminSignup>,
}
