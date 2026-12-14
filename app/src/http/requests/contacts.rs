//! What `contacts` accepts: the bodies and queries its handlers read.
use crate::http::requests::teams::present;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

#[derive(Deserialize, IntoParams)]
pub struct ContactQuery {
    /// Case-insensitive search in the handle and display name, 1 to 100 characters after
    /// trimming.
    pub q: Option<String>,
    /// Only contacts with this tag.
    pub tag: Option<String>,
    /// e.g. `bluesky`.
    pub platform: Option<String>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<String>,
    /// Only contacts who wrote to any of these accounts (the picked set's), up to 100 account
    /// ids, comma separated. A contact counts when it has an inbox item on one of them.
    pub account_ids: Option<String>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContactChange {
    /// At most 2000 characters; `null` or blank clears them. Absent: unchanged.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub notes: Option<Option<String>>,
    /// Replaces the set: at most 20, each 1 to 30 characters after trimming and lowercasing,
    /// no commas or control characters. Absent: unchanged.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Keeps the contact out of every broadcast. Every member sets it; only owners and admins
    /// clear it. Absent: unchanged.
    #[serde(default)]
    pub opted_out: Option<bool>,
}

/// One row of a contacts CSV: a person without a network, so its handle is the identity.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportRow {
    /// Required. Trimmed, without a leading `@`, 1 to 100 characters and no spaces: it is
    /// matched to an existing contact's handle in any case. A row without one is `invalid`.
    #[serde(default)]
    pub handle: String,
    /// Absent or blank: the contact keeps the name it has, and a new one has none.
    pub display_name: Option<String>,
    /// Kept on the contact; no inbox item sets it.
    pub email: Option<String>,
    /// Created if the team has them not: each 1 to 30 characters after trimming and
    /// lowercasing, no commas, at most 20 with the ones the contact already has.
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContactImport {
    /// 1 to 2000 rows, in the file's order.
    pub rows: Vec<ImportRow>,
}
