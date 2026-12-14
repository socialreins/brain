//! Tables as models. `api_token`, `automation`, `automation_run`, `feed`, `feed_item`, `inbox`, `inbox_item`, `inbox_reaction`, `inbox_reply`, `magic_link`, `media_library_item`, `newsletter_subscriber`, `passkey_challenge`, `post`, `post_list`, `post_metric`, `post_page`, `post_target`, `queue_schedule`, `session`, `snippet`, `social_account`, `social_set`, `stored_passkey`, `task`, `team`, `team_invitation`, `team_user`, `testimonial`, `user` and `waitlist_signup` are Laravel models
//! (`#[model]`, on the connection of `config::database`); the other modules are SeaORM entities that
//! move one table at a time (decision 0051). A Laravel model is used from a handler (which runs in the
//! application's context) or from work run with `AppState::within`, such as a scheduler round.
use chrono::{DateTime, FixedOffset};
use laravel::time::Timestamp;

mod api_token;
mod automation;
mod automation_run;
mod feed;
mod feed_item;
mod inbox;
mod inbox_item;
mod inbox_reaction;
mod inbox_reply;
mod magic_link;
mod media_library_item;
mod membership;
mod newsletter_subscriber;
mod passkey_challenge;
mod post;
mod post_list;
mod post_metric;
mod post_page;
mod post_target;
mod queue_schedule;
mod session;
mod snippet;
mod social_account;
mod social_set;
mod stored_passkey;
mod task;
mod team;
mod team_invitation;
mod team_user;
mod testimonial;
mod user;
mod waitlist_signup;

pub use api_token::ApiToken;
pub use automation::Automation;
pub use automation_run::AutomationRun;
pub use feed::Feed;
pub use feed_item::FeedItem;
pub use inbox::Inbox;
pub use inbox_item::InboxItem;
pub use inbox_reaction::InboxReaction;
pub use inbox_reply::InboxReply;
pub use magic_link::MagicLink;
pub use media_library_item::MediaLibraryItem;
pub use membership::Membership;
pub use newsletter_subscriber::NewsletterSubscriber;
pub use passkey_challenge::PasskeyChallenge;
pub use post::Post;
pub use post_list::PostList;
pub use post_metric::PostMetric;
pub use post_page::PostPage;
pub use post_target::PostTarget;
pub use queue_schedule::QueueSchedule;
pub use session::Session;
pub use snippet::Snippet;
pub use social_account::SocialAccount;
pub use social_set::SocialSet;
pub use stored_passkey::StoredPasskey;
pub use task::Task;
pub use team::Team;
pub use team_invitation::TeamInvitation;
pub use team_user::TeamUser;
pub use testimonial::Testimonial;
pub use user::User;
pub use waitlist_signup::WaitlistSignup;

/// A framework error as the `DbErr` the handlers still answer with while SeaORM goes.
pub fn db_err(e: laravel::Error) -> crate::database::DbErr {
    crate::database::DbErr::Query(e)
}

/// A model's `Timestamp` as the `chrono` time the rest of brain uses.
pub fn chrono_of(at: Timestamp) -> DateTime<FixedOffset> {
    // Nanoseconds since 1970 fit an `i64` from 1678 to 2262; a time outside is the epoch.
    DateTime::from_timestamp_nanos(i64::try_from(at.as_nanosecond()).unwrap_or_default())
        .fixed_offset()
}

/// A `chrono` time as the `Timestamp` a model takes.
pub fn timestamp_of<Z: chrono::TimeZone>(at: DateTime<Z>) -> Timestamp {
    Timestamp::from_nanosecond(i128::from(at.timestamp_nanos_opt().unwrap_or_default()))
        .unwrap_or(Timestamp::UNIX_EPOCH)
}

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
