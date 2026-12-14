//! Tables as models. `inbox_reaction`, `passkey_challenge` and `post_metric` are Laravel models
//! (`#[model]`, on the connection of `config::database`); the other modules are SeaORM entities that
//! move one table at a time (decision 0051). A Laravel model is used from a handler, which runs in
//! the application's context.
use chrono::{DateTime, FixedOffset};
use laravel::time::Timestamp;

mod inbox_reaction;
mod passkey_challenge;
mod post_metric;

pub use inbox_reaction::InboxReaction;
pub use passkey_challenge::PasskeyChallenge;
pub use post_metric::PostMetric;

/// A model's `Timestamp` as the `chrono` time the rest of brain uses.
pub fn chrono_of(at: Timestamp) -> DateTime<FixedOffset> {
    // Nanoseconds since 1970 fit an `i64` from 1678 to 2262; a time outside is the epoch.
    DateTime::from_timestamp_nanos(i64::try_from(at.as_nanosecond()).unwrap_or_default())
        .fixed_offset()
}

pub mod api_tokens;
pub mod automation_runs;
pub mod automations;
pub mod feed_items;
pub mod feeds;
pub mod inbox_items;
pub mod inbox_replies;
pub mod inboxes;
pub mod magic_links;
pub mod media_library;
pub mod passkeys;
pub mod post_lists;
pub mod post_pages;
pub mod post_targets;
pub mod posts;
pub mod queue_schedules;
pub mod sessions;
pub mod snippets;
pub mod social_account_social_set;
pub mod social_accounts;
pub mod social_sets;
pub mod subscribers;
pub mod tasks;
pub mod team_invitations;
pub mod team_user;
pub mod teams;
pub mod testimonials;
pub mod users;
pub mod waitlist_signups;

#[cfg(test)]
mod tests {
    use super::chrono_of;
    use laravel::time::Timestamp;

    #[test]
    fn a_models_time_is_the_same_instant_in_chrono() {
        let at: Timestamp = "2026-12-14T09:30:15.250Z".parse().unwrap();
        assert_eq!(
            chrono_of(at).to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "2026-12-14T09:30:15.250Z"
        );
        // Before 1970 the sub-second part is still a positive fraction.
        let early: Timestamp = "1969-12-31T23:59:59.500Z".parse().unwrap();
        assert_eq!(chrono_of(early).timestamp_millis(), -500);
    }
}
