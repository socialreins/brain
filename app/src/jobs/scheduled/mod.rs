//! The rounds the scheduler runs (`console::kernel`), one module each: its name, how often it
//! runs and what a round does.
use std::time::Duration;

/// The period of most rounds.
pub const MINUTE: Duration = Duration::from_secs(60);

pub mod account_archives;
pub mod auth_purge;
pub mod automation_flows;
pub mod automation_sweep;
pub mod broadcasts;
pub mod feeds;
pub mod inbox;
pub mod inbox_digest;
pub mod inbox_mail;
pub mod inbox_retention;
pub mod linkedin_inbox;
pub mod mastodon_inbox;
pub mod meta_backfill;
pub mod metrics;
pub mod newsletters;
pub mod operator_digest;
pub mod playlists;
pub mod publish;
pub mod publish_leases;
pub mod purge;
pub mod reply_jobs;
pub mod reply_learning;
pub mod review_mail;
pub mod server_settings;
pub mod site_admins;
pub mod social_apps;
pub mod task_digest;
pub mod task_mail;
pub mod threads_inbox;
pub mod tokens;
pub mod unknown_outcomes;
pub mod update_check;
pub mod webhooks;
pub mod x_credit_sweep;
pub mod x_inbox;
pub mod x_tokens;
pub mod youtube_inbox;
