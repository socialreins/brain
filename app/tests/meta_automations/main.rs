//! Automations on Facebook and Instagram against a mock Graph API (no real Meta call): the
//! engine's safety rules and, in the other modules, the rules Meta sets. Needs `DATABASE_URL`
//! like the request tests.
mod account_history;
mod ai_settings;
mod answered;
mod conditions;
mod dm_reactions;
mod draft;
#[path = "../support/entities.rs"]
mod entities;
mod hanging;
mod log;
mod lookups;
mod meta;
mod reactions;
mod reads;
mod reply;
mod reply_learning;
mod reply_origin;
mod reply_setup;
mod rules;
#[path = "../support/sql.rs"]
mod sql;
mod support;
