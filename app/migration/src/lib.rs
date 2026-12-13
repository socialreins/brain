pub use sea_orm_migration::prelude::*;

mod m20261026_000001_waitlist_signups;
mod m20261027_000001_users_sessions_magic_links;
mod m20261028_000001_passwords_passkeys;
mod m20261028_000002_teams;
mod m20261028_000003_rate_limit_hits;
mod m20261029_000001_social_accounts;
mod m20261030_000001_social_set_names;
mod m20261031_000001_posts;
mod m20261101_000001_google_sign_in;
mod m20261102_000001_inbox;
mod m20261103_000001_api_tokens;
mod m20261104_000001_idempotency_keys;
mod m20261105_000001_webhooks;
mod m20261106_000001_post_lists;
mod m20261107_000001_post_groups;
mod m20261108_000001_thread_posts;
mod m20261109_000001_waitlist_verify;
mod m20261110_000001_post_media;
mod m20261111_000001_threads_connect;
mod m20261112_000001_meta_picks;
mod m20261113_000001_inbox_permalink;
mod m20261114_000001_first_comment;
mod m20261115_000001_video_cover;
mod m20261116_000001_tiktok_settings;
mod m20261117_000001_post_fanned_out;
mod m20261118_000001_magic_link_name;
mod m20261119_000001_google_login_only;
mod m20261120_000001_youtube_settings;
mod m20261121_000001_read_only_tokens;
mod m20261122_000001_admin_console;
pub mod m20261123_000001_all_sets_name;
pub mod m20261124_000001_team_code;
mod m20261125_000001_post_pages;
mod m20261126_000001_newsletter;
mod m20261127_000001_automation_triggers;
mod m20261128_000001_posting_queue;
mod m20261129_000001_media_library;
mod m20261130_000001_post_approvals;
mod m20261201_000001_post_repeat;
mod m20261202_000001_feeds;
mod m20261203_000001_automation_flows;
mod m20261204_000001_team_slug;
pub mod m20261205_000001_contacts;
pub mod m20261206_000001_post_metrics;
pub mod m20261207_000001_inbox_conversations;
pub mod m20261208_000001_broadcasts;
mod m20261209_000001_newsletters;
mod m20261210_000001_newsletter_sender_logo;
mod m20261211_000001_billing;
mod m20261212_000001_team_ai_keys;
mod m20261213_000001_stripe_events;
mod m20261214_000001_comp_plans;
mod m20261215_000001_inbox_automated;
mod m20261216_000001_plan_inboxes;
mod m20261217_000001_inbox_accounts;
mod m20261218_000001_ai_monthly;
mod m20261219_000001_inbox_attachments;
mod m20261220_000001_post_account_ids;
mod m20261220_000001_target_retry;
mod m20261221_000001_media_uploads;
mod m20261221_000001_post_notices;
mod m20261222_000001_repeat_ended_notice;
mod m20261223_000001_media_alt;
mod m20261224_000001_inbox_resume;
mod m20261225_000001_waitlist_name;
mod m20261226_000001_pinterest;
mod m20261230_000001_bluesky_inbox_retry;
mod m20261230_000001_x_inbox;
mod m20261230_000002_bluesky_activity_kinds;
mod m20261230_000003_inbox_actions;
mod m20261231_000001_meta_synced;
mod m20270101_000001_inbox_moderation;
mod m20270102_000001_automation_safety;
mod m20270103_000001_post_numbers;
mod m20270103_000001_team_slug_history;
mod m20270103_000001_threads_inbox;
mod m20270103_000001_wait_for_reply;
mod m20270103_000001_youtube_inbox;
mod m20270104_000001_run_retries;
mod m20270105_000001_story_mention_trigger;
mod m20270106_000001_automation_misses;
mod m20270107_000001_number_automations;
mod m20270107_000001_number_broadcasts;
mod m20270107_000001_number_contacts;
mod m20270107_000001_number_inbox_items;
mod m20270107_000001_number_inboxes;
mod m20270107_000001_number_newsletters;
mod m20270107_000001_number_post_lists;
mod m20270109_000001_bluesky_read_stamp;
mod m20270110_000001_posts_live_idx;
mod m20270110_000001_scheduler_ticks;
mod m20270110_000001_trial_uses;
mod m20270110_000002_page_reports;
mod m20270111_000001_scaling_indexes;
mod m20270112_000001_post_notice_retries;
mod m20270113_000001_account_deletions;
mod m20270114_000001_drop_team_slug_holds;
mod m20270115_000001_inbox_search_trigram;
mod m20270116_000001_credit_takebacks;
mod m20270117_000001_search_trigram;
mod m20270118_000001_inbox_retention_index;
mod m20270119_000001_team_storage_budget;
mod m20270120_000001_trial_card;
mod m20270121_000001_rate_limit_windows;
mod m20270122_000001_idempotency_secret_rows;
mod m20270123_000001_post_lease;
mod m20270124_000001_post_events;
mod m20270125_000001_saved_views;
mod m20270126_000001_ai_draft;
mod m20270127_000001_testimonials;
mod m20270128_000001_testimonial_wall;
mod m20270129_000001_user_terms;
mod m20270130_000001_tasks;
mod m20270130_000002_approval_notices;
mod m20270131_000001_wall_reports;
mod m20270132_000001_task_notices;
mod m20270133_000001_task_digests;
mod m20270134_000001_inbox_notices;
mod m20270135_000001_inbox_digests;
mod m20270136_000001_inbox_posts;
mod m20270137_000001_visibility_note;
mod m20270138_000001_team_ai;
mod m20270139_000001_replies_elsewhere;
pub mod m20270140_000001_answered_threads;
mod m20270141_000001_list_playlists;
mod m20270142_000001_playlist_made_at;
mod m20270143_000001_post_caption_reads;
mod m20270144_000001_older_reads;
mod m20270145_000001_team_likes_answer;
mod m20270146_000001_inbox_reactions;
mod m20270147_000001_inbox_read_by_them;
mod m20270148_000001_contact_email;
mod m20270149_000001_chat_channels;
mod m20270150_000001_utm_tags;
mod m20270151_000001_bio_pages;
mod m20270152_000001_post_labels;
mod m20270153_000001_review_links;
mod m20270154_000001_instagram_trial;
pub mod m20270155_000001_answered_done;
mod m20270156_000001_ai_reply_learning;
mod m20270157_000001_mcp_oauth;
pub mod m20270158_000001_replied_is_done;
mod m20270160_000001_telegram;
mod m20270161_000001_reply_origin;
mod m20270162_000001_short_links;
mod m20270163_000001_kept_pictures;
pub mod m20270164_000001_reply_setup;
mod m20270165_000001_reply_learning;
mod m20270166_000001_reply_jobs;
mod m20270167_000001_reply_languages;
mod m20270168_000001_account_archives;
mod m20270169_000001_agency_plan;
mod m20270170_000001_mastodon_apps;
mod m20270171_000001_team_nav_counts;
mod m20270172_000001_ai_reply_emojis;
mod m20270173_000001_account_post_default;
mod m20270174_000001_queue_slot_kinds;
mod m20270175_000001_automation_30_accounts;
mod m20270176_000001_comment_digest;
mod m20270177_000001_provider_apps;
mod m20270178_000001_site_admins;
mod m20270179_000001_app_settings;
mod url_numbers;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261026_000001_waitlist_signups::Migration),
            Box::new(m20261027_000001_users_sessions_magic_links::Migration),
            Box::new(m20261028_000001_passwords_passkeys::Migration),
            Box::new(m20261028_000002_teams::Migration),
            Box::new(m20261028_000003_rate_limit_hits::Migration),
            Box::new(m20261029_000001_social_accounts::Migration),
            Box::new(m20261030_000001_social_set_names::Migration),
            Box::new(m20261031_000001_posts::Migration),
            Box::new(m20261101_000001_google_sign_in::Migration),
            Box::new(m20261102_000001_inbox::Migration),
            Box::new(m20261103_000001_api_tokens::Migration),
            Box::new(m20261104_000001_idempotency_keys::Migration),
            Box::new(m20261105_000001_webhooks::Migration),
            Box::new(m20261106_000001_post_lists::Migration),
            Box::new(m20261107_000001_post_groups::Migration),
            Box::new(m20261108_000001_thread_posts::Migration),
            Box::new(m20261109_000001_waitlist_verify::Migration),
            Box::new(m20261110_000001_post_media::Migration),
            Box::new(m20261111_000001_threads_connect::Migration),
            Box::new(m20261112_000001_meta_picks::Migration),
            Box::new(m20261113_000001_inbox_permalink::Migration),
            Box::new(m20261114_000001_first_comment::Migration),
            Box::new(m20261115_000001_video_cover::Migration),
            Box::new(m20261116_000001_tiktok_settings::Migration),
            Box::new(m20261117_000001_post_fanned_out::Migration),
            Box::new(m20261118_000001_magic_link_name::Migration),
            Box::new(m20261119_000001_google_login_only::Migration),
            Box::new(m20261120_000001_youtube_settings::Migration),
            Box::new(m20261121_000001_read_only_tokens::Migration),
            Box::new(m20261122_000001_admin_console::Migration),
            Box::new(m20261123_000001_all_sets_name::Migration),
            Box::new(m20261124_000001_team_code::Migration),
            Box::new(m20261125_000001_post_pages::Migration),
            Box::new(m20261126_000001_newsletter::Migration),
            Box::new(m20261127_000001_automation_triggers::Migration),
            Box::new(m20261128_000001_posting_queue::Migration),
            Box::new(m20261129_000001_media_library::Migration),
            Box::new(m20261130_000001_post_approvals::Migration),
            Box::new(m20261201_000001_post_repeat::Migration),
            Box::new(m20261202_000001_feeds::Migration),
            Box::new(m20261203_000001_automation_flows::Migration),
            Box::new(m20261204_000001_team_slug::Migration),
            Box::new(m20270103_000001_team_slug_history::Migration),
            Box::new(m20261205_000001_contacts::Migration),
            Box::new(m20261206_000001_post_metrics::Migration),
            Box::new(m20261207_000001_inbox_conversations::Migration),
            Box::new(m20261208_000001_broadcasts::Migration),
            Box::new(m20261209_000001_newsletters::Migration),
            Box::new(m20261210_000001_newsletter_sender_logo::Migration),
            Box::new(m20261211_000001_billing::Migration),
            Box::new(m20261212_000001_team_ai_keys::Migration),
            Box::new(m20261213_000001_stripe_events::Migration),
            Box::new(m20261214_000001_comp_plans::Migration),
            Box::new(m20261215_000001_inbox_automated::Migration),
            Box::new(m20261216_000001_plan_inboxes::Migration),
            Box::new(m20261217_000001_inbox_accounts::Migration),
            Box::new(m20261218_000001_ai_monthly::Migration),
            Box::new(m20261219_000001_inbox_attachments::Migration),
            Box::new(m20261220_000001_post_account_ids::Migration),
            Box::new(m20261221_000001_media_uploads::Migration),
            Box::new(m20261220_000001_target_retry::Migration),
            Box::new(m20261221_000001_post_notices::Migration),
            Box::new(m20261222_000001_repeat_ended_notice::Migration),
            Box::new(m20261223_000001_media_alt::Migration),
            Box::new(m20261224_000001_inbox_resume::Migration),
            Box::new(m20261225_000001_waitlist_name::Migration),
            Box::new(m20261226_000001_pinterest::Migration),
            Box::new(m20261230_000001_bluesky_inbox_retry::Migration),
            Box::new(m20261230_000001_x_inbox::Migration),
            Box::new(m20261230_000002_bluesky_activity_kinds::Migration),
            Box::new(m20261230_000003_inbox_actions::Migration),
            Box::new(m20261231_000001_meta_synced::Migration),
            Box::new(m20270103_000001_post_numbers::Migration),
            Box::new(m20270101_000001_inbox_moderation::Migration),
            Box::new(m20270102_000001_automation_safety::Migration),
            Box::new(m20270103_000001_wait_for_reply::Migration),
            Box::new(m20270104_000001_run_retries::Migration),
            Box::new(m20270103_000001_youtube_inbox::Migration),
            Box::new(m20270103_000001_threads_inbox::Migration),
            Box::new(m20270105_000001_story_mention_trigger::Migration),
            Box::new(m20270106_000001_automation_misses::Migration),
            Box::new(m20270107_000001_number_post_lists::Migration),
            Box::new(m20270107_000001_number_automations::Migration),
            Box::new(m20270107_000001_number_broadcasts::Migration),
            Box::new(m20270107_000001_number_newsletters::Migration),
            Box::new(m20270107_000001_number_inboxes::Migration),
            Box::new(m20270107_000001_number_inbox_items::Migration),
            Box::new(m20270107_000001_number_contacts::Migration),
            Box::new(m20270110_000001_trial_uses::Migration),
            Box::new(m20270110_000002_page_reports::Migration),
            Box::new(m20270109_000001_bluesky_read_stamp::Migration),
            Box::new(m20270110_000001_scheduler_ticks::Migration),
            Box::new(m20270110_000001_posts_live_idx::Migration),
            Box::new(m20270111_000001_scaling_indexes::Migration),
            Box::new(m20270112_000001_post_notice_retries::Migration),
            Box::new(m20270113_000001_account_deletions::Migration),
            Box::new(m20270114_000001_drop_team_slug_holds::Migration),
            Box::new(m20270115_000001_inbox_search_trigram::Migration),
            Box::new(m20270116_000001_credit_takebacks::Migration),
            Box::new(m20270117_000001_search_trigram::Migration),
            Box::new(m20270118_000001_inbox_retention_index::Migration),
            Box::new(m20270119_000001_team_storage_budget::Migration),
            Box::new(m20270120_000001_trial_card::Migration),
            Box::new(m20270121_000001_rate_limit_windows::Migration),
            Box::new(m20270122_000001_idempotency_secret_rows::Migration),
            Box::new(m20270123_000001_post_lease::Migration),
            Box::new(m20270124_000001_post_events::Migration),
            Box::new(m20270125_000001_saved_views::Migration),
            Box::new(m20270126_000001_ai_draft::Migration),
            Box::new(m20270127_000001_testimonials::Migration),
            Box::new(m20270128_000001_testimonial_wall::Migration),
            Box::new(m20270129_000001_user_terms::Migration),
            Box::new(m20270130_000001_tasks::Migration),
            Box::new(m20270130_000002_approval_notices::Migration),
            Box::new(m20270131_000001_wall_reports::Migration),
            Box::new(m20270132_000001_task_notices::Migration),
            Box::new(m20270133_000001_task_digests::Migration),
            Box::new(m20270134_000001_inbox_notices::Migration),
            Box::new(m20270135_000001_inbox_digests::Migration),
            Box::new(m20270136_000001_inbox_posts::Migration),
            Box::new(m20270137_000001_visibility_note::Migration),
            Box::new(m20270138_000001_team_ai::Migration),
            Box::new(m20270139_000001_replies_elsewhere::Migration),
            Box::new(m20270140_000001_answered_threads::Migration),
            Box::new(m20270141_000001_list_playlists::Migration),
            Box::new(m20270142_000001_playlist_made_at::Migration),
            Box::new(m20270143_000001_post_caption_reads::Migration),
            Box::new(m20270144_000001_older_reads::Migration),
            Box::new(m20270145_000001_team_likes_answer::Migration),
            Box::new(m20270146_000001_inbox_reactions::Migration),
            Box::new(m20270147_000001_inbox_read_by_them::Migration),
            Box::new(m20270148_000001_contact_email::Migration),
            Box::new(m20270149_000001_chat_channels::Migration),
            Box::new(m20270150_000001_utm_tags::Migration),
            Box::new(m20270151_000001_bio_pages::Migration),
            Box::new(m20270152_000001_post_labels::Migration),
            Box::new(m20270153_000001_review_links::Migration),
            Box::new(m20270154_000001_instagram_trial::Migration),
            Box::new(m20270155_000001_answered_done::Migration),
            Box::new(m20270156_000001_ai_reply_learning::Migration),
            Box::new(m20270157_000001_mcp_oauth::Migration),
            Box::new(m20270158_000001_replied_is_done::Migration),
            Box::new(m20270160_000001_telegram::Migration),
            Box::new(m20270161_000001_reply_origin::Migration),
            Box::new(m20270162_000001_short_links::Migration),
            Box::new(m20270163_000001_kept_pictures::Migration),
            Box::new(m20270164_000001_reply_setup::Migration),
            Box::new(m20270165_000001_reply_learning::Migration),
            Box::new(m20270166_000001_reply_jobs::Migration),
            Box::new(m20270167_000001_reply_languages::Migration),
            Box::new(m20270168_000001_account_archives::Migration),
            Box::new(m20270169_000001_agency_plan::Migration),
            Box::new(m20270170_000001_mastodon_apps::Migration),
            Box::new(m20270171_000001_team_nav_counts::Migration),
            Box::new(m20270172_000001_ai_reply_emojis::Migration),
            Box::new(m20270173_000001_account_post_default::Migration),
            Box::new(m20270174_000001_queue_slot_kinds::Migration),
            Box::new(m20270175_000001_automation_30_accounts::Migration),
            Box::new(m20270176_000001_comment_digest::Migration),
            Box::new(m20270177_000001_provider_apps::Migration),
            Box::new(m20270178_000001_site_admins::Migration),
            Box::new(m20270179_000001_app_settings::Migration),
            // inject-above (do not remove this comment)
        ]
    }
}
