//! What `api_tokens` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
pub struct NewToken {
    /// 1 to 60 characters after trimming.
    pub name: String,
    /// A live set of the current team; absent or `null` for a whole-team token.
    pub social_set_id: Option<Uuid>,
    /// 1 to 3650; absent or `null`: never expires.
    pub expires_in_days: Option<i64>,
    /// `true`: the token can only read (see `ApiToken.read_only`). Default `false`.
    #[serde(default)]
    pub read_only: bool,
    /// `true`: the token may read the inbox, and answer it unless `read_only`. Whole-team tokens
    /// only. Default `false`.
    #[serde(default)]
    pub inbox: bool,
}

/// `?validate_only=true` on `POST /posts` and `POST /post-groups`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ValidateOnly {
    /// `true`: check the request and create nothing. `200` with a `Validation` listing every
    /// problem the create would refuse (all of them, per platform), by the create's own code.
    /// A read-only token may send it; an `Idempotency-Key` is ignored. Anything but `true` or
    /// `false` is `422 invalid_query`.
    #[serde(default)]
    pub validate_only: bool,
}
