# AGENTS.md: brain

The Rust backend for SocialReins. Project overview and install docs live in
[socialreins/socialreins](https://github.com/socialreins/socialreins). This
backend replaces an earlier Laravel app.

## Run

```sh
docker compose up -d postgres
export DATABASE_URL=postgres://brain:brain@localhost:5432/socialreins_brain
export MAIL_LOG=true   # sign-in links go to the log
export ENCRYPTION_KEY=$(openssl rand -base64 32)
cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p socialreins-brain
```

## Layout

- `app/`: the one application crate (package `socialreins-brain`, library `app`, binary `brain-laravel`, the only server). `bootstrap.rs` is the Laravel Rust application and `bridge.rs` a middleware that puts back the `X-Forwarded-For` values Laravel's kernel strips. The code is in Laravel Rust's layout: handlers, requests and resources, Laravel models, services, jobs, mail, console, config sections and providers. `routes/` list each area's paths with their flow and body limit, `http/` holds `handlers/` (parse and respond), `requests/` (what a route accepts: bodies and queries, with their checks) and `resources/` (what it answers), `middleware/` (the route flow, the layers around every answer), `limits.rs` and `openapi.rs`, `services/` the work that is not about a request (publishing, the inbox, automations, billing, media; `services/connectors/` one client a network), `jobs/` background jobs, `console/kernel.rs` the list of the scheduled rounds (one module each in `jobs/scheduled/`) and `console/schedule.rs` the in-process runner that starts them (periods under a minute, locks and claims kept for several replicas); a round waits until the Laravel application is built (`AppState::built`, test `boot_scheduler`), so none runs without its scope, `mail/` the mails a feature sends as framework mailables (`notice.rs`) and the transport behind them (`transport.rs`: Resend, SMTP, log), `models/` Laravel models (`#[model]`), `providers/` what is registered in the service container,
  `config.rs` reads every env var (defaults live there and only there).
- Architecture migration: brain runs in Laravel Rust's own layout. A change must not alter what brain does unless it is meant to, and three snapshots in `app/tests/snapshots/` prove it: `routes.txt`, `openapi.json` and `schema.txt` (run by CI job `coverage`). Change one only for a real route, API or migration change: `UPDATE_SNAPSHOTS=1 cargo test -p socialreins-brain --test snapshots`, then read the diff. `app/tests/support/golden.rs` records an area's answers before it moves (`UPDATE_GOLDEN=1`) and replays them after. CI job `coverage` gates on the floors in `.github/coverage-floor.json` (one for the workspace and one for each area); raise a floor in the PR that earns it. `AppState` is one service in the container (`Inject<AppState>`), not a replaced thing: the framework has no synchronous container lookup, so the services functions read through `&AppState`. SeaORM is a dev-dependency, for the test fixtures only (`app/tests/support/entities.rs`).
- `ops/backup/`: the database backup job (pg_dump, age, S3-compatible bucket; own Dockerfile, README, runs as a cron service, not part of the brain image). Its prune rule has a test: `bash ops/backup/prune_test.sh` (GNU date).
- `app/database/migrations/`: one file per migration (`pub async fn migrate(tx)`, raw SQL), run in name order by Laravel's migrator on boot (`app/src/database/migrations.rs`), forward only; a new migration is a new file, named `m<yyyymmdd>_<nnnnnn>_<what>` so it sorts after the last. `seaql_migrations` is the old runner's table and is no longer read. Needs Postgres's `pg_trgm` extension (contrib; the official image has it): inbox search (`ILIKE '%q%'` on `inbox_items.text`, `author_name`, `author_handle`) uses trigram GIN indexes, and `grouped_sql` makes a search prove a matching DM per conversation so those indexes are used.
- `crates/*`: framework-free domain code. Never depend on `axum` or `sea-orm` there.
- `/v1` routes carry `utoipa::path` annotations; `/openapi.json` is generated from them.
  `PATCH /auth/me` and `POST /auth/terms` are documented there too, under their own `/` server
  (`auth::api`).
- Terms and Privacy: `GET /auth/me` (and the answer of a sign-in) carries `terms:
  {accepted, version, current}`; `current` is `auth::TERMS_VERSION`, the date the text last
  changed, and `accepted` is only true when `users.terms_version` is that same version. Bump the
  constant and everyone is asked again. `POST /auth/terms {version}` records `now()` and the
  version for the signed-in user, refuses any other version (`422 stale_terms`) and never moves an
  existing `terms_accepted_at`. The web app keeps a person on `/welcome/terms` until it is done;
  the record is in the person's own export (`http/handlers/account.rs`).
- `app/src/mcp/`: `/mcp`, whose tools call the same service fns as their `/v1` routes; `list-posts` answers pages of its own (20 posts, at most 50 or 45,000 bytes, then a second text `more: ...` with the total and a cursor), and it, `list-inbox-items` and `get-inbox-conversation` leave out fields that are `null` or an empty list, because an assistant cannot use an answer over about 50,000 characters; `mcp/oauth.rs` is MCP sign-in (OAuth 2.1, PKCE, dynamic registration): a code from the web consent page becomes an ordinary API token (`api_tokens::mint`), so the bearer path and revocation are unchanged. Any site may call `/mcp` and the sign-in from a browser (`mcp_cors` in `http/middleware/wrap.rs`): never read a cookie on a path in `open_to_browsers`.
- `app/src/services/billing.rs` and `http/handlers/billing.rs`: Cloud billing. `BILLING_ENABLED` (off by default and on
  self-host, where nothing is capped) makes a team's subscription decide what it may use (`effective`; no live
  plan means nothing). `plans` holds the limits (NULL is unlimited), `subscriptions` one row per team, written by
  the payment provider's webhook (not built yet), and `credit_ledger` prepaid credits for `x` posts and `ai`
  calls: signed amounts, balance is the sum, `grant` and `spend` take an idempotency `ref` unique per team and
  kind, and `spend` locks the team row so the balance never goes below 0. `GET /v1/team/billing` and
  `GET /v1/team/credits` are read-only for any member. With billing on, `save_account` (new accounts, under a team row lock), invitations and their acceptance, and the create or send handlers of automations, broadcasts and newsletters answer `402 plan_limit` (`controllers::billing::plan_limit`, `needs_automation`); inbox create counts custom inboxes against `plans.max_inboxes` under the team row lock (`limit: "inboxes"`); OAuth callbacks redirect with `connect_error=plan_limit`. `plans.max_contacts` is enforced when billing is on, in the one SQL statement that stores an item (`inbox::INSERT`, its `billing` argument): past the limit a new person makes no contact (the item is stored with `contact_id` null: it still arrives and answers, but its person has no tags and their DMs are not grouped as one conversation), the contacts there stay and keep updating, and a team with no live plan makes none; `GET /v1/team/billing` shows `usage.contacts`. One free trial per person, not per team (`trial_uses`, keyed by `core::email::person_key`: no `+tag`, no Gmail dots): checkout adds the trial only when the team never had a plan and the person has no row, puts the key in the subscription's metadata, and the webhook writes the row once Stripe starts the trial (a second trial that starts for the same person in another team is cancelled like a second live subscription); `billing.trial_available` says whether checkout would. A trial is also once per card: while a subscription event says `trialing`, the webhook reads the subscription's payment method from Stripe (GET only: the expanded default payment method, else the customer's `invoice_settings` default) and stores the plain SHA-256 of its `card.fingerprint` in `trial_uses.card_hash`; a second trial that starts on a card already in that column, even for another person, is cancelled the same way (`Extra`) and both rows are kept. checkout may collect no card at all, and a failed read is treated the same: a trial with no card is recorded by its person key alone (`card_hash` NULL), which is the older email rule; nothing forces card collection. With billing off, `ANTHROPIC_API_KEY` is capped per team a day (`AI_DAILY_CAP`, default 200, 0 is none; `skipped: ai_daily_cap`). New automations get a 10 minute per-person cool-down unless the input says `cooldown_minutes` (0 is none; a `PUT` without it keeps the stored value). With billing on, an X target holds one `x` credit per post (the root and each thread part still to send) before anything is sent, under a fresh ref (`publish_target_held`), and `release_x` gives back the ones that did not go out; a team without credits for the whole thread fails the target before sending, saying how many it needs. A crash between the two keeps the held credits, except that `x_credit_sweep` (hourly, billing on) grants back, under the spend's own ref and the reason `x post unsent (swept)`, the credits of a spend over 2 hours old (and under 7 days) still marked `x post` (`release_x` renames a spend whose credits all stayed spent to `x post kept`), with no grant under that ref, the latest of its target, whose target is `failed`, untouched since its attempt ended (within 20 minutes of the spend), with no remote id, no thread part and an error `publish::credit_kept` calls certainly unsent; a post that may have gone out (a timeout, a run cut off by a restart) keeps its credits and is settled by hand. `POST /v1/admin/teams/{id}/credits` grants credits by hand.
- `app/src/services/stripe.rs` and `http/handlers/stripe.rs`: Stripe for Cloud. `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`, `STRIPE_PRICE_SCHEDULER`, `STRIPE_PRICE_AUTOMATION` and their `_YEARLY` twins (shape-checked and distinct at start; checkout needs the key and all four prices, the webhook only its secret). The Agency plan adds `STRIPE_PRICE_AGENCY` and `STRIPE_PRICE_AGENCY_YEARLY`, both or neither (`Stripe::with_agency`); `Stripe::offers()` lists the plans that can be bought now and `GET /v1/team/billing` returns it as `offers`. `POST /v1/team/billing/checkout` and `/portal` are owner only with a recent sign-in. `POST /webhooks/stripe` is the only writer of `subscriptions`: raw body signature first, the event id in `stripe_events` in the same transaction as the change, `provider_event_at` drops older events, and the team comes only from the metadata brain put on the subscription (or the row already holding that subscription id). A price that is no plan is logged: on the subscription the team already holds, the event applies with the plan it has (so a renewal or an end is never lost), and on any other it is ignored. An unstarted (`incomplete`) subscription or an unknown team is logged and ignored, and its event id is not stored, so it can be resent from Stripe once mended. A second live subscription for a team (two checkouts open at once) is never written: it is cancelled in Stripe and logged (a person refunds any charge). `POST /v1/team/billing/credits` sells X credit packs (`stripe::PACKS`, prices `STRIPE_PRICE_X100`/`X500`) as one-time Checkouts; the paid `checkout.session.completed` grants them through `billing::grant` keyed by the session id, the team and pack only from the session metadata brain set. The grant's reason names the payment (`x pack <payment_intent>`): a paid `charge.refunded` or `charge.dispute.created` of that payment takes credits back (`take_back`, in the event's transaction): a refund its share (`amount_refunded` of `amount`), a dispute the whole pack, never below a zero balance (the ledger row `ref` is `takeback:<event id>`, its reason says how much was already spent), and `credit_takebacks` adds up the events of one payment so none takes back more than the pack; a won dispute gives nothing back, and a payment brain did not grant (a subscription, a pack granted before reasons named the payment) is only mailed to the admins, as every refund and dispute is. The operator digest counts the last day's take-backs. Comped plans: `subscriptions.provider = 'comp'`, `active`, no period; given by the comp migration to every team that existed then and by `PUT /v1/admin/teams/{id}/plan`, never over a live Stripe plan. Billing emails (`tell_owners`) go to the team owners after the event commits: trial ending (`customer.subscription.trial_will_end`, not for a trial already set to cancel), the first `invoice.payment_failed` of an invoice (`attempt_count` 1), and a live plan ending. Stripe sends the receipts. The portal opens with our own configuration (`Stripe::portal_configuration`): upgrades prorated and invoiced at once, downgrades and cancels at the period end.
- `app/src/http/handlers/account.rs`: `POST /v1/account/export` and `DELETE /v1/account`, session cookie only. The export is a table-driven allowlist (`OWN`, `MEMBER`, `TEAM_PARTS`: `cols` are exported, `skip` are left out on purpose) written one page of `PAGE` rows at a time into a channel, so memory is one page; a test fails when a column of an exported table, or a table with a `team_id`, is in neither list (`NOT_EXPORTED`). New table or column: decide it there. One export an hour per user (`rate_limit_hits`, bucket `export:<user>`). `erase` is one transaction: lock the user and their teams, refuse a team they alone own that others belong to, cancel each solo team's Stripe subscription (inside the transaction, so a Stripe failure removes nothing), delete those teams (slug retired like `DELETE /v1/team`, which does not cancel Stripe), clear rows keyed by their email, hash their `trial_uses` key (`trial_offer` reads both forms), delete the user (cascade), write an `account_deletions` count row. Stored files of a deleted team go with the media sweep (`SWEEP_DAYS`, 7 days).
- `app/src/services/settings.rs`: the server settings an admin can save in the console instead of environment variables (`app_settings`; secrets sealed). `DEFS` lists each with its group, words, `secret`, the `env` variable it replaces and `restart`; saved overrides env. The `server` group (Admin, Settings, Server) holds `server.terms_required` (`TERMS_REQUIRED`, read live by `AppSettings::terms_required(site.terms_required)`, so a saved value beats the environment and removing it brings the environment back), `server.terms_url` and `server.privacy_url` (`TERMS_URL`, `PRIVACY_URL`, `AppSettings::legal_urls`, served by `GET /auth/providers` as `terms_url` and `privacy_url`; `AppSettings::legal_warning` is the overview's and the diagnostics' warning, through `AppState::config_warnings`, while people are asked and an address is missing, never on socialreins.com: `Site::hosted`), `server.inbox_retention_days` and `server.team_storage_bytes` (live, `AppSettings::inbox_retention_days(base)` and `team_storage_bytes(base)`, where `base` is the environment or default in `Site`) and `server.media_max_bytes` (the only `restart` one: `AppState::use_saved_settings` sets `media.max_bytes`). A setting's `default` (`default_of`) is what applies with nothing saved and nothing in the environment; `restart_pending` compares only the `restart` settings of a group. Read at start and every minute; the mailer (`Mailer::Shared`) is rebuilt when mail settings change. With no mail in the environment (no `RESEND_API_KEY`, `SMTP_URL` or `MAIL_LOG=true`) the environment's mailer is `Mailer::Off`: brain still starts (the saved settings are read after `Config::from_env`), `server.rs` warns once if none is in force then, `GET /auth/providers` says `mail: false` (`AppSettings::mail_sends`: only a provider counts, not the log), and every send fails with `mail::NOT_SET_UP`; only `MAIL_LOG=true` writes mail to the log. Storage settings are `restart` (the media store is built once at start by `AppState::use_saved_storage`; `POST /v1/admin/server-settings/storage/test` writes, reads and deletes a probe file in the saved bucket, or the disk). Billing applies live: `billing::Module` (`AppState.billing`) is the one place that says whether billing is on (`on()`) and which Stripe is in force (`stripe()`); every copy of the state shares it, `AppSettings::apply_billing` sets it, and `validate_billing` refuses billing that is on without the key, the webhook secret and the four plan prices (`billing_incomplete`), since teams would be held to a plan they cannot buy. Never read `Config::billing_enabled` anywhere else. A new group adds its `Def`s, a `build`/validate rule and a console page. A secret is never returned: the console gets `has_value` and `masked` (`socialreins_core::mask`: `tail` is eight dots and the last four characters, only the dots under 12 characters; the SMTP address goes through `url_password`, `smtps://user:••••@host:465`), and a save with the box empty keeps the stored one. A secret is sealed in `app_settings.sealed`; `AppSettings::load` seals a secret row found in the plain `value` column (idempotent, never twice), so a row put there by hand ends up sealed. Admin settings and social app answers carry `Cache-Control: no-store`.
- `app/src/services/key_check.rs`: is `ENCRYPTION_KEY` the key that sealed this database? `server::run` asks it right after the database connects, before the saved settings are read (`AppSettings::load` seals rows, so it writes) or anything else is. The proof is the one row of `key_check` (a constant sealed with the key, written by the first start that proves the key: an empty database, or one whose sealed values open). A database from before the table has no row, so up to 5 sealed values of each of `social_accounts.access_token`, `app_settings.sealed`, `team_ai_keys.key`, `team_webhooks.secret`, `provider_apps.client_secret`, `mastodon_apps.client_secret` and `chat_channels.url` stand in for it once; one unreadable row never stops a start, only every row tried failing does (`ENCRYPTION_KEY does not match the key that sealed this database: nothing was changed. Use the original key.`; a refusal writes nothing). A new table that seals a secret goes in `SEALED`. `ACCEPT_NEW_ENCRYPTION_KEY=true` (the original key is lost) replaces the row with the new key's and warns; every saved login then has to be connected again. The key must never change. A saved login a publish cannot open (`publish::UNREADABLE_LOGIN`, also `publish::unopened_refresh` for a refresh token that is saved and does not open) fails the target with that text and never flags the account `reconnect`: only a platform refusing a token that opened is a reconnect.
- `app/src/services/error_tracking.rs`: Sentry, off unless a DSN is set; nothing is sent without one. The DSN is the `monitoring.sentry_dsn` setting (group `monitoring`, `restart`), set in the admin panel and documented only there (no `.env.example` line, no README row, nothing that tells a self-hoster to use env). Its env `SENTRY_DSN` is an undocumented legacy fallback that keeps SocialReins Cloud's existing deployment reporting without a production save; a saved panel value replaces it, and brain starts Sentry from it after the settings load (`server.rs`), so a change waits for a restart (a live client swap is not reliable: thread hubs keep the client they first saw). `parse_dsn` is the one check (Sentry's parser, a numeric project id, https, or plain http only to this machine); `check()` uses it. `GET /auth/providers` carries `error_tracking: {dsn, saved}` (null when off) so the web server and the browser report to the same DSN at run time; a DSN in brain's own env alone is not handed out (SocialReins Cloud keeps separate DSNs per project). `POST /v1/admin/server-settings/monitoring/test` (admin, recent sign-in) posts one test event straight to the DSN's envelope endpoint, so it proves the DSN itself works and answers Sentry's status (`422 error_tracking_off`, `502 sentry_failed`), with `running` saying whether this server already uses that DSN.
- `app/src/services/admins.rs`: who is a site admin: `ADMIN_EMAILS`, `OWNER_EMAIL`, the people named in the admin console (`site_admins`, read into a live cell at start and every minute), or the oldest account while nobody is named. Every admin check goes through `http/handlers/waitlist::is_admin` (async); the console never removes the last admin named (`last_admin`).
- `app/src/services/provider_apps.rs`: the apps registered at each network (meta, threads, linkedin, linkedin-pages, x, tiktok, pinterest, google; LinkedIn has two because it approves the Community Management API only for an app with no other product, `linkedin::App`), settable from the admin console (`http/handlers/admin.rs`, `/v1/admin/settings/apps*`) instead of the env vars. Every connector keeps its credentials in a shared `Live` cell (`Creds`, `connector.app_cell()`), never a plain field, so `ProviderApps` can swap them while the server runs: `AppState::new` wires the cells from the config (what the environment gave is the fallback), `ProviderApps::load` applies the `provider_apps` rows (secret and Meta/Threads webhook verify token sealed with the cipher) at start and in the scheduler's `social apps` round (every minute, so replicas follow), and a save or delete applies at once under a lock shared with `load`. A saved row replaces the environment's for its network. `AppState::providers()` (GET `/v1/connections/providers`) reads the connectors live, so there is no stored list; Google's one app feeds both the YouTube cell and `AppState.google` (sign-in, a `Live<Option<Google>>`). Never return or log a secret (`SocialApp.secret_masked` and `extra[].masked` are the only trace of one: `mask::tail`), and a new connector with an app takes a `Creds`, adds a `NETWORKS` entry and a `Wiring` field. `Network` also carries what the console shows on a card: `webhooks` (paths after `BRAIN_URL`), `scopes` (a test holds them to each connector's `SCOPES`), `notes` (review and limits, taken from the install docs, never invented), `extra` (`ExtraDef`: the webhook verify token, `required` for Meta since Facebook and Instagram comments and DMs arrive only through the webhook, not enforced on save) and `flag` (`FlagDef`: Meta Human Agent and LinkedIn Community Management API as a tick, saved by `PUT /v1/admin/settings/apps/{provider}/flag` in `app_settings` under `apps.<network>.<flag>`; `Meta::human_agent()` and `LinkedIn::community_api()` read the saved tick (`Tick` cell) over the env field, so a tick applies at once and other replicas follow in `load`). `OWNER_EMAIL` counts as an admin in `waitlist::is_admin` (the Railway template sets no `ADMIN_EMAILS`); the operator digest goes to every admin the same way.
- `app/src/mail/operator_digest.rs`: the daily mail to every admin (`Admins::list`: `ADMIN_EMAILS`, `OWNER_EMAIL`, the people named in the console, else the oldest account; 08:00 Asia/Dhaka, scheduler loop `operator digest`, one round every 10 minutes). Counts come from `post_notices` of the last 24 h (by network, one per post; approval notices are not counted), each as the post stands now: a failed or part failed post that has since published on every account counts only on the "Recovered after retry" line. Reasons are `posts.error`, else the post's newest `failed` event (what the timeline shows), with accounts, link paths and queries, tokens and addresses stripped, teams are slug and post numbers only. Zero everywhere sends nothing except an all-clear line on Mondays. The day's row in `rate_limit_hits` (`operator-digest:<Dhaka date>`) is the record that makes it once a day, given back when no mail could be sent. Backup age is read from `backups/latest.json` through the media store: over 7 h or unreadable is a problem, but a file that was never written (no `db-backup` job on this install, the usual self-host) is no problem and leaves the backup line out. Sign-in mails (link or no-account notice) that still failed after their retries are counted as hits in `rate_limit_hits` bucket `signin-mail-failed` (`mail::SIGNIN_FAILED`) and listed as "Sign-in mails failed (N)"; any count is a problem. With `BILLING_ENABLED` and a Stripe key it also adds "Stripe mismatches" (`services/stripe_check.rs`): the `active`, `trialing` and `past_due` subscriptions Stripe lists (read only, `GET /v1/subscriptions`) against `subscriptions` rows of provider `stripe`, one line a team (slug or code, never an id or an email) for Stripe-only, brain-only, status and plan differences; anything changed in the last 30 minutes is left out, and nothing is written. No new variable, table or route.
- `app/src/http/handlers/ai_settings.rs`: a team's AI settings (`team_ai`). `source` is
  `off` (the default, and every team without a row: no AI call is made, runs are `skipped: ai_off`), `ours`
  (`ANTHROPIC_API_KEY`) or `own` (the team's key). `automations::ai_pay` is the one gate and payment for every AI
  call of a team (automations, suggestions, and any new AI feature: never call `Ai::write` around it). `GET
  /v1/team/ai` (every member; the key only for owners and admins; `usage` is the last 24 hours on our key with
  billing off), `PUT` (owners and admins). The feature Comment replies: `suggest` lets any member ask `POST
  /v1/inbox-items/{id}/suggestions` (a comment, mention or DM, 1 to 5 replies from the comment, its post's caption
  and image descriptions, up to 6 earlier messages of its thread, or from a DM's conversation, and the team's `tone`;
  the prompt also carries the account's name, handle and kind (`ai::account_kind`, from the provider and `meta`
  only: nothing stored tells one person's Page from a brand's) and has the model work out who is speaking (a
  person or a brand) and whether the post is about the account's own product or someone else's, so a person is
  answered for as a peer and a brand as that brand; a reply's length follows the person's message (as a rule no
  longer than it plus a few words, one sentence by default, a fragment is fine, at least two of the five a handful
  of words), `ai::norm` gives each network's shape and never a sentence count to fill, nothing the person showed
  they know is explained back, and an answer to a question the account asked is received, not graded; `services/ai.rs` has
  both cases as fixtures and an ignored test that prints their prompts
  (`cargo test -p socialreins-brain --lib print_the_bank_case -- --ignored --nocapture`);
  a DM's prompt says the reply is a private message and the item's DM reply refusals apply, such as
  `threads_no_dm`, `no_dm_access` and Meta's `outside_window`; nothing is sent; a call with nothing usable is given
  back), `auto` also runs one automation the settings own (`team_ai.auto_automation_id`:
  `ai_reply_publicly` on every account, 10 minute cool-down): `run_matching` runs it after the team's other
  automations and, with `skip_handled` (default on), skips a comment another automation acted on, may have answered
  (an unclear send, or a run cut off at one: `handled`) or holds a draft
  for (`skipped: handled`). That automation answers `409 managed` to `PUT`, enable, disable and `DELETE` on
  `/v1/automations/{id}` and carries `managed: true`; switching the mode off switches it off and keeps it.
  Suggestions take `previous` and a member's `feedback` (up to 300 characters, its addresses allowed) and keep only
  replies that pass `ai::well_formed` (a finished sentence, no hashtag, no emoji unless the person used one) and the
  link, leak, length and repeat checks; fewer than 3 usable asks the model once more, paid once. Learning
  (`team_ai.learn`, on by default): the suggestions shown for an item are kept in
  `ai_reply_examples` (team, account, item, cascade with each), and the first reply a person sends to it within a
  day (`inbox` `send_reply` calls `learn_sent`) is kept with `edited`; up to 8 of the team's own kept replies are
  the prompt's `<examples>` (same account, kind and network first), never another team's. Rows never answered go
  after 7 days. `team_ai.voice` (up to 1000 characters) goes in the prompt when the team learns; `POST
  /v1/team/ai/voice` (owners and admins, one paid call) drafts it from up to 30 kept replies, `422 no_examples`
  under 3. Reply origin and kept suggestions (step 1; migration
  `m20270161`): every set of suggestions shown is also one `ai_reply_suggestion_sets` row (team, account, item,
  cascade with each; `suggested`, and `feedback`, the Regenerate note that produced it), and the suggestions
  answer carries its id as `set_id` (`null` when the team does not learn: nothing is kept). A set no person
  answered after it was shown goes after 7 days, on the team's next suggestion call (`shown`). Every reply
  `inbox::send_inner` stores says where it came from in `inbox_replies.origin`: `automation` for any automation
  send (set there, so no caller can forget it), and for a person's reply (`send_reply`) what
  `ai_settings::origin_of` decides from the kept sets: `ai` when the sent text equals a kept suggestion of the
  item, `ai_edited` when the request's optional `suggestion: {set_id, index}` names a kept suggestion the text
  differs from (`edit_ratio`: `core::edit::ratio`, Levenshtein distance in characters over the longer text's
  length, first 2000 characters of each), else `manual`. The hint is never believed by itself: one that names
  nothing kept for that item changes nothing. `suggestion_set_id` and `suggestion_index` say which suggestion.
  Untagged (NULL) stay replies sent before the migration, on-network replies, broadcasts, and a person's reply
  while `team_ai.learn` is off (no sets are kept then, so `manual` would be a guess). The learning run reads
  them (below). Both are in the account export. Setup, instructions and rules (step 2; migration `m20270164`, table `ai_reply_layers`: one row a level, the team's with
  `social_set_id` NULL and one for each set that saved its own): `http/handlers/reply_setup.rs` stores and
  serves a level (`GET`, `PUT /v1/team/ai/reply-setup`; `GET`, `PUT`, `DELETE
  /v1/social-sets/{id}/reply-setup`; members read, owners and admins write) and `services/reply_rules.rs` holds the
  rules with no database. A level is free-text `instructions` (2000 characters) and up to 30 `rules` (200
  characters each, `{id, text, checked, check, recognised}`). Inheritance (`reply_rules::combine`): the
  team's instructions, then the set's, and the prompt says the set's wins; the rules of both, and a set
  switches single team rules off by id (`rules_off`). Rules are hard limits, stated in the prompt
  (`<team_instructions>`, each part with `from="team"` or `from="set"`, the team's text escaped;
  `ai::layer_guidance` says they win over everything else the team gave and never over the lines on
  links, untrusted data and the answer's format). A rule with a `Check` (`banned_text`, `no_emoji`,
  `no_hashtags`, `max_sentences`, `max_characters`, `max_words`) is also checked on every suggestion;
  `reply_rules::recognise` reads the check from the obvious wordings when a rule is saved, with a regex
  and never a model. A suggestion that breaks a checked rule is not shown: the second ask the endpoint
  already had (fewer than 3 usable) also runs when one broke a rule and names what broke
  (`<broke_rules>`), and what breaks one again is dropped; still at most 2 model calls and one payment a
  request, given back when nothing is left. Setup comes first: until the level in effect has `setup_at`
  (instructions or rules saved, or `none: true`), suggestions answer `409 setup_needed` with `level` and
  `set_id`; the level in effect is the set when the comment's set switched replies on for itself (`mode:
  "suggest"`; `"off"` switches them off for the set), else the team. The migration marks every team
  whose source and Comment replies were both on as set up, with `instructions` NULL: until a team saves
  instructions, its `team_ai.voice` stands in and is sent as `<voice>` as before; after, the voice is not
  sent. A comment's set (`reply_setup::set_of_item`): of the live sets that hold its account and saved a
  level, the set its post was published from, then a set of the team's own before the default set, then
  the oldest. `GET /v1/team/ai/reply-setup/preview` (`?set=`) answers the team's part of the prompt as
  `ai::team_part` writes it for the real call too, with no model call. The automatic reply
  (`ai_reply_publicly`) is not gated by setup and does not read the rules yet. Reply languages (migration `m20270167`, columns `language` and `extra_languages` on `ai_reply_layers`): English
  until a team picks a primary language (and up to 5 more) in its `PUT .../reply-setup` (`languages:
  {primary, extra}`; absent leaves them as they are). A set with no primary language follows the team's;
  one with its own brings its own list. `ai::language_line` writes the prompt line: a reply is in the
  commenter's language only when it is an allowed one, else in the primary one. The answer is checked by script
  (`Languages::allows`, inside `Layer::broken_by`): more than 30% of its letters in a script none
  of the languages uses (Bengali when only English is picked, English when only Bengali is) counts
  as a broken rule, so the suggestions are asked again once and then dropped. Languages that share a
  script (English and French) are not told apart; the automatic AI steps are not checked. The automatic AI steps (`automations::ai_write`) get the same languages through
  `ai::language_rule`, unless the owner's own prompt names a language. The ignored printer
  (`print_the_bank_case`) also prints one prompt with rules and its second ask. The learning run and
  learned lines (step 3; migration `m20270165`, tables `ai_reply_learned_lines` and
  `ai_reply_learning_runs`, both keyed to the level's `ai_reply_layers` row and gone with it):
  `services/reply_learning.rs` holds the run with no database (the bounds, `prompt`, `parse`, `decide`, `cost`)
  and `http/handlers/reply_learning.rs` the rows, the endpoints and the tick. Learned lines are the third
  and weakest part of the prompt (`reply_rules::Kind::Learned`, `<learned>` inside
  `<team_instructions>`, after the rules, a set's own before the team's; `ai::LEARNED_GUIDANCE` is
  added only when there are any). `reply_rules::against` leaves a line out when it goes against a
  checked rule in effect (no model: the rule's own check run on the line, or a higher limit of the
  same kind); what was left out is in the preview as `learned_off`. Up to 12 lines a level, 200
  characters each. A run (`prepare`, then `finish`) looks at the team's level and then each set's own
  (at most 10 levels a run, the sets least recently run first), one model call a level: the team's own
  replies only (`gather`: up to 60 typed or edited replies, 30 kept sets where a suggestion was sent as
  it was, 30 Regenerate notes, newest first, each text cut and fenced as data), the level's instructions
  and rules, its current lines and the ones a person rejected. A level needs 5 replies and, after its
  first run, 3 new ones (`skipped_no_evidence`, no call). The answer is JSON (`{"lines":[{"id","text"}]}`)
  and `decide` applies it: pinned and edited lines and lines marked right are never changed, a line
  marked wrong is removed, a rejected or inherited line is not added, a line that fails `line_ok`
  (too long, markup, an address the team did not write) or goes against a checked rule is dropped. Each
  call is paid through `automations::ai_pay_as` like a suggestion (own key free; plan allowance, then
  one `ai` credit, ledger reason `ai learning run`; our key's daily cap with billing off), given back
  when the answer is unusable; with nothing to pay with the level and the rest of the run are
  `skipped_no_credits`, on record. `team_ai.learn_schedule` (NULL off, `weekly`, `daily`) and
  `learn_next_at`; `tick` (every 5 minutes, advisory lock, each due team claimed by one statement)
  runs due teams; only a `done` level moves the next run a full period, anything else retries a day
  later. `billing::Limits::learn_daily` (`plans.learn_daily`, the top plan): with billing on Weekly needs
  a live plan and Daily that flag (`402 plan_limit`, `learn_schedule`); billing off or the team's own
  key picks freely. `POST /v1/team/ai/learning/run` ("Update now") answers `202` and runs in a task,
  once in 10 minutes a team. With `team_ai.learn` off, the source off or no team setup, no run starts
  and no learned line is sent; nothing is deleted. The ignored printer `print_the_learning_run_prompt`
  prints a run's whole prompt. `services/ai.rs` asks our model with `output_config.effort = "low"` and `max_tokens` 4000: thinking counts against
  `max_tokens`, and at 800 it cut answers; a cut answer (`max_tokens`, `length`) is an error, never used.
- `app/src/http/handlers/ai_key.rs`: BYOK. `team_ai_keys` holds one sealed key per team: `provider` is the API it
  speaks (`anthropic` or `openai`), with an optional `base_url` (any compatible endpoint: `https://`, a public
  host, checked when saved and on every call by `Ai::base_url`; called through a client that resolves only public
  addresses and follows no redirect) and `model` (needed with a base URL), plus `last4`. `/v1/team/ai-key` is owner
  and admin only and never answers the key; saving one sets the team's source to `own`. `POST
  /v1/team/ai-key/test` makes one call with it (50 a day). `key_of` gives the clear key to `ai_pay`.
- `app/src/http/handlers/ai_compose.rs`: `POST /v1/ai/compose`, AI writing help in the composer (ideas, a rewrite per network, hashtags). Pays like AI steps through `automations::ai_pay` and `ai_refund` (keyed by team), so the team's AI source (`off` answers `422 ai_off`), `AI_DAILY_CAP` and credits apply the same; a per-person limit of 10 calls in 10 minutes; the answer is JSON the model writes, read by `read_answer`, which drops a text over its limit or with an invented link. Nothing is stored.
- `app/src/services/ai.rs`: AI steps in automations (`ai_send_dm`, `ai_reply_publicly`, as actions or flow steps;
  `automations::ai_send`) and reply suggestions (`suggest_prompt`, `parse_suggestions`). The team's source decides
  the key: `own` is free and unmetered; `ours` is `ANTHROPIC_API_KEY`, which
  with billing on is paid by `billing::spend_ai` under the ref `ai:{run}:{step or kind}`: the plan's
  `plans.ai_monthly` allowance per calendar month (UTC, `ai_plan` ledger rows) first, then 1 `ai` credit,
  given back when nothing usable came back; a ref given back is never paid or written again. The stranger's
  name and message go to the model capped, escaped and fenced in `<incoming_message>`. A reply that repeats
  12 words of the prompt in a row (`ai_leak`) is never sent. Models live only in `services/ai.rs` (`ANTHROPIC_MODEL`, `OPENAI_MODEL`); `anthropic_url` and
  `openai_url` are overridable for tests. A reply that is empty, too long for the network (`inbox::fits_on`)
  or holds a link, domain, email or @handle that is not in the owner's prompt (exact normalised hosts, after
  NFKC, zero-width characters and look-alike or spelled-out dots) is never sent. Keys and prompts are never logged.
  At most 8 calls on our key are out at once in a process; calls on teams' own keys (`Target.team`) have places
  apart from those, 8 a team and 32 in all, so a team whose provider hangs holds up only itself.
- `app/src/http/handlers/labels.rs`: post labels. `labels` (team, name unique ignoring case, one of 8 named colours) and `post_labels` (post, label, team; the label by `(id, team_id)`, so a post can never carry another team's label) are tables of their own: making, renaming or deleting a label, or putting one on a post, writes nothing to `posts`, so no scheduled post changes or asks for approval again. Owners, admins and a whole-team token manage labels (`GET` for any caller); `label_ids` on `POST /v1/posts`, `POST /v1/post-groups` and `PUT /v1/posts/{id}` (absent keeps the post's, `[]` clears) and `PUT /v1/posts/{id}/labels` (not an edit: no new version, no approval reset) set them, in the caller's transaction (`attach`, so `validate_only` checks them too). Posts carry `labels`; `label_id` filters `GET /v1/posts` and `GET /v1/analytics`; a repeat's copy keeps its labels (`labels::copy`); the export lists both tables; `list-labels` is the MCP tool. At most 100 labels a team and 10 on a post.
- `app/src/http/handlers/review.rs`: client review links. A member (any member; a session or a whole-team token, never a read-only or set token) makes `POST /v1/review-links {name, post_ids (1..50 drafts or scheduled posts of the team), expires_in_days (1..90, default 14)}`; the answer carries the 256 bit token once (`token::new`, only its SHA-256 is in `review_links.token_hash`, found by hash and compared again with `token::same`; `idempotency::stores` leaves the route out so the token is never stored). A link's posts are fixed at creation (`review_items`). `GET /v1/public/review/{token}` and `POST /v1/public/review/{token}/posts/{item}/decision {decision: approved|changes, version, comment}` take no sign-in: a token that is malformed, unknown, revoked or expired is the same `404`, every answer is `Cache-Control: no-store` and `Referrer-Policy: no-referrer`, `logged_path` hides the token, and the page names no id of a post, team or account (`item` is the link's own id for a post). Limits: `review_read_limiter` 60 a minute and `review_decide_limiter` 20 a minute per IP, `review_link_read_limiter` 600 and `review_link_decide_limiter` 60 an hour per link, `review_make_limiter` 30 links an hour per person, 50 open links a team, a comment of at most 1000 characters (required for `changes`), at most 20 answers a post. Nothing here writes to `posts`: an answer is one `INSERT` into `review_decisions`, an append-only log with the link id, the post, the time and `seen`, the `FINGERPRINT` (md5 of the post's text, media, alt texts, thread, first comment, cover, time, network settings and accounts) of the post as the client saw it. The page sends that `version` back; the insert takes it only while the post is still a draft or scheduled in a live set and its fingerprint is the same (else `409 changed`), so a decision on an edited post is void by itself and a label or an approval (neither is in the fingerprint) never voids one. A client's answer is advice: `posts.approval` is never touched (a member makes links, so a link must not release a post the team holds back for an owner or admin). `Post.client_review` is the newest answer that still matches (`reviews_of`, one query in `posts_json`). `GET /v1/review-links` and `/{id}` give the team the counts and each post's answer (`stale` for one given before an edit); `DELETE` revokes at once and keeps the answers. Each post of a link also has a conversation (`review_messages`): the client writes with `POST /v1/public/review/{token}/posts/{item}/messages {text}`, a member replies with `POST /v1/review-links/{id}/posts/{post_id}/messages` (`say` writes both in one statement: 1000 characters, 100 a side a post, only while the link and the post are open). `messages` on both reads merges the comments with every answer, oldest first; a teammate's `name` goes to the team only, never to the client. An answer and a client's comment are mailed (`mail/review_mail.rs`, queues `review_notices` and `review_message_notices`, a daily cap each) and go to chat as `review_answered` (`decision` is `comment` for a comment). The client gets no notice of a reply: no address is known.
- `app/src/services/utm.rs` and `crates/core/src/utm.rs`: UTM tags on a post's links. `teams.utm` is the team's template and `posts.utm` a post's own (`Template`: `on`, `source`, `medium`, `campaign`, saved as slugs; the post's fields win, `on` off unless one says on). `publish::utm_tags` resolves them per target (`source` defaults to the network, `medium` to `social`, `campaign` to the post's list name) and `utm::tagged` rewrites the body, thread parts and first comment at publish time only; the stored text is never changed. `core::utm::tag` leaves alone a link with a `utm_` key, a shortener, a non-http link and a link cut at its own `)`, and keeps the fragment; tags that would take text over the network's limit (`post::check`, so X counts a link as 23) are dropped for that text, never failing a post. A new column of `teams` or `posts` goes in `account.rs`'s export lists.
- Facebook and Instagram DMs the account sends on the network itself (webhook echoes, `message_echoes`, and the account's own messages in the conversation read) are kept as `elsewhere` replies by `inbox::sent_elsewhere` and answer the conversation (`meta_inbox::echoes`, `listed_sent`); a send from here deletes the echo copy of its own message first. `POST /v1/inbox/refresh` (`meta_inbox::refresh_team`) reads the team's Meta accounts now, for the Refresh button, skipping any read in the last 20 s.
- `app/src/jobs/reply_jobs.rs` and `reply_now` in `http/handlers/inbox.rs`: the web app's replies go through a queue. `POST /v1/inbox-items/{id}/reply-jobs` saves a `reply_jobs` row and answers `202` at once, `reply_jobs::start` sends it in a task with the same code as `POST /v1/inbox-items/{id}/reply` (`reply_now`, which stays and answers at once for the API, MCP and tests), and `GET /v1/reply-jobs/{id}` says `queued`, `sending`, `sent` (with the `item`), `failed` (`status`, `error`, `message` as the route would have answered) or `unsure` (a 5xx after the send began, a `422` whose `error` is in `bluesky::MAY_HAVE_SENT`, `threads_unsure`, `mastodon_unsure` and, on every other network, `send_unsure`: a send answered with a server error or no id, or cut off, so the reply may be up, its `message` kept; or `sending` for over 10 minutes). One queued or sending job an item (partial unique index `reply_jobs_active`, `409 reply_in_progress`); a job is claimed `queued` to `sending` in one statement and never run twice or retried, so a failed reply goes back to the person. The `reply jobs` scheduler loop (30 s) runs jobs queued over 45 s, marks cut-off sends `unsure` and deletes jobs finished over 7 days ago. A reply to an item from an automation does not use the queue. On shutdown `reply_jobs::stop` (with `publish::stop`) stops new claims, the job stays `queued` for the next instance's sweep, and `reply_jobs::drain` (20 s, next to the mail drain in `server::serve`) waits for sends in progress, so a deploy does not leave a reply `unsure`. `POST /v1/inbox-items/{id}/check` asks Meta (`meta_inbox::still_there`, a GET of the comment with the account's token) whether a Facebook or Instagram comment still exists (`exists` true, false, or null when it cannot be told; Meta's `100`/subcode `33` and `404` are "gone"), and `POST /v1/inbox-items/{id}/gone` asks again and, only when Meta says so, keeps it as deleted and `done` (`settle_gone`; `409 still_there` or `unknown` otherwise). Both are for any member, share the moderation limiter, and have no request test yet (the Meta mock in `tests/requests.rs` has no GET of a comment).
- `app/src/services/account_archive.rs`: a disconnect keeps the account's inbox history, and its places in sets and custom inboxes, for 30 days. `disconnect` (http/handlers/connections.rs) calls `archive` inside its transaction before deleting the account: every row as JSON (`account_archives` one row per team, provider and external id, `account_archive_rows` one row per kept row, `tbl` `<table>/<n>`, never one JSON of a whole table: that took Postgres's memory with a big account; an archive from before has the bare `<table>` with all its rows in one, and still goes back; contacts, inbox_items, inbox_replies, inbox_notices, inbox_reactions, ai_reply_examples, ai_reply_suggestion_sets, automation_runs, automation_misses, inbox_accounts, social_account_social_set). `save_account` calls `restore` when it made a new row for the same team, provider and `external_id`: the rows go back with the same ids and the new account's id (`jsonb_populate_record`, `ON CONFLICT DO NOTHING`); contacts and items together on one savepoint, every other table on its own. Both are best effort inside savepoints, so a failed snapshot or restore never fails the disconnect or the connect. The `account archives` scheduler loop (hourly) deletes snapshots past `expires_at`. A new table that hangs off `inbox_items` goes in `TABLES`. Matching is by the network's own id only; no handle fallback for a network without a stable id. A run that was waiting goes back as `skipped: automation_changed`, never to send. The archive's id is the account's old id (an older archive has it in its items), so what names the account without a foreign key (`NAMED`: an automation's `conditions.account_ids`, `saved_views.filters`, `account_ids` of a post not fanned out) names the new id after a restore; an account with no items is archived only when one of those names it or it is in a custom inbox or a set other than the default one (`placed`). A set or inbox deleted since is left out of what goes back. Anything new that stores an account id outside a foreign key goes in `NAMED`. Not brought back: anything of a LinkedIn or YouTube account, which keeps no archive.
- `POST /v1/inbox-items/{id}/reaction` (`react_item`, `meta_inbox::react`, `Meta::react`): a member reacts to a person's DM on Facebook or Instagram with an emoji, or takes it back with `{emoji: null}`, through the Send API's `sender_action` `react` / `unreact` on `{page}/messages` (Instagram through its linked Page; Meta added it on 2025-12-02, any emoji). One to twelve characters, no letters or digits (`valid_emoji`); a new one replaces the old. The emoji is kept in `inbox_items.moderation.reacted` and shown as `my_reaction`, `can_react` says whether the item takes one; a comment or another network answers `422 not_supported`. A chat Facebook makes from a comment ("Facebook created this chat because ... commented on your post") holds that notice and a copy of the comment as DMs, and neither is a message the person sent the Page, so Meta refuses a reaction to them (code 551, "not available"): `meta_inbox::comment_chat` finds them (the notice text, and a DM with the words of the same person's comment on the account within a day, in a conversation that has the notice), `can_react` is false with `react_blocked: "comment_chat"`, and a call answers `422 comment_chat` without asking Meta. Any other 551 or 2018001 on a reaction is `422 reaction_unavailable` (not the reply wording "cannot deliver a message"). Shares the moderation limiter (60 a minute per user). Our own reactions that Meta might echo are already dropped by `meta_inbox::reactions`. Tested against the mock only; not run on the live API.
- `app/src/services/short_links.rs`, `http/handlers/short_links.rs` and `crates/core/src/short.rs`: short links with click counts. `teams.short_links` is the team's switch (off by default) and `posts.short_links` a post's own setting, settled when the post is saved (a create takes the team's unless it says, an edit keeps the post's, null is off: `posts::create_post`, `update_post`, the group's inputs), so the team's switch never reaches a post already made. `publish::publish_claimed` plans every text after the UTM tags (`short_links::body`, `comment`), makes or reads the post's codes before anything is sent (`codes`: one row per post and link in `short_links`, unique on the post and `md5(url)`, so a retry, a second account and the first comment send the same code; a database error there is before the first platform call, so the target gets its one retry) and sends `Planned::sent`. With the setting off `base` is none and each text is exactly `utm::tagged` or the text itself: keep it that way, the tests named `links_go_out_as_written_unless_the_post_has_short_links` prove it per connector. Connectors only ever get text (Bluesky reads its facets from the text it is given, so they span the short link; Pinterest's `link` is the pin's own target and is never shortened), so nothing in `services/connectors/` knows about short links. `core::short` rewrites through `utm::rewrite`, the one walk over a post's links: never write a second link finder. Codes are 7 characters of an alphabet without look-alikes, always with a capital letter, because the web serves link in bio at the same `/l/` and a handle is lower case; a code is never reused (`short_link_tombstones`, written by a delete trigger, which is also why a deleted team's link answers `410` and not `404`). Lengths: a save measures a post that has the setting on with short links in place only where the text as written is over the limit (`measured`, in `posts::rule_problems`), and publishing falls back to the text as before when the shortened one does not fit. `GET /v1/public/short-links/{code}` is the web app's `/l/<code>` lookup and the only place a click is counted: one upsert per link and UTC day in `short_link_clicks`, only when `X-Visitor-User-Agent` (`short_links::VISITOR_AGENT`) passes `bio::is_visit`, the same bot list as link in bio; never store an address, agent, cookie or visitor id there. `SHORT_LINK_BASE` (default `WEB_URL`) is the only place the address comes from. Clicks are read in `posts_json` (`clicks_of`, `Post.clicks`), `GET /v1/posts/{id}/short-links` and `analytics::SCOPED` (`Totals.clicks`, null where no post has a link). `PUT /v1/admin/short-links/{code}` switches one link off (`disabled_at`), and `PUT /v1/admin/teams/{id}/short-links` all of a team's, the ones it makes later too (`teams.short_links_off_at`, checked in `RESOLVE` beside the link's own; giving them back leaves a link that is off by itself off). Not built: a team's own short domain.
- `app/src/services/playlists.rs`: a list's playlists on the networks (`SUPPORTED`: YouTube; `services/connectors/youtube/playlists.rs`). Not part of publishing: the `playlists` loop (every minute) reads from `list_playlists` and `list_playlist_items` what is missing (a published video of a list not in its playlist, a list whose name, description or privacy is not what was sent), leases those rows through `retry_at` (no advisory lock), then makes the playlist, updates it and adds the videos at their list position. A create is looked up by title from `started_at` before it is sent again and a video is looked up in the playlist before it is added, so a lost answer makes nothing twice. A failure is kept in `error` with a doubling wait; "playlist not found" on the read before an add means nothing (YouTube answers it for a playlist it just made) and the add goes on; from an add or an update it counts as deleted only when the playlist was made (`made_at`) over 30 minutes ago and `playlists.list` by id has none (`gone`); a playlist deleted on YouTube waits for `POST /v1/lists/{id}/playlists/{account_id}/retry` (`retry_at = 'infinity'`). Every write call first takes 50 units from `playlist_writes` (`room`, `spend`): `TEAM_UNITS` 500 a day per team and `PROJECT_UNITS` 1,500 over all teams, from midnight Pacific; a playlist without budget is `Stop::Capped`, waits until the reset (`retry_at`) and asks Google for nothing, not even a token. An update goes out at most every 15 minutes per playlist (`synced_at`). Nothing here deletes anything on a network. Another network: add it to `SUPPORTED` and to the `VIDEOS` join, and branch in `sync`.
- `app/src/http/handlers/waitlist.rs`: the public waitlist. No captcha: each new or unverified
  email gets a confirmation link to the web app, which posts the token to
  `POST /v1/waitlist/verify` (never a state-changing GET: mail scanners open links). Mail goes
  out after the reply, at most hourly per email, 20 a day per IP and 500 a day overall
  (`rate_limit::daily_reserve`). `POST /v1/waitlist/name` sets an optional name with the join's `name_token` (hash stored on a new row only, a dummy for a known email, valid an hour). `GET /v1/waitlist/count` counts verified signups, cached 30 seconds, and `GET /v1/admin/waitlist` is for `ADMIN_EMAILS` (`config.rs`) with a
  session cookie only; its `signups` are the newest 1000 the filters and search match, or one page
  of them with `?limit=` (1 to 200) and `?offset=` (a bad value is `422 invalid_query`, never clamped; a page past the end is empty), while
  `total` and `verified` stay overall and `matched` says how many the filters find in all, so
  a reader can tell what the page leaves out and show "1 to 50 of N". Approving means inviting: `POST /v1/admin/waitlist/{id}/approve` claims `approved_at` and sends the invite mail, and `invite_sent_at` (migration `waitlist_invite_sent`; rows approved before it count as sent at their approval, since nobody can say) is set only when that mail went out, so a failed or unconfirmed send leaves the approval standing and `invite_sent_at` null. `POST /v1/admin/waitlist/{id}/resend-invite` (`resend_invite`, no recent sign-in needed) sends the invite again to any approved signup (`404 not_found`, `422 not_approved`, `429 rate_limited` at the shared `waitlist:invite` cap, a failed mail gives its hit back), answers the same `{signup, mail}` and sets `invite_sent_at` on success. `mail` is `sent`, `failed` (the provider refused it: nothing went out) or `unsure` (the provider did not answer in time, `mail::send` error ending in `timeout`: it may have gone out, so the approval, and for a resend the cap hit, stay, and the web page tells the admin to check the person's inbox or the provider's log before pressing Resend; `approve` answers the same words). Invites in batches (`admin.rs`): `GET /v1/admin/waitlist-invites?count=N` previews the oldest N verified signups not yet approved, `POST` with their `ids` (1 to 50, recent sign-in) approves each by one claiming UPDATE (so nobody is mailed twice, `approved_at` is the invited timestamp) and sends the invite mail (`send_invite`: sign in with this address, 7-day trial, connect, publish) within 100 a day (`waitlist:invite` in `rate_limit_hits`); a reached cap gives the claim back (not approved, `capped`), while a mail that fails or times out behaves as a single approve does: the approval stands with `invite_sent_at` null and the answer names the signup in `failed_signups` (the provider refused it, so its cap hit is given back and a resend is safe) or `unsure_signups` (no answer in time, the cap hit stays), for the page's Resend invite; a sent mail sets `invite_sent_at`. `overview.waitlist.signed_up` counts approved emails with an account.
- `app/src/http/handlers/pages.rs`: public pages of posts. `teams.public_pages` (`PATCH /v1/team`,
  owner or admin) switches them on; `post_pages` holds one row per `subject` (the post's
  `group_id`, else its `id`), so a group has one page under one permanent `code`.
  `GET /v1/public/pages/{code}` takes no sign-in (`page_limiter`, per IP) and is a `404` until the
  page is enabled, the team has pages on and a post of the subject is `published`; never return
  ids, errors, first comments or unpublished versions from it. `http/handlers/image.rs` serves
  `GET /v1/public/image?url=<percent-encoded>`: a page's image fetched by brain
  (`media::Media::public_image`, the download client's public https, `PublicOnly` and 3 redirects),
  so the author's host sees brain, never the reader. A `image/*` by header and magic bytes else
  `422`, 5 MB streamed (`413` past it), 8 seconds in all, no stored copy, no cookie or auth header
  on the way out, and the type sent back is the one the bytes show, never the other server's
  header; `image_limiter` 120 a minute per IP, and the bytes served go to one info line,
  never one a request. For a picture uploaded to brain, `&w=` asks for its small copy (`Media::small`, below), and one over 5 MB asked for whole is served as its 1200 copy. `POST /v1/public/pages/{code}/report` ("Report this page") stores a `page_reports` row and mails `CONTACT_TO`: 5 an hour for an address (`429`); the daily caps (10 for an address, 20 for a page, 200 in all) only stop the mail, the report is always stored; Turnstile when on. An admin sets `post_pages.taken_down_at` (`PUT /v1/admin/pages/{code}/takedown`, `GET /v1/admin/page-reports`): the page answers `404` whatever the team's `enabled` says. A wall is reported and taken down the same way (`POST /v1/public/testimonials/{team}/report`, `PUT /v1/admin/walls/{team}/takedown` sets `teams.wall_hidden` and `wall_hidden_at`): one reporter (their email) reports one wall once, and `GET /v1/admin/page-reports` lists every kind. A link in bio page is too (`POST /v1/public/bio/{handle}/report`, `PUT /v1/admin/bio/{handle}/takedown` sets `bio_pages.taken_down_at`): while it is down the page, its buttons and its rename redirects answer `404`, the team reads `taken_down: true`, and a delete answers `409 taken_down`. `pages::mail_report` mails all three kinds. Turnstile (when set) is also checked on invitations (`POST /v1/team/invitations`) and the newsletter subscribe form; invitations also have a daily cap per IP (60, counted only when the client address is known) and overall (2,000).
- `app/src/http/handlers/subscribers.rs`: newsletter sign-ups from public pages. `teams.newsletter`
  (`PATCH /v1/team`, owner or admin) puts an email box on live pages; `POST /v1/public/pages/{code}/subscribe`
  stores `subscribers (team_id, email)` unconfirmed and mails a link (once an hour per email, 20 a day per IP,
  200 per team, 5000 overall) to the web app, which posts its token to `POST /v1/public/newsletter/verify`.
  Same reply for a known email. `GET /v1/subscribers` and `DELETE /v1/subscribers/{id}` are for owners and
  admins; the list is the newest 5000 rows and its `total` says how many there are in all.
  Mail only confirmed rows without `unsubscribed_at`. `POST /v1/public/newsletter/unsubscribe`
  sets it (token in the body or, one-click, in the query; same `200` for any token; never a GET) and only
  confirming a link mailed after it clears it.
- `app/src/services/newsletters.rs` and `http/handlers/newsletters.rs`: newsletters, one email to every confirmed,
  not unsubscribed subscriber (owners and admins only, session only). The list
  (`GET /v1/newsletters`) is the latest 200; its `x-total-count` response header says how many
  there are in all (the CORS layer exposes the header to the web app). It goes out from our own mail
  domain, so everything errs on the side of not sending. `checked` and `render` are the whole markup
  (paragraphs, `**bold**`, bare `https://` links; everything escaped, never pass HTML through), `compose`
  the mail with its legal footer, `mail` the one place a newsletter mail is sent (test included), with
  the `List-Unsubscribe` headers (`Mailer::send_list`). `start` needs the team's sender
  (`teams.newsletter_sender_*`, copied onto the newsletter; the optional `logo` is a public `https` link, checked in `teams::logo`, never fetched and only ever the escaped `src` of the image above the mail), a test since the last edit and
  `confirm_total` equal to the snapshot's row count (one a team per 24 hours, 5000 recipients).
  `newsletters::tick` (every minute, for up to `ROUND`, own advisory lock held for each claim only) again
  and again moves a second's worth of recipients, `PER_SECOND` (5) over all newsletters and instances (counted
  from the hits, as Resend takes 10 requests a second from one account and sign-in mail shares them) and `GENTLE_PER_MINUTE` (50) of a newsletter until its first `GENTLE_MAILS` (500) are
  a minute old, so its sender has 10 minutes to cancel a mistake, `pending` to
  `sending` with their hit of the cap over all teams
  (`MAILS_PER_DAY`, `claim`, `SKIP LOCKED`), commits, then `attempt` reads the subscriber again
  (`addressee`, which also makes their unsubscribe token: its hash for lookups, a sealed copy so each
  mail carries the same link) and sends. Any mailer error (`Tried::Trip`) or 5 failed sends in a row
  set it `paused`; only `resume` (a person) puts it back. Never mail a recipient without claiming it,
  and never retry one. `attempt` commits `mailing` right before the mail call: after 15 minutes
  `recover` fails a `mailing` row as `interrupted` and hands a merely claimed (`sending`) one back
  (`HAND_BACK`: `pending`, or `skipped` when the newsletter was cancelled, like `release`).
- `app/src/services/diagnostics.rs`, `console/ticks.rs` and `http/handlers/self_check.rs`: `POST /v1/admin/diagnostics` ("Check my setup"). Each check is a pure function of a finding (`database`, `scheduler`, `mail`, `storage`, `urls_check`, `webhook`, `clock`, `version`, `restart`, `backup`, `config`) so it is tested with a passing and a failing input; `run` gathers the findings in parallel, every probe on its own `tokio::spawn` with a timeout, so a panic or a hang is one line. A failure is a fixed `&'static str` phrase (`Failure`), never the library's error text, and an address is shown as `scheme://host[:port]` only (`origin_of`): that is how no secret reaches the answer. `console/ticks.rs` is an in-memory registry that `schedule::every` fills (a round that panics does not tick; stale is no tick for 3 periods and 60 seconds). The webhook and clock checks call `{BRAIN_URL}/webhooks/self-check` with `x-self-check`, a value sealed with `Cipher` (`seal_self_check`, accepted within 120 seconds), redirects not followed; a `localhost` `BRAIN_URL` is skipped. The handler uses the `Admin` extractor, not `FromWeb` or the recent-sign-in check, on purpose: it changes nothing and a JSON-only body gives a cross-site form `415`. Add a check: a pure function, a `Finding` in `run`, an id in `CHECK_IDS` in `tests/requests.rs`, and a row in the web page's docs.
- `app/src/config/urls.rs`: the boot warnings about `BRAIN_URL` and `WEB_URL` (`Config::warnings`, logged at start and kept in `Site.warning_items`, which `GET /v1/admin/overview` returns as `config_warnings`): a `localhost` address with another sign of a real server (Railway, `TRUST_PROXY`, the other address being public), `http://` web address with `TRUST_PROXY=true`, and the two not on one site without `BRAIN_PROXY_URL`. No Public Suffix List: `registrable` is a small rule plus hosting suffixes (`up.railway.app`, `vercel.app`, ...); extend `HOSTING_SUFFIXES` rather than the rule. Warnings only, never a failed boot.
- `app/src/config/warning.rs` and `app/src/services/config_warnings.rs`: every boot warning has a stable id (`Config::warning_items`: `brain_url_local`, `web_url_local`, `web_url_http`, `urls_not_one_domain`, `stripe_without_billing`, `trust_proxy_railway`, `railway_drain_short`, `publish_drain_short`, `review_login_token`; a new warning gets a new id, never a reused one). An admin hides one with `PUT /v1/admin/config-warnings/{id}` (`{"hidden": true|false}`), saved install-wide in `app_settings` under `config.warnings.hidden` as `id:fingerprint` pairs, the fingerprint being 8 hex characters of the SHA-256 of the text, so a warning whose text changes shows again. `GET /v1/admin/overview` carries `config_warning_items` (all, with `hidden`) and keeps `config_warnings` as the lines not hidden, for web builds from before the ids (brain deploys before web). The "Check my setup" report's `config` check skips hidden warnings too.
- `app/src/http/handlers/admin.rs`: the admin console, `/v1/admin/*` (totals, users, teams, waitlist
  approve and delete, sign-up rules). Every handler takes the `Admin` extractor (`ADMIN_EMAILS`,
  session cookie only) and changing ones `FromWeb`; never return post bodies, tokens or
  credentials from it. Sign-up rules are read in one place, `auth::signup_rules`: the
  `signup_settings` row once an admin saved one, else `REGISTRATION_DISABLED` and
  `SIGNUP_DOMAINS`. `GET /v1/admin/settings/signup` also says `env_set`: `REGISTRATION_DISABLED` or
  `SIGNUP_DOMAINS` is in the env with a value, even the default (`Config::signup_env_set`), so the
  checklist can take an env-decided server as decided. `OWNER_EMAIL`, invited emails and approved waitlist emails
  (`waitlist_signups.approved_at`) pass in every mode. Its tests each run on their own database.
  A team's upload storage is read there (`storage_used`, `storage_budget`, the team's own
  `teams.storage_budget_bytes` else `TEAM_STORAGE_BYTES`) and set by `PUT
  /admin/teams/{id}/storage-budget` (`0` unlimited, `null` back to the default), logged for the
  record like the console's other writes.
- `app/src/services/media.rs`: post media. Publishing downloads each URL (Drive and Dropbox share links rewritten)
  once into local disk (`MEDIA_DIR`) or an S3-compatible bucket (`S3_*`, `config.rs`), saved in
  `post_media`, and the publisher reads the stored bytes (LinkedIn, YouTube, X and Bluesky upload them themselves; a PDF is LinkedIn's document post only, any other platform's target fails it in `publish::send`), or (Threads, Facebook, Instagram and TikTok,
  which download media themselves) gets an unguessable `/media/` link to them (`media::link`, `http/handlers/media.rs`). Instagram (posts, carousel items, covers) takes JPEG images only and TikTok photos JPEG or WebP, so `publish::ingest` swaps a PNG (and for Instagram a WebP) for a JPEG (`media::to_jpeg`: quality 90, same size, upright by EXIF, RGB colour profile kept, transparency on white); one that does not decode is refused as before. A still image over a platform's limit for one (`post::IMAGE_LIMITS`: Bluesky 1 MB, X 5 MB) is shrunk the same way (`media::fit`: JPEG quality down to 70, then scaled down, a bounded number of tries); a GIF never is, nor an animated WebP or PNG (`media::animated`, which the save-time probe also reads), and `publish::media_problem` refuses what still does not fit. Conversions run two at a time in the process (`media::CONVERTING`). The image sets `MALLOC_MMAP_THRESHOLD_`, or glibc keeps tens of MB for each blocking thread that converted a picture: keep it. Every download goes through
  `PublicOnly`. An upload (`http/handlers/uploads.rs`, `POST /v1/uploads`) is already stored: a post names it by its `/media/` link and publishing copies it in the store (`Media::upload_key`, which matches the link by its decoded path, never its host). Its row is written `pending` with the request's `Content-Length` reserved (`MEDIA_MAX_BYTES` without one) before the file streams (3 at once per team); a body longer than it said is cut off, so uploads side by side never pass the budget. The web app sends a file over 10 MB in parts of 8 MB (`uploads::start`, `part`, `finish`, `cancel`; not in the API docs), because hosting platforms cut a request after some minutes: each part is a file `<key>.p<n>` in the store until `finish` streams them through `put_stream`, so a restart or another replica on the same store goes on, and one on another disk answers `400 upload_interrupted`. One `finish` of an upload runs at a time in a process (`429 uploads_in_progress`), as each holds the parts it is writing; a store that fails is a `500`, which the web app asks again. `media_uploads.parts_at` is the last sign of the page; after 15 minutes (`media::PARTS_IDLE`) the row goes with the team's next upload or the sweep, and its parts right after (`uploads::delete_parts`; what fails is `release_orphans`'s), and `media::release_uploads` deletes a row under `FOR UPDATE` after a re-check, while a post save holds its uploads `FOR SHARE` (`uploads::foreign`); with billing on it also releases a day-old upload of a team with no live plan, since none of its posts will publish; `release_orphans` deletes stored uploads with no row. The team's upload bytes are capped by its `teams.storage_budget_bytes` when an admin set one, else `TEAM_STORAGE_BYTES` (5 GiB, 0 unlimited), checked under the team's upload advisory lock around the insert, so parallel uploads cannot both pass (`413 storage_limit` with `used` and `budget`); `MEDIA_MAX_BYTES` still caps one file, and a larger video goes in as a link. The media library counts nothing: it holds public URLs, not bytes. Drive answers a large file with a confirmation page: `Media::open` follows its form once, to a Drive host only (`drive_page`), and tells a file that is not shared (`NotShared`) from one over its download quota (`DriveQuota`) and a page it could not get past (`DriveConfirm`). A video (up to `MEDIA_MAX_BYTES`, 1 GiB) is never held whole: `download` streams it to the store in `PART_BYTES` parts within a deadline that grows with its size (`INGEST_DEADLINE`, `MIN_SPEED`, `STALL`, `INGEST_CEILING`), `publish::load` hands it on as a `media::Blob::Stored` that connectors read by range (`Blob::range`, `Blob::body`), and `/media/{name}` streams it with `Range`. A PDF goes to LinkedIn the same way (`Blob::body`). Only images and covers (`MAX_STILL_BYTES`) are read whole. Posts of one group take turns per URL (`media::TURNS`, per process) so a video is downloaded once and copied in the store for the others (`Media::copied`); each post still owns its file. `publish::patience` gives a publish with a large video more time and `connectors::extra_polls` more processing checks. Files go once the post settles or is deleted, and the hourly sweep deletes the
  rest after 7 days; a storage error is only logged. Small copies for the web's thumbnails (`Media::small`, asked for with `w` on `/media/{name}` and `/v1/public/image`): JPEGs in the sizes of `media::SMALL` only, all made in one decode on first view (`make_small`: one picture at a time and in `CONVERTING`'s turns, requests for one picture share it), stored beside the upload as `uploads/<team>/<id>.w<size>`, an empty one meaning the file itself is shown. They have no row: every request reads the upload's row first, `delete_upload` deletes them with the file and `release_orphans` with an upload that has no row; never publish one, and they do not count toward the team's storage. Cleanup lists `posts/<post id>/` in the
  store, so it also catches files no row names. Local disk assumes one brain instance: run
  more than one replica only with the `S3_*` bucket. A team's publish places, post claims and
  short rate limits are shared through Postgres; `POST_SLOTS`, `TARGET_SLOTS` and the per-URL
  media turns are per process.
- `app/src/services/media_source.rs` (and `media_source/`): media that stays at its source. A post names a file in a team's cloud storage by brain's own URL, `{BRAIN_URL}/media/remote/<provider>/<connection id>/<file id>` (`Media::remote_url`, read back by `Media::remote_ref` whatever the host, never fetched), so saving, groups, threads and the API are unchanged. `Provider` (today `Drive`) is the one list of providers: another is a new variant and a new `Source` (`describe`, `open` with a `Range`), with no schema change. `Media::ingest` of such a URL asks the source (`Source::describe`: size, MP4 or MOV type, duration, and proof that the first bytes come back as `206` with the same total) and returns a `Stored` with `remote` set and no key: no `post_media` row, no copy, nothing in the store. `Media::blob` then gives `Blob::Remote`, with the same `range` and `body` as a stored file, so no connector changed; every `range` or `body` is a new request (a retry opens the file again), a short or wrong-sized answer is an error and never a short upload. The cap `Media::max_bytes` holds for linked videos too (`Fail::TooLarge`) until a decision changes the limits; only MP4 and MOV are read from a source, other types read as `NotVideo`. `SourceError` carries a plain sentence per reason (`message`), `Fail::Source` shows it as "Video N: ..." and marks only `Down` and `Quota` as unsent (retried automatically). `Media::probe_remote` is the save-time check (`http/handlers/posts.rs` `probe`): facts go to the platform checks as for any probe, a file that cannot be read at all (no size, no `Range`, not a video, not found, no working connection) is a `422` `media_source_unreadable` with the sentence in `detail`, and a provider that is down or over quota is not a refusal (publishing asks again). `drive.rs` is Google Drive (`files.get` for facts, `files.get?alt=media` with `Range`; access tokens renewed from the team's refresh token held behind the `Connections` trait, cached in memory only, renewed once more on a `401`, and a refresh Google refuses with `invalid_grant` calls `Connections::broken` and reads as `Gone`; the Google app is the same `Creds` cell as YouTube and sign-in). Every call is for one team: a connection of another team reads as gone. For Threads, Facebook, Instagram, TikTok and Pinterest, which fetch media by URL, `media::link` of a remote file is `GET /media/src/<name>` (`media_source/signed.rs`): the claim (post, team, file, size, type, end) sealed with `ENCRYPTION_KEY`, good for an hour, served by `http/handlers/media.rs::source` only while its post is `queued`, streaming from the source with the requested `Range`, `404` for anything wrong so the network learns nothing of the team's files. Tests: `app/tests/media_remote.rs` (a mock Drive and token endpoint on loopback, no real Google).
- `app/src/services/team_drive.rs`, `http/handlers/team_drive.rs`: a team's Google Drive for media. Table `team_media_drive` (one row per team: the switch, `connection_id`, the Google account's `google_sub` and email, the refresh token sealed with `ENCRYPTION_KEY`, `broken_at`). Drive is offered only when the Google app is set and the server settings `google_drive.picker_api_key` and `google_drive.app_id` (both or neither, `google_drive_incomplete`; the key is a masked secret) are set (`team_drive::offered`); the team switch is off by default and set by owners and admins (`PUT /v1/team/media-drive`); an owner or admin connects an account with the shared OAuth flow (`/connections/drive/redirect`, `/connect/drive/callback`, scope `drive.file` only, landing on `/app/team/drive`). The same Google account connecting again keeps `connection_id` (posts that use its files work again), another account gets a new one, a disconnect clears everything. Any member may fetch a one-hour Picker token (`GET /v1/team/media-drive/picker`, browser sessions only, never the refresh token) and check a picked file (`POST /v1/team/media-drive/files`, which answers the `Media::remote_url` to put in `media`). `DbConnections` is the `Connections` the Drive client reads through (`active` is asked before a cached token is used, so a disconnect stops reads at once); Google refusing the token sets `broken_at`. Posts carry `media_warnings` (`source_disconnected`, `source_broken`) computed when they are read, never stored, for `draft`, `scheduled` and `queued` posts whose Drive files no longer belong to the team's working connection. Switching the team off hides the source but does not warn or stop posts already saved. Tests: `app/tests/team_drive.rs` (a mock Google on loopback, no real Google).
- `app/src/services/publish.rs`: the scheduler's round is `publish::begin`, run on every whole minute and at the next scheduled post's time, by the database's clock (`next_round`; a post saved less than a minute ahead may wait for the whole minute): under the advisory lock it does the upkeep and claims due posts (an instance that finds the lock taken only claims), starts each as its own task and lets the lock go without waiting (`tick` waits, for tests), so a large video never delays posts due after it. `IN_FLIGHT` keeps a round from taking a post the process still runs, `POST_SLOTS` and `TARGET_SLOTS` bound what runs at once, `NETWORK_AT_ONCE` (6 of those 8, Facebook and Instagram as one) keeps a network that hangs from taking every place, a post that only waits for its platform (`connectors::idle`) gives all its places back, its team's too unless it keeps files in memory (`keeps_files`), but keeps its lease, and `STUCK_MINUTES` is derived from `media::INGEST_CEILING` and `PUBLISH_LIMIT`. A team's places (`TEAM_AT_ONCE`) hold across replicas: `claim` takes `pg_advisory_xact_lock(hashtext(team))`, counts the team's `queued` posts with `lease_until > now()`, and sets each claimed post's lease two minutes ahead; the process running a post renews its lease every 30 s (`renew_leases`, the `publish leases` scheduler loop), and `publish_post`, `settle`, `unclaim`, `release`, `draft_late` and a retry waiting for its time clear it, so a crashed process's places free within two minutes. On SIGTERM (`server::serve`) `publish::stop` ends claiming and hands posts not yet started back to `scheduled` (`release`), and `publish::drain` waits up to `DRAIN` (120 seconds by default, `PUBLISH_DRAIN_SECONDS`; a slow Threads post can take a minute or two) for the ones publishing and for any `publish_post` still running; Railway kills at once unless `RAILWAY_DEPLOYMENT_DRAINING_SECONDS` is set above it (600 on SocialReins, with `PUBLISH_DRAIN_SECONDS=540`). A Threads, Bluesky, Mastodon, Facebook or Instagram target left failed as "may have posted" (a cut-off run, a timeout or no answer, single posts only) is settled by `unknown_outcome` every 15 minutes for 7 days: it lists the account's posts between the post's planned time and the failure (2 minutes either side); one with the text that was sent (`publish::sent_body`, links tagged and shortened) publishes the target with its link, none at all turns the error into `unknown_outcome::not_posted` (retryable, nothing resent), anything else leaves it to the owner. A Facebook Reel and an Instagram trial reel may be up without being listed (`may_be_unlisted`), so they are found but never called not posted. `meta_avatars::refresh` (the daily tokens job, also at start) asks Meta again for each Facebook Page and Instagram picture, since Meta's signed CDN links expire, and for the picture of each person who sent a DM in the last 30 days (newest first, `AUTHORS` a run; `profile_pic` lasts a few days), written onto their `dm` items and contact. When a network keeps a published post more private than asked, the connector says so (`connectors::kept_private`, the `VISIBILITY` task-local) and `send` saves it as the target's `visibility_note`: TikTok when an unaudited app is asked again with `SELF_ONLY` (`tiktok::KEPT_PRIVATE`), YouTube when the upload answers `privacyStatus: private` though more was asked (`youtube::KEPT_PRIVATE`).
- `app/src/services/publish.rs`: what is retried and what is not. Failures that certainly sent nothing carry `connectors::UNSENT` and get the one retry 5 minutes later (`fail_target`): a rate limit, a connection that never opened, a call that only prepares the post and got no answer or a 5xx (a sign-in, a token renewal, an upload, a container, a status check: `connectors::before_post`, `server_trouble`), a media host answering 429 or 5xx, an unreachable or stalled media host, a storage error (`media_error`, `load`), and a database error after the claim and before the first call to the platform (`publish_target_held`, `sending`). Once the call that creates the post may have been made nothing is retried, and a call that got no answer there (`unanswered`), a 5xx, or a success that names no post (`connectors::answered`, `in_doubt`) fails as "may have posted", so Retry is not offered either. A new connector words its refusals with `connectors::answered` and names its creating step one of `CREATING`. After the platform took the post, its id is saved with up to 4 tries (`save_sent`); if none works the id goes to the log at error level and the target fails as "may be live". `jobs/unknown_outcome` looks an unknown outcome up on the account (five networks), a thread by the one post in doubt: its first, or the reply to the last part saved. An unknown outcome (timeout, cut off) keeps its X credit (`XHold::failed`).
- `app/src/services/publish.rs`: the hour counts without brain's own downtime. `note_tick` (the scheduler calls it before each `begin`, tests do not) stamps `scheduler_ticks`; a round more than 2 minutes after the last keeps that stretch (at most 24 hours) as `down_from`..`down_to`, and the SQL function `post_lateness(scheduled_at)` is `now() - scheduled_at` less the overlap with it. `claim` and `draft_late` both judge by it, so a deploy that fails or a database that is away does not turn the posts due meanwhile into drafts. Only the last stretch is kept.
- `app/src/services/rate_limit.rs`: the short burst limits (`RateLimiter`: sign-in links, invitations,
  exports, uploads, contact form, review login, publish calls, public pages, API tokens). Each is a
  fixed window kept in Postgres, table `rate_limit_windows` (`bucket` is `<prefix>:<key>` with the
  network, user, team or token, plus `window_start` and `hits`), so every replica counts one window
  and a restart does not reset it. A check is one upsert that takes the row lock, so two replicas
  cannot both pass the cap; the window starts at the first hit and a refused check never moves it;
  a database error allows the request and logs a warning. Prefixes and caps are set in
  `state.rs` and must not change: they are the documented limits. A request with no client address
  (a server with no socket peer, which is a test server) is counted per instance, since there is no
  address a second replica could key it by. Daily caps (`daily_reserve`, `daily_refund`) stay rows
  in `rate_limit_hits`; the first check after an hour prunes both tables. `tests/rate_limit.rs`
  proves two connections share a window, a refused check does not extend it, the window rolls, an
  error fails open, and 1,000 buckets do not slow a check.
- `config/database.rs` and `models/`: the Laravel connection. `config::database` is a `#[config::section]` that gives the framework's `postgres` connection the old pool's session settings (`database::session`: `statement_timeout`, `idle_in_transaction_session_timeout`, and `jit = off`: Postgres compiled the open Inbox list of a team with many conversations, which doubled its time and almost tripled the memory of a connection), the same five second wait and its own size (`DB_MAX_CONNECTIONS`, default 5); `bootstrap::configure` hands it `DATABASE_URL` and the timeouts from `Config`. The session and team lookups of every request (`auth::signed_in`, `teams::team_by_code`) run on the old, larger pool (`app.db.laravel()`) and, without an answer within 250 ms, on the framework's (`auth::on_either_pool`), and a handler whose transaction locks its team's row takes `services::team_turn::team_turn` before the transaction and drops it before any network call, so one team's waiting writes hold one connection and not all of them (the wait ends in an error after 8 seconds, before the web app's 10, with nothing written). `models/inbox_reaction.rs`, `passkey_challenge.rs` and `post_metric.rs` are Laravel models (`#[model]`); the other files are SeaORM entities that move one table at a time (a moved model is used from a handler, which runs in the application's context; work outside a request needs `app.scope(...)` or `laravel::task::spawn`, a plain `tokio::spawn` has no context, so the app spawns through `http::task::spawn`, which keeps it; `tests/spawn_rule.rs` fails on a stray `tokio::spawn`, and `mcp::serve` carries the request's context into rmcp's tool task). `tests/laravel_db.rs` proves the settings.
- `lib.rs`: `connect` sets the pool (`DATABASE_MAX_CONNECTIONS`, default 20; a request waits 5 seconds for a connection, then errors) and migrations run first on a 3 connection pool of their own (`migrating_pool`) with no statement timeout but a fixed 15 second `lock_timeout`, which is then closed, and the app pool sets `statement_timeout` (`DATABASE_STATEMENT_TIMEOUT_SECONDS`, default 300, 0 is none) and `idle_in_transaction_session_timeout` (`DATABASE_IDLE_IN_TRANSACTION_TIMEOUT_SECONDS`, default 1800, 0 is none) on every connection (`after_connect`); `connect_when_ready` (what `bin/main.rs` calls) retries it every 5 seconds for 5 minutes instead of exiting while Postgres is away; `console::scheduler::start` gives each job a first round 2 seconds after the one before it (`stagger`, back to 0 after 25), so the minute loops do not all wake in one second (the publish loop is not delayed); `tests/boot.rs` proves the boot wait and the full pool, `tests/db_timeouts.rs` the timeouts.
- `app/src/services/publish.rs`: a scheduled post more than an hour past its time is never published:
  each tick puts it back to `draft` with the reason in `error` (`draft_late`), and its repeat
  copy is still made; a post left `queued` is drafted only if it was never fanned out into targets (a retried one keeps its old `scheduled_at` and is picked up as left behind instead); a `rejected` post is left alone, so its series ends, and so is a post the
  process is still publishing. `draft_late` locks the posts before it reads their targets and
  `claim_target` takes a shared lock on a still `queued` post, so a post never turns draft while
  a target starts. A claim takes the posts of one `group_id` whole or not at all, so they are
  all judged by the same clock. A target retries by itself up to four times, 5, 15, 60 and 180 minutes after the try
  before (`post_targets.retry_at`, `retries`, `retried`; a person's Retry starts them over), only after an error a connector marked `connectors::UNSENT` (a rate limit, a
  connection that never opened, a dropped call before the one that posts) and never once its remote id is saved.
- `app/src/services/publish.rs`: on start, `release_unstarted` hands posts claimed and never started back to
  `scheduled`; every round, `release_abandoned` does it for those whose lease ran out (their process died). A team publishes at most `TEAM_AT_ONCE` (3) posts and 3 targets at once in a
  process, taken before the shared slots, and a round claims a team no more posts than it has
  places left (counted from `IN_FLIGHT`, whole groups at a time), so a team's backlog stays
  `scheduled` and never fills the batch or sits `queued` long enough to look stuck (so another
  instance's `draft_late` leaves a claimed post alone); each post that ends claims the
  next due ones at once, of any team with places left (`refill`), so throughput is the places and the time a post takes, not one claim a
  tick. The
  cap is per process: with several instances a team gets 3 on each (a shortcut, noted in the
  README). Deleting a set fails its scheduled posts
  (`SET_DELETED`), and one already claimed the same way, with no mail either: the user did it; the 30-day purge deletes the set with all its posts (cascade). Repeats step
  in the set's queue time zone (`services/repeat.rs`; a copy a clock change moved, 2:30 to 3:30, keeps the
  time it was meant for in the rule's hidden `time`, so the series returns to 2:30), and a copy that cannot be made is mailed about.
- `app/src/mail/post_mail.rs`: a post that settles as failed or partly failed, or goes back to draft
  for being late, queues a `post_notices` row in the same transaction; each publish round mails
  the queued ones in the background to the post's author and the team's owners, once, at most
  10 a team a day (`rate_limit::daily_reserve`). Post approvals use the same notices: a member's
  save into `pending` queues `awaiting_approval` for the team's owners and admins (not its
  author), and a decision queues `approved` or `rejected` (with its note and who decided it) for
  the author, never the decider. One row per post and kind, made new each round: another save
  while it still waits, or deciding again, sends nothing new, but a request after a decision (or
  after `request_over`: a manager's save, or a late post back in draft) is mailed again.
- `app/src/services/post_events.rs`: a post's real timeline (`post_events`), written where the publisher
  already acts: `target_claimed` and `attempt_started` (with its number) when a target is
  claimed, `published` (with the platform's id), `failed` (with the error), `retry_scheduled`
  (with the time), `late_to_draft`, `taken_down`, `comment_posted`, `comment_failed`,
  `cover_set` and `cover_failed`. That list is the whole list: keep it small, and a new kind is
  a migration and a line here. `detail` is our own words or a code, never post text, a URL with
  a query or a token: it goes through `operator_digest::clean` (`note`; `note_code` only for our
  own ids such as a platform post id, which stripping would mangle). Writing is best effort, so
  a failed insert never fails the publish step. `GET /v1/posts/{id}/events` is any member of the
  team's, newest first, `limit` (1 to 200, 50 by default) and an opaque `cursor`; another team's
  post is a `404`. Rows go with their post (and their target) by cascade, so no purge of its own.
- `app/src/services/publish.rs`: `{{post:<number>}}` in a body mentions one of the team's posts
  (`post::mentions`, `post::without_mentions` in core: the token never goes out and counts toward no
  limit). Where that post (or its group copy) is up on the same account, `publisher.quotes` puts it
  beside the post's own text or media and `publisher.reposts` shares it alone; `post_targets.share`
  (`quote` or `repost`), `shared_id` and `shared_cid` record it. A repost's take down calls
  `unrepost` and never `delete`, and metrics, inbox and dry-run reads skip repost targets. X only
  reposts (a quote or a link costs more on pay per use). While an X or Mastodon
  account's repost is up, another (a repeat's copy too) fails before any call or credit
  (`Publisher::repost_once`). LinkedIn reshares (`reshareContext.parent`) beside text or alone, never
  beside media (`quotes_media`), and records `quote` also with no words (`quotes_bare`: the reshare is a
  post of its own, deleted like one); a clearly refused reshare posts the text alone. A Facebook Page and
  a public Telegram channel have no share: `Publisher::link_to` adds the original's link after the text
  (`share` stays null; a private channel has none). `core::post::check` keeps `MENTION_LINK_ROOM` free for
  it, and `unknown_outcome` leaves a Facebook mention to a person, whose sent text it cannot know.
- `app/src/services/publish.rs`: a post's `first_comment` (Facebook, Instagram, LinkedIn, YouTube) goes out
  once, after its target is saved as `published`: `post_targets.comment_status` is claimed
  (`posting`) before the call and never reset, so it is never retried; a failure only sets
  `comment_error`. Take down deletes the post alone, the platform removes its comments.
- `app/src/services/publish.rs`: image alt text (`posts.media_alt`, parallel to `media`; a thread part's in its
  `media_alt`; `post::check_alt` and `post::normal_alt` in core) goes to Bluesky, X, Threads, Instagram and
  LinkedIn through `Attachment::alt`. A step that fails never fails the post: connectors call
  `connectors::alt_note`, which `publish::send` collects into `post_targets.alt_error`. Only calls that
  cannot have posted are retried without the text (Threads and Instagram containers, a LinkedIn `400`/`422`).
  Facebook is left out on purpose (its photo alt text parameter is unconfirmed).
- `app/src/services/publish.rs`: a post's `cover` (one video; Instagram, Facebook, YouTube) is downloaded
  with the media and checked before any target is posted (a bad one fails the target, nothing
  goes out). Instagram gets it as `cover_url` in the publish call; Facebook and YouTube get it
  set once on the live video after `published`, and a refusal only sets `post_targets.cover_error`;
  a person tries the cover alone again (`publish::retry_cover`, `POST /v1/posts/{id}/cover/retry`).
- Saving a post (`posts::checked_fully`, also the group, retry and MCP paths) runs `checked` (rules without calls, `socialreins_core::post`), then `preflight` outside any transaction: `Media::probe_all` types and sizes each media URL and the cover for `post::validate_media_facts` and `validate_cover_facts`, a TikTok level is checked against live creator info, and an X post over 280 weighted characters against the set's X accounts (`x_short`: each needs `x::x_long_posts`, the user's `meta.plan` (`free` or `paid`, set with `PUT /v1/connections/{id}/plan`, kept across reconnect and renewal) when set, else `meta.long_posts`, a paid X plan learned at connect or at the next token renewal; `post::check` itself holds X to 25,000). Only a definite violation is a `422` with `platform` and `detail`; no answer passes, and publish-time checks stay. Tests point probes at a mock with `Media::probe_rewrite`. Creates (`create_post`, `create_post_group`) run the same checks through `posts::examine`, which keeps every problem (`post::check*`; `validate*` is the first of each): a create answers the first (`first_refusal`), `?validate_only=true` answers them all as a `Validation` and rolls its insert back (`posts::report`), which stores every post (a blank `stand_in` for an invalid one) so the cap and the list are reported either way; the flag is query-only on the routes, and a body carrying `validate_only` is `422 validate_only_in_body` (`Creating`), and `on_invalid: "skip"` leaves the failed platforms out. Add a new check to `rule_problems` or `media_problems`, never beside them, so the three cannot disagree. `api_tokens::validates_only` is what lets a read-only token through and keeps the idempotency layer out.
- TikTok per-post settings (`posts.tiktok`, `connectors::tiktok::Options`): validated on save by `post::validate_tiktok` (privacy required, disclosure complete, branded content not private); `Publisher::publish_with_tiktok` hands them to `TikTok::post`, which checks the chosen level against the live creator info and keeps an interaction off when the creator disabled it. No settings (API posts): the old most-public, all-off behaviour. `GET /v1/connections/{id}/tiktok` is the editor's creator info.
- YouTube per-post settings (`posts.youtube`, `connectors::youtube::Options`): `privacy` is `private` (also the default with none), `unlisted` or `public`, checked on save by `post::validate_youtube`; `Publisher::publish_with_youtube` sends it as `privacyStatus`.
- Instagram per-post settings (`posts.instagram`, `connectors::meta::InstagramOptions`): `trial_reel` is `MANUAL` or `SS_PERFORMANCE` (a trial reel) or absent, checked on save by `post::validate_instagram` (one media item); `publish::publish_claimed` scopes it as the `meta::TRIAL` task-local around the root `send`, and `publish_instagram` adds `trial_params` to the Reel's container, refusing anything but one video before any call.
- `app/src/http/handlers/inbox.rs`: `GET /v1/comments/counts` is the numbers beside the Comments filter chips in one statement (all, unanswered, assigned to me, hidden or held, and all per network), over the same comments and mentions scope the Comments list reads (`state`, `q`, `account_ids`, `post_id`, and `from`/`to` days in the reader's `tz`). It does not take the filters a chip counts (`unanswered`, `assigned`, `hidden`, the network), so each number is the length of the list its chip opens.
- `app/src/services/inbox.rs` (`store_new`): the Bluesky tick gives each account `Bluesky::inbox_budget` (20 s,
  notifications get half) and stops at the next page or conversation after that, or after the
  page, item and conversation caps. What is left is saved on `social_accounts`
  (`notifications_cursor` with `notifications_pending_at`, `messages_resume_at`) and read next tick:
  `notifications_seen_at` and `messages_seen_at` move only when a round reaches its end, and a
  tick always reads at least one page and one conversation. Items store once (unique on account
  and remote id), so a reread adds nothing; a refused saved cursor starts the read over. Trade-off:
  while a long backlog is read back, items newer than the round's first page wait until it ends.
  Only the 50 latest conversations are listed, so older ones with news past that are never seen.
  The automations on what a read found run beside the rounds (`hand_on`), never inside one: an
  account's reads one after another, in the order they came, at most `READ_CHUNK` accounts at
  once. What waits is only in memory, and the `automation sweep` round takes it after a restart.
  A page or conversation that fails after an earlier one (`Notifications::stopped`,
  `Messages::stopped`) keeps what the earlier ones gave and resumes at the failed one; a 429
  also sets `inbox_retry_at` (5 minutes) so the tick skips the account, a refused password sets
  `inbox_error_at` and flags the account for reconnecting (`inbox::read_failed`). A public reply
  first asks `getPosts` (`Bluesky::can_reply`) whether the post still shows, its author blocks
  the account or its threadgate bars replies, and sends nothing when so. A person's public reply
  on Bluesky takes up to 4 `images` (`POST /inbox-items/{id}/reply`, each `{url, alt}`, `url` a
  finished upload of the team): `inbox::reply_pictures` reads them (`Media::reply_image`, a JPEG
  fit under 1 MB when over it, a GIF over it refused), `Bluesky::reply` uploads every blob before
  `createRecord` makes the `app.bsky.embed.images` record, so a failed picture sends nothing
  (`422 image_upload_failed`, `image_gone`, `image_too_large`, `too_many_images`,
  `image_alt_invalid`; `images_not_supported` for any other network or a DM). Text is still
  required and held to 300 graphemes. AI replies carry no images; an automation's `send_dm` flow step may carry one
  (`Step::image`, an upload link checked at save with the same refusals and kept by `media::RELEASABLE`): it goes
  before the text in a Facebook or Instagram conversation and is left out elsewhere, the private reply to a comment
  included (`automations::picture`; `meta_image_needs_reply` at save when limited to Meta accounts). Meta takes
  pictures too (`inbox::reply_attachments`, `Attached`): up to 4 on a Facebook or Instagram DM,
  each sent first as its own Send API message (`Meta::image_message`: an `image` attachment with
  `url`, plus `is_reusable: false` on Facebook), so the text message sent last gives the reply its
  `remote_id`, and 1 on a Facebook comment reply (`attachment_url` on the comment edge). Meta
  fetches the image itself, so the `url` is brain's own `/media/` link of the upload
  (`Media::reply_image_link`: a finished upload of the team still in the store, JPEG, PNG or GIF
  as sniffed on upload, at most 8 MB; WebP is refused, nothing is shrunk). More than the
  network takes is `too_many_images`; an Instagram comment reply, a private reply to a comment
  and every other network is `images_not_supported`. Every picture is checked before the first
  message goes, the 24 hour and Human Agent rules are unchanged, and if Meta refuses a picture
  nothing after it is sent (a picture sent before it stays sent). Meta has no alt text, so `alt`
  is ignored there.
  Likes and reposts of the account's posts (`like`, `repost`; with follows, `inbox::ACTIVITY`) are
  stored `done` and left out of lists, counts and `kind`-less queries via `inbox::NOT_ACTIVITY`;
  `kind=activity` lists them. `GET /inbox-items/{id}/thread` reads `getPostThread` upwards live.
- `app/src/services/bluesky_actions.rs` and `http/handlers/inbox_actions.rs`: like, repost, follow, mute, block,
  hide a reply (the threadgate's `hiddenReplies` on our own root post), delete our reply and report
  (`com.atproto.moderation.createReport` through the PDS with the moderation service as
  `atproto-proxy`) from an inbox item. Each is confirmed in the body, checks the live state first
  where it makes a record, and is logged in `inbox_actions` whatever came of it. Block, hide, delete
  and report are for owners and admins (`Action::manages`). The same endpoint takes the DM calls
  (`dm_action`: accept, leave, mute, read mark, delete for self, reactions) and `GET` reads the
  conversation live (`bluesky_actions::convo`); `Bluesky::messages` also reads `listConvoRequests`. Tests only mock these: never report,
  block, follow or message a real account from one.
- Pinterest per-post settings (`posts.pinterest`, `connectors::pinterest::Options`: `board_id`, `title`, `link`): validated on save by `post::check_pinterest`, and `posts::pinterest_board` refuses a post with no board named and a Pinterest account of the set without `meta.default_board_id` (no call). `Publisher::publish_with_pinterest` hands them to `Pinterest::pin`, which sends images by brain's `/media/` link and a video as a registered form upload that it polls; the pin's alt text is the first image's, cut to 500. The token renews under a row lock like TikTok's (`controllers::pinterest::renew`), and a daily job (`refresh_tokens`) keeps the 60-day refresh token alive. Pinterest has no inbox, automation or analytics here.
- Telegram (`services/connectors/telegram.rs`, `http/handlers/telegram.rs`): a team's own bot token, sealed as the account's `access_token`; the chat id is the account's `external_id`. The Bot API carries the token in the path of every call (`/bot<token>/<method>`) and in every file link, so never log, store or return a request address or a file link: request errors are logged `without_url`, Telegram's words go through `clean`, and no file is ever read from Telegram. A target's `remote_id` is every message id of the post, comma separated (`telegram::message_ids`). Tests only use the mock (`TELEGRAM_API_URL`, `config.telegram`): never call api.telegram.org from one.
  Inbox (`services/telegram_inbox.rs`, `http/handlers/telegram_webhook.rs`): webhook only, no polling and no history. `PUT /v1/connections/{id}/telegram-inbox {enabled}` (`telegram_inbox::switch_on`/`switch_off`, owners and admins) calls `setWebhook` to `{BRAIN_URL}/webhooks/telegram/{account id}` with a random secret and `allowed_updates` `message` and `message_reaction`; only the secret's SHA-256 is kept (`meta.inbox.secret_hash`, never returned or logged), with `meta.inbox.enabled` and, for a channel, `meta.inbox.linked_chat` (its discussion group, from `getChat`; one added or changed later is learnt from the first channel post Telegram copies into it, or the first comment, `learn_group`). `422 inbox_needs_public_address` unless `BRAIN_URL` is public `https`. A bot has one webhook: the account switched on last owns it, and `point` puts each new secret's hash on every enabled account of the team on that bot, so a chat's updates are stored under the account that is that chat or whose channel's discussion group it is (`route`); a private chat goes to the owner. Switching the owner off hands the webhook to another enabled account of the bot, else `deleteWebhook` (disconnect does the same). `POST /webhooks/telegram/{account_id}` checks the secret header in constant time (`401`, `404` when the inbox is off), answers `200` to everything stored or skipped and `500` on a database failure. Items: a private message is a `dm` (`convo_id` the person's chat id); a message in the linked discussion group that answers the automatic copy of a channel post, and in a group an answer to the bot or a message naming `@bot`, is a `comment`; a visitor writing as their own channel (`sender_chat`) is that channel; bots, the bot itself, the connected channel, anonymous administrators (they write as the group), edits, channel posts and service messages are skipped; a picture or sticker is the attachment placeholder (no file is ever read). `remote_id` is `<chat id>:<message id>`; a comment finds its post by any message id the target keeps (`inbox::INSERT`). A reply is `sendMessage` (plain text, 4096 characters, `reply_parameters` for a comment, none for a DM); a reaction is `setMessageReaction` through `POST /v1/inbox-items/{id}/reaction` (`can_react` is true for Telegram DMs and comments; Telegram may refuse: the bot must be an administrator in groups, and only its own emoji exist); people's reactions (`message_reaction`) are kept like Meta's (`inbox_reactions`). Tests: `tests/telegram_inbox.rs` against a mock Bot API; DMs, a reply and a reaction were tried on real Telegram on 2026-12-25.
- Mastodon: `services/connectors/mastodon.rs` (server name normalising in `host`,
  the `/api/v2/instance` check, app registration, OAuth with PKCE, uploads, statuses, delete; every
  call through `PublicOnly`, redirects off, answers read up to 1 MB; `test_origin` points every
  server at a mock in tests) and `http/handlers/mastodon.rs` (`GET /connections/mastodon/redirect?host=`
  and `/connect/mastodon/callback/{server}`, one callback a server so a code is never sent to another one; the app per server in `mastodon_apps`, its secret sealed; the
  server, client id, limits and verifier sealed with the OAuth state; daily caps per user and per
  team and server; `refresh_limits` in the daily `tokens` job). An account's `meta.host` is its
  server and `meta.limits` the server's limits, which `publish::Mastodon::status` holds a status
  to before any upload; core `post.rs` holds a post to Mastodon's defaults when saved
  (`mastodon_length`: a link counts 23). The status's `Idempotency-Key` is the target id
  (`connectors::TARGET`, `target_key`). No refresh job: Mastodon tokens do not expire. Inbox:
  `services/mastodon_inbox.rs` polls mentions every 5 minutes from `social_accounts.mastodon_cursor`
  (`min_id`, so none is skipped; empty: read, and there was nothing), keeps a private
  mention as a `dm` that only a person answers (`include_filtered`: servers filter a stranger's) and
  hands the other new items to the automations, but never what a first read finds, a day-old item or a bot's
  (stored as already automated). A change to
  `mastodon::SCOPES` registers the app again per server (`mastodon_apps.scopes`); older accounts
  get `meta.replies_denied` until they reconnect.
- `app/src/services/meta_inbox.rs` and `http/handlers/meta_webhook.rs`: `/webhooks/meta`. The signature of
  the raw body is checked before anything is parsed; items are stored before the `200` (unique
  on account and remote id, so redeliveries are harmless), names, links and automations run
  after it. Meta replies and DMs go out through `inbox::send` like Bluesky ones, once, never
  retried.
  That work shares 8 places (`services/places.rs`): an account starts with 2, earns up to 6 while
  its work ends quickly and loses them when it slows, so a Page whose calls hang never holds them
  all. Work that has run for 5 seconds leaves its shared place to the next and goes on (`Shared::hold`,
  64 spare at most, and not while the database is slow, `places::well`; flows use it too), so many hanging Pages do not hold them all either. The name lookup of a DM has 5 seconds (`NAME_LIMIT`), then `{name}` is "there"; a send keeps
  its long limit, because one cut short may have gone out. What waits is only in memory: the
  `automation sweep` round (`automations::sweep`, every minute, 4 accounts at once, one item at a
  time for each, 45 seconds to start items) takes items stored over 2 minutes ago that nobody
  finished, on every network. It may meet work still going on: the AI settings' reply then leaves
  the item unfinished while another automation is answering it (`automations::answering`), and
  whoever sends that answer decides next. It is not part of the Bluesky round, which must never
  wait for a send.
  Opening a DM item (`GET /v1/inbox-items/{id}`) marks its conversation seen on Messenger or
  Instagram (`sender_action=mark_seen` on the Page's `/messages`; `pages_messaging`, and
  `instagram_manage_messages` through the linked Page) once a minute for a conversation, never
  from a list: it runs in the background, a refusal or a timeout is logged and dropped so the
  read always answers, and a permission the account lacks stops it for that account for the day
  (`rate_limit_hits` bucket `meta-seen-denied:<account>`).
  `meta_inbox::tick` (every minute, 4 accounts; each account once connected and then hourly,
  `social_accounts.meta_synced_at`; the first read starts right after the connect, which only calls
  `meta_inbox::connected`, and the round takes what that did not reach) reads the last 7 days of a Page's posts and comments, an
  Instagram account's media and comments, and the conversations (`meta_inbox::backfill`), so a
  webhook outage or a new connection leaves no hole. A Page's comments are read with
  `filter=stream`, so replies under a comment (a reply to our reply included) come with them;
  Instagram lists top-level comments and each comment's replies inline, and a comment whose
  replies run past that page is asked for its next pages (`{comment}/replies`, 25 a page,
  2 pages, at most 10 comments a pass). Items older than a day are marked
  `automated_at`, so no automation answers them. A comment or DM with no text but a photo,
  sticker or video is still an item: its files are read (the listed conversation asks for
  `attachments{...}` and `shares{...}` too), and every one it can show is kept on the item
  (`inbox::MAX_ATTACHMENTS`, 10, https links only, with the still the API gave as `preview_url`;
  a listed photo that names only its preview keeps that). A shared post or reel is a `link`, a
  sticker a `sticker` (Meta sends it as its own type since 30 August 2026, before as an `image`
  with a `sticker_id`), a voice note an `audio`. Its body is empty so the reader names the file,
  or `inbox::ATTACHMENT_ONLY` when nothing can be shown; a placeholder matches no keyword and an
  AI step is told the kind instead of reading it. Meta's CDN links expire: the link is kept as
  Meta gave it and the reader says when it no longer loads, nothing is copied.
  `POST /v1/inbox-items/{id}/moderate` hides, deletes or likes a Meta comment
  (`meta_inbox::moderate`; what was done is kept in `inbox_items.moderation`); a person's DM
  reply after 24 hours goes out with the HUMAN_AGENT tag only with `META_HUMAN_AGENT`.
  A reaction on a message (`message_reactions`, in `messaging` for Instagram and in `changes` for
  a Page) is kept on the DM or on our reply it names (`inbox_reactions`, `inbox_item_id` or
  `inbox_reply_id`: one row per person and message, the
  latest wins, `author_name` from their contact or their newest item, a removal deletes it), and
  the item read answers them as `reactions` (name, handle, emoji), on the item and on each of its
  `replies`; a reaction to a message the
  inbox does not hold makes no item, and Meta sends none on a comment.
  A read receipt (`message_reads`, in `messaging` for both objects and in `changes` for a Page)
  is when the person read the conversation: its `watermark` (or, on Instagram, the last message
  it names) is kept on the conversation's DM items as `inbox_items.read_by_them_at`, moving
  forward only, and the item read answers it as `read_by_them_at`. A read for a conversation the
  inbox does not hold makes no item. Meta only sends an event to a Page
  subscribed to its field (`WEBHOOK_FIELDS`); an account connected before a field was added is
  subscribed again by its next hourly read (`meta_inbox::resubscribe`).
  A click on a button of a message that also holds a link comes as `messaging_postbacks`, not as a
  quick reply, and is kept the same way: a `dm` with `button_payload`.
- `app/src/services/linkedin_inbox.rs`: LinkedIn comments for a person to answer, all behind `capability` (off until
  `LINKEDIN_COMMUNITY_API=true`, the account is a Page with `meta.organization` and its token holds
  `r_organization_social_feed` and `w_organization_social_feed` in `meta.scopes`, which connect records from
  LinkedIn's token answer). Pages connect through the second app (`linkedin::App::Pages`), off until the approval; a personal profile can
  never be (apps cannot read a member's comments). A ready Page's newest 5 posts are polled every 3 hours
  (1 call each, `meta.linkedin_inbox` counts the day: reads stop at 80, reads and writes at 100, LinkedIn's
  Development tier per member), and `send` (a reply as the Page) and `like`
  are one call each, never retried. Comment limit 1250 (`inbox::fits_on`); no DM, no hide. Nothing was run
  against real LinkedIn. LinkedIn's terms bind every `linkedin` inbox item, whatever reads it: no automation
  (`automations_of` gives `linkedin_no_automations`, `automations::run` skips it), its text is
  only in `inbox_texts` (never `inbox_items.text`; the backup job leaves that table out, `fill` puts it on what
  `items_json` shows, search does not find it), deleted after `KEEP_HOURS` (`purge_due`, hourly; the item stays so a
  re-read does not store it again), and copied
  nowhere: no contact, AI call or learning, testimonial, export, archive, mail or chat (`inbox_mail::QUOTED`).
  New code that copies an item's text elsewhere has to leave LinkedIn out (`tests/linkedin_inbox.rs`).
- `app/src/services/youtube_inbox.rs`: YouTube comments into `inbox_items` (`services/connectors/youtube/comments.rs`:
  `commentThreads.list` with `allThreadsRelatedToChannelId`, newest first). Opt-in per channel
  (`youtube_inbox`), because the Google project's 10,000 units a day are shared: a channel's
  `daily_units` (reads are 1 unit) and all channels' `YOUTUBE_INBOX_UNITS` bound it, both by
  Pacific day, and `quotaExceeded` pauses the channel. A sweep is bounded in pages and time and
  keeps its place (`page_token`, `pending_at`); `newest_at` moves only when one ends. A first
  read is 7 days of history stored `automated`. Top-level comment: parent and root are the
  video; reply: parent is the top-level comment (YouTube replies are one level deep, so a reply
  to our reply is listed under the same top-level comment, and a thread whose reply count
  changed is read again). YouTube's
  developer policy allows stored API data 30 days, so `purge` deletes older comments, video
  titles and contact names. No new OAuth scope: `youtube.force-ssl` was asked for from the start.
- `app/src/services/automations.rs`: an automation holds `actions` or `steps` (a flow of sends and
  waits). A flow's run claims each step before sending it (`claim_step`, with the send's hit of
  the daily cap), a `wait` parks it as `waiting`; for a `wait_for_reply` the run's `updated_at` is when the
  question's send began (`park`), and only a DM stored after that answers it. A person's answer goes on with its run at once
  (`answers_waiting`), and `automations::begin` (every minute) queues the due ones, the answered runs
  nobody went on with included. Both go through `start`: one task a chat, its runs one after another, with a
  place for the chat, the account (`ACCOUNT_AT_ONCE`, 1 on X so its budget holds) and the process
  (`RUNS_AT_ONCE`, which a slow run gives back); only then one statement (`claim_due`) moves them to `running`, so a queued run
  belongs to no instance. Never send a step without claiming it, and never retry one. Every claim and park
  checks `UNCHANGED` (the flow is on and has the steps the run started on, `steps_hash`). A quick reply click is
  a `dm` item with `button_payload` (`trigger_of`: `button_clicked`, never `dm_received`). A Bluesky like or
  repost of one of our posts is a `like` or `repost` item (stored `done`, no contact), which runs
  `like_received` and `repost_received` (`post_remote_ids` limits them to a post); nobody is behind them to
  message or tag, so `validate` refuses sends and tags there.
- `ai_draft_reply` (an action or a flow step; `comment_received` and `mention_received`; once, never beside a public send): `automations::ai_draft` writes the reply with `ai_write` (the same key, `AI_DAILY_CAP`, allowance, credits and refusals as an AI reply, charged under `ai_reference`, keyed by the step in a flow) and stores it as `inbox_items.ai_draft` (only while `replied_at` is null and no draft is held, else `skipped: already_replied` or `already_drafted`, so two automations on one item take one credit and the second cannot replace the first's text). As an action it runs after the list's sends and its fallback reply: the item is read before the call, so a reply that already answered the comment (`send_dm` included) skips it with no call, and one that lands while the model writes gives back the slot or credit (`ai_refund`) as a call that came back unusable does. Drafts have their own daily cap a team (`draft_bucket`, `RUNS_PER_DAY`, else `skipped: daily_cap`), given back only when no call was made or the provider did not answer. As a step it claims nothing of the daily send cap (`Step::outward` is false), the flow goes on whatever came of it, and it is not a send, so a flow may be only a draft step. Nothing is sent; a `done` run's result is the draft. A person sends it through the normal reply route, which clears the draft in the same statement that sets `replied_at`; `PATCH /v1/inbox-items/{id}` with `discard_draft: true` drops it. Never auto-send AI text: `ai_reply_publicly` stays the explicit "send without review" and is unchanged. The draft is in the account export.
- `app/src/services/automation_effects.rs`: `like_comment` (on Bluesky; Facebook's is Meta moderation), `repost_comment` and
  `follow_back` on Bluesky go through `bluesky_actions::perform`, so the inbox buttons' own live-state check and
  refusals apply, under the buttons' per-item lock, with an `inbox_actions` row that has no `done_by`.
  That lock (`database/action_lock.rs`, also of X's buttons) is a row in `inbox_action_locks`, not a
  transaction: never hold a connection of the pool while a network answers. A row a dead process
  left is taken over after 3 minutes, a reply's after 10. `x_react` takes the lock of X's buttons.
  A person's reply (`reply_now`) takes `take_reply`, renewed while it sends (`during`: a Meta message
  with four pictures can take 10 minutes). A reply that was cut off, or went out and was not
  recorded, leaves its row, and the next one answers `send_unsure` once instead of sending.
  `network_limits` refuses `repost_comment` and `follow_back` for an account list with no Bluesky account
  (`bluesky_only_action`), `dry_run::effect_step` mirrors them: keep both in step.
- `app/src/services/automation_misses.rs`: why an automation did not run on an item, `automation_misses` (one row per
  automation and item: the failed condition codes (`wrong_set`, `wrong_account`, `wrong_network`,
  `wrong_post`, `no_keyword`, ...), `wrong_trigger`, `not_yet_on`, `followed_before`,
  `no_public_page`, `stopped_by_other`). Writing is best effort (a failed insert never stops an automation).
  Runs held back for a safety reason are `automation_runs` rows instead (`skip_run`, `claim`), so nothing is
  stored twice. `automations::tick` prunes every tenth minute: 14 days, and the newest 100 of each kind per
  automation (items for another trigger, account or set are one kind apart). `GET /v1/automations/{id}/misses` and
  `GET /v1/inbox-items/{id}/automations`.
- `app/src/http/handlers/queue.rs`: posting queues. `queue_schedules` holds one row per set (an IANA
  `time_zone`, `slots` as sorted minutes of the week, weekday 0 Sunday). `queue: true` on a create
  takes `queue::pick` inside the insert's transaction, under a per-set advisory lock held until
  commit; a slot is free when no `scheduled` post of the set is at that exact time. Every answer with a
  set (`GET /v1/social-sets`) carries its queue's `time_zone` and `slot_count` (`queue::zones`, one query for
  all sets), so web needs no queue read per set; both are null on a deleted set, whose queue is a 404.
- `app/src/http/handlers/testimonials.rs`: quotes kept from comments and mentions (`testimonials`).
  `POST /v1/testimonials` copies the item's text and author, refuses a kind that is not a comment or
  mention (`422 not_a_comment`) and one already saved (`409 already_testimonial`); `permission`
  (`not_asked`, `granted`, `declined`) records the person's answer, and the quote survives the item's
  purge. Any member adds one; only its maker, an owner, an admin or a token changes or removes it.
  `GET /v1/testimonials` is newest first with an opaque cursor. `published` (`published_at`) puts a
  quote on the team's public wall: `PATCH` needs `granted` for `published: true` (`422 not_granted`),
  moving the permission away from `granted` or deleting takes it off first, and
  `GET /v1/public/testimonials/{team}` (slug or code, no sign-in, `wall_limiter`, cached 5 minutes)
  answers the team's name and its published quotes newest first, never a source link, note, contact
  or id; an address that is no team's is a `404`. In the account export.
- `app/src/http/handlers/tasks.rs`: a team's to-do list (`tasks`): a title (trimmed, 1 to 200), optional
  notes, `open` or `done`, an assignee from the team (`422 invalid_assignee` for anyone else), an
  optional `due_at`, and the `inbox_item_id` and `post_id` it came from (both go null with their row).
  A member who leaves the team or is removed is taken off its tasks, open and done.
  Any member reads, creates, edits and completes one; only its maker, an owner or an admin deletes it.
  `GET /v1/tasks` filters `status` (`open` by default, `done`, `all`), `assignee` (an id or `me`) and
  `due` (`overdue`, `today`, `week`, `none`, counted in the `tz` IANA zone, UTC without it), with
  `order=due` (default, the undated last) or `newest`, and an opaque `cursor`. `GET /v1/tasks/counts`
  answers the same filters' lengths (`open`, `done`, `overdue`, `due_today`, `mine_open`) in one
  statement, the reader's `tz` day included, so each number is the length of its list. `done` sets
  `completed_at`, reopening clears it. Giving a task to someone new queues a `task_notices` row in
  the save's own transaction (`mail/task_mail.rs`): the assignee is mailed the task's title, the team,
  its due date (read in the team's queue zone, else UTC), who gave it and `/t/<team>/tasks`, once,
  at most 10 a team a day, with the same retries as a post notice. Assigning it to yourself queues
  nothing, an edit that keeps the assignee mails nothing, and completing or deleting it mails
  nobody. Besides that notice, one reminder a person a day (`task_mail::digest`, scheduler loop
  `task digest`, every 10 minutes) queues a `task_digests` row a person at 08:00 UTC, unique on the
  person and the day, for every open task due today or overdue, and mails it from the same claim
  and retry path, grouped by team with each team's `/t/<team>/tasks` link: a person with tasks in
  two teams gets one mail, a task done, undated or due later is never listed, the days are counted
  in UTC and the mail says so, and a second round the same day sends nothing. The operator digest
  reads only `post_notices`, so these are never counted. In the account
  export: an owner or admin gets the team's tasks, a plain member the ones they made or were given.
- `app/src/mail/inbox_mail.rs`: mail about the inbox. Assigning a comment, mention or DM to someone new
  queues an `inbox_notices` row in the change's own transaction (`PATCH /v1/inbox-items/{id}`,
  scheduler loop `inbox mail`): the new assignee is mailed the network, the first line, who gave
  it, the team and a link to the item (Comments for a comment or mention, the inbox for a DM).
  Assigning it to yourself, unassigning it and a change that keeps the assignee queue nothing,
  and a notice whose item was since unassigned or given to someone else is not sent. Besides
  that, one waiting digest a team a day (`inbox_mail::digest`, scheduler loop `inbox digest`,
  every 10 minutes) queues an `inbox_digests` row a team at 08:00 UTC, unique on the team and the
  day, and mails the team's owners and admins from the same claim and retry path: the count of
  unanswered comments and mentions from the last 24 hours, the three oldest with network, first
  line and age, how many are assigned to nobody, and `/t/<team>/comments?answer=unanswered`. A
  team with none is not mailed, an item answered before the mail goes out is not counted, the
  times are counted in UTC and the mail says so, and a second round the same day sends nothing.
  Both use the post notice retries, so a mailer outage loses nothing.
- `app/src/http/handlers/library.rs`: the media library (`media_library`, URLs only, unique per team,
  at most 1000) and snippets (`snippets`, `caption`, `hashtags` or `reply`, a saved inbox reply; name unique per team and kind
  ignoring case, at most 500). Team assets: every member and whole-team token writes them; a set
  token is `403 team_token_required` on every route (same for `POST /v1/uploads`), and a
  read-only token never; creates take a per-team advisory lock so the caps hold.
- `app/src/http/handlers/contacts.rs`: contacts (`contacts`, one per team, platform and author id;
  `contact_tags`, at most 20 a contact). `inbox::store` is the only place an item is stored and
  upserts the author's contact in the same statement, so never insert into `inbox_items` any
  other way; the contact keeps the profile of its newest item. Tags are written under the
  contact's row lock (`inbox::add_tag`, `PATCH /v1/contacts/{id}`), checked by `inbox::tag`.
  `DELETE /v1/contacts/{id}` (owner, admin) and a disconnect (contacts left with no items)
  remove a person's data; items outlive a deleted contact with `contact_id` null.
  Session only, like the inbox. `inbox_items.assigned_to` is set under a share lock of the
  member's `team_user` row, and `teams::change_member` clears it after deleting that row.
- `INBOX_RETENTION_DAYS` (default 365, 0 keeps every item, else 1 to 3650): the daily job
  `console::scheduler::purge_old_inbox_items` deletes `inbox_items` created before now minus the window,
  1000 rows a statement, each in its own short transaction under its own advisory lock (two
  instances never delete the same batch; one that finds the lock held stops early and the other
  carries on). Replies, `automation_runs` and `automation_misses` go with the item by cascade;
  contacts (with their tags, notes and opt-outs), posts and media stay, and inbox lists and
  counts read what remains. `inbox_actions` keeps its rows with the item unset.
  `inbox_items_created_idx` serves the delete.
- `app/src/http/handlers/views.rs`: saved views (`/v1/views`, table `saved_views`): a person's named filters for a list page (`scope` `comments` or `inbox`; `filters` is a map of short strings the web page reads as its query, brain checks only shape and size), at most 20 per person, team and page, a name unique ignoring case, at most one `is_default` (setting one clears the old in one transaction under the member's `team_user` row lock; `PUT {is_default: false}` clears it and keeps the view). Only the person's own view is found: another member's or another team's id is `404`. Not in the account export on purpose (`NOT_EXPORTED`: UI preferences, deleted with the person or team by cascade).
- Comments reads the team's "All" inbox through `GET /v1/inboxes/{id}/items` and `/count`, which also take `kind=comments` (comments and mentions), `account_ids` and `platforms` (comma lists, 100 and 8 at most), `post_id`, `from` and `to` (`received_at >= from`, `< to`), `hidden=true` (`moderation` hidden on Facebook and Instagram, held on YouTube) and `unanswered` (`true`: `replied_at IS NULL`, `false`: has a reply), all in `narrow_sql` so the list and the count agree. The inbox list carries `open_dm_count` and `open_comment_count` beside `open_count`: the Inbox page badges DMs, Comments badges the rest.
- Every comment and mention in an item list carries `post`, the post it sits under, for grouping by post: one of ours from `posts` and this account's `post_targets` row (text, published time and link), else the `inbox_posts` row (per account and thread root: text, first picture, link, time) that the sync writes once, when it first meets a root (`inbox::remember_posts` for Bluesky, `getPosts` 25 at a time, at most 50 a round); a page load never calls a network. `post.media_url` is always the picture the network gave (`inbox_posts.media_url`: a video's still, a carousel's first picture; as brain's own copy of it once made, see `services/pictures.rs` below), for ours too, else null: `posts.media` and `posts.cover` are the addresses the files were read from (a share link to a video file, a signed link that expires, an upload deleted once the post settles) and brain keeps no copy, so they are never shown. That is why the sync also reads the row of one of ours that has media (`captions_due(.., ours_too)`: Facebook, Instagram, Threads, YouTube and Bluesky; LinkedIn gives no picture and X no caption, so theirs stay null). Every other sync reads its post's caption the same way, once per post ever: `inbox::captions_due` lists the posts of the last 30 days still without a row (never read, or a failed read due again), `inbox::keep_caption` keeps what the network gave, `inbox::caption_failed` records a failure with `next_try_at` (60 minutes, doubling, given up after 4 attempts, `last_error` kept) and `CAPTIONS_A_ROUND` (10) bounds one pass, so a read never holds up the comment. Facebook reads a post's `message` and Instagram its `caption` by the id the comment carries (`meta_inbox::captions`), Threads its `text` by the thread id (`threads_inbox::captions`), LinkedIn its `commentary` by the post urn (`linkedin_inbox::captions`, which spends the Page's day like any other call and rarely runs since its comments are on our own posts), and YouTube its title and description from `youtube_videos` with no call at all (`youtube_inbox::captions`; `videos.list` already reads the snippet). X reads none: its mention answer names the post a reply answers but not its text, and expanding it would be a paid read per comment, so an X reply shows no caption rather than a guessed one. A cached row with no text, picture or link is left out of `post`, so a failed read shows what the item showed before.
- `app/src/services/pictures.rs`: pictures brain keeps its own copy of. Facebook, Instagram and Threads give signed CDN links (`oe=<hex unix time>`) that answer 403 a few days later, and a post is read once ever, so `inbox_posts.media_url` alone went dead. After its captions, the Meta and Threads sync copies each picture that has no copy yet (`pictures::posts`, `A_ROUND` 10 a pass, only posts with a comment in the last 30 days, 20 s a pass): fetched through the image proxy's guarded client (`Media::network_image`), shrunk to a JPEG of at most 640 px and 120 KB (`media::fit`; a GIF or animation is kept as fetched up to 2 MB), stored at `pictures/<uuid>.<ext>` in the media store and recorded in `kept_pictures` (per account, `kind` `post` or `avatar`, remote id; `name`, `url`). No sweep of post media touches that prefix. A link past its `oe` time is not asked for at all; that, a 401/403/404/410 from the CDN or a file that is not a picture has the post read again from its network (one call, `pictures::Read`) and the fresh link copied, which is how rows from before the copy existed heal. Any other failure waits (60 minutes, longer each time, 4 attempts, `last_error`). `post_context` shows `kept_pictures.url` when there is one, else the network's link. `GET /pictures/{name}` (`http/handlers/media.rs`) serves the copy, cacheable for good; the image proxy reads a `/pictures/` link from the store (`Media::kept_picture`), since the web sends every post picture through it. A name the store no longer has loses its row there, so it is copied again. The hourly media sweep (`pictures::sweep`) forgets rows 30 days past `INBOX_RETENTION_DAYS` and deletes stored pictures no row names. A video's own file is never a picture: `inbox::still` takes an Instagram or Threads `thumbnail_url`, else `media_url` only when `media_type` is not a video or audio and the file's name is not one.
- Facebook commenter photos (`pictures::avatars`, `pictures::avatar_later`): the comments edge gives `from{id,name}` only, so the photo is asked for with the Page token by the person's Page-scoped id, `GET /{id}/picture?redirect=false&height=160&width=160` (documented for PSIDs with a Page token; the link expires), copied like a post picture (`kind` `avatar`, 160 px) and written as brain's `/pictures/` link to `inbox_items.author_avatar` of that person's comments and to their contact. One call a person: at most 20 people a pass who commented in the last 30 days, and the author of a webhook comment once its follow-up ended, a few at once, so a slow photo holds no answer (`avatar_later`; up to 1,000 wait in memory, the rest come with the hourly pass). Asked again every 30 days while the person still comments; Meta's silhouette is not kept. Instagram gives no commenter photo. Not verified against the live API: that the id in a comment's `from` is accepted by `/{id}/picture` for someone who only commented.
- Answered on the network: a reply the account writes on the network itself, outside SocialReins, answers the comment it is under (`inbox::answered_elsewhere`): it is kept as an `inbox_replies` row with `elsewhere` (the API's `Reply.elsewhere`), the item's `replied_at` becomes the reply's time (so it leaves `unanswered=true` and the Unanswered filters), any `ai_draft` goes, and `automations::run` runs nothing on an item that has such a reply. Where each sync sees it: Bluesky reads the account's own feed (`getAuthorFeed`, one call a round, only while an unanswered comment from the last 7 days waits); X and YouTube where the read meets the account's own reply; Threads from `is_reply_owned_by_me` replies in the conversations it reads; Facebook and Instagram in the backfill (the Page's own comments and the account's own replies) and in the webhook for Instagram; LinkedIn from the account's own comments under a post. These reads go back 7 days (X only forward from its cursor). The hourly Meta read also reads again up to 8 posts or media that still hold an unanswered comment from the last 30 days (`inbox::ANSWERED_DAYS`, `meta_inbox::open_posts`), so an older comment answered on Facebook or Instagram clears too; Threads does the same every 6 hours over 5 posts (`threads_inbox::older`) and YouTube every 6 hours over 5 videos, one page of threads each (`youtube_inbox::older`, `YouTube::video_threads`). All of them share `inbox::older_roots`: `social_accounts.older_cursor` says where the last round stopped (`inbox::keep_older`, NULL at the end so the next round starts over), `inbox::older_due` gates Threads and YouTube, a round leaves out the posts its normal pass just read, and a post a read fails on is logged while the rest are read. X reads none: its mentions timeline is the only paid read it already makes, and the replies under an older post need a search or conversation call of their own. Facebook and Instagram list a reply to a reply under the top comment, with the person it answers named at its start (Facebook: `message_tags` at offset 0, else the longest whole author name; Instagram: `@handle`): such a reply answers every comment of that person in the thread written before it, else the comment it is under (`meta_inbox::answered_targets`). Migration `m20270140` repaired, once, the rows the first releases kept under the top comment. Bluesky looks back the same 30 days at any state: one feed page a round, back to the oldest waiting comment (5 pages at most) in the first minute of an hour. A reply written as a person's own profile, not the Page, is never counted: it cannot be told from a customer's. Such a reply also marks the item `done`, unless an open item was written under it after the reply (that newer comment stays its own open, unanswered item). A comment or mention written by another account the team connected on the same network (by its id, or its handle in any case: `inbox::by_teammate`) is the team answering: `inbox::store_with` keeps it `done` and automated, and it answers the comment it is under the same way. Migration `m20270155` did both, once, for what was stored before.
- Answered by a like: a team with `teams.likes_answer` on (`PATCH /v1/team`, off by default) counts a like or reaction by someone else on a reply the team sent as an answer (`inbox::liked_reply_answers`): the liked post is matched to the account's `inbox_replies` rows, and the item's `replied_at` becomes the like's time with any `ai_draft` gone, as an on-network answer does. Nothing is written to the thread (a like is not a reply), a like on one of the team's own posts, by its own account, or on a reply the inbox did not keep changes nothing and is logged at debug, and `inbox::answered_by_hand` keeps an automation off the item when the switch is on. Bluesky's notification read is the only source for now.
- `app/src/services/broadcasts.rs` and `http/handlers/broadcasts.rs`: broadcasts, one DM to every reachable
  contact with a tag (owners and admins write, session only). The list (`GET /v1/broadcasts`) is
  the latest 200; its `x-total-count` response header says how many there are in all. `ROUTE` is the one place that says
  who is reachable and through which item: never opted out (`contact_opt_outs`, a row per team,
  platform and person that outlives the contact, written by a DM that says `stop` or
  `unsubscribe` in `inbox::store` and by `PATCH /v1/contacts/{id}`), no broadcast in the last 24
  hours (`contacts.last_broadcast_at`, set before the send), an account without
  `meta.reconnect`, and on Facebook and Instagram a DM under 24 hours old (never a message tag). `start` snapshots the
  audience and checks `confirm_total` against that same statement's row count, under a per-team
  advisory lock (one `sending` a team, 3 starts a day). `broadcasts::tick` (every minute, own
  advisory lock held for the claim only) moves up to 20 recipients a broadcast `pending` to
  `sending` with their hit of the daily cap (`claim`, `SKIP LOCKED`), commits, then `attempt`
  checks the same audience clause again (tag included) and sends through `inbox::send`. A
  platform error that is not about the one person (`Tried::Trip`), or 5 failed sends in a row
  (`pause_failing`), sets the broadcast `paused`; only `resume` (a person) puts it back. Never send to a recipient without
  claiming it, and never retry one. `attempt` commits `delivering` right before `inbox::send`:
  after 15 minutes `recover` fails a `delivering` row as `interrupted` and hands a merely claimed
  (`sending`) one back, as `release` does when the round ran out of time before the send began
  (`HAND_BACK`: `pending`, or `skipped` when the broadcast was cancelled).
- `app/src/services/metrics.rs` and `http/handlers/analytics.rs`: post metrics (`post_metrics`, one latest
  row per published target, no history) from the networks `metrics::supported`
  names: LinkedIn, TikTok and X only while their tick in the console is on (`provider_apps::FlagDef`), since they need
  an approval or money; never read one that needs a new scope without such a tick. `SPARSE` (X, LinkedIn) is once a UTC
  day for a week, and every X post read is counted first against the month's limit (`x_spend`). `metrics::tick` (every 15
  minutes, own advisory lock held only while it reads what is due; 500 targets, then further passes of
  Facebook, Instagram and Threads only, `SHARE` an account, within `ROUND`: those limits are per account, the others'
  are for the install or the address. Meta's app-wide limit (codes 4 and 341, `Uncounted::AppLimited`) ends the
  round's Facebook and Instagram reads and leaves the rest unclaimed, and the other
  networks get the places Meta had in the first pass (`due_others`); a per-account code skips that account only) and
  `POST /v1/posts/{id}/metrics/refresh` both go through `claim`, one statement that marks a batch
  as tried, so a target is never read twice within a minute and no connection is held while a
  platform is asked. `fetched_at` is the last try; a failed one keeps the numbers, a missing post
  is `gone` (only once the target is an hour old), asked for again a week later, 4 times. A
  reconnect (`connections::save_account`) clears every error of the account's targets
  (`metrics::reset`). Graph v26 refuses `/?ids=`, so `meta_counts` asks one id a call (and a Reel
  once more with a video node's fields); one post's error is its own.
  `GET /v1/analytics` sums in Postgres (`analytics::SCOPED`) and loads only the top posts.
  LinkedIn's numbers are never given to a token (`metrics::supported_for`, `posts::posts_json`; its terms allow no
  outside product) and go when the account is disconnected (`metrics::forget_linkedin`).
  `GET /v1/analytics/best-times?platform=&tz=[&social_set_id=][&account_id=][&grid=true]` is read
  only: it ranks day and hour slots (in `tz`) by the team's own published posts' likes, comments and shares together
  (no reach or followers exist), from `post_metrics` rows read without error on posts 3 to 180 days old, at most the
  newest 5000. One post is one row however many accounts it went to (the average of its targets' numbers, its earliest time).
  Under 20 such posts nothing is suggested (`reason: too_few_posts`); a slot needs 3 posts and a median above the
  median post's (so one viral post moves nothing; `no_clear_time` otherwise); `posts`, `from` and `to` say what it
  rests on. The numbers are each target's last reading, and metrics stop refreshing 30 days after publishing.
  `grid=true` adds every day and hour with a post, thin ones too (the heatmap on Analytics).
  Nothing is stored, no table or loop; the team, set token and set narrowing are the same as `GET /analytics`.
- `app/src/services/feeds.rs` and `http/handlers/feeds.rs`: RSS and Atom feeds that post on their own
  (`feeds`, `feed_items`, at most 20 per team; owners, admins and full tokens write). `Fetcher`
  is the only way a feed is read: `public_url`, `PublicOnly`, at most 3 redirects each checked
  again, 10 seconds, 1 MB; its `test_origin` (tests only, never from the environment) lets the
  tests' one loopback server through and nothing else. `feeds::tick` (every 15 minutes, own
  advisory lock; due at `DUE_SECS`, 10 minutes, since a stamp made during a round is younger than the period when the next one starts) claims each due feed (`claim`, one statement, also the once-a-minute limit of
  `POST /feeds/{id}/check`) and `check` posts its new items, 5 a check and oldest first, through
  `posts::create_group_guarded`: the guard marks the item seen in the group's transaction, so
  an item never posts twice. A refused item is retried 3 times (`feed_items.failed`); one that
  met a busy team (`team_turn::TeamBusy`) uses up no try and ends the check. 10 failed
  reads in a row switch the feed off. A round runs 8 checks at once within `ROUND` (5 minutes);
  parsing runs in `spawn_blocking` (`parsed`), so a parser panic is a failed check; an item's
  link is kept only as an absolute http(s) URL (`web`). Never read a feed inside a transaction.
- Post approvals (`teams.require_approval`, `posts.approval*`): `posts::approval_for` is the one
  place a save decides the value (member `pending`, owner, admin or token `approved`, draft or
  switch off null), `publish::claim` never takes a `rejected` post and skips `pending` only while the team's
  switch is on (so switching it off releases those), and `posts::decide` is the approve and reject of a
  post or a group in one statement, queueing the author's notice with it. A member's publish now is
  `403 approval_required` unless
  the post is `approved`, anyone's is for a `rejected` post, and a manager's approves a
  `pending` one in the claim (which mails nobody: they decided it).
- `app/src/services/repeat.rs`: repeating posts (`posts.repeat`, set by `posts::set_repeat` on the post and
  the scheduled posts of its group). `repeat::spawn` makes the next copy and clears the rule; call
  it in the transaction of anything that takes a post out of `scheduled` to publish it
  (`publish::claim`, and publish now through `publish::reserve_and`), so a post yields one copy
  at most. A copy's group id is a UUID v5 of the old one, so group mates agree without talking.
- Team slugs (`teams.slug`, optional): `teams::team_by_code` is the one place a request's
  `X-Team` or `?team=` becomes a team, by `code` or by slug. A slug never equals a code (`insert_team`
  draws again, `team_slugs::taken` refuses) and is unique on `lower(slug)`; the code is permanent. The
  slug has its own routes in `http/handlers/team_slugs.rs` (`PATCH /team/slug`: owner, fresh sign-in;
  `GET /slugs/check`; public `GET /public/team-slugs/{slug}`) and `POST /teams` takes one. A slug given
  up (change, clear, team delete) is a `team_slug_history` row, written in the same transaction: it holds
  the slug for other teams 400 days, the same window that feeds the web redirect (`SLUG_WINDOW_DAYS`), and counts
  the team's changes (3 per 30 days). `crates/core/src/team.rs` has the rules and `RESERVED_SLUGS`; the web repo's
  `tests/unit/team-slug.test.ts` checks it covers every web route. Post notice mail links by
  `COALESCE(slug, code)`.
- `app/src/services/dry_run.rs`: `POST /v1/automations/test`, "Test this automation". It runs the real matching (`automations::mismatches`), `network_limits`, `{name}` and `{page}` filling and the AI step (`automations::ai_write`, shared with the real send, so the key choice, the monthly allowance and the checks are the same) on a sample from a stranger, and sends nothing, stores no inbox item or run and takes no daily hit. Keep it in step with `automations::run_matching` and `act` when a rule changes.
- `app/src/services/x_inbox.rs` and `services/connectors/x/inbox.rs`: the X inbox. X has no webhooks we can use and
  bills every read (pay-per-use credits), so it is opt-in per account (`x_inbox.enabled`, off by
  default) and a slow poll (`poll_minutes`, 60 by default): mentions after `mentions_since_id`
  (a quiet account costs nothing), DMs by a probe of one event (X has no DM cursor). Each account
  has a monthly budget in millionths of a dollar (`budget_micros`, $2 by default) that what X
  returned (`cost_micros`) is counted against; the poll stops at it (`paused_reason = budget`),
  and stops for good, until `POST /connections/{id}/x-inbox/resume`, on `credits` or
  `usage_capped`. A budget that ends part way moves the cursor past what was paid for, so the oldest
  of that backlog is skipped and said so. A first read, and anything over 24 hours old, is stored as
  already automated. A failed round waits for the next interval, five in a row pause it. Never add
  a retry. With `BILLING_ENABLED` the team's `x` credits pay too (1 per reply, DM or action, 1 per
  `READS_PER_CREDIT` items read). The inbox scopes (`dm.read dm.write like.write
  tweet.moderate.write`) are asked only by `GET /connections/x/redirect?inbox=1` (the X app must allow
  Direct message, so the plain connect cannot break) and never required; `meta.scope` keeps what was
  granted (`Granted`), so older accounts keep publishing and are told to reconnect for DMs. The
  mentions timeline (`GET /2/users/:id/mentions`) is the whole read: it gives posts that @ the
  account, replies directly to its posts, and a reply to one of its replies only when that reply
  also @s it. A reply to our reply that names someone else is not in it, and X has no endpoint
  for a thread's replies short of the paid search API, so it is not read.
- `app/src/services/chat.rs` and `http/handlers/chat_channels.rs`: team alerts to Slack and Discord. A channel is an incoming webhook URL (sealed in `chat_channels.url`, answered only as `host` and `last4`; `chat::host_ok` allows only `hooks.slack.com/services/` and `discord.com/api/webhooks/`, and a "SocialReins connected" message must be taken before it is saved) with the events it picked (`chat::EVENTS`) and `snippets`. Sources queue a neutral row with `chat::queue` (once per channel and key, `chat_deliveries`): `webhooks::with_event` for `post_failed` and `post_published`, `post_mail::queue_awaiting` and `queue_decision` (`chat::queue_approval`), `expiry::notify` (`account_reconnect`), `inbox_mail::send_digest` (`inbox_digest`, the first lines stored only for a channel with snippets). `webhooks::tick` sends them (`chat::tick`, one channel's rows one after the other, stopping at its first failure) through `Webhooks::post_chat` with the same public-address check and `retry_in` backoff, formatting at send time (`chat::body`: Slack mrkdwn escaped, Discord embeds with no mentions; errors and snippets go through `operator_digest::clean`). Add an event: a name in `EVENTS`, a branch in `chat::message`, a queue call at its source.
- `app/src/services/webhooks.rs`: outbound webhooks. Every `post_targets` status change goes through
  `webhooks::with_event`, so its event is queued in the same statement; README documents the
  payload and signature. `webhooks::tick` sends a batch of 50, then batches with up to `TEAM_SHARE` a team
  until nothing is due or `ROUND` is over; a team whose receiver is in trouble (`Tries::rests`: slow, a 429, over
  1 in 10 failed, or over half of its last batch) waits for the next round, and a `Retry-After` moves all it has
  queued (`hold`, up to `HOLD_MAX`) except events over a day old, so none waits for ever. Chat alerts stay one a channel a round.

- Shutdown, everything that is not a post: `services/in_flight.rs`. A round or run of automations, broadcasts, newsletters, outbound webhooks, notice mails and daily digests (`send_due` and `send_digests` in `mail/`) takes `in_flight::begin()` before it claims anything (none once `stop` was called) and keeps it until it is settled; between two sends it looks at `in_flight::stopping()` and hands back what it did not start. `drain` (60 s, next to `publish::drain`) waits for the send in progress. An item whose automations did not run is taken by the next instance's `automations::sweep`. A new loop that sends something does the same.
- Shutdown: `publish::drain` waits `PUBLISH_DRAIN_SECONDS` (default 120; `Config::publish_drain`, `publish::set_drain`) for posts publishing, and exits as soon as none is. On Railway it should cover `publish::STUCK_MINUTES` (31 min, the longest a claimed post may run) with `RAILWAY_DEPLOYMENT_DRAINING_SECONDS` above it, or a deploy can cut a post into "may have posted"; brain warns at start otherwise (`config::drain_warning`). SocialReins runs 1860 and 1920; a publish-now post still waiting for a slot goes back to `scheduled` with its daily-cap hit given back (`hand_back_reserved`) instead of waiting as left behind. The X token call has its own 30 s timeout (`TOKEN_TIMEOUT`) since it runs under the account's row lock.
- Shutdown, requests (`server::serve`): new connections are answered until the posts, the other sends and the requests begun before the stop are done, for `PUBLISH_DRAIN_SECONDS` at most; then the listener closes and what is still open gets 20 s (`LAST_REQUESTS`). With one container nothing else answers meanwhile. Connections made before the stop close after their request. During that wait: reads, changes, direct replies and sign-in are served; publish now is taken and handed to the next process (`hand_back_reserved`), a queued reply stays `queued`, a webhook's items are stored and the next process's sweep runs their automations; an upload, a retry of a post and a learning run are `503 restarting` with `Retry-After` (`http::reply::restarting`). A new route whose work outlives its request does one of these. `/health` stays `200`: the process does answer. Tests: `tests/stop_serving.rs`.
- `app/src/http/handlers/stripe.rs`: a checkout call carries Stripe's `Idempotency-Key` (`checkout_key`: team, price, minute), so a double click opens one session. What only a person can fix (a paid session with no team or pack, a refund or dispute, a second subscription that could not be cancelled) is mailed to `ADMIN_EMAILS` (`alert_admins`) as well as logged. There is still no reconciliation against Stripe's event list: subscription state comes only from webhooks.
- A network that hangs: one read for the inbox has 20 seconds (`connectors::INBOX_READ_LIMIT`; Mastodon 15, Bluesky 10, Meta history 20 of its own), a call that changes something keeps its client's longer limit, because one cut short may have gone out. The Threads and Mastodon rounds claim their next chunk as soon as a place is free (`services/rounds.rs`), so a hanging account holds one place and not the round. A 2xx whose body broke off or was no JSON is a failed read too (`connectors::unread`; `ApiError::Unread` on X), never an empty list, so no cursor moves past it, and nothing is flagged, closed, made again or saved as none because of it (`connectors::whole`: YouTube's channel and playlists, the numbers of posts); on a call that changes something it stays what its status says. X, YouTube and LinkedIn claim 20 accounts once a round, as many as before; YouTube's hourly read of channel names runs beside the round (`start_profiles`).
- Provider outages (`x_inbox::tick`, `youtube_inbox::tick`, `inbox::read_failed`, `automations::advance`): an X or YouTube inbox paused for `errors` ends the pause by itself after `RESUME_HOURS` (2) and reads once, re-pausing at once if that still fails (`budget`, `quota` and `credits` pauses are not touched); a Bluesky account whose read failed with an outage is left alone `OUTAGE_MINUTES`; a flow's AI step whose provider gave no answer (timeout, 429, 5xx) is parked and tried again in 5, 10 and 15 minutes like a rate-limited send (`ActionResult::unavailable`, `ai_reference`), the credit given back each time.

- Link in bio: `http/handlers/bio.rs` (`PUT /bio` replaces a set's page and its whole button list; a button keeps its
  `clicks` by its id, so a reorder never resets it; `GET /public/bio/{handle}/go/{link}` counts and redirects in one
  `UPDATE ... RETURNING url`, no visitor data stored, `bio_go_limiter` 60 a minute per IP). `crates/core/src/bio.rs`
  has the checks (handle = team slug rules, https to a public host only). Tables `bio_pages`, `bio_links` are
  additive; the web's `/l/<handle>` page reads the public route. A handle a page gives up (delete, rename, a set or team purged) goes into `bio_handle_history` by trigger and is the team's for `SLUG_WINDOW_DAYS`; a rename answers `moved_to` on the public `404`. A click counts only for a `GET` with a browser `User-Agent` (`bio::is_visit`). `WEB_SERVER_KEY` (`X-Web-Key`, `AppState::is_web_server`) exempts the web server's own page reads from the per-IP limit.

## Rules

- No em dashes in any text: code, comments, docs, commit messages, PR bodies. Use a comma, a
  colon or two sentences. CI fails on one.
- Ship through a pull request with green CI. No direct pushes to `main`.
- Do not re-run CI on an older `main` commit once a newer one is merged: Railway deploys the
  re-run commit over the newer one, and re-running CI on the newer commit does not deploy it again.
- Railway waits for CI: a merge deploys only after every workflow on its `main` commit (`ci`, `image`,
  `audit`) passes, about 15 minutes. A failed or cancelled one skips that commit; the next merge carries
  it. After a merge, check that `/version` answers the new commit.
- Never force-push.
- Never commit or log secrets. `.env` is gitignored; `Config` has no `Debug` because
  `DATABASE_URL` holds a password.
- Logging is `tracing` only. Clippy denies `println!`, `eprintln!`, `dbg!`, `todo!` and
  `unimplemented!` workspace-wide.
- Every new endpoint gets a request test in `app/tests/` against a real Postgres.
- Laravel Rust (the `app/` crate is the server, the image runs `brain-laravel`):
  every route is answered by Laravel; the old axum router is gone. Work test-driven: a failing request
  test first (`app/tests/`, run through `app::bootstrap::front_blocking`, which builds the
  router the server runs), then the handler. Tests are judged by what they assert (status, JSON body,
  rows written, mail sent, the error shape), not by lines run; a test that only calls a handler and
  checks it did not panic does not count. A bug fix starts as a failing regression test. `laravel-rust`
  is pinned `=0.5.0`: a framework upgrade is its own PR.
  When a connection drops, the framework runs a statement outside a transaction once more, writes too, so a write
  that must not happen twice (credits, a post, a mail) binds its own id, has a unique index, checks the state it
  leaves, or runs in a transaction.
  How a route is added: its area lists it in `app/src/routes/<area>.rs` (`get "/v1/posts", Flow::V1, MAX_BODY_BYTES => posts::list;`); the flow puts around the handler what every
  route had (body limit, the `/v1` prefix, idempotency, catch-panic). First add it to `TABLE_ROUTES` in
  `app/tests/front.rs` and see the test fail, then add the entry; `every_documented_route_is_answered_by_laravel`
  fails for a `#[utoipa::path]` route that is not in the route lists. A path or method with no route answers a bare
  `404` or `405` with `Allow` (`bootstrap::compose`). Laravel's own defaults that change a request or an answer
  (host check, CORS, security headers, body size, timeout, trimming) are off, each with a test in
  `app/tests/defaults.rs`. CI job `coverage` gates on the floors in `.github/coverage-floor.json`.
