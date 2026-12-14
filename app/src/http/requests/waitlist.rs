//! What `waitlist` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

#[derive(Deserialize, ToSchema)]
pub struct NewSignup {
    pub email: String,
    /// Where the signup came from, e.g. `landing-hero`. At most 100 characters.
    pub source: Option<String>,
    /// Ignored: accepted so older clients that still send a Turnstile token keep working.
    pub turnstile_token: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct VerifyBody {
    /// The `token` query parameter of the emailed link.
    pub token: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct NameBody {
    /// The `name_token` `POST /v1/waitlist` answered.
    pub token: Option<String>,
    /// 1 to 80 characters after trimming, no control, invisible or direction-changing characters.
    pub name: Option<String>,
}

#[derive(Deserialize, IntoParams)]
pub struct AdminQuery {
    /// Only verified (`true`) or unverified (`false`) signups; both when absent.
    pub verified: Option<bool>,
    /// Only signups whose email contains this, in any case.
    pub q: Option<String>,
    /// `true` leaves out unverified, unapproved signups older than 30 days.
    pub hide_stale: Option<bool>,
    /// Rows per page, 1 to 200. Without it the list is the newest 1000, as before paging.
    pub limit: Option<u64>,
    /// Rows to skip, in the same newest-first order. 0 when absent.
    pub offset: Option<u64>,
}
