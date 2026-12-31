//! What the scheduler runs: every round of `jobs::scheduled`, in the order they
//! start. The first starts at once and each next one 2 seconds after the one before, so the minute
//! rounds do not all take a database connection in the same second.
use crate::console::schedule::Schedule;
use crate::jobs::scheduled::{
    account_archives, auth_purge, automation_flows, automation_sweep, broadcasts, feeds, inbox,
    inbox_digest, inbox_mail, inbox_retention, linkedin_inbox, mastodon_inbox, meta_backfill,
    metrics, newsletters, operator_digest, playlists, publish, publish_leases, purge, reply_jobs,
    reply_learning, review_mail, server_settings, site_admins, social_apps, task_digest, task_mail,
    threads_inbox, tokens, unknown_outcomes, update_check, webhooks, x_credit_sweep, x_inbox,
    x_tokens, youtube_inbox,
};
use crate::state::AppState;

/// Starts one round: the publish loop has a start of its own, every other round is a job.
macro_rules! start_round {
    ($schedule:ident, publish) => {
        publish::start($schedule.app())
    };
    ($schedule:ident, $round:ident) => {
        $schedule.job($round::NAME, $round::PERIOD, $round::handle)
    };
}

/// Lists the rounds in the order they start, and builds `run` and `NAMES` from the one list.
macro_rules! rounds {
    ($($round:ident),* $(,)?) => {
        /// The name of every round, in the order they start.
        pub const NAMES: &[&str] = &[$($round::NAME),*];

        /// Starts the rounds. Dropping the runtime stops them.
        pub fn run(app: AppState) {
            let schedule = Schedule::new(app);
            $(start_round!(schedule, $round);)*
            meta_backfill::start_first_reads(schedule.app());
        }
    };
}

rounds!(
    tokens,
    x_tokens,
    social_apps,
    server_settings,
    site_admins,
    feeds,
    metrics,
    task_mail,
    inbox_mail,
    inbox_digest,
    task_digest,
    webhooks,
    reply_jobs,
    account_archives,
    reply_learning,
    review_mail,
    automation_flows,
    broadcasts,
    newsletters,
    inbox,
    x_inbox,
    threads_inbox,
    mastodon_inbox,
    youtube_inbox,
    playlists,
    linkedin_inbox,
    meta_backfill,
    publish,
    publish_leases,
    auth_purge,
    inbox_retention,
    operator_digest,
    unknown_outcomes,
    x_credit_sweep,
    purge,
    update_check,
    automation_sweep,
);

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::NAMES;
    use crate::jobs::scheduled::{
        account_archives, auth_purge, automation_flows, automation_sweep, broadcasts, feeds, inbox,
        inbox_digest, inbox_mail, inbox_retention, linkedin_inbox, mastodon_inbox, meta_backfill,
        metrics, newsletters, operator_digest, playlists, publish_leases, purge, reply_jobs,
        reply_learning, review_mail, server_settings, site_admins, social_apps, task_digest,
        task_mail, threads_inbox, tokens, unknown_outcomes, update_check, webhooks, x_credit_sweep,
        x_inbox, x_tokens, youtube_inbox,
    };

    #[test]
    fn every_round_has_a_name_of_its_own() {
        let distinct: HashSet<_> = NAMES.iter().collect();
        assert_eq!(distinct.len(), NAMES.len(), "{NAMES:?}");
        assert_eq!(NAMES.len(), 37);
        assert_eq!(NAMES[0], "tokens", "the first round to start");
    }

    #[test]
    fn a_round_runs_at_least_every_day_and_never_in_a_hot_loop() {
        let periods = [
            tokens::PERIOD,
            x_tokens::PERIOD,
            social_apps::PERIOD,
            server_settings::PERIOD,
            site_admins::PERIOD,
            feeds::PERIOD,
            metrics::PERIOD,
            task_mail::PERIOD,
            inbox_mail::PERIOD,
            inbox_digest::PERIOD,
            task_digest::PERIOD,
            webhooks::PERIOD,
            reply_jobs::PERIOD,
            account_archives::PERIOD,
            reply_learning::PERIOD,
            review_mail::PERIOD,
            automation_flows::PERIOD,
            broadcasts::PERIOD,
            newsletters::PERIOD,
            inbox::PERIOD,
            x_inbox::PERIOD,
            threads_inbox::PERIOD,
            mastodon_inbox::PERIOD,
            youtube_inbox::PERIOD,
            playlists::PERIOD,
            linkedin_inbox::PERIOD,
            meta_backfill::PERIOD,
            publish_leases::PERIOD,
            auth_purge::PERIOD,
            inbox_retention::PERIOD,
            operator_digest::PERIOD,
            unknown_outcomes::PERIOD,
            x_credit_sweep::PERIOD,
            purge::PERIOD,
            update_check::PERIOD,
            automation_sweep::PERIOD,
        ];
        for period in periods {
            assert!(period.as_secs() >= 30, "{period:?}");
            assert!(period.as_secs() <= 24 * 3600, "{period:?}");
        }
    }
}
