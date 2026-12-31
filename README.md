<p align="center"><img src="https://raw.githubusercontent.com/socialreins/socialreins/main/brand/logo.svg" width="96" height="96" alt="SocialReins logo"></p>

<h1 align="center">brain</h1>

**brain is the API server of [SocialReins](https://socialreins.com)**, an open-source (AGPL-3.0), self-hosted social media manager for teams: one post scheduled to Facebook, Instagram, Threads, LinkedIn, Bluesky, X, TikTok, YouTube, Pinterest, Mastodon and Telegram, with approvals, an inbox for comments and messages, and automations. It is written in Rust (Laravel Rust, on Axum) and needs only Postgres.

**To run SocialReins, you want the [main repo](https://github.com/socialreins/socialreins), not this one.** Its [Quick start](https://github.com/socialreins/socialreins#run-it-in-5-minutes) starts Postgres, brain and the web app with Docker in a few minutes. The main repo includes this repo as the git submodule `brain/`, pinned to the commit it was released with; this repo is where brain itself is developed. The images are `ghcr.io/socialreins/brain` (`linux/amd64`, `linux/arm64`).

**To work on brain:** see [CONTRIBUTING.md](CONTRIBUTING.md) (three commands to a running server, one command to run every check CI runs) and [docs/architecture.md](docs/architecture.md) (what lives where). The rest of this file is reference: the REST API, rate limits, environment variables and operations.

brain is the whole backend: sign-in (email link, passkey, Google), teams and invitations, the connections to each network, and the workers that publish and schedule posts and take them down where the platform allows it. It serves the REST API under `/v1` (OpenAPI at `/openapi.json`), the MCP server at `/mcp` for AI assistants, and the waitlist behind the socialreins.com landing page. The user docs are at [socialreins.com/docs](https://socialreins.com/docs).

## Stack

Rust, [Laravel Rust](https://crates.io/crates/laravel-rust) 0.5 (on [Axum](https://github.com/tokio-rs/axum) 0.8)
on Postgres, OpenAPI docs generated with [utoipa](https://github.com/juhaku/utoipa).

```
app/             HTTP app: routes, http (handlers, middleware), services, models, config, the binary
app/database/migrations/   one file a migration, run in name order by Laravel's migrator on every boot (forward only)
crates/core/     framework-free domain rules (email checks, tokens)
```

## Endpoints

Playlists: on a network that has them (YouTube today) a list is also a playlist of each account its posts publish on. Nothing has to be asked for: put a post in a list (`list_id` and `position` on `POST /v1/posts`, `POST /v1/post-groups` and `PUT /v1/posts/{id}`, or `POST /v1/lists/{id}/posts`) and, within a minute of the post being scheduled for a channel (a draft waits), the list's playlist is made on that channel (once, with the list's `name`, `description` and `privacy`), so its address is there before the first video; each video is put in it in list order as it publishes. `playlists` of a list has one entry per account of its set (a team-wide list: of the team): `{"social_account_id","platform","handle","display_name","status","url","error","videos"}`, where `status` is `created`, `pending` (made within a minute of a post of the list being scheduled there), `failed` (`error` says why; it is tried again by itself after 5 minutes, doubling up to 6 hours, and `POST .../retry` tries now) or `unsupported` (the network has no playlist API: Facebook, Instagram, Threads, TikTok, X, LinkedIn, Bluesky, Pinterest, Mastodon and Telegram; the list still orders the posts here). Each `lists` entry of a post has `playlists` too: `{"social_account_id","platform","status","url","error"}` with `status` `added`, `pending` or `failed`. A playlist failure never fails or changes the post. Changing a list's name, description or privacy changes its playlists; reordering a list, taking a post out of it, taking a post down or deleting the list changes nothing on the network. A playlist deleted on YouTube is `failed` and is made again only by `retry`. It needs no new permission: `youtube.force-ssl`, which every connected channel holds. Each write to YouTube (a new playlist, an update, a video added) costs 50 of the project's 10,000 daily quota units, and playlists keep to a budget so uploads never run short: 500 units a day for a team (10 writes) and 1,500 a day over all teams, counted from midnight Pacific time, when YouTube's quota resets. A playlist with no budget left stays `pending` or `created` and goes on after the reset; it is not a failure. A changed name, description or privacy is sent at most once in 15 minutes per playlist, with the latest values.

Numbers: next to their `id`, posts, lists, automations, broadcasts, newsletters, inboxes, inbox items and contacts carry a `number` in every answer: an integer, one counter per kind over every team, which the web app puts in its addresses (`/t/<team>/lists/12`, `?item=4821`). Every route with one of those `{id}`s takes the `id` or the `number` (the MCP list tools too); a number that names nothing, or belongs to another team, is `404`. An answer that points at one carries its number too (`contact_number`, `inbox_item_number`, `automation_number`, `lists[].number` on a post). The automation notice mail links to the item's number. The UUID stays the primary key and the only form in request bodies and filters. Numbers go up and are never reused; a deleted row leaves a gap.

| Method | Path | What it does |
|---|---|---|
| GET | `/health` | `{"status":"ok"}` |
| GET | `/version` | `{"commit":"<sha>","version":"<release tag or dev>"}`: the commit from `RAILWAY_GIT_COMMIT_SHA` (or the baked `GIT_COMMIT`), the release from the baked `APP_VERSION`, both `dev` locally |
| GET | `/openapi.json` | OpenAPI document for `/v1` |
| POST | `/mcp` | MCP server (streamable HTTP, stateless): tools for sets, posting queues, accounts, posts (with `approve-post`, `reject-post`, `set-post-repeat`, `clear-post-repeat` and `takedown-post-group`, write tools), lists, the media library (`list-media`, `add-media`), feeds (`list-feeds`, `add-feed`, `remove-feed`), analytics (`get-analytics` and `get-best-times`, read tools) and snippets (`list-snippets`, `save-snippet` creating or, with an `id`, replacing, `delete-snippet`). Bearer API token in the `Authorization` header only, never in the address, same scope and per-token limit as `/v1`, bodies up to 64 KiB; a 401 answers `WWW-Authenticate: Bearer resource_metadata="{BRAIN_URL}/.well-known/oauth-protected-resource/mcp"` so an MCP client can sign in with OAuth (below); `Idempotency-Key` does not apply. Scripts of any site may call it, the metadata, `/oauth/register` and `/oauth/token` (CORS `*`, never with cookies), so an MCP client that runs in a browser works; every other route stays with `CORS_ORIGINS`. A token made with `inbox` also sees `list-inbox-items`, `get-inbox-item`, `get-inbox-conversation`, `reply-to-inbox-item` and `set-inbox-item-state` (see "The inbox over a token"). `create-post` and `create-post-group` take `validate_only` (see "Validate only"), which a read-only token may send |
| GET | `/.well-known/oauth-protected-resource`, `/.well-known/oauth-protected-resource/mcp`, `/.well-known/oauth-authorization-server` | MCP sign-in metadata (RFC 9728, RFC 8414): the resource `{BRAIN_URL}/mcp`, this server as issuer, the consent page `{WEB_URL}/oauth/authorize`, `S256` PKCE only, public clients only, scopes `read` and `write` |
| POST | `/oauth/register` | Dynamic client registration (RFC 7591) for MCP clients: `client_name` and 1 to 5 `redirect_uris` (https, http to localhost, or an app scheme; no fragment). Public clients only. 20 a minute per network with `/oauth/token`. A client never used is forgotten after 7 days |
| GET | `/oauth/clients/{id}` | The consent page's read of a client: `{client_id, name}`; with `?redirect_uri=` `422 invalid_redirect_uri` unless the client registered it |
| POST | `/oauth/authorize` | The consent page's answer (session, from the web app, owners and admins signed in within 10 minutes like making an API token): `{client_id, redirect_uri, allow, code_challenge, code_challenge_method: "S256", read_only, inbox?, state?, resource?}` answers `{redirect_to}`, the client's redirect with a one-time code (10 minutes) or `error=access_denied`, `state` and `iss` |
| POST | `/oauth/token` | Form-encoded `authorization_code` grant with `code_verifier`: an API token of the team the person picked, named `<client> (MCP)`, read-only when they chose so, listed and revoked with the others. It ends after 90 days without use (each use moves `expires_at`), and the app signs in again. A code works once (a wrong verifier spends it). Errors as RFC 6749 (`invalid_grant`, `unsupported_grant_type`) |
| POST | `/v1/waitlist` | `{"email":"...","source":"..."}` joins the waitlist (unverified) and emails a confirmation link; answers `{"status":"ok","name_token"}` |
| POST | `/v1/waitlist/name` | `{"token":<name_token>,"name"}` adds the joiner's optional name (1 to 80 characters, no control, invisible or direction-changing characters) within an hour of joining and until the email is verified; `200 {"status":"ok"}` for any well-formed token, `422 invalid_link` or `invalid_name` |
| POST | `/v1/waitlist/verify` | `{"token"}` from the emailed link: marks the signup verified, `200 {"status":"verified"}`, else `422 {"error":"invalid_link"}` |
| GET | `/v1/waitlist/count` | `{"count":n}`: every signup, verified or not, cached for 30 seconds |
| GET | `/v1/admin/waitlist` | `ADMIN_EMAILS` only, session cookie: `{"total","verified","signups":[{"id","email","source","name","created_at","verified_at","approved_at"}]}`, newest first, at most 1000 (`?limit=` 1 to 200 and `?offset=` page it, and `matched` counts every match for the page numbers; a bad value is `422 invalid_query`; `?verified=true\|false`, `?hide_stale=true` (leaves out unverified, unapproved signups older than 30 days) and `?q=` (part of the email, any case) filter the list) |
| GET | `/v1/admin/overview` | Admin console (every `/v1/admin/*` route: `ADMIN_EMAILS` only, session cookie). Totals: `{"users","new_users_7d","teams","accounts":{"total","by_provider":{"bluesky":n}},"posts":{"scheduled","published","failed",...},"waitlist":{"total","verified","approved"}}` |
| POST | `/v1/admin/diagnostics` | "Check my setup": runs the checks now and answers `{"checked_at","checks":[{"id","label","status","detail","fix","fix_link"}],"loops":[{"name","period_seconds","last_tick_at","stale"}]}`. Body `{"origin"?}` (JSON only): the address the admin's browser used, compared with `WEB_URL`. `status` is `ok`, `warn`, `fail` or `skipped`; one failing or hanging check is one line, never a failed report. Checks, in order: `database`, `scheduler` (a background loop that has not run for three periods is stale), `mail`, `storage` (writes, reads and deletes a tiny blob), `urls`, `webhook` (a signed call from the server to its own public `BRAIN_URL`, never to a third party), `clock` (database and the answer's `Date` header), `version`, `restart` (settings saved but waiting for a restart), `backup`, `config` (the boot warnings). No secret and no raw error text is returned, only fixed phrases and `scheme://host` addresses. Admin session only, no recent sign-in needed (it changes nothing); `Cache-Control: no-store` |
| GET | `/v1/admin/users` | `?q=` (part of the email or name, any case), `?limit=` (1 to 200, default 50), `?offset=`: `{"total","users":[{"id","email","name","is_admin","created_at","last_sign_in_at","teams":[{"id","name","role"}]}]}`, newest first. `last_sign_in_at` is the start of the newest session still stored, else `null` |
| GET | `/v1/admin/teams` | `?q=` (part of the name, any case), `?limit=`, `?offset=`: `{"total","teams":[{"id","name","created_at","members","accounts","posts","owner_email","storage_used","storage_budget"}]}`, newest first; `posts` leaves out deleted ones. `storage_used` is the team's upload bytes now, `storage_budget` its own budget or `TEAM_STORAGE_BYTES` (0 is unlimited) |
| GET | `/v1/admin/failed-posts` | Admin console. Posts whose publishing failed, on every team, newest failure first: `?team_id=` (one team), `?platform=` (one network, e.g. `bluesky`), `?limit=` (1 to 200, 50 when absent), `?offset=`; `422 invalid_query` for a value it cannot read. `{"total","posts":[{"id","team":{"id","name"},"platform","scheduled_at","failed_at","error","accounts":[{"social_account_id","provider","handle","display_name","error"}]}]}`. `error` is the reason the team sees on the post; `accounts` are the failed targets (an account disconnected since has `null` ids and names). Never the post's text, media or a token |
| PUT | `/v1/admin/teams/{id}/storage-budget` | Admin console, sign-in from the last 10 minutes. `{"bytes":N\|null}`: the team's own upload budget in bytes (0 is unlimited, most 1 TiB), `null` back to `TEAM_STORAGE_BYTES`. Answers `{"used","budget"}` as they are after the change, `422 invalid_storage_budget`, `404` for an unknown team. Never deletes a stored upload |
| POST | `/v1/admin/teams/{id}/credits` | Admin console. `{"kind":"x"\|"ai","amount":1 to 1000000}` adds credits by hand (each call adds again; sign-in from the last 10 minutes): `201 {"balance"}`. Owners can also buy packs (`/v1/team/billing/credits`). |
| PUT, DELETE | `/v1/admin/teams/{id}/plan` | Admin console, sign-in from the last 10 minutes. PUT `{"plan":"scheduler"\|"automation"}` gives the team a comped plan (free, no Stripe, no end; `plan.comped` in `/v1/team/billing`), `409 has_paid_plan` over a live paid plan, `422 invalid_plan`. DELETE ends a comped plan (`404` when there is none). Every team that existed at migration `m20261214_000001_comp_plans` got a comped Scheduler and Automation plan, so switching billing on locks no early team out. |
| POST | `/v1/admin/waitlist/{id}/approve` | Approves a signup: its email may sign up whatever the sign-up rules say and is mailed how to start, with a link to `WEB_URL/signup`. `{"signup":{...},"mail":"sent"\|"failed"\|"unsure"\|"already_approved"}`; a second call sends nothing. `failed`: the provider refused the mail. `unsure`: it did not answer in time, so the mail may have gone out. Either way the approval stays and `invite_sent_at` stays empty. `404 not_found` |
| POST | `/v1/admin/waitlist/{id}/resend-invite` | Sends the invite mail again to an approved signup, whether or not one went out before; `invite_sent_at` becomes now when it goes out. Answers like approve: `{"signup":{...},"mail":"sent"\|"failed"\|"unsure"}`, and on `unsure` check the person's inbox or the mail provider's log before sending again. `404 not_found`, `422 not_approved`, `429 rate_limited` past the 100 invite mails a day the batch shares (a `failed` mail gives its hit back, an `unsure` one keeps it) |
| GET | `/v1/admin/waitlist-invites?count=N` | Who a batch would invite: the oldest `N` (1 to 50) verified signups not yet approved. `{"eligible","left_today","selected":[signup...]}`, changes nothing. `422 invalid_count` |
| POST | `/v1/admin/waitlist-invites` | `{"ids":[...]}` (1 to 50, from the preview), sign-in from the last 10 minutes (`403 reauth_required`). Approves each verified, not yet approved signup oldest first and mails the invite (how to start, 7-day trial), at most 100 mails per 24 hours. `{"sent","failed","capped","skipped","unsure","failed_signups":[signup...],"unsure_signups":[signup...]}`. A mail that fails or times out leaves the signup approved, as a single approve does: `failed` means the provider refused it (nothing went out, resend is safe), `unsure` that it did not answer in time (the mail may have gone out, so check before a resend); `failed_signups` and `unsure_signups` name them, and `POST /v1/admin/waitlist/{id}/resend-invite` sends the mail again. A capped signup stays not approved, an already approved one is skipped and never mailed again. `422 invalid_ids` |
| DELETE | `/v1/admin/waitlist/{id}` | Removes a signup (and its approval, if it has not signed up yet), `204`. `404 not_found` |
| GET | `/v1/admin/page-reports` | `ADMIN_EMAILS` only, session cookie: the latest 200 reports of public pages, `{"reports":[{"id","code","team_id","team","reason","message","contact","created_at","reports","taken_down"}]}` |
| PUT | `/v1/admin/pages/{code}/takedown` | `{"taken_down": bool}`: takes a public page down for everyone, or gives it back; the team's own switch cannot undo it. `204`, `404` for an unknown code |
| POST | `/v1/public/pages/{code}/report` | No sign-in. `{"reason": "phishing"\|"spam"\|"illegal"\|"other", "message"?: up to 1000 characters, "email"?, "turnstile_token"?}`: stores the report and mails `CONTACT_TO`. `404` unless the page is live, `422 invalid_reason\|invalid_message\|invalid_email`, `429` past 5 an hour for an address (shared with the contact form). Past the daily caps (10 for an address, 20 for a page, 200 in all) the report is still stored and shown to admins, only the mail is not sent |
| GET, PUT | `/v1/admin/settings/signup` | The sign-up rules: `{"mode":"open"\|"closed"\|"domains","domains":[...],"source":"env"\|"saved"}`. `PUT {"mode","domains"}` saves them (sign-in from the last 10 minutes, else `403 reauth_required`): at most 50 domains or email addresses, trimmed, lowercased, deduplicated, at least one for `domains` (`422 invalid_mode`, `invalid_domains`) |
| GET | `/v1/admin/settings/apps` | Social apps (admin console; `ADMIN_EMAILS` or `OWNER_EMAIL`, session cookie): the app of each network that needs one, `[{"provider","name","configured","source":"saved"\|"env"\|"none","client_id","has_secret","id_label","secret_label","redirect_uri","redirect_uris":[...],"docs_url","extra":[{"name","label","set"}]}]` for `meta`, `threads`, `linkedin`, `linkedin-pages`, `x`, `tiktok`, `pinterest` and `google`, in that order. `redirect_uri` is what to paste into the network's app (`{BRAIN_URL}/connect/<provider>/callback`; Google lists the sign-in one too in `redirect_uris`), `docs_url` the network's developer console. The secret is never returned |
| PUT, DELETE | `/v1/admin/settings/apps/{provider}` | `PUT {"client_id","client_secret"?,"extra"?}` saves the app (sign-in from the last 10 minutes, else `403 reauth_required`) and applies it at once, no restart; a secret left out or blank keeps the saved one. `422 invalid_client_id`, `invalid_client_secret`, `invalid_extra` (`extra` is the webhook verify token of `meta` and `threads`; empty clears it, left out keeps it), `client_secret_required` (none saved yet); `404` for any other provider. `DELETE` removes the saved app, so the environment's applies again (`source` `env`) or the network is off (`none`). Both answer `200` with the app as `GET` lists it |
| GET, POST | `/v1/admin/admins` | The site admins (admin console). `GET` lists `{"admins":[{"email","source":"env"\|"owner"\|"saved"\|"first_user","removable"}],"notice"}`: `ADMIN_EMAILS`, `OWNER_EMAIL`, the ones named here, or, while nobody is named, the oldest account (`first_user`, and `notice` is `"first_user"` so the console can ask for a name). `POST {"email"}` names an admin (sign-in from the last 10 minutes, else `403 reauth_required`; `422 invalid_email`): the email need not be a user yet and may sign up whatever the sign-up rules say. Returns the list |
| DELETE | `/v1/admin/admins/{email}` | Takes an admin named in the console off the list (returns the list; a name that is not there is no error). `422 set_by_server` for one set by `ADMIN_EMAILS` or `OWNER_EMAIL`, `422 last_admin` for the only one named. Sign-in from the last 10 minutes |
| GET, PUT | `/v1/admin/server-settings` | Server settings an admin can set here instead of environment variables (admin console). `GET` lists them by group: `{"groups":[{"group","label","help","settings":[{"key","label","help","secret","env","restart","source":"saved"\|"env"\|"none","has_value","value"}]}]}`; a secret is never returned (`value` is `null`, `has_value` says one is in use), and the email group also says `configured` and `provider` (`resend`, `smtp` or `log`). `PUT {"values":{key:value}}` saves several together, all or none (sign-in from the last 10 minutes, else `403 reauth_required`), and applies them at once, no restart; a blank value clears a setting that is not a secret and keeps a secret. `404` for an unknown key, `422 invalid_value`, `422 mail_from_required` (a mail provider needs the address it sends from), `422 billing_incomplete` (billing on without the Stripe key, webhook secret and the four plan prices). A saved value replaces the environment's; other replicas follow within a minute |
| DELETE | `/v1/admin/server-settings/{key}` | Takes a saved setting away, and the other half of a pair of keys (Turnstile's, Google Drive's): the environment's value applies again (returns the list; `422 mail_from_required` if it would leave a mail provider without its address). Sign-in from the last 10 minutes |
| POST | `/v1/admin/server-settings/email/test` | `{"to"}`: sends a test mail through the provider now in force. `422 mail_not_configured` while mail only goes to the log, `422 invalid_email`, `502 mail_failed` when the provider refused it or could not be reached. Sign-in from the last 10 minutes |
| POST | `/v1/admin/server-settings/monitoring/test` | Sends one test error straight to the DSN now in force, so it proves the DSN itself works: `{"ok":true,"host","event_id","running"}` (`running` says whether this server already reports to that DSN; a changed DSN applies after a restart). `422 error_tracking_off` while no DSN is set, `502 sentry_failed` when Sentry refused it or could not be reached. Sign-in from the last 10 minutes |
| POST | `/v1/contact` | `{"name","email","message"}` mails `CONTACT_TO`, `202 {}` |
| POST | `/auth/link` | `{"email":"...","name":"..."}` emails a sign-in link, `202 {"status":"sent"}`. `name` is optional, 1 to 80 characters (else `422 invalid_name`), and only names an account this link creates. With `"login_only":true`, an email without an account is sent a pointer to sign up instead of a link |
| POST | `/auth/link/me` | Session cookie. Emails a sign-in link to the signed-in user's own address, `202 {"status":"sent"}`. No body and no captcha; opening the link starts a fresh session, for actions that answer `403 reauth_required` |
| GET | `/auth/magic/{token}` | The emailed link: a page that names the account and has a sign-in button, does not use the link. A browser already signed in as another account gets a `409` conflict page instead of the button |
| POST | `/auth/magic` | Form field `token`: uses the link, sets the session cookie and redirects to `WEB_URL/t/_/home` (the app, not the marketing page). A different signed-in account gets the same `409` page and the link stays unused |
| GET | `/auth/me` | The signed-in user with `current_team` (the team as `GET /v1/team` gives it) and `is_admin` (a site admin: `ADMIN_EMAILS`, `OWNER_EMAIL`, named in the admin console, or the oldest account while nobody is named), or `401 {"error":"unauthorized"}`. When the request names a team (see "Team codes"), that team is returned, and with the `X-Team` header it becomes the current team |
| PATCH | `/auth/me` | `{"name":"..."}`: trimmed, 1 to 80 characters, no control characters, else `422 {"error":"invalid_name"}`. Replies like `GET /auth/me`. Origin must be in `CORS_ORIGINS` |
| POST | `/auth/logout` | Deletes the session, `204`. Origin must be in `CORS_ORIGINS` |
| GET | `/auth/providers` | `{"google":bool,"turnstile_site_key":"..."\|null,"signup":"open"\|"closed"\|"domains"\|null,"error_tracking":{"dsn","saved"}\|null,"terms_url":"..."\|null,"privacy_url":"..."\|null}`: the optional sign-in methods this install offers, the Turnstile key when the captcha is on, the sign-up mode in force (never its domains), so the sign-up page can say when it is closed, and the Sentry DSN in force (null while error tracking is off; a DSN is public by design, it only lets a client send reports) so the web server and the browser report to the same place, and the addresses of the operator's own Terms of Service and Privacy Policy (null while none is set: the hosted pages apply) |
| GET | `/auth/google/start?next=/path&mode=login` | Redirects to Google (`404` when Google is not configured). `next` must be a path on the web app, else `/app`. `mode=login` never creates an account: a new Google account lands on `WEB_URL/signup?error=no_account` |
| GET | `/auth/google/callback` | Google's redirect back: sets the session cookie and redirects to `WEB_URL` + `next`, or `WEB_URL/welcome` for a new account, or `WEB_URL/login?error=google_failed` (or `registration_disabled` with `mode=login`), or `WEB_URL/signup?waitlisted=1` when sign-up is refused and the email joined the waitlist |
| GET | `/review-login/{token}` | App Review sign-in, only while `REVIEW_LOGIN_TOKEN` is set (else `404`, as for a wrong token): signs the browser in to the demo user `review@socialreins.com` and redirects (`303`) to `WEB_URL/app`. See [App Review login](#app-review-login) |
| POST | `/auth/passkeys/register/start` | Needs a sign-in from the last 10 minutes: `{"challenge_id","options"}` for `navigator.credentials.create` |
| POST | `/auth/passkeys/register/finish` | `{"challenge_id","credential","name"}`: stores the passkey, `201` |
| POST | `/auth/passkeys/login/start` | `{"challenge_id","options"}` for `navigator.credentials.get` (discoverable, no email) |
| POST | `/auth/passkeys/login/finish` | `{"challenge_id","credential"}`: sets the session cookie, returns the user |
| GET | `/auth/passkeys` | The signed-in user's passkeys |
| DELETE | `/auth/passkeys/{id}` | Deletes one of the signed-in user's passkeys, `204`, else `404` |
| POST | `/v1/account/export` | Your data as one JSON file (`socialreins-export-<date>.json`), streamed one page of 200 rows at a time. Session cookie only (an API token is `401`) from the web app's origin. An owner or admin gets each team's data (settings, billing summary, ledger, token names, sets, accounts without tokens, posts and targets, lists, automations, contacts, inbox text, broadcasts, newsletters, media library, saved replies, feeds, queues); a member gets the team's name and their own posts. Never tokens, passwords, passkey secrets, `ENCRYPTION_KEY` material, Stripe ids or other members. One a hour for each user (`429 rate_limited`); our own failure gives the slot back (a reader that leaves does not). The file ends with `"complete": true`; a file without it was cut short. |
| DELETE | `/v1/account` | Deletes the signed-in user (`{"email"}`, their own, typed; `422 email_mismatch`), from a sign-in of the last 10 minutes (`403 reauth_required`). A team only they belong to is deleted with them, its Stripe subscription cancelled first inside the transaction (`502 stripe_failed`: nothing is deleted; Stripe saying the subscription is already gone is fine). A team they alone own but others belong to is `409 {"error":"owns_shared_team","teams":[names]}`: hand it over or delete it first. Sessions, passkeys, memberships and the API tokens they made go; so do their waitlist, sign-in link, invitation and newsletter-subscriber rows by email; the trial record is kept as a hash. One `account_deletions` row of counts, a mail to the address, the session cookie cleared, `204`. Posts already on a network stay. The App Review demo user is `403 review_account` |
| POST, GET | `/v1/teams` | Create a team (`{"name","slug"}`, `slug` optional: see "Team slugs"; with its default set, named "All sets"; caller owns it and switches to it), or list mine |
| PUT | `/v1/current-team` | `{"team_id"}`: switch to one of my teams |
| GET, PATCH, DELETE | `/v1/team` | The current team (`{"id","name","code","slug","public_pages","newsletter","newsletter_sender","require_approval","likes_answer","nav_counts","comment_digest","utm","short_links","role"}`), or the one the request names; rename it, or switch its public pages, their newsletter sign-up, post approvals or likes answering comments (`{"name","public_pages","newsletter","newsletter_sender","require_approval","likes_answer"}`, any of them; owner, admin; see "Team slugs", "Approvals" and "Comments"). `likes_answer` (off by default) makes a like or reaction by someone else on a reply the team sent answer the comment it answers, as a reply written on the network does: the comment leaves Unanswered, its AI draft goes and no automation answers it. A like on the post itself, a like by the team's own account, and a like on a reply the inbox did not keep change nothing. `newsletter_sender` is who the team's newsletters are from, `{"name": 1 to 80 characters on one line without `@`, `<`, `>`, `:` or `/`, "address": the postal address the law wants under every newsletter, 10 to 300 characters, line breaks allowed, "logo": optional, the team's logo above every newsletter in place of the name, a public `https` image link of at most 2000 characters with a host and no user name or password; `null`, `""` or leaving it out means no logo}` or `null` to clear it (`422 {"error":"invalid_sender","field"}`, `field` being `name`, `address` or `logo`). The whole object is replaced, so send `logo` with every change that should keep it; the reply shows it as stored (`"logo": null` without one). The logo is never fetched here, only put in the mail as an image; no newsletter is tested or sent without it, and changing it clears `tested_at` of the team's drafts; delete it (owner, sign-in from the last 10 minutes; the body names it, `{"team"}`: its code, slug or id, else `409 wrong_team`) `nav_counts` (on by default) is whether the web app's sidebar shows the number of waiting comments on its Comments entry; every member reads it, an owner or admin switches it off. `comment_digest` is how often owners and admins are mailed the comments and mentions still waiting: `"weekly"` (the default for every team; looks back 7 days, at most one a week), `"daily"` (looks back 24 hours) or `"off"`; any other value is `422 {"error":"invalid_comment_digest"}`; owner, admin. |
| PATCH | `/v1/team` (`utm`), `utm` of `POST /v1/posts`, `POST /v1/post-groups` and `PUT /v1/posts/{id}` | UTM tags on a post's links, off by default. A team's template is `{"on", "source", "medium", "campaign"}` (owner, admin; `null` clears it; every member reads it in `GET /v1/team`), saved in lower case with dashes; a post may carry its own `utm` whose fields win (`"on": false` turns the team's off for that post; on a group, an override per platform wins over the group's). When a post publishes, each `http(s)` link in its text, thread parts and first comment gets `utm_source` (the network's name unless set, so each network tags its own), `utm_medium` (`social`) and `utm_campaign` (the template's, else the name of the post's list, else none), once. Left as written: a link with any `utm_` parameter, a shortener's link (bit.ly, t.co, tinyurl.com, ow.ly, buff.ly, lnkd.in and a few more), anything that is not an http or https link, mentions, and a link that ends in its own `)`. A query is kept and the fragment stays last. The stored text is never changed, so a retry tags again. **A post keeps the setting it was made with:** when it is created or edited, brain saves the post's own `utm` with its team's fields filled in and `on` settled (`GET` shows it), so a team that later turns tags on, off or renames its campaign changes only posts made after that, never one already scheduled or approved; an edit that sends no `utm` keeps the post's. A link ends at the sentence marks `।` `॥` `。` `、` `，` `！` `？` `；` `：` `）` `」` `』` `】`, so tags never land after one. Each network's own counting applies (X counts a link as 23 either way); text the tags would push over the network's limit goes out without them. A value no tag can carry (`"!!!"`) is `422 {"error":"invalid_utm","field"}`. Pinterest's `link` setting and media URLs are not tagged |
| PATCH | `/v1/team` (`short_links`), `short_links` of `POST /v1/posts`, `POST /v1/post-groups` and `PUT /v1/posts/{id}` | Short links with click counts, off by default. The team's switch is `{"short_links": true\|false}` (owner, admin; every member reads it in `GET /v1/team`); a post may say its own `short_links` (on a group, an override per platform wins over the group's). **A post keeps the setting it was made with:** a new post without the field takes the team's, an edit without it keeps the post's, and a post from before the setting stays off, so turning the switch on never changes a post already scheduled; `GET` shows it as `short_links`. When such a post publishes, after any UTM tags, each `http(s)` link in its text, thread parts and first comment is replaced by `{SHORT_LINK_BASE}/l/<code>`: 7 random characters from letters and digits without look-alikes (no `0`, `O`, `o`, `1`, `I`, `i`, `l`), always with one capital letter so a code is never a link in bio handle. One code per post and link (a post is one network's, so clicks are per network), kept: a retry, a second account of the network and the first comment send the same code. Left as written: a link that is already under `{SHORT_LINK_BASE}/l/`, a shortener's link (the UTM list), anything that is not an http or https link, a link that ends in its own `)`, and a link over 2048 bytes. The stored text is never changed. Lengths: text over the network's limit as written that fits with short links is accepted and goes out with them; text that fits as written but not with short links (a short link can be longer than the link) goes out as written; text over the limit either way is `422 too_long` with the numbers of the text as written. A post with the setting off, or without it, publishes byte for byte what it did before short links existed. |
| GET | `/v1/public/short-links/{code}` | Public, no sign-in: where a short link goes, for the web app's `/l/<code>` redirect, and the click counted in the same call. `200 {"url"}` (redirect the visitor there with a `302`), `404 {"error":"not_found"}` for a code that never existed (or text that is no code), `410 {"error":"gone"}` for a link an admin switched off or whose post or team was deleted (the bare code is kept in `short_link_tombstones`, nothing else). A team without a live plan keeps its links working. A click is one more in `short_link_clicks` for the link and the UTC day, and only when the call carries the visitor's own `User-Agent` in the header `X-Visitor-User-Agent` and it is a browser's: a call without the header, an empty one, and a crawler or link-preview fetcher are answered without a count. The list is the one link in bio uses (`socialreins_core::bio::is_visit`): an agent holding `bot`, `crawl`, `spider`, `slurp`, `preview`, `unfurl`, `fetch`, `scan`, `monitor`, `facebookexternalhit`, `whatsapp`, `telegram`, `slack`, `discord`, `skype`, `embedly`, `curl`, `wget`, `python-requests`, `go-http-client`, `okhttp`, `headless` or `lighthouse`, in any case. So the web app sends the header for a visitor's `GET` and leaves it out for a `HEAD` or a prefetch. Nothing about the visitor is stored: no address, agent, cookie or id. `Cache-Control: no-store`. `429` past 120 a minute for an address; calls with the web server's `X-Web-Key` are not limited |
| GET | `/v1/posts/{id}/short-links` | A post's short links (any member, a token within its set): `{"links":[{"code","short_url","url","clicks","disabled","created_at"}]}` in the order they were made, `clicks` all days together. Made when the post publishes, so empty before. A post also carries `clicks` (the sum, `null` for a post with no short link) in every read |
| GET | `/v1/admin/short-links/{code}` | An admin, session only: where a short link goes, whose it is and what is switched off, the same body as the `PUT` below. Counts no click. `404 not_found` |
| PUT | `/v1/admin/short-links/{code}` | `{"disabled": true\|false}` (an admin, session only): switches one short link off for a phishing report, or back on. While off the public route answers `410` and counts nothing, and the team cannot undo it. `200 {"code","url","disabled","team","team_id","team_disabled","platform","clicks"}` (`team` is its slug, else its code); `404 not_found` |
| PUT | `/v1/admin/teams/{id}/short-links` | `{"disabled": true\|false}` (an admin, session only): switches all short links of a team off, or back on, the ones it makes meanwhile included. Same `410` for visitors; a link that was switched off by itself stays off afterwards. `204`; `404 not_found` |
| PATCH | `/v1/team/slug` | `{"slug", "team"}` (`slug`: `null` goes back to the code; `team`: the code, slug or id of the team meant, else `409 wrong_team`; both required): set or clear the team's slug. Owner only, with a sign-in from the last 10 minutes; see "Team slugs" |
| GET | `/v1/slugs/check?slug=&for_team=` | `{"slug","available","reason"}`: whether a slug can be taken now, for a live check; `for_team` (a team of mine, by code or slug) makes its own slugs read right |
| GET | `/v1/public/team-slugs/{slug}` | Public. `{"address"}`: where the links of a slug a team gave up lead now (its current slug, else its code); `404` otherwise. The web app uses it to redirect |
| GET, POST | `/v1/labels` | The team's post labels by name, `[{"id","name","color"}]` (any member or token, a set token too), and make one with `{"name","color"?}` (owner, admin, whole-team token; `201`): `name` 1 to 30 characters, unique ignoring case (`409 label_name_taken`), `color` one of `gray` (the default), `red`, `orange`, `yellow`, `green`, `teal`, `blue`, `purple`; `422 {"error":"invalid_label","field"}`, `422 too_many_labels` over 100 |
| PUT, DELETE | `/v1/labels/{id}` | Rename or recolour a label (same body and errors; leaving `color` out keeps the current one), or delete it (`204`); owner, admin, whole-team token. Posts that carry it show the change or lose it, and none is written to |
| PUT | `/v1/posts/{id}/labels` | `{"label_ids":[..]}` replaces a post's labels (up to 10 of the team's, each once; `[]` clears; `422 invalid_labels` for another team's label, an unknown one or a repeat). Not an edit of the post: its text, time, status and approval stay, so it works on a scheduled or published post and for a member under approvals. `label_ids` also goes in `POST /v1/posts`, `POST /v1/post-groups` and `PUT /v1/posts/{id}` (absent keeps a post's labels); every post has `labels: [{"id","name","color"}]`, and `label_id` filters `GET /v1/posts` and `GET /v1/analytics`. A label never changes how a post publishes |
| GET | `/v1/bio?social_set_id=` | The set's link in bio page (`social_set_id` defaults to the team's default set), or `null`. Every member reads: `{"social_set_id","handle","title","bio","avatar_url","enabled","taken_down","latest_posts","links":[{"id","label","url","image_url","enabled","clicks"}]}` in the order shown, `clicks` counted since the button was made; `taken_down` is true while an admin of the server has the page down |
| PUT | `/v1/bio` | Owners and admins (`403` otherwise). Makes or replaces the set's page with its whole button list: `{"social_set_id"?,"handle","title","bio","avatar_url"?,"enabled","latest_posts"?,"links":[{"id"?,"label","url","image_url"?,"enabled"}]}`, at most 30 buttons, the array's order is the order shown. `latest_posts` lists the set's latest published posts under the buttons (off on a new page; absent keeps what is saved). A button that sends its `id` keeps its click count (a reorder or an edit never resets it); one left out is deleted with its count. The handle follows the team slug rules (3 to 32 of `a-z`, `0-9`, `-`, not reserved, nothing with `socialreins`, no blocked word). Every URL (buttons, `image_url`, `avatar_url`) must be `https` to a public host: letters, digits, hyphens and dots only (a name outside ASCII goes as `xn--`), a dot in it, a last label of letters, so no `localhost`, IP address, `\\` or `%2e` tricks, internal suffix or `user:pass@`. `200` with the page, `404` for a set that is not the team's, `409 handle_taken` (another page has it, or another team gave it up in the last 400 days, the window of a team slug; a page that has been off for 90 days loses its handle to a claim), `422 invalid_handle` (`reason`: `reserved`, `length`, `characters`, `blocked`) or `422 invalid_bio` (`field`: `title`, `bio`, `avatar_url`, `links`, `links.N.label\|url\|image_url\|id`) |
| DELETE | `/v1/bio?social_set_id=` | Owners and admins. Deletes the page and its click counts, `204`. The handle stays the team's for 400 days (`bio_handle_history`, written by triggers on delete, rename, set or team purge), so a link already shared never opens another team's page; a rename leads on (see the public read). `409 taken_down` while an admin has the page down |
| GET | `/v1/public/bio/{handle}` | Public, no sign-in: `{"handle","title","bio","avatar_url","links":[{"id","label","url","image_url"}],"posts":[{"platform","url","text","image_url","published_at"}]}` with only the buttons that are on and no count; `posts` is empty unless the page's `latest_posts` is on, else the set's 6 latest published posts, newest first: `text` is the first line, at most 140 characters, a post sent to several networks is there once, and Telegram, a TikTok or YouTube post that is not public and a post its network keeps more private than asked are left out; a page links each button to the redirect below, never straight to `url`, so the visit is counted. `404` while the page is off, unknown, or its set is deleted; for a handle renamed in the last 400 days the `404` body is `{"error":"not_found","moved_to":"<handle>"}` with the live page at the end of the renames, which the web app turns into a redirect. `Cache-Control: public, max-age=60`; 120 requests a minute per IP (shared with the other public pages), except a request with the web server's `X-Web-Key` (`WEB_SERVER_KEY`), which every visitor's read through the web app is and which is not counted |
| GET | `/v1/public/bio/{handle}/go/{link}` | Public. Adds 1 to the button's counter and answers `302` to its URL (only a `GET` with a browser's `User-Agent` counts: a `HEAD`, a crawler, a chat app's link preview, curl and an empty agent are sent on uncounted), with `Cache-Control: no-store` and `X-Robots-Tag: noindex`; the count is one counter per button, with no IP, agent or visitor stored. `404` for an off button, a button of another page or an unknown handle, `429` past 60 a minute per IP (a refused click is not counted) |
| POST | `/v1/public/bio/{handle}/report` | Public. Reports a live link in bio page: `{"reason":"phishing\|spam\|illegal\|other","message"?,"email"?,"turnstile_token"?}`, `202`. Stored for the admins and mailed to `CONTACT_TO`, with the limits of the page report; one email reports one page once. `404` unless the page is live |
| PUT | `/v1/admin/bio/{handle}/takedown` | Admins. `{"taken_down":true}` takes the page down (the page and its buttons answer `404`, and the team cannot undo it), `false` gives it back. `204`, or `404` for an unknown handle |
| GET | `/v1/team/members` | The current team's members |
| PATCH, DELETE | `/v1/team/members/{user_id}` | `{"role"}`: change a role (owner, admin); remove a member, or leave. Open review links the member made are revoked when they are removed or leave (deleting their account revokes them too); links made by other members stay open |
| POST, GET | `/v1/team/invitations` | `{"email","role"}`: invite as `admin` or `member` (owner, admin); list pending |
| DELETE | `/v1/team/invitations/{id}` | Withdraw an invitation (owner, admin) |
| GET, PUT, DELETE | `/v1/team/webhook` | The team's outbound webhook (owner, admin): read it (no secret, `404` when none); `{"url"}` sets it (sign-in from the last 10 minutes), `201` with the `secret` once when new, `200` when changing the URL; delete it, `204` |
| GET | `/v1/team/billing` | Any member. The team's plan (`null` when none), what it allows (`limits`, `null` is unlimited) and what it uses. `enabled: false` on a self-hosted install, where nothing is capped (`BILLING_ENABLED`). With billing on and no live plan, nothing is allowed. Read-only. Where the limits bite, the answer is `402 {"error":"plan_limit","limit":"accounts"|"members"|"automation"|"inboxes"}`: connecting a new account (an OAuth connect that would pass it redirects with `connect_error=plan_limit`), inviting or accepting a member (open invitations hold a seat), creating or sending automations, broadcasts and newsletters, or enabling an automation (`automation`), and creating an inbox past the plan's `inboxes` (Scheduler 1, Scheduler and Automation 10, Agency 50; "All" never counts, a downgrade keeps the inboxes made). `usage.inboxes` counts them. `limits.learn_daily` says the plan may run the AI reply learning run daily, and `usage.learning_runs` and `usage.learning_run_calls` count this month's runs and the AI calls they were charged. Every plan reads and replies in the inbox. A team without a live plan (`trialing`, `active`, or `past_due` while the payment is retried) publishes nothing: due posts stay scheduled with the reason and go out once the team pays, and publishing now or retrying answers `402` with `limit: "plan"`. Existing automations keep running. Contacts: past the plan's `contacts` (Automation 2,500) a new person is not made a contact (their message still arrives, the contacts there keep updating); `usage.contacts` counts them. `trial_available` says whether checkout starts with the 7-day trial: once for each person, not for each team. `offers` lists the plans checkout can sell now (`scheduler`, `automation`, and `agency` once `STRIPE_PRICE_AGENCY` and `STRIPE_PRICE_AGENCY_YEARLY` are set). |
| GET | `/v1/team/credits` | Any member. The team's prepaid credits: `x` (posts to X) and `ai` (AI calls on our key). |
| POST | `/v1/team/billing/checkout` | Owner, sign-in from the last 10 minutes. `{"plan":"scheduler"\|"automation","interval":"year"\|"month"}` (`interval` defaults to `year`): `{"url"}`, a Stripe Checkout page for a subscription (the team's first has a 7-day trial; `client_reference_id` and the subscription metadata carry the team id). `409 already_subscribed` while a plan is live, `422 invalid_plan`, `503 billing_unavailable` (billing off or Stripe unset), `502 stripe_failed` |
| POST | `/v1/team/billing/portal` | Owner, same checks. `{"url"}`, the Stripe customer portal (card, invoices, switch plan, cancel) under brain's own configuration, found by its `metadata.socialreins` tag (the sorted plan prices) or made when none exists: a switch to a dearer price or a longer interval is prorated and invoiced at once, a switch to a cheaper price or a shorter interval and a cancellation wait for the period end. If the configuration cannot be made the account's default portal opens. `409 no_customer` before a subscription |
| POST | `/v1/team/billing/credits` | Owner, same checks. `{"pack":"x100"\|"x500"}` (100 or 500 X posts, never expire): `{"url"}`, a one-time Stripe Checkout. The credits are granted by the webhook once paid. `422 invalid_pack`, `503 billing_unavailable` also when `STRIPE_PRICE_X100`/`X500` are unset |
| POST | `/webhooks/self-check` | Answers only the server's own diagnostics call: the `x-self-check` header must be a fresh value (120 seconds either way) sealed with `ENCRYPTION_KEY`, else `403 forbidden`; the answer echoes its nonce. Holds no data and does nothing else |
| POST | `/webhooks/stripe` | Stripe's events, signed (`Stripe-Signature`, 5 minute tolerance, `404` while `STRIPE_WEBHOOK_SECRET` is unset). `customer.subscription.created`, `.updated`, `.deleted` set the team's plan; `checkout.session.completed` and `.async_payment_succeeded` of a paid credit pack grant its credits once (the session id is the ledger key); `charge.refunded` and `charge.dispute.created` take the pack's credits back once, the refunded share for a refund and the whole pack for a dispute, never below a zero balance, and are logged as errors for a person. The owners are mailed on `customer.subscription.trial_will_end`, the first `invoice.payment_failed` of an invoice and when a live plan ends. Each event id is taken once, and an event older than the last one applied is dropped. Register `{BRAIN_URL}/webhooks/stripe` in Stripe with those nine events |
| GET, PUT, DELETE | `/v1/team/ai-key` | The team's own AI provider key (BYOK; owner, admin). `{"provider","key"}` sets it (`anthropic` key `sk-ant-…` or `openai` key `sk-…`; `422 invalid_key` on a wrong shape; sign-in from the last 10 minutes); read answers the provider and the last 4 characters only, `null` when none; delete it, `204`. Sealed at rest. AI steps in automations use it before any credit is spent. |
| GET, PUT | `/v1/team/ai/reply-setup` | The team's own instructions and rules for AI replies (read: any member, write: owner, admin). `{"instructions","rules":[{"id","text","checked","check"}],"none"}` saves the whole level: up to 2000 characters of instructions, up to 30 rules of up to 200 characters. A rule whose words name a check ("No em dashes", "Max 2 sentences", "No emoji", "No hashtags", "Max 200 characters", "Never say X") is answered with it and `recognised: true`, and is checked on every suggestion. Saving finishes the team's setup; nothing to save needs `none: true` (`422 confirm_none`). Until a team has saved it, `POST /v1/inbox-items/{id}/suggestions` answers `409 {"error":"setup_needed","level","set_id"}`. |
| GET | `/v1/team/ai/reply-setup/preview` | The team's part of the suggestion prompt exactly as it is sent (`prompt`, `guidance`) and where each line comes from (`lines`), for the team or with one set on top (`?set=<id>`). No model call, no charge. Any member. |
| GET | `/v1/team/ai/learning` | What the app learned for AI replies at the team's level (any member): `lines` (`{id, text, pinned, edited, verdict, in_prompt, left_out, rule, run_id, created_at, updated_at}`, up to 12 of up to 200 characters), `last_run`, `last_change`, `history` (the last 10 runs with `evidence` counts, `changes` `{added, removed, reworded}`, `cost`, `charged`), `running`, `schedule` (`{schedule, allowed, next_run_at, update_now_at, cost}`) and `sets` (each set with a level of its own). Learned lines are the weakest part of the suggestion prompt; one that goes against a checked rule is not sent (`left_out: "rule"`). |
| PATCH, DELETE | `/v1/team/ai/learning/lines/{id}` | Owner, admin; a line of the team's or of one of its sets. PATCH `{"text","pinned","verdict":"right"\|"wrong"\|"none"}` (any of them): an edited or pinned line is kept by every run, `wrong` takes it out of the prompt at once and the next run removes it for good. DELETE removes it and no run proposes it again. Both answer the level as the GET does. `422 invalid_line`, `invalid_verdict`, `nothing_to_change`. |
| POST | `/v1/team/ai/learning/lines/{id}/rule` | Owner, admin. Makes the line a rule of its level (checked when its words name a check) and removes the line: `{"rules","learning"}`. `422 too_many_rules`. |
| PUT | `/v1/team/ai/learning/schedule` | Owner, admin. `{"schedule":"off"\|"weekly"\|"daily"}`: when the learning run rereads the team's own replies. Answers `{schedule, allowed, next_run_at, update_now_at, cost}`; `cost` says what a run is charged (one AI call a level, at most 10 a run, like a suggestion; nothing on the team's own key) and a monthly estimate. With billing on, Weekly needs a plan and Daily the top plan (`402 plan_limit`, `learn_schedule`). `422 invalid_schedule`. |
| POST | `/v1/team/ai/learning/run` | Owner, admin. "Update now": starts a run at once, `202` with the level (`running: true`); read `GET /v1/team/ai/learning` until `running` is false. Once in 10 minutes a team (`429 rate_limited`, `Retry-After`), `409 running`, `409 setup_needed`, `422 learn_off`, `422 ai_off`. A run with nothing to pay with is recorded as `skipped_no_credits` and `GET /v1/team/ai` says so (`learning.notice`). |
| POST | `/v1/ai/compose` | AI writing help for the composer (session, any member): `{"task":"ideas"\|"rewrite"\|"hashtags","text","platforms":[{"platform","limit"}]}` answers `{"suggestions":[{"platform","text"}],"dropped","provider","model"}`: 3 captions within the smallest limit, one rewrite per network within its limit (a limit over 5000 counts as 5000), or up to 10 hashtags. Nothing is saved or posted. Same key and payment as AI steps (the team key, else ours under `AI_DAILY_CAP` or the plan's allowance and credits); 10 calls a person in 10 minutes (`429 rate_limited`); a rewrite over its limit or with a link the draft lacks is left out and named in `dropped`; `422 no_ai_key`, `ai_daily_cap`, `no_ai_credits`; `502 ai_failed` (given back only when the model call itself failed). |
| POST | `/v1/team/webhook/test` | Sends a signed `ping` now: `{"status"}` from the receiver, or `{"error"}` (`blocked_address`, `timeout`, `unreachable`) |
| GET, POST | `/v1/team/chat-channels` | The team's Slack, Discord and Telegram alert channels (owner, admin). `GET` lists them: `id`, `kind`, `name`, `host`, `last4` (the last 4 characters of the URL, of the bot's token on Telegram), `events`, `snippets`, `needs_reconnect`; the incoming webhook URL is sealed and never answered. `POST {"kind": "slack", "discord" or "telegram", "name", "url", "events", "snippets"}` connects one (sign-in from the last 10 minutes, `403 reauth_required` otherwise): the URL must be `https://hooks.slack.com/services/...` or `https://discord.com/api/webhooks/...`, or on Telegram `https://api.telegram.org/bot<token>/sendMessage?chat_id=<chat>` (a bot the team made with @BotFather and added to the chat; the chat is a number or a public `@name`), at a public address (`422 invalid_url`), a "SocialReins connected" message is sent first and the channel is saved only when the platform takes it (`422 channel_unreachable`); 5 a team (`409 limit`). `events`: `post_failed`, `post_published` (one message per target), `account_reconnect` (a connection that ended, was refused or ends within 7 days), `approval_requested`, `approval_decided`, `review_answered` (a client approved a review link's post or asked for changes), `inbox_digest` (one message with the count of unanswered comments and mentions each time the team's digest is sent: weekly by default, see `comment_digest`). A message is a title, a line or two and a link to the page; it never holds a token, and carries the first lines of waiting comments, a decision note or a client's review comment only when `snippets` is true. Messages are sent by the webhook round, the oldest waiting one of each channel a minute, with the same retries as webhooks (1 and 5 minutes, 30 minutes, 2, 6, 12 and 24 hours); a `429` waits for its `Retry-After` and spends no try; a `404` or `410` from the platform (on Telegram also `401` and `403`: a token taken back, a bot that was removed) marks the channel `needs_reconnect`, drops its waiting messages and queues nothing more for it. The platform's error text of a failed post is in a message only on a channel with `snippets`; an approval round that follows a decision posts again |
| PATCH, DELETE | `/v1/team/chat-channels/{id}` | Change `name`, `events` or `snippets`; remove a channel and its pending messages (`204`) |
| POST | `/v1/team/chat-channels/{id}/test` | Sends the "SocialReins connected" message again: `{"status"}` from the platform, or `{"error"}` (`blocked_address`, `timeout`, `unreachable`); a `404` or `410` (on Telegram also `401` and `403`) marks the channel `needs_reconnect`, a `2xx` clears it |
| GET, POST | `/v1/invitations/{token}` | Public preview of an invitation; accept it as the signed-in invited email |
| GET | `/v1/connections` | The current team's connected accounts with their `set_ids`; never tokens |
| GET | `/v1/connections/providers` | Each provider with `configured`: Bluesky, Mastodon and Telegram always, the others once their app id and secret are set |
| POST | `/v1/connections/bluesky` | `{"handle","app_password"}` (owner, admin): checks it on the account's PDS, stores it encrypted, joins the default set; `201`, or `200` when it replaces the password of an account the team already has |
| GET | `/connections/threads/redirect` | A page navigation from web (session cookie; owner, admin of the current team): sends the browser to Threads to connect a profile. Lands back on `{WEB_URL}/app/connections` |
| GET | `/connect/threads/callback` | Where Threads sends the browser back (register `{BRAIN_URL}/connect/threads/callback` in the Threads app); lands on `{WEB_URL}/app/connections?connected=threads` or `?connect_error=<code>&provider=threads` (`threads_not_eligible`: Threads lets only public profiles of people 18 or older use apps, from 2027-03-22) |
| GET | `/connections/linkedin/redirect` | Like the Threads one: sends the browser to LinkedIn (scopes `openid profile email w_member_social`) to connect a member's profile |
| GET | `/connect/linkedin/callback` | Where LinkedIn sends the browser back (register `{BRAIN_URL}/connect/linkedin/callback` in the LinkedIn app); lands on `{WEB_URL}/app/connections?connected=linkedin` or `?connect_error=<code>&provider=linkedin` |
| GET | `/connections/linkedin-pages/redirect` | The same through the second LinkedIn app, the one approved for the Community Management API (scopes `rw_organization_admin r_organization_social_feed w_organization_social_feed w_organization_social`), to connect Company Pages; `not_configured` until that app is saved and its approval ticked |
| GET | `/connect/linkedin-pages/callback` | Where LinkedIn sends the browser back (register `{BRAIN_URL}/connect/linkedin-pages/callback` in the Pages app); adds every Page the member administers as a `linkedin` account and lands on `?connected=linkedin-pages` or `?connect_error=<code>&provider=linkedin-pages` (`linkedin_no_pages` when they administer none) |
| GET | `/connections/youtube/redirect` | Like the Threads one: sends the browser to Google (scopes `youtube.upload`, `youtube.readonly`, `youtube.force-ssl`; `access_type=offline`, `prompt=consent`, `include_granted_scopes=false`) to connect a YouTube channel |
| GET | `/connect/youtube/callback` | Where Google sends the browser back (register `{BRAIN_URL}/connect/youtube/callback` in the Google OAuth client, besides the sign-in one); lands on `{WEB_URL}/app/connections?connected=youtube` or `?connect_error=<code>&provider=youtube` |
| GET | `/connections/x/redirect` | Like the Threads one, with PKCE: sends the browser to `x.com/i/oauth2/authorize` (scopes `tweet.read tweet.write users.read offline.access media`, `code_challenge_method=S256`; with `?inbox=1` also `dm.read dm.write like.write tweet.moderate.write` for the inbox, which a person may untick without losing publishing) to connect an X account |
| GET | `/connect/x/callback` | Where X sends the browser back (register `{BRAIN_URL}/connect/x/callback` in the X app); lands on `{WEB_URL}/app/connections?connected=x` or `?connect_error=<code>&provider=x` |
| GET | `/v1/connections/{id}/tiktok` | What a connected TikTok account may post now (any member; a set token only for its set's account): `{"nickname","username","privacy_level_options","comment_disabled","duet_disabled","stitch_disabled","max_video_post_duration_sec","can_post","reason"}`, read live from TikTok's creator info. `can_post` false (a daily limit, a ban, the app's user cap, no level offered) comes with `reason`, still `200`. `409 reconnect_required` for a dead token, `502 tiktok_failed` when TikTok cannot be reached |
| GET | `/connections/tiktok/redirect` | Like the Threads one: sends the browser to TikTok (scopes `user.info.basic,video.upload,video.publish`) to connect an account. It always shows TikTok's permission screen, reconnecting included (`disable_auto_auth=1`), so the person sees and grants each scope |
| GET | `/connect/tiktok/callback` | Where TikTok sends the browser back (register `{BRAIN_URL}/connect/tiktok/callback` in the TikTok app); lands on `{WEB_URL}/app/connections?connected=tiktok` or `?connect_error=<code>&provider=tiktok` |
| GET | `/v1/connections/{id}/pinterest/boards` | The boards of a connected Pinterest account (up to 1000; secret boards are not listed) and its default board, read live: `{"boards":[{"id","name","privacy"}],"default_board_id"}` (any member; a set token only for its set's account). `409 reconnect_required` for a dead token, `502 pinterest_failed` when Pinterest cannot be reached |
| PUT | `/v1/connections/{id}/pinterest` | Sets the account's default board, the one a pin goes to when its post names none: `{"default_board_id": "..." \| null}` answers `{"default_board_id","default_board_name"}`. The board must be one of the account's (`422 invalid_board`). Owners and admins, web origin only |
| GET | `/connections/pinterest/redirect` | Like the Threads one: sends the browser to Pinterest (scopes `boards:read,boards:write,pins:read,pins:write,user_accounts:read`) to connect an account |
| GET | `/connect/pinterest/callback` | Where Pinterest sends the browser back (register `{BRAIN_URL}/connect/pinterest/callback` in the Pinterest app); lands on `{WEB_URL}/app/connections?connected=pinterest` or `?connect_error=<code>&provider=pinterest` |
| GET | `/connections/mastodon/redirect?host=<server>` | Connects a Mastodon account on any server (owners, admins): checks the server (see Mastodon below), registers SocialReins there once, then sends the browser to the server's consent page (scopes `profile write:statuses write:media read:statuses`, PKCE). A start that cannot go on lands on `{WEB_URL}/app/connections?connect_error=<code>&provider=mastodon`: `invalid_host`, `not_mastodon`, `mastodon_unreachable`, `mastodon_failed` or `rate_limited` |
| GET | `/connect/mastodon/callback/{server}` | Where the Mastodon server sends the browser back (registered by brain on each server as `{BRAIN_URL}/connect/mastodon/callback/{server}`); lands on `?connected=mastodon` or `?connect_error=<code>&provider=mastodon` (`mastodon_failed`, `missing_scopes` besides the Threads codes) |
| POST | `/v1/connections/telegram` | `{"bot_token","chat"}` (owner, admin): connects a Telegram channel or group through the team's own bot. `chat` is the `@username` (or a `t.me/username` link) or the numeric chat id. Telegram is asked whether the token is a bot's, whether the bot sees the chat and whether it may post there; nothing is sent to the chat. The token is stored encrypted and never returned; `201`, or `200` when it replaces the token of a chat the team already has. `422` `invalid_token`, `invalid_chat`, `chat_not_found`, `chat_not_supported`, `bot_cannot_post`; `429 rate_limited`; `502` `telegram_unreachable`, `telegram_failed`. Needs no setup: `telegram` is always `configured` in the providers list |
| GET | `/connections/meta/redirect` | Like the Threads one: sends the browser to Facebook Login for Pages and their linked Instagram accounts |
| GET, POST | `/webhooks/meta` | Meta's webhook (register `{BRAIN_URL}/webhooks/meta` in the Meta app). `GET` is the subscribe handshake: `hub.mode=subscribe` and a `hub.verify_token` equal to `META_WEBHOOK_VERIFY_TOKEN` get `hub.challenge` back as plain text, else `403`; `404` while the variable is unset. `POST` needs `X-Hub-Signature-256` (HMAC-SHA256 of the raw body under `META_APP_SECRET`, `403` otherwise, `404` without the secret), takes at most 4 MiB (over 256 KiB, 4 deliveries at once; `429` for one that finds no place within 10 seconds), and answers `200` once the items are stored |
| GET, POST | `/webhooks/threads` | Threads' webhook (register `{BRAIN_URL}/webhooks/threads` in the Threads app, subscribe `replies` and `mentions`). Threads delivers only to an approved app, so brain polls anyway; a delivery just makes the accounts it names due for a read at the next tick (one early read per account in 30 seconds) and stores nothing. `GET` is the subscribe handshake as Meta's, with `THREADS_WEBHOOK_VERIFY_TOKEN`; `404` while the variable is unset. A `POST` needs `X-Hub-Signature-256`, the HMAC-SHA256 of the raw body under `THREADS_APP_SECRET` (`403` otherwise) |
| GET | `/connect/meta/callback` | Where Meta sends the browser back (register `{BRAIN_URL}/connect/meta/callback` in the Meta app); lands on `{WEB_URL}/app/connections?pick=meta` when there is something to pick, `?connected=meta` when not, or `?connect_error=<code>&provider=meta` |
| GET, POST, DELETE | `/v1/connections/meta/pick` | The caller's pending Meta pick (owner, admin): the Pages and Instagram accounts not connected yet (`{"facebook":[{"id","name","picture_url"}],"instagram":[...]}`, never tokens, `404` when none or over 15 minutes old); `{"facebook":[ids],"instagram":[ids]}` connects them (`201` with the accounts; `422 nothing_picked`, `invalid_pick`); drop it, `204` |
| GET | `/media/{name}` | A stored post file at an unguessable link, for platforms that download media themselves (Threads, Facebook, Instagram); `404` once the post settles. An uploaded picture (`POST /v1/uploads`) too, where `?w=160`, `480` or `1200` gives a small JPEG copy that covers a square of that many pixels, made on first view and deleted with the upload; the file itself comes back for any other value and when it has no such copy (a GIF, an animation, transparency, CMYK, a file that is small already) |
| GET | `/pictures/{name}` | Public: brain's own small copy of a picture a network only lends out (the picture of a post that comments sit under on Facebook, Instagram and Threads, a Facebook commenter's profile photo), at an unguessable name. `post.media_url` and a Facebook comment's `author.avatar_url` in the inbox are such links once the sync made the copy. `Cache-Control: public, max-age=31536000, immutable`; `404` for any other name |
| PUT | `/v1/connections/{id}/sets` | `{"set_ids"}` (owner, admin): the sets of the current team holding the account; must include the default set |
| PUT | `/v1/connections/{id}/default` | `{"post_by_default": bool}` (owner, admin): whether the composer ticks the account for a new post; on for every new account, and `post_by_default` shows on each connection |
| PUT | `/v1/connections/{id}/plan` | `{"plan": "free"\|"paid"\|null}` (owner, admin; X accounts only): which X plan the account is on, which decides if its posts may take 25,000 characters instead of 280 and beats what X reported (`null` removes the setting). The connection shows `long_posts` (the effective answer), `plan` (the setting) and `detected_long_posts` (what X reported) |
| DELETE | `/v1/connections/{id}` | Disconnect an account (owner, admin), `204` |
| GET, POST | `/v1/social-sets` | The current team's live sets with `account_ids` and their queue's `time_zone` and `slot_count`, the default set first (`?deleted=true`: deleted ones still restorable); create one (`{"name"}`, owner, admin) |
| PATCH, DELETE | `/v1/social-sets/{id}` | Rename (`{"name"}`, the default set too); delete (sign-in from the last 10 minutes, not the default set), restorable for 30 days. Owner, admin |
| POST | `/v1/social-sets/{id}/restore` | Restore a set deleted in the last 30 days, with its accounts (owner, admin) |
| GET, PUT, DELETE | `/v1/social-sets/{id}/reply-setup` | One set's own instructions and rules for AI replies on top of the team's (read: any member, write: owner, admin): the body of the team's plus `mode` (`suggest` or `off` for this set alone, null follows the team) and `rules_off` (ids of team rules switched off for this set). Delete it and the set follows the team again, `204`. |
| GET | `/v1/social-sets/{id}/learning` | What the app learned for one set, from the replies of the set's own accounts on top of the team's lines (any member): as `GET /v1/team/ai/learning` with `level: "set"` and no `schedule`. Its lines are changed through `/v1/team/ai/learning/lines/{id}`. |
| GET, PUT | `/v1/social-sets/{id}/queue` | The set's posting queue: `{"time_zone","slots":[{"weekday","time","kind"}],"next","next_primary","next_secondary"}` (weekday 0 is Sunday, `time` is `HH:MM` in the IANA `time_zone`, `UTC` until saved; `next` is the next 10 slot times with no `scheduled` post of the set). `PUT {"time_zone","slots"}` replaces both (any member): `422 invalid_time_zone`, `invalid_slot`, `duplicate_slot`, `too_many_slots` (over 50). A slot missing on a spring-forward day is skipped, an ambiguous fall-back one is its first occurrence; a slot `kind` is `primary` (when absent) or `secondary`, and `next_primary` / `next_secondary` list the next free times of each; `queue: true` takes the earliest of either unless `queue_slot: "primary"\|"secondary"` names a kind (`422 queue_empty` when the set has none of it) |
| GET, POST | `/v1/posts` | The current team's posts (`?social_set_id=&status=&group_id=&approval=&repeat=&from=&to=&limit=&order=` on `scheduled_at`, `approval` being `pending`, `approved` or `rejected`, `repeat=true` the posts with a repeat rule; `limit` 1 to 2000 (the default) and `order` `asc` (default, soonest first, unscheduled last) or `desc` (newest first, unscheduled last), so past 2000 posts a call without `from` and `to` needs `order=desc` or a window to reach the newest; the default set's id gives every set's posts), or create one (`{"social_set_id","platform":"bluesky","account_ids":[ids],"body","media":[urls],"thread":[{"body","media"}],"first_comment","cover","tiktok","youtube","pinterest","scheduled_at","queue"}`; any member). `"queue": true` instead of `scheduled_at` schedules it at the earliest free slot of the set's queue, picked under a lock per set so two calls never share one (`422 queue_with_scheduled_at` with both, `422 queue_empty` without slots; `PUT` answers `422 queue_not_supported`). `first_comment`: see "First comment" below; `cover`: see "Video cover"; `tiktok`: see "TikTok settings"; `youtube`: see YouTube below; `pinterest`: see Pinterest below. `thread`: up to 25 follow-up posts, each a reply to the one before and checked like the post (`422 {"error","part"}` names a bad one); `?validate_only=true` checks without creating (see "Validate only"); each part is saved on its target as it goes out, a target whose part fails is `failed` naming it with the parts before it kept, and a takedown deletes the parts last first, then the root |
| GET, PUT, DELETE | `/v1/posts/{id}` | One post with its `targets` (every route with a post `{id}` takes the post's `id` or its `number` (an integer, one counter over every team, also in every post answer and the web app's addresses; a number outside the caller's team is `404`), with `url`, its page in the web app under the team's own code); replace a `draft` or `scheduled` one; delete (`204` for draft, scheduled or failed (a failed one with nothing posted anywhere), `200` after taking a published one down, `422 takedown_failed` with a `message`, `409 not_deletable` for queued) |
| GET, PUT | `/v1/posts/{id}/page` | The post's public page, one per post or per group: `{"enabled","details","code","live"}` (`code` is `null` before the first save, `live` says whether the public route serves it now). `PUT {"enabled","details"}` saves it whatever the post's status and makes the permanent 10-character `code` the first time: `422 details_too_long` over 5000 characters, `422 public_pages_off` for `enabled: true` while the team has public pages off |
| GET | `/v1/public/pages/{code}` | Public, no sign-in: `{"team","body","media","thread","details","published_at","links":[{"platform","url"}]}` from the first published post of the page, `links` from every published target. `404` unless the page is enabled, its team has public pages on and a post of it is `published`. `Cache-Control: public, max-age=60`; 120 requests a minute per IP |
| POST | `/v1/post-groups` | One post per platform of a set in one call (`{"social_set_id","platforms","account_ids","body","media","scheduled_at","queue","list_id","position","thread","first_comment","cover","tiktok","youtube","pinterest","overrides":{"<platform>":{"body","media","thread","first_comment","cover","tiktok","youtube","pinterest"}}}`; `platforms` defaults to those brain publishes to with a connected account; bodies up to 64 KiB): `201 {"group_id","posts","skipped"}`; `"queue": true` puts the whole group at one free slot of the queue; an invalid post creates nothing and its error names the `platform`, unless `"on_invalid":"skip"` (see "Validate only"). `?validate_only=true` checks without creating |
| POST | `/v1/posts/{id}/publish` | Publish a draft or scheduled post now: `202` with the post `queued`; poll it for the result. `403 approval_required` for a member while the team requires approval, unless the post is `approved`, and for anyone when the post is `rejected`. An owner's, admin's or token's publish of a `pending` post approves it |
| POST | `/v1/posts/{id}/cover/retry` | Set the cover again on a live YouTube or Facebook video that went up without it: `200` with the post, each target's `cover_error` `null` where it worked, else the new reason. The video is never sent again. `409 nothing_to_retry` when no cover is missing, `409 publish_in_progress` while the post is `queued`. One of the 10 publish, retry or take-down calls a minute |
| POST | `/v1/posts/{id}/metrics/refresh` | Read the post's metrics from its platforms now: `200` with the post. At most once a minute per post (`429 refreshed_recently`); a post with nothing to read comes back as it is. Any member or a token that is not read-only. See "Analytics" |
| GET | `/v1/analytics` | Metrics of the posts published in a range of UTC days (`?social_set_id=&from=YYYY-MM-DD&to=YYYY-MM-DD`, default the last 30 days, at most 366): `{"supported":[..],"totals":{"posts","likes","comments","shares","views","clicks"},"by_platform":[{"platform","posts","likes","comments","shares","views","clicks","supported"}],"by_day":[{"date","posts","likes","comments","shares","views","clicks"}],"top_posts":[..]}`. `clicks` is the clicks on those posts' short links, `null` where none of them has one. Any member, read-only tokens too; `422 invalid_range`. See "Analytics" |
| POST | `/v1/posts/{id}/approve`, `/v1/posts/{id}/reject` | Approve or reject a `scheduled` post (optional `{"note"}`, trimmed, at most 500 characters, else `422 invalid_note`): `200` with the post. Owner, admin or a token that is not read-only (`403 forbidden` for a member); `409 not_awaiting_approval` unless the post is `scheduled` with an `approval`. See "Approvals" |
| PUT, DELETE | `/v1/posts/{id}/repeat` | Make a `scheduled` post repeat (`{"every":"day"\|"week"\|"month","interval":1..12,"until":"YYYY-MM-DD"\|null,"remaining":1..100\|null}`), or stop it: `200` with the post, the rule in its `repeat`. It covers the other `scheduled` posts of the post's group. Any member; `409 not_scheduled`, `422 repeat_not_supported` for TikTok and YouTube, `422 {"error":"invalid_repeat","field"}`, `422 too_many_repeats` over 200 posts with a rule per team. See "Repeating posts" |
| POST | `/v1/post-groups/{group_id}/takedown` | Takes every `published` post of a group down, one after another: `200` with the group and `results` (`post_id`, `platform`, `state` `taken_down`, `already_gone`, `failed` with a `message`, or `not_published`, left alone: a scheduled or queued post still goes out). A failure (TikTok has no delete call) does not stop the others, and calling it again only tries what is still up. One of the 10 publish, retry or take-down calls a minute. A token works too (`404` for a group outside a set token's set, `403 read_only_token` for a read-only one); the MCP tool is `takedown-post-group` |
| POST | `/v1/post-groups/{group_id}/approve`, `/v1/post-groups/{group_id}/reject` | The same for every `scheduled` post of a group that has an `approval`, all or none: `200 {"posts":[...]}` with the posts it changed, `409 not_awaiting_approval` when there is none |
| GET, POST | `/v1/lists` | Post lists (ordered groups such as a series), or create one (`{"name","social_set_id","description","privacy"}`; no set means team-wide, or the token's own set for a set token; `description` is at most 1000 characters and `privacy` is `public` (the default), `unlisted` or `private`: both are for the list's playlists, see below). A name or description with `<` or `>` is `422 invalid_name` or `invalid_description`, another privacy `422 invalid_privacy` |
| GET, PATCH, DELETE | `/v1/lists/{id}` | One list (as every `{id}` of a list, automation, broadcast, newsletter, inbox, inbox item or contact: the `id` or the `number`, see "Numbers") with its `items` (`post_id`, 1-based `position`, 1-based `part`, `post`; a list of posts for several networks holds one post per network and part, so `part` counts a post among those of its own network, the `Part N` the apps show, while `position` counts all posts of the list; each `lists` entry of a post carries both too) and its `playlists`; change it (`{"name","description","privacy"}`, any of them); delete (posts stay, and so does every playlist on a network) |
| POST | `/v1/lists/{id}/playlists/{account_id}/retry` | Try the list's failed playlist on that account again now, waiting up to 10 seconds for it (`200` with the list; `404` when it has no failed playlist there; `403` for a set token on a team-wide list, as for a rename) |
| POST | `/v1/lists/{id}/posts` | Add a post (`{"post_id","position"}`; appends by default, an existing post moves) |
| DELETE | `/v1/lists/{id}/posts/{post_id}` | Take a post out; later posts move up |
| PUT | `/v1/lists/{id}/order` | Reorder (`{"post_ids"}`: every post of the list once, else `422 invalid_order`) |
| GET, POST | `/v1/media-library` | The team's media library, newest first: `{"items":[{"id","url","name","created_at","created_by"}],"next_cursor"}` (`?q=&cursor=&limit=`: `q` searches name and URL in any case, wildcards matched as typed; `limit` 1 to 100, default 50; `created_by` is `null` for a token). Add one (`{"url","name"}`, `201`): `url` a public `https://` URL up to 2048 bytes with no user or password, `name` trimmed up to 100 characters, by default the URL's last path segment decoded. `422 {"error":"invalid_media","field"}`, `409 {"error":"already_in_library","id"}` for a URL the team has, `422 library_full` past 1000 items. A set token is `403 team_token_required` An upload's own link (`POST /v1/uploads`) may be added: the upload is then kept past its day until the item is deleted, and still counts toward the team's storage. |
| PATCH, DELETE | `/v1/media-library/{id}` | Rename (`{"name"}`, `200` with the item); remove (`204`). Posts keep their media URLs |
| POST | `/v1/uploads` | A file from the device for a post: the raw file as the body (any member, any whole-team token that may write; a set token is `403 team_token_required`). Typed by its bytes: JPEG, PNG, WebP, GIF or PDF up to 100 MB, MP4 or MOV up to `MEDIA_MAX_BYTES`. `201 {"id","url","content_type","size"}`; `422 media_type_not_supported`, `413 media_too_large`, `409 too_many_uploads` (200 uploads kept per team), `413 storage_limit` with `used` and `budget` (the team's upload bytes, `TEAM_STORAGE_BYTES` or its own budget, an upload in progress counting its `Content-Length`, or `MEDIA_MAX_BYTES` without one), `400 upload_interrupted` (the body broke off or is longer than its `Content-Length`), `429 uploads_in_progress` (3 at once per team), `429 rate_limited` (60 a minute per team), `402 plan_limit` (billing on, no live plan). Put `url` in a post's `media` or `cover`: another team's (or a deleted) upload is `422 invalid_upload`, whatever the link's host or query. Kept a day, then while a post not yet published, or published with a failed target, names it; with billing on, one a day old whose team has no live plan goes too (none of its posts would publish) |
| GET, POST | `/v1/feeds` | The team's RSS and Atom feeds, oldest first, as an array of `{"id","url","social_set_id","platforms":[..],"template","mode":"draft"\|"queue"\|"now","active","last_checked_at","last_error","items_posted","created_at"}`. Add one (`{"url","social_set_id","platforms","template","mode"}`, `201`; owner, admin or a full token): see [Feeds](#feeds). `422 {"error":"invalid_feed","field"}`, `422 {"error":"platform_not_supported","platform"}` for TikTok and YouTube, `422 {"error":"feed_unreadable","reason"}`, `422 too_many_feeds` past 20 |
| GET, PUT, DELETE | `/v1/feeds/{id}` | One feed; replace it (the same fields and `active`, `200`); remove it (`204`, its posts stay). Another team's id is `404` |
| POST | `/v1/feeds/{id}/check` | Check the feed now and answer it (`200`). At most once a minute per feed, every other check included: `429 checked_recently` |
| GET, POST | `/v1/snippets` | Saved captions, hashtag sets and inbox replies by name, ignoring case: `{"items":[{"id","kind","name","body","created_at","updated_at"}]}` (`?kind=caption`, `hashtags` or `reply`, a saved inbox reply). Save one (`{"kind","name","body"}`, `201`): `name` trimmed 1 to 80 characters, unique per team and kind ignoring case (`409 snippet_name_taken`), `body` 1 to 5000 characters. `422 {"error":"invalid_snippet","field"}`, `422 too_many_snippets` past 500 per team. A set token is `403 team_token_required` |
| PUT, DELETE | `/v1/snippets/{id}` | Replace kind, name and body, checked as on create (`200`); delete (`204`) |
| GET, POST | `/v1/inboxes` | The team's inboxes, the undeletable "All" first (every item of the team, `account_ids: []`), each with `account_ids` and `open_count` (its `open` items, follows left out; in the list only) with `open_dm_count` and `open_comment_count` (comments and mentions) of the same items; create one (`{"name","account_ids":[..],"filters":{"kinds","keywords","unanswered"}}`, owner, admin): a custom inbox holds the items of its accounts, 1 to 100 of the team's Bluesky, Facebook and Instagram accounts (`422 invalid_accounts`), and an account may be in several. Its filters narrow it further. Past the plan's inboxes `402 plan_limit` with `limit: "inboxes"`; past 50 ("All" included) `409 too_many_inboxes` |
| PUT, DELETE | `/v1/inboxes/{id}` | Replace name, accounts and filters (same body); delete (owner, admin; not "All"). Disconnecting an account takes it out of every inbox |
| GET, POST | `/v1/views` | A person's saved views of a list page, in this team only. `GET ?scope=comments\|inbox` lists yours, the default first, then by name; `POST {"scope","name","filters":{"key":"value"},"is_default"}` saves one (session only): the name is 1 to 60 characters and unique per page ignoring case (`409 name_taken`), `filters` is an object of at most 24 short string values (the page decides what they mean, `422 invalid_view`), at most 20 per page (`409 too_many_views`). At most one view per page is the default |
| PUT, DELETE | `/v1/views/{id}` | Rename, replace the filters, or set (`is_default: true`, which takes the mark from the old default) or clear (`false`, the view stays) the default; delete. Only your own view: another member's or another team's id is `404`. Views are not part of the account export and go with the person or the team |
| GET | `/v1/inboxes/{id}/items` | `?state=open\|done&kind=comment\|mention\|comments\|dm\|follow\|like\|repost\|activity&q=&tag=&assigned=me\|none\|<user id>&account_id=&platform=&account_ids=&platforms=&post_id=&from=&to=&hidden=&unanswered=&cursor=&limit=`: items newest first with their `replies`, and `next_cursor`. Each item has `inbox_ids`, the custom inboxes that hold it (its account is in them and it passes their filters), for chips in "All". `account_id` keeps one account's items. The Comments page's filters: `kind=comments` is comments and mentions together; `account_ids` (up to 100) and `platforms` are comma lists; `post_id` keeps the comments under one post of ours; `from` (at or after) and `to` (before) are RFC 3339 times on `received_at`; `hidden=true` keeps Facebook and Instagram comments hidden from the inbox and YouTube comments held for review; `unanswered=true` keeps items with no reply sent from SocialReins and `unanswered=false` those with one. A malformed list or time is `422 invalid_query`, and `GET /v1/inboxes/{id}/count` takes the same filters. `tag` keeps the items whose author's contact has that tag, `assigned` those assigned to you, to nobody or to that member. Each item has `contact_id`, `contact_tags` and `assigned_to` (`{"id","name"}` or null). `q` (1 to 100 characters after trimming) searches the text and the author's name and handle, any case, `%` and `_` literal. Activity items (`follow`: a new follower; `like` and `repost` of one of the account's posts, with `parent_remote_id` and `remote_url` pointing at that post) are stored `done`, never count as open and are listed only with their own `kind` or `kind=activity` (all three). A DM replying to an Instagram story has `story_reply: true` and `story_id`, `story_url` when Meta gave them; a DM that is a click on a quick reply button has its `button_payload`. `attachments` lists the photos, videos, stickers, GIFs, audio, files and links an item carries (`[{"kind","url","preview_url"?}]`, https links only, at most 10; a sticker or photo with no text has `text: ""`). Meta's links expire after a while, so a client falls back to the kind's name and `remote_url`. `group=conversations` lists the DMs of one account and contact as one row, the latest item, with `conversation` (`{"count","open_count","first_at","last_at"}`, counted over the items the inbox holds; `null` on a comment or mention): `state=open` keeps a conversation with any open item and `done` one with none, `q` and `tag` match any of its items, `assigned` its latest, and the cursor follows the latest item. A DM without a contact is a conversation of its own |
| GET, PATCH | `/v1/inbox-items/{id}` | One item; `{"state":"open"\|"done","assigned_to":"<user id>"\|null}`, either or both (any member): `assigned_to` is a member of the team (`422 invalid_assignee`) or null for nobody. A member removed from the team loses their assignments. With `"conversation":true` on a DM the change reaches every DM item of its conversation (ignored for other kinds). Reading a Facebook or Instagram DM marks its conversation seen on Messenger or Instagram (best effort, at most once a minute for a conversation; it never delays or fails the answer). A Facebook or Instagram DM carries `read_by_them_at`, when the person last read the conversation from Meta's read event, or null when Meta never said (a Page connected before `message_reads` was added sends none until it is connected again). While a reply to it is queued or sending, the item carries `pending_reply` (`id`, `state`, `input` with `text`, `images`, `suggestion`), so a reloaded page keeps showing it as Sending; absent otherwise |
| GET | `/v1/inbox-items/{id}/conversation` | `?limit=&before=` (1 to 100, default 50): for a DM item, every DM item of the same account and contact with its `replies`, `{"items","has_more"}`: the newest page, oldest first within it; `before` (the first item's id) pages back. `422 not_a_conversation` for any other kind |
| POST | `/v1/inbox-items/{id}/reply` | `{"text","conversation","images"}` (any member): a public reply to a comment or mention, a DM for a DM. `images` (`[{"url","alt"}]`, `url` a finished upload of the team from `POST /v1/uploads`; `text` is still required): up to 4 on a public Bluesky reply (shrunk under 1 MB, alt text kept), up to 4 on a Facebook or Instagram DM (each goes out as a message of its own before the text, then the text; JPEG, PNG or GIF up to 8 MB, no WebP, alt text ignored) and 1 on a Facebook comment reply; every picture is checked before anything is sent (`image_gone`, `image_not_supported`, `image_too_large`, `too_many_images`), and any other reply (an Instagram comment, Threads, X, LinkedIn, YouTube, Telegram) answers `422 images_not_supported`. A comment or mention is `done` once the reply went out; a DM's state is left alone, unless `conversation` is true: then every open item of its conversation is `done` once the reply went out; In a public reply or a DM, an `@handle` that Bluesky resolves becomes a mention of its DID (at most 5; one that does not resolve stays plain text) and a `#tag` a tag, besides links. `422 {"error","message"}` when it cannot go (on Bluesky `reconnect_required`, `no_dm_access`, `dm_not_allowed`, and for a public reply, checked first so nothing is sent: `post_unavailable` (the post is gone or not shown to the account), `blocked_by_author`, `replies_disabled` (its threadgate); on Facebook and Instagram `meta_reconnect_required`, `meta_denied`, `meta_failed`, `outside_window`, `dm_unavailable`). Optional `suggestion: {"set_id","index"}` names the AI suggestion the text started from (`set_id` from `POST /v1/inbox-items/{id}/suggestions`, `index` its position from 0; without `set_id` the item's newest set): a hint only. Each reply in the answer carries `origin`, decided by brain from the suggestions it kept (`manual`, `ai` for one sent unchanged, `ai_edited` with `edit_ratio` 0 to 1, `automation`; `null` when not recorded), so a hint that names no kept suggestion changes nothing. A Facebook or Instagram DM item carries `reply_window` (`closes_at` 24 hours after the person's last message, `open`, and `human_agent_until` only with `META_HUMAN_AGENT`) |
| POST | `/v1/inbox-items/{id}/moderate` | `{"action"}` (`hide`, `unhide`, `delete`, `like`, `unlike`; every member, `delete` owners and admins): hides, shows, deletes or likes the comment on Facebook (as the Page) or Instagram (as the account: Meta's Like API, which needs `instagram_manage_engagement`, so an Instagram account connected before that permission was asked for must be connected again; until then `meta_denied` says so), answers the item, whose `moderation` says what was done and what `can` still be; `422 not_supported` for an item that takes no such action. On a LinkedIn Page's comment only `like` and `unlike` work, as the Page, each one of the Page's 100 calls a day (`linkedin_call_budget` once they are spent). On a YouTube comment the actions are `hold` (held for review: hidden until approved), `publish` (shown again), `reject` and `ban` (hidden for good, and the author banned from the channel; owners and admins only; the item becomes `done`) and `delete_reply` with `reply_id` (deletes a public reply of the channel sent from SocialReins; owners and admins). Each costs 50 YouTube quota units, counted in `write_units_today` (at most 40 calls a channel a Pacific day, then `youtube_write_budget`); `youtube_reconnect_required` and `youtube_failed` (with a `message`, e.g. comments turned off on the video) are the refusals. A YouTube reply (`/reply`, public only: YouTube has no DMs and no private replies) goes under the top-level comment, 10,000 characters at most, and YouTube has no like or heart for comments in its API |
| GET | `/v1/inbox-items/{id}/thread` | The posts above a comment, mention, like or repost in its Bluesky thread, read live as the account sees them: `{"posts":[{"uri","url","author","text","created_at","attachments"}],"truncated"}`, oldest first (a like or repost lists the liked post last, after what it answers); `truncated` when the chain ends at a post that is deleted or hidden. `422 not_a_thread` (a DM, a follow, another platform), `422 post_unavailable`, `422 reconnect_required`, `429` Threads replies and mentions are read from Threads the same way (the post answered, then its parent, up to 6) |
| GET | `/v1/inbox-items/{id}/replies` | The replies under a comment or mention that are items of their own, at any depth, open or done: `{"items":[Item]}`, oldest first, at most 200, each with `parent_remote_id` to nest it. Replies the team sent are the item's `replies`. Empty for a DM or any other kind |
| GET, POST | `/v1/inbox-items/{id}/actions` | What a person does from a Bluesky item beyond replying. GET (any member): `{"viewer":{"liked","reposted","following","blocking","muted","thread_muted"},"viewer_error","hidden","log":[{"id","action","status","target","error","done_by","created_at"}]}`, the account's live state toward the item's post and author and what was done from here, newest first (`viewer` is `null` when Bluesky cannot be read). POST `{"action","confirm":true,...}`, `confirm` required (`422 confirm_required`): `like`, `unlike`, `repost`, `unrepost` (comments and mentions), `follow`, `unfollow`, `mute_author`, `unmute_author`, `mute_thread`, `unmute_thread` (any member), and for owners and admins `block_author`, `unblock_author`, `hide_reply`, `unhide_reply` (adds or takes the reply out of the `hiddenReplies` of the threadgate on our root post; `not_our_thread` otherwise), `delete_reply` (`reply_id`: one of the item's `replies[].id`, taken out of our repo) and `report` (`reason_type` `spam`, `violation`, `misleading`, `sexual`, `rude` or `other`, `reason` up to 2000 characters, `account: true` to report the author's account instead of the post; once per item and target, `409 already_reported`; goes to Bluesky's moderation service). On a DM (`kind: dm`): `accept_convo` (a message request), `mute_convo`, `unmute_convo`, `mark_read` (the item's message becomes the read mark), `react` and `unreact` (`emoji`: exactly one), and for owners and admins `leave_convo` (declines a request or leaves) and `delete_message` (for the account only); GET adds `convo` (`{status: accepted\|request, muted, group, members, unread}`, read live; a `group` reply goes to everyone in it). Message requests are read next to accepted conversations (`listConvoRequests`). Chat takes no images, only an embedded post, so a DM reply is text. A locked conversation answers `422 convo_locked`. Like, repost, follow and block look at the live state first, so repeating one adds nothing. Every attempt is logged (the reason's text is not). `403`, `404`, `422 {"error","message"}` (`not_applicable`, `own_account`, `invalid_reason`, Bluesky errors) or `429`; 60 a minute per user with thread reads On a Threads reply only `hide_reply` and `unhide_reply` work (owners and admins, a reply directly under a post of the account); any other action is `422 threads_no_action`, a nested reply `threads_nested` |
| POST | `/v1/inbox-items/{id}/reply` | `{"text","conversation"}` (any member): a public reply to a comment or mention, a DM for a DM. A comment or mention is `done` once the reply went out; a DM's state is left alone, unless `conversation` is true: then every open item of its conversation is `done` once the reply went out; `422 {"error","message"}` when it cannot go (on Bluesky `reconnect_required`, `no_dm_access`, `dm_not_allowed`, and for a public reply, checked first so nothing is sent: `post_unavailable` (the post is gone or not shown to the account), `blocked_by_author`, `replies_disabled` (its threadgate); on Facebook and Instagram `meta_reconnect_required`, `meta_failed`, `outside_window`, `dm_unavailable`) |
| GET, PUT | `/v1/connections/{id}/x-inbox` | An X account's inbox settings (read: any member; set: owners and admins). Off until `{"enabled":true}`; `poll_minutes` 15 to 1440 (60), `budget_usd` $0.10 to $100 a month for this account ($2), `read_dms` (needs the DM permission, else `422 reconnect_for_dms`). Answers the state (`spent_usd` this month, `paused`, `message`, `last_error`, `can_read_dms`, `can_like`, `can_hide`, `reconnect`) and an `estimate` of what reads cost. X bills each post, user and DM event returned, so the poll asks only for what is new and stops at the budget |
| POST | `/v1/connections/{id}/x-inbox/resume` | Owners and admins: poll again after a pause (`credits`, `usage_capped`, `errors`); add credits or raise the cap with X first. A pause for `budget` ends on the 1st (UTC) or when the budget is raised |
| GET | `/v1/automations/linkedin` | Why automations do not run on each of the team's LinkedIn accounts (LinkedIn's terms forbid automated posting): `approved` (the server flag) and per account `status` (`linkedin_no_automations`, `linkedin_needs_approval`, `linkedin_personal_profile`, `linkedin_needs_scope`) with `message`. Saving or enabling an automation that names a LinkedIn account answers `422` with that code; `POST /v1/automations/test` still works and lists it under `blocks`. One for every account of the team skips LinkedIn. `linkedin_unsupported_trigger`, `linkedin_no_dm` and `linkedin_no_hide` come first where they apply |
| GET, PUT | `/v1/connections/{id}/youtube-inbox` | A YouTube channel's inbox settings (read: any member; set: owners and admins). Off until `{"enabled":true}` (the Google project's 10,000 quota units a day are shared by every team); `poll_minutes` (10 to 1440, default 30), `daily_units` (20 to 2000, default 300: what reading may cost the channel a Pacific day, a read is 1 unit). The answer shows `units_today`, `write_units_today`, `paused` (`budget`, `quota`, `errors`) with `message`, `reconnect`, `reconnect_for_comments` and `shared_exhausted` (all channels together reached `YOUTUBE_INBOX_UNITS`). `422 invalid_poll`, `invalid_budget`, `reconnect_for_comments`; `409 reconnect_required` |
| POST | `/v1/connections/{id}/youtube-inbox/resume` | Owners and admins: read again after a pause |
| POST | `/v1/inbox-items/{id}/x-action` | `{"action":"like"\|"repost"\|"hide"\|"unhide"}` on an X comment or mention (hide: a reply to our post); `204`, or `422 {"error","message"}` (`x_reconnect_required` for an account connected before the inbox permissions) |
| GET | `/v1/contacts` | The people who wrote to the team's accounts, one per platform and author id, kept up by every stored inbox item: `?q=&tag=&platform=&account_ids=&cursor=&limit=` (1 to 100, default 50), newest `last_seen_at` first: `{"items":[{"id","platform","external_id","handle","display_name","avatar_url","tags","notes","opted_out","first_seen_at","last_seen_at","items_count"}],"next_cursor"}`. `q` searches the handle and display name, any case, `%` and `_` literal; `tag` is exact; `account_ids` (up to 100, comma separated) keeps the people who wrote to any of those accounts, how the web narrows contacts to a picked set; `next_cursor` is opaque (it holds where the page ended, so a contact seen again between two pages repeats no row). Session only, like the inbox: no API tokens |
| GET, PATCH, DELETE | `/v1/contacts/{id}` | The contact plus `recent`, its 20 latest inbox items as the inbox lists them; `{"notes":string\|null,"tags":[..],"opted_out":bool}`, any of them (any member, but only an owner or admin sets `opted_out` back to `false`, else `403 forbidden`): `notes` at most 2000 characters, `tags` replaces the set (at most 20, each trimmed and lowercased, 1 to 30 characters, no commas, control, zero-width or text direction characters). `422 {"error":"invalid_contact","field"}`. `opted_out` (default `false`) keeps the contact out of every broadcast: a new DM whose whole text is `stop` or `unsubscribe` (trimmed, any case) sets it, one that says `start` clears it. Only broadcasts read it: automations and replies by hand are unaffected. It is kept for the person (team, platform and their id there), not the contact: deleting the contact keeps it, and a contact a later item makes is still opted out. Existing DMs were read once the same way when the feature came. `DELETE` (owner, admin; `204`) removes a person's data: the contact with its notes and tags; their inbox items stay with `contact_id` null, and a later item of theirs makes a new contact. Disconnecting an account deletes its inbox items and every contact left with none; deleting the team deletes them all |
| GET | `/v1/contact-tags` | `[{"tag","count"}]`: the tags in use, by count then name |
| GET, POST | `/v1/broadcasts` | Broadcasts: one DM to every reachable contact with a tag. The team's, newest first (the latest 200), each `{"id","name","text","tag","platform"\|null,"status":"draft"\|"sending"\|"paused"\|"sent"\|"cancelled","pause_reason","counts":{"total","sent","skipped","failed","pending"},"created_by","created_at","started_at","finished_at"}` (`pause_reason` is text only while `paused`; `counts` are the recipients of the start, all 0 for a draft; `pending` includes the ones going out right now); create a draft with `{"name","text","tag","platform"?}` (`201`): `name` 1 to 80 characters, `text` 1 to 1000 with each `{name}` (the contact's display name, "there" without a usable one) counted as 64, and for `instagram` or `null` at most 1000 bytes too with each `{name}` counted as 256 (Instagram's own limit), `tag` a contact tag, `platform` `bluesky`, `facebook` or `instagram`, or `null` for all three. `422 {"error":"invalid_broadcast","field"}`. Every member lists and reads; every other call here is for owners and admins (`403 forbidden`). Session only, like contacts: no API tokens. Another team's id is a `404` |
| GET, PUT, DELETE | `/v1/broadcasts/{id}` | One broadcast; replace a draft (`409 already_started` for anything else); delete a draft or a finished one with its recipients (`204`; `409 still_sending` while it sends or is paused, cancel it first) |
| POST | `/v1/broadcasts/{id}/preview` | Who it would go to if it started now, nothing stored or sent: `{"total","reachable","by_reason":{"opted_out","recently_messaged","outside_window","no_conversation","account_disconnected"},"by_platform":[{"platform","reachable"}],"sample":[up to 5 {"contact_id","display_name","platform"}]}`. `total` is the contacts with the tag on Bluesky, Facebook and Instagram (or the broadcast's one platform; contacts of other platforms are never counted), and equals `reachable` plus the five reasons. A contact is reachable when it did not opt out, no broadcast of the team went out to it in the last 24 hours (`recently_messaged`) and the account it last wrote to is connected and needs no reconnect (`account_disconnected` otherwise, also a Bluesky account without DM access). Facebook and Instagram: only a contact whose latest DM to that account is under 24 hours old (Meta's standard messaging window; a message tag is never used), else `outside_window`, and one who only ever commented is `no_conversation`. Bluesky: anyone who wrote a DM, comment or mention (a follower who wrote nothing is `no_conversation`) |
| POST | `/v1/broadcasts/{id}/send` | `{"confirm_total": n}` starts a draft when `n` is the reachable count of this very moment: those contacts become its recipients (one row each, in the same transaction as the count) and it is `sending`; `200` with the broadcast. `409 {"error":"audience_changed","preview":{..}}` with the new preview otherwise, `409 already_started` for anything but a draft, `409 another_sending` while another broadcast of the team sends, `422 no_recipients` with nobody reachable, `422 too_many_recipients` over 1000, `429 too_many_broadcasts` after 3 starts in 24 hours per team. A minute's round then sends to up to 20 recipients of each sending broadcast, each **at most once and never again**: a recipient is claimed before its send, and one whose send was started when the process died ends `failed` (`interrupted`) after 15 minutes; one only claimed goes back to `pending` (or is `skipped` when the broadcast was cancelled). Right before each send everything is checked again with the start's own rules: the tag (`untagged` when it was removed since), the opt-out, the 24 hours since another broadcast, the account and Meta's 24 hours. **Circuit breaker:** a send the platform refuses for more than the one person (a rate limit, a block, a policy or permission error, an outage, a dead token) fails that recipient, hands the other claimed ones back to `pending` and makes the broadcast `paused` with what the platform said in `pause_reason`; so do 5 failed sends in a row, whatever failed them. A paused broadcast never goes on by itself. The DM goes out from the account the contact last wrote to and shows in the inbox conversation like a reply sent by hand. At most 1000 broadcast messages per team in 24 hours: past it the rest stay `pending`, the broadcast stays `sending` and goes on as the cap frees. It is `sent` once nobody is pending |
| POST | `/v1/broadcasts/{id}/resume` | `paused` back to `sending` (owner, admin), `200` with the broadcast; the failed recipients are not tried again. `409 not_paused` otherwise, `409 another_sending` while another broadcast of the team sends. No new start: it does not count against the 3 a day |
| POST | `/v1/broadcasts/{id}/cancel` | `sending` or `paused` to `cancelled`: recipients not sent to yet are `skipped` (`cancelled`), the ones sent to stay. `409 not_sending` otherwise |
| GET | `/v1/broadcasts/{id}/recipients` | `?status=&cursor=`: `{"items":[{"id","contact_id","display_name","handle","platform","status","reason","updated_at"}],"next_cursor"}`, 100 a page in a fixed order (owner, admin). `status` is `pending`, `sending` (claimed by a round), `delivering` (the send was started), `sent`, `skipped` (`opted_out`, `recently_messaged`, `outside_window`, `no_conversation`, `account_disconnected`, `untagged`, `dm_not_allowed`, `too_long`, `contact_gone`, `cancelled`) or `failed` (`interrupted`, `internal`, or the platform's refusal, e.g. `rate_limited`, `meta_failed`, `bluesky_refused`). The contact's fields are `null` once it was deleted |
| GET | `/v1/subscribers` | Newsletter sign-ups from the team's public pages (owner, admin): `{"subscribers":[{"id","email","confirmed","subscribed_at","unsubscribed_at"}]}`, newest first, at most 5000. Only a `confirmed` one whose `unsubscribed_at` is `null` is ever mailed. `DELETE /v1/subscribers/{id}` removes one (`204`) |
| GET, POST | `/v1/newsletters` | Newsletters: one email to every confirmed subscriber who did not unsubscribe. Owners and admins only, reads included, session cookie only. The team's, newest first (the latest 200), each `{"id","subject","body","status":"draft"\|"sending"\|"paused"\|"sent"\|"cancelled","pause_reason","tested_at","counts":{"total","sent","failed","pending"},"created_by","created_at","started_at","finished_at"}` (`counts` are 0 for a draft; what is not `sent`, `failed` or `pending` was skipped: the person unsubscribed or was removed after the start, or the newsletter was cancelled first). `POST {"subject","body"}` makes a draft (`201`): `subject` 1 to 150 characters on one line, `body` 1 to 20000 characters of plain text with at most 20 links. The whole markup: a blank line ends a paragraph, a line break stays one, `**text**` is bold, a bare `https://` address becomes a link whose text is the address. Everything else is escaped, so HTML shows as typed and nothing but `https` is ever a link. `422 {"error":"invalid_newsletter","field"}` |
| GET, PUT, DELETE | `/v1/newsletters/{id}` | One newsletter; replace a draft (`409 already_started` for anything else; a changed subject or body clears `tested_at`); delete a draft or a finished one (`204`; `409 still_sending` while it sends or is paused, cancel it first) |
| POST | `/v1/newsletters/{id}/test` | Mails the draft to the caller's own account email and nobody else, exactly as a subscriber would get it (its unsubscribe links unsubscribe nobody), and sets `tested_at`; `200` with the newsletter. `422 sender_required` without the team's `newsletter_sender`, `409 already_started` for anything but a draft, `429 too_many_tests` after 10 in 24 hours per team, `502 mail_failed` |
| POST | `/v1/newsletters/{id}/send` | `{"confirm_total": n}` starts a draft when `n` is the number of confirmed, not unsubscribed subscribers of this very moment: they become its recipients (one row each, in the same transaction as the count) and it is `sending`; `200` with the newsletter. Checked in this order: `409 already_started`, `422 sender_required`, `422 test_required` (no test since the last edit), `422 no_recipients`, `422 too_many_recipients` (over 5000), `409 {"error":"audience_changed","total"}` with the current number, `429 too_many_newsletters` (a team starts one per 24 hours). A round every minute then mails for up to 45 seconds, at most 5 mails a second over all newsletters (they take turns) and at most 50 a minute of one newsletter until its first 500 are out for a minute, each recipient at most once and never again: one whose mail was started when the process died ends `failed` (one only claimed is mailed by a later round), and before each mail the subscriber is read again (gone or unsubscribed: skipped). Any error of the mail provider (a rate limit, a refusal, an outage), or 5 failed sends in a row, makes it `paused` with a `pause_reason`. All teams together send 10000 newsletter mails per 24 hours; past that, recipients wait as `pending` |
| POST | `/v1/newsletters/{id}/resume` | `paused` back to `sending`, `200` with the newsletter; failed recipients are not tried again. `409 not_paused` otherwise. Nothing resumes by itself |
| POST | `/v1/newsletters/{id}/cancel` | `sending` or `paused` to `cancelled`: recipients not mailed yet are skipped, the ones mailed stay. `409 not_sending` otherwise |
| POST | `/v1/public/newsletter/unsubscribe` | Public, no sign-in, 120 a minute per IP. Sets the subscriber's `unsubscribed_at`; they are never mailed again until they sign up on a public page and confirm the new link. The token is each subscriber's own (random, made with their first mail, stored as a hash plus a copy sealed under `ENCRYPTION_KEY` so every mail carries the same link) and comes as `{"token"}` in the body, from the web page `{WEB_URL}/newsletter/unsubscribe?token=...` that the mail's footer links to and whose button posts it, or as `?token=` in the query with any body: the one-click POST of RFC 8058. `200 {"status":"ok"}` for any token, known or not. There is no `GET` (`405`): mail scanners open links. Every newsletter mail has the sender name as its From name (the address stays `MAIL_FROM`'s), a plain-text and an HTML part (the sender's logo, else their name, above a white card with the subject and the text), a footer with the sender name and postal address, "You get this because you signed up on a page of <team name>" (the name with everything but letters, digits, spaces, `_`, `'` and `-` turned into spaces, so it cannot be a link) and the unsubscribe link, and the headers `List-Unsubscribe: <{BRAIN_URL}/v1/public/newsletter/unsubscribe?token=...>` and `List-Unsubscribe-Post: List-Unsubscribe=One-Click` |
| GET, POST | `/v1/automations` | The team's automations; each with `runs: {"sent","skipped","failed","running","waiting","total","count","last_at"}` (`count` equals `total`, `waiting` counts runs of a flow at a `wait`) and `steps` (null unless it is a flow, see Automation flows below); create one (`{"name","trigger","conditions","actions":[{"type":"send_dm"\|"reply_publicly","text"}],"active","fallback_public_reply"}`, owner, admin). Beside its sends, `actions` may hold up to 3 `{"type":"tag_contact","tag"}`, each tag once (every trigger takes it): it adds the tag to the contact of the item's author, sends nothing and takes no daily hit; its result in a run is `done`, or `skipped` with `already_tagged`, `tag_limit` (the contact holds 20) or `no_contact` (it was deleted), and a run's own status is that of its sends. Triggers: `comment_received` (conditions `social_set_id`\|`account_ids`, `post_remote_ids`, `keywords`, `first_per_author`; both actions), `mention_received` (scope, `keywords`; both actions), `dm_received` (scope, `keywords`, `first_message`: only the author's first DM ever stored on the account; `send_dm` in the conversation), `story_reply` (an Instagram DM replying to a story, which never runs `dm_received`; scope, `keywords`; `send_dm`), `button_clicked` (a click on a quick reply button on Facebook or Instagram, which never runs `dm_received` either; scope and `payloads`, 1 to 20 button payloads, required; `send_dm`) and `new_follower` (a Bluesky follow, once per follower per account ever: a refollow is stored but runs nothing; scope only; `send_dm`, skipped as `dm_not_allowed` when the follower takes no DMs). A condition or action the trigger does not take is `422 invalid_conditions` or `invalid_actions`; `fallback_public_reply` and `{page}` are for `comment_received` and `mention_received` only (`invalid_fallback`, `invalid_text`). Texts may hold `{name}` (the commenter's display name, else "there") and `{page}` (the address of the public page of the post the comment is under, counted as 100 characters); `{page}` needs a space, `(` or the start before it and a space, closing punctuation or the end after it, else `422 invalid_text`; an automation whose action holds `{page}` does not run (no run, no daily hit) on a comment whose post has no live page, and a fallback reply holding it is then `skipped` with `no_public_page`. Limited to accounts by name (`account_ids`): one on a network with no inbox (only Bluesky, Facebook and Instagram fire automations) is `422 unsupported_account`; when every account is Facebook or Instagram, a comment flow with more than one DM is `meta_one_private_reply` (one private reply per comment), a DM trigger's DM after 24 hours of waits, or a comment's private reply after 7 days, is `meta_reply_window`, and an Instagram DM over 1000 bytes ({name} counted as 64 four-byte letters) is `invalid_text`; enabling an automation checks these again. AI sends: `{"type":"ai_send_dm"\|"ai_reply_publicly","prompt"}` (as actions or flow steps, in place of a `send_dm` or `reply_publicly`; prompt 1 to 2000 characters, no `{page}`) send a reply an AI model writes from the prompt and the comment or DM. The team's own key (`/v1/team/ai-key`) goes first; without one, brain's `ANTHROPIC_API_KEY`, which with billing on costs 1 `ai` credit per reply. Its result carries `provider` and `model`; `skipped` with `no_ai_key` or `no_ai_credits`, or `failed` with `ai_failed`, `ai_empty`, `ai_too_long` or `ai_link` (a link or domain the prompt does not hold), and then nothing is sent |
| POST | `/v1/automations/test` | "Test this automation" (owner, admin, Automation plan, session only): `{"automation": <the body of POST /v1/automations, saved nowhere>, "sample": {"account_id","text","author_name","post_remote_id","button_payload","author_can_dm"}}` tries it on a sample from a stranger (so the guard against the team's own accounts does not apply) and answers `{"trigger","matched","mismatches","blocks","steps"}` without sending anything or storing an inbox item or a run. `mismatches` are the conditions that fail (`wrong_set`, `wrong_account`, `wrong_post`, `no_keyword`, `button_not_named`; a sample is always its author's first comment or message); `blocks` are rules that would stop it: `no_public_page` (a text holds `{page}` and the post has no live page: it would not run, `steps` is empty) and `meta_one_private_reply`, `meta_reply_window`, `x_unsupported_trigger` or `bluesky_unsupported_trigger` (the steps are still listed); `author_can_dm: false` (Bluesky accounts, default true) tries a person Bluesky would not let us DM: the DM (an AI one is still written and counted, as in a run) is `would_skip` `dm_not_allowed` and the fallback reply takes its place; each step has `status` `would_send` (with its final `text`, `{name}` and `{page}` filled in, AI text written by the real model with `provider` and `model`), `would_skip` or `would_fail` (with a `reason` as a run gives it, e.g. `no_dm_access`, `too_long`, `daily_cap`, `ai_link`), `would_tag`, `would_wait` or `not_reached`. An AI step counts against the AI allowance (or credit) like a run and is given back the same way. 100 tests a team a day, each AI step counting as one more (`429 rate_limited`); it runs to the end even if the request is dropped, so an AI spend is never left unrefunded; `422 invalid_sample` for an empty or over 2000 character text or an account that is not the team's or cannot run automations |
| GET, PUT, DELETE | `/v1/automations/{id}` | One automation with its `runs` counts; replace it; delete it (owner, admin). Changing a flow's steps or deleting it ends its waiting runs |
| POST | `/v1/automations/{id}/enable`, `/disable` | Switch it on (acts on items from then on) or off, which ends its waiting runs (owner, admin) |
| GET | `/v1/automations/{id}/runs` | Its runs newest first (`?cursor=`): `sent`, `failed` or `skipped` with a `reason` and per-action `results`, or `running`, or `waiting` for a flow at a `wait`; `step_index` (a flow's step last tried, from 0, null without steps) and `resume_at` (when a `waiting` run goes on, else null) |

`POST /v1/waitlist` answers `200 {"status":"ok","name_token":"..."}` for a new email and for one
already on the list, so it never reveals who signed up. The `name_token` (64 hex characters) is
stored hashed on a new row only; for a known email it is a random value that opens nothing.
`POST /v1/waitlist/name` with it sets the optional name within an hour of joining and answers
the same `200` for any well-formed token, so a stranger cannot change anyone's name or learn
who is on the list. A bad email gets `422 {"error":"invalid_email"}`. Each
client IP (IPv6 by /64) gets 10 requests a minute, then `429`. A new or still unverified email
gets a confirmation email ("Confirm your spot on the SocialReins waitlist") after the reply, at
most once an hour however often it signs up; a verified one gets none. At most 20 confirmation
emails go out per client IP (IPv6 by /64) and 500 across all signups per rolling 24 hours; past
either, and when a mail fails, the
signup is still saved and answered ok, nothing is sent, and the next signup of that email may
try again. The link opens the web app at `WEB_URL/waitlist/verify?token=...`, which posts the
token to `POST /v1/waitlist/verify` (so a mail scanner opening the link changes nothing): the
first post sets `verified_at`, later ones answer the same `200`, and a missing, malformed or
unknown token gets `422 invalid_link`. A resend replaces the token. It shares the waitlist's
10 requests a minute per IP. Only the token's SHA-256 hash is stored. `GET /v1/waitlist/count` is public and counts every signup, verified or not. Signups made before names existed keep `verified_at` as it was (set only by opening the link), so none became verified by the migration. `GET /v1/admin/waitlist` needs a session cookie
(not an API token) of a site admin: a user in `ADMIN_EMAILS` or `OWNER_EMAIL`, one named in the
console (`/v1/admin/admins`), or, while nobody is named at all, the oldest account (so a new
install with no settings still has an admin: whoever signed in first): `401 unauthorized` signed out, `403 forbidden`
otherwise. So does every other `/v1/admin/*` route (the admin console); the ones that change
something also need an `Origin` in `CORS_ORIGINS`. None of them returns post bodies, tokens or
credentials.

`POST /v1/contact` (on when `CONTACT_TO` is set, else `503 {"error":"contact_unavailable"}`)
takes a name of 1 to 100 characters on one line, an email and a message of 1 to 5000
characters (`422` `invalid_name`, `invalid_email` or `invalid_message`), and mails them to
`CONTACT_TO` with the sender as Reply-To. Each client IP gets 5 an hour, then `429`.

With `TURNSTILE_SITE_KEY` and `TURNSTILE_SECRET_KEY` set, `POST /auth/link` and `/v1/contact`
need a `turnstile_token` from the widget, checked with Cloudflare after the
rate limit and before anything is stored or sent: a missing or rejected token gets
`422 {"error":"captcha_failed"}`, and Cloudflare unreachable for 5 seconds gets
`503 {"error":"captcha_unavailable"}`. With Turnstile off the field is ignored, and
`/v1/waitlist` always ignores it.

Sign-in is by magic link, Google or passkey; there are no passwords. `POST /auth/link` answers the same `202`, at the same speed,
whether or not the email has an account (or is refused by `REGISTRATION_DISABLED` or `SIGNUP_DOMAINS`, see sign-up rules below): the lookup
and the mail run after the reply. Opening the link shows the account it signs in and a button
that posts it back, so mail scanners that prefetch links cannot use it up, and `POST /auth/magic`
only accepts a post whose `Origin` (or `Referer`) is `BRAIN_URL`. A browser already signed in as
another account sees a conflict page, and the link is left for the account's own browser. One email holds at most 3 unexpired links. The link works once, for 15 minutes; using it
creates the account if needed, then a 30-day session in an HttpOnly,
SameSite=Lax cookie: `__Host-sr_session` over https (the prefix stops a sibling subdomain setting one), or
plain `sr_session` when `BRAIN_URL` is `http://` for local dev; `Secure` unless `BRAIN_URL` is `http://`. A dead link
redirects to `WEB_URL/login?error=invalid_link` (or `registration_disabled`). Only SHA-256
hashes of link and session tokens are stored. `POST /auth/link` and `POST /auth/magic` share 5 requests a minute per IP. A link to an address with no account also draws from a daily
allowance, 20 per IP and 1000 overall (only links that are sent count); past it the answer is the same `202` and no mail goes out. A link to an existing account is
never counted, so a used-up allowance stops new sign-ups by email for the day and never a sign-in.

Sign-up rules: an existing account always signs in. A new account needs its whole address or
its domain in `SIGNUP_DOMAINS` (anyone when unset) and open registration (`REGISTRATION_DISABLED`
off); `OWNER_EMAIL`, invited emails and waitlist emails an admin approved
(`POST /v1/admin/waitlist/{id}/approve`) are always admitted. Once an admin saves rules with
`PUT /v1/admin/settings/signup` they replace `REGISTRATION_DISABLED` and `SIGNUP_DOMAINS` (mode
`open`: anyone, `closed`: nobody new, `domains`: the listed domains and addresses) without a
restart, and the same three exemptions hold; a server where nothing was saved follows the two
variables as before (`GET /v1/admin/settings/signup` says `source` `env` and `env_set`, whether either variable is in the env, so the console can tell a server decided in `.env` from one nobody has decided for). Anyone else who tries to sign up
goes on the waitlist instead. By email link (not `login_only`): the same `202`, and after the
reply the address joins the waitlist (source `signup`) with the waitlist's own confirmation
email, which starts "Sign-ups are closed for now. We've added you to the waitlist and will email
you when SocialReins is live." It follows the waitlist's rules: unverified until the link is
used, at most one email an hour per address, none once verified, 20 a day per IP and 500 a day
overall. By Google: the address joins the waitlist as verified (source `google`; a known
unverified signup becomes verified) and the browser lands on `WEB_URL/signup?waitlisted=1`. A
refused login-only attempt (the login page's email link, or Google with `mode=login`) joins
nothing: the link sends nothing and Google lands on `WEB_URL/login?error=registration_disabled`.

Social apps: connecting an account at Meta, Threads, LinkedIn, X, TikTok, Pinterest or Google
(YouTube) needs the credentials of an app its operator made at that network, because every network
wants an app of its own for each install. SocialReins runs without them; each network just shows as
not set up until its app is. They come from the environment (the `*_APP_ID` and `*_CLIENT_ID`
variables below) or from the admin console (`PUT /v1/admin/settings/apps/{provider}`, saved in
`provider_apps`, the secret and the webhook verify token sealed with `ENCRYPTION_KEY` like the
account tokens). A saved app replaces the environment's for that network, and removing it brings the
environment's back. The secret is never returned or logged. A save applies to this process at once
(`GET /v1/connections/providers`, the connect redirects and the Meta and Threads webhooks follow it
live, no restart) and to every other replica within a minute (the scheduler's `social apps` round
reads the table; so does start). The one Google app serves YouTube and Google sign-in alike, and
both follow a save live. A saved row an install cannot open (a changed `ENCRYPTION_KEY`) is logged
and the environment's settings stay in force.

Google sign-in (when `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` are set) uses the
authorization code flow with PKCE, a state and a nonce. The attempt is kept in Postgres for 10
minutes and used once; the browser holds the state in an HttpOnly cookie scoped to
`/auth/google`, so only the browser that started can finish (login CSRF). The id_token comes
straight from Google's token endpoint over TLS, so brain checks its issuer, audience, expiry,
nonce and `email_verified` but not its signature. An account is found by its linked Google
`sub`. Otherwise the email counts only when Google vouches for the mailbox itself (a gmail.com
or googlemail.com address, or an address on the account's Workspace domain `hd`): then it finds
the account of that email (linking the `sub`; an email linked to another Google account is
refused) or creates one under the same rules as a magic link, `OWNER_EMAIL` included. Any other
address links only to the account signed in on that browser in the last 10 minutes with the
same email (sign in by magic link once, then use Google). A new account lands on
`WEB_URL/welcome`, with `?next=` when it was going elsewhere. Errors redirect with no details. Register `{BRAIN_URL}/auth/google/callback` as the redirect URI.

Adding a passkey, deleting one, deleting a team or a social set, changing a member's role,
removing another member, inviting an admin and disconnecting an account need a session started
in the last 10 minutes (`403 reauth_required`: sign in again). Passkey and Google
sign-in share 10 attempts a minute per IP. Deleting a passkey ends every other session of the
user.

Passkeys use WebAuthn through the web app's pages: each `start` keeps the ceremony state in
Postgres for 5 minutes and the matching `finish` uses it once. The state-changing endpoints in
this section only accept requests whose `Origin` (or `Referer`) is one of `CORS_ORIGINS`, else
`403 {"error":"forbidden_origin"}`.

Team codes: every team has a `code`, 6 characters from `23456789abcdefghjkmnpqrstuvwxyz` (no
`0`, `o`, `1`, `l`, `i`), unique, given when the team is made and never changed, not even by a
rename. Teams that existed before the column get theirs from the migration. The web app uses it
as the team's address (`/t/<code>/home`). It is not a secret and gives no access. A cookie
request may name the team it acts in: the `X-Team: <code>` header, or `?team=<code>` on a page
navigation such as `/connections/<provider>/redirect`, in any case. The server checks the
caller's membership every time, and answers `404 {"error":"not_found"}` both for a team the
caller is not in and for a code no team has. A request that names no team acts in the user's
current team (`users.current_team_id`, the team opened last), so older clients keep working.
API tokens ignore both: a token always acts in its own team.

Team slugs: a team may also pick a `slug` (`null` until it does), and wherever a request names
a team by code (`X-Team`, `?team=`) it may use the slug instead, in any case. The code keeps
working and never changes. A team can start with one (`POST /v1/teams` with `{"name","slug"}`),
and its owner sets, changes or clears it with `PATCH /v1/team/slug` and `{"slug": "acme"}` or
`{"slug": null}`, with a sign-in from the last 10 minutes (`403 reauth_required`); admins and
members get `403 forbidden`, and `PATCH /v1/team` no longer takes a slug. A slug is trimmed and
lowercased, then must be 3 to 32 characters of `a-z`, `0-9` and `-`, start and end with a letter
or digit, hold no `--`, not be one of the reserved words (every first path segment of the web
app, brain's own paths, and names of SocialReins, its owner and the networks: `RESERVED_SLUGS` in
`crates/core/src/team.rs`), not contain `socialreins`, and have no hyphen-separated part from a
short blocklist: otherwise `422 {"error":"invalid_slug","reason":...}` with `reason` one of
`reserved`, `length`, `characters`, `blocked` (checked in that order). A slug that is another
team's slug or any team's code is `409 {"error":"slug_taken"}`, and no new team is given a code
that is a slug. `GET /v1/slugs/check?slug=acme` answers the same questions without taking the
slug (`{"slug","available","reason"}`, `reason` also `taken` or `current`), for a form that
checks while someone types; at most 120 calls a minute per user.

A team gives up a slug (changes it or clears it) at most 3 times in 30 days, then `429
{"error":"slug_changed_too_often"}`; setting its first slug, refused changes and sending the slug
it already has do not count. A slug given up (by changing or clearing it, or when the team is
deleted) is written to `team_slug_history` and stops naming the team for API calls at once
(`404`, so link by code where a call must last). For 400 days after that no other team can take
it (`409 slug_taken`), so an old link never lands on another team; the team that had it may take
it back at any time. For the same 400 days `GET /v1/public/team-slugs/{slug}` answers
`{"address"}`, the team's current slug or its code, and the web app redirects `/t/<old>/...`
there with a permanent redirect, keeping the path and the query. The hold and the redirect end on
the same day, so a slug another team takes is one whose old links have stopped redirecting (and
a slug two teams gave up redirects nowhere). The lookup is public (a slug is in every link
a team shares) and limited to 600 calls a minute per IP. Everything else is keyed by the team's
id: API tokens, posts, public post pages (`/p/<code>`), newsletter and invitation links and
webhooks do not hold the slug and do not notice a change. Post notice mails link to
`/t/<slug or code>/posts/...`, built when they are sent.

Teams: every sign-in gives a user with no team a personal team named after the first word of
their name, owned by them, with its Default social set. The team routes use the session cookie, and the state-changing ones the same origin
check. They only reach the caller's own teams: anything else is `404 {"error":"not_found"}`,
and a role that may not act gets `403 {"error":"forbidden"}`. The last owner cannot be demoted
or leave (`409 last_owner`), and a user's last team cannot be deleted (`409 last_team`).
Deleting a team needs a sign-in from the last 10 minutes. Invitations email a
link to `WEB_URL/invitations/{token}` that works once within 7 days, for the invited email only
(`403 email_mismatch`); only its SHA-256 is stored. An invited email may sign up even with
`REGISTRATION_DISABLED` or outside `SIGNUP_DOMAINS`. Each user sends at most 10 invitations a minute and 50 a day, each
team 50 a day, and one address gets at most 3 a day from one team and 20 a day overall; only
sent invitations count. Re-inviting a pending address replaces its invitation. Each user creates at most 10 teams a day. The daily caps are
counted in Postgres (`rate_limit_hits`), so deletes and restarts do not reset them. Team names are 1 to 60 characters. An invitation dies with its inviter's right to
invite: when they are removed, leave or drop below admin, theirs are deleted.

Social sets group a team's accounts. Names follow the team name rules and are unique among a
team's live sets in any case (`409 name_taken`); a team holds at most 50 live sets
(`409 too_many_sets`). The default set (`is_default`, named "All sets" on a new team) holds every account; it can be renamed but not deleted
(`409 default_set`). Deleting a set needs a sign-in from the last 10 minutes;
it keeps its account links, hidden, so a restore within 30 days brings them back. An hourly
job in brain hard-deletes sets deleted over 30 days ago, one instance at a time (advisory lock).

Posts go to every account of their platform in their social set; Bluesky (300 graphemes, 4
images from public https URLs, a still image over 1 MB shrunk to fit, links become facets) and Threads (500
characters, an emoji counting its UTF-8 bytes, up to 20 JPEG or PNG images or MP4 or MOV videos as a carousel), LinkedIn (3000
characters, up to 20 JPEG, PNG or GIF images, one MP4 video or one PDF as a document, no threads), Facebook (63206
characters, up to 10 JPEG, PNG or GIF images or one MP4 or MOV video) and Instagram (2200
characters, 1 to 20 JPEG images or MP4 or MOV videos, `media_required` without one), YouTube
(one MP4 or MOV video, a title and a description, no threads), X (280 characters as X counts
them, up to 4 images or one GIF or one video, threads) and TikTok (2200 characters, one MP4 or MOV
video or 1 to 35 JPEG or WebP photos, `media_required` without one, no threads) publish today.
Saving with `scheduled_at` makes a post `scheduled`, else `draft`; only those two can change.

**Choosing accounts.** A post (and a post group) takes `account_ids`, the accounts to post to;
absent or `null` means every account of the platform in the set, an account added later
included. Each id must be the team's account of the post's platform in the set, and the list
may not be empty, else `422 invalid_accounts` (`field: "account_ids"`, `social_account_id` the
first bad one). A group gives each post the ids of its platform, and without `platforms` posts
to the platforms of the chosen accounts. Edits, repeats (the copy keeps the choice), the queue,
approvals and the MCP tools take and keep it. A chosen account that leaves the set or is
disconnected before the post goes out gets a `failed` target saying so, so the post names it.
A round at each post's time, and on every whole minute, claims due posts (each once, whichever instance takes it), creates one
target per account and claims each target once, so nothing posts twice; a publish is never
retried. A target cut off mid-publish for 31 minutes (longer than the slowest healthy post: 12 minutes of downloads, 14 of publishing, and a margin) fails as "unknown, check the account".

**Checks before saving.** `POST /posts`, `PUT /posts/{id}`, `POST /post-groups`, both retries
and the MCP tools that share them refuse a post that can never publish, before anything is
stored, with `422 {"error", "platform", "field"}` and, where the check knows them, `part` (the
1-based thread part), `limit`, `actual` and `detail`. Each media
URL and the cover are probed (a ranged GET of the first bytes through the same public-address
checks as publishing, Drive links included, all within 4 seconds) and typed by their magic bytes:
`media_type_not_supported` for a type the platform's publisher does not take (a PDF anywhere but
LinkedIn, a GIF on Instagram, Threads, TikTok or YouTube, a MOV on LinkedIn; a PNG or WebP on
Instagram and a PNG on TikTok pass, since publishing turns them into JPEGs),
`mixed_media` for a video next to other media on Bluesky, Facebook, LinkedIn, X or TikTok (a PDF
on LinkedIn, a GIF on X), `media_too_large` for a GIF over 1 MB on Bluesky or 15 MB on X, an animated WebP or PNG over Bluesky's 1 MB or X's 5 MB, a video over 1 GiB (100 MB on Bluesky, 512 MB on X), or any other file over 100 MB (a
still image over Bluesky's 1 MB or X's 5 MB passes, since publishing shrinks it), `invalid_cover_type` and `cover_too_large` for a
cover, and `cover_needs_one_video` when the one media item is not a video. A TikTok post's
`privacy_level` is checked against each TikTok account of the set (creator info, live, 5
seconds): `tiktok_privacy_not_offered` names the account and carries its
`privacy_level_options`. A probe or a TikTok call that gets no clear answer (unreachable, slow,
not 200 or 206, an unknown type, a daily limit) never refuses: publishing checks again. A retry
checks only a post with a failed target.

**Validate only.** `POST /v1/posts?validate_only=true` and `POST /v1/post-groups?validate_only=true`
take the create's body, run the create's own checks through the same code, create no post, post
group, list entry, media, idempotency record or webhook, and answer `200` (the TikTok privacy
check may renew and save a connected TikTok account's token, as on any save):

```json
{"ok": false,
 "platforms": [
  {"platform": "bluesky", "account_ids": ["..."], "ok": false, "problems": [
    {"code": "too_long", "field": "body", "limit": 300, "actual": 412, "detail": "..."},
    {"code": "too_many_images", "field": "media", "limit": 4, "actual": 7, "detail": "..."}]},
  {"platform": "facebook", "account_ids": ["..."], "ok": true, "problems": []}],
 "problems": []}
```

Every problem of every platform is listed, not only the first, in the order a create checks
them. `code` is the `error` a create answers. `field` is `platform`, `body`, `media`, `thread`,
`first_comment`, `cover`, `tiktok` or `youtube`; `part` is the 1-based thread part and absent
for the post itself; a key the check does not know is left out. `limit` and `actual` come with
`too_long` (in the platform's own unit, which `detail` names), `too_many_images` (media items),
`too_many_parts`, `first_comment_too_long`, `media_too_large` and `cover_too_large` (bytes);
other codes have none. `account_ids` are the set's accounts of that platform (none is not a
problem, as for a create). The top `problems` holds what is wrong with the request as a whole,
in the same shape: `invalid_set` and `no_accounts` (both leave `platforms` empty),
`invalid_override`, `too_many_posts` and a list's `not_found`, `invalid_position` or
`invalid_set`. The post cap and the list are checked whether or not the posts themselves are
valid, and the first such problem is listed. A post with `too_many_images` or `too_many_parts`
has none of its files fetched, so it lists no media type or size problem. `ok` is whether the same request without the flag would create every post. A
body that cannot be read is still `422 invalid_body`, and a flag other than `true` or `false`
`422 invalid_query`. The flag is read from the query only: a body with a `validate_only` key
(what the MCP tools take) is `422 validate_only_in_body` on both routes, whatever its value,
and creates nothing. A read-only token may send it (and is still refused the create), a set
token stays in its set, and an `Idempotency-Key` is ignored.

**One more platform for a saved post.** `POST /v1/posts` with `with_post` (the id of a `draft` or
`scheduled` post of the same set) makes the new post another version of that one: both get one
`group_id`, and a scheduled one takes its repeat rule. `422 invalid_with_post` for any other post,
`422 platform_in_group` for a platform the group has. To take a platform off, delete its post.

**Skip instead of refuse.** `POST /v1/post-groups` takes `"on_invalid": "refuse"` (the default:
one invalid post creates nothing) or `"skip"`: invalid platforms are left out, the rest are
created, and the `201` lists them in `skipped`, each `{"platform","account_ids","ok":false,
"problems":[...]}` as above (`skipped` is `[]` when nothing was left out). When every platform is
invalid, and for a problem of the request as a whole, `skip` answers the same `422` as `refuse`.
An idempotent replay answers the same body, `skipped` included. A response stored for replay
before this version replays as it was stored, without `skipped`.

**Video cover.** A post with exactly one media item, a video, may carry `cover`, a public https
link to a JPEG or PNG fetched at publish time like `media` (Google Drive share links included, same
public-address and magic-byte checks). Only three platforms have an API for it; any other answers
`422 cover_not_supported` (TikTok can only pick a frame, `video_cover_timestamp_ms`, so there is no
image cover there), a post without exactly one media item `cover_needs_one_video`, and a bad link
`invalid_cover`. Instagram: `cover_url` on the Reel's container, JPEG only, 8 MB. Facebook: after
the Reel is published, `POST /{video-id}/thumbnails` with `source` and `is_preferred=true`
(JPEG or PNG, 10 MB; the call Meta's Reels guide points to, whose page does not say it works for
Reels). YouTube: `thumbnails.set` after the upload (JPEG or PNG, 2 MB), which needs a verified
channel. A cover that cannot be downloaded or is the wrong type, or a media item that is not a
video, fails the target before anything is posted. On Facebook and YouTube the cover is set once
after the video is `published`: a refusal leaves the post published and shows as the target's
`cover_error`. Only Facebook's "does not exist", which a Reel can answer for some seconds after it
is published, is tried again (3 more times within 30 seconds). Nothing else is tried again by itself; `POST /v1/posts/{id}/cover/retry` does, with the
cover only, never the video. A post group takes `cover` with a per-platform override
(`overrides.<platform>.cover`, `""` for none).

Instagram trial reels: an Instagram post may carry `instagram`: `{"trial_reel": "SS_PERFORMANCE"}`
or `{"trial_reel": "MANUAL"}` (saved as `posts.instagram`, returned on the post, copied by repeats).
The Reel goes out as a trial reel, shown first only to people who don't follow the account:
`trial_params` `{"graduation_strategy": ...}` on its `REELS` container
([Content Publishing, Trial Reels](https://developers.facebook.com/docs/instagram-platform/content-publishing/)).
With `SS_PERFORMANCE` Instagram shares it to followers if it performs well; with `MANUAL` it stays a
trial until the account shares it in the Instagram app (the API has no call for that, nor a field
that tells a trial's state). A trial reel is one video: several items answer `422
trial_reel_needs_one_video` on save, and an image fails the target at publish before anything goes
out. Another value is `invalid_trial_reel`, another platform `instagram_not_supported`. A group
takes `instagram` for its Instagram post only, with an override (`overrides.instagram.instagram`).
No new permission: the publishing scope the account already has.

**Alt text.** A post (and each thread part) may carry `media_alt`, a list of strings parallel to
`media`: one description per image, in order, at most 1000 characters each (the strictest limit of
the networks that take one), trimmed, no control characters. A shorter list leaves the last images
without; a longer one is `422 invalid_alt_text` (also a control character) and a long text `422
alt_text_too_long`, both on `media_alt` (a thread part's with its `part`). `media_alt` is saved aligned
with `media` (empty when no image has one) and comes back on the post. Left out on `PUT /v1/posts/{id}`,
the texts stored for the same links stay with them, so adding, removing or reordering images keeps each
text with its image; `[]` clears them (a thread part keeps them unless it sends a list). A group takes
`media_alt` like `media`, and an override with its own `media` has its own `media_alt` or none. Sent with
the images to Bluesky (`alt`), X (`POST /2/media/metadata` after the upload), Threads and Instagram
(`alt_text` on the image's container) and LinkedIn (`altText`); Facebook, TikTok and YouTube have none, and
a video's is ignored. A network that refuses the text still gets the post without it (a Threads or
Instagram container, or a LinkedIn post a `400` refused before anything was posted, is made again without
it; X's call comes after the upload and before the tweet), and the target's `alt_error` says so.

**First comment.** A post may carry `first_comment`, text its own account comments right after
the post is saved as published on that target, e.g. for sources and caveats. Only Facebook,
Instagram, LinkedIn and YouTube do; any other platform answers `422 first_comment_not_supported`
(like `thread_not_supported`), and a longer text `422 first_comment_too_long`. Limits, in
characters: Facebook 8000, Instagram 2200, LinkedIn 1250, YouTube 10000. None of the four
documents a number for comments through its API (Google only names `commentTextTooLong`), so these
are the widely reported figures, and a text over the real limit fails as a comment, never as a
post. Blank counts as none. A post group takes it at group level with a per-platform override
(`overrides.<platform>.first_comment`, `""` for none), so a group that includes Bluesky, X, Threads
or TikTok needs `""` there. A group without `platforms` covers every connected platform, so with
a `first_comment` it fails with `first_comment_not_supported` naming the first platform that
cannot take it: pass `platforms`. The comment is posted at most once per target and never retried, since
a retry could comment twice: the target claims it (`comment_status` `posting`) before the call,
then records `posted` with `comment_id` or `failed` with `comment_error`. A refused, timed out or
cut-off comment leaves the post and its target `published` (a cut-off one is failed by the same
sweep that recovers stuck targets, as "unknown, check the account"); the web app shows the error.
Nothing is posted if the target never reached `published`. A takedown deletes the post only: the
platform removes its comments with it. Calls (all with the account's own token): Facebook `POST
/{post-id}/comments` with `message` (the Page token, `pages_manage_engagement`), Instagram `POST
/{media-id}/comments` with `message` (`instagram_manage_comments`), LinkedIn `POST
/rest/socialActions/{post urn}/comments` with `actor` (the member), `object` and `message.text`
(plain text, not escaped; `LinkedIn-Version` `202610`), YouTube `POST
/youtube/v3/commentThreads?part=snippet` with the channel and video ids (`youtube.force-ssl`;
brain waits 10 seconds after the upload first, and a refusal such as `processingFailure` is the
comment's failure). LinkedIn's docs name `w_member_social_feed` for member comments while the
connector asks for `w_member_social`; if LinkedIn refuses, the comment error says so and the
scope needs a decision (it is a separate LinkedIn product permission). Webhook payloads are
unchanged.
Posts of a deleted set are hidden and held back until it is restored. Errors never carry URLs
or tokens. A team has at most 2000 posts that still need something done (drafts, scheduled, queued and failed ones, a post group counting once; `409 too_many_posts`), published and taken-down posts do not count; publish now and take-down are
10 a minute per user. A team publishes at most 100 posts a day, scheduled or now (`429
publish_quota` on publish now); a due post over the limit stays `scheduled` and goes out once
it frees up. A tick claims at most 50 posts, and a team no more than 3 at once (the rest wait `scheduled`, and each post that ends claims its team's next at once, so a burst takes minutes, not a tick each); 8 posts and 8 targets publish at once. The team limit is a database lease (`posts.lease_until`), set for two minutes when a post is claimed and renewed every 30 seconds by the process running it, so it holds across replicas and frees within two minutes of a crash; the 8 posts and 8 targets are per process. A past
`scheduled_at` means now.

A token created with `"read_only": true` (whole-team or set) only reads: every `POST`, `PUT`,
`PATCH` or `DELETE` it sends, and every `/mcp` write tool, is `403 {"error":"read_only_token"}`
before anything runs, except a create with `validate_only`, which creates nothing. A token is
revoked when the member who created it is removed from the team, leaves it, or becomes a plain
member: only an owner or admin may hold one. `GET /v1/posts/{id}` lists the post's `accounts` (id, provider, handle,
display name, target id and status), also before it publishes and has targets.

**The inbox over a token.** A token reads the inbox only when it was made with `"inbox": true` (`POST
/v1/api-tokens`, whole-team tokens only, else `422 inbox_needs_team_token`; the MCP consent page asks).
Every token made before that has it off. Then `GET /v1/inboxes/{id}/items`, `GET` and `PATCH
/v1/inbox-items/{id}`, `GET .../conversation` and `POST .../reply` take it; without it they answer `403
inbox_not_allowed`. It acts for the member who made it: a reply counts in that member's 10 a minute and
carries their name. Three differences from a person: LinkedIn items are not there (LinkedIn's terms),
reading a message does not mark it seen on the sender's phone, and a reply never uses Meta's Human Agent
tag after the 24 hours, because an app wrote it. The AI learns nothing from it.

The media library and snippets are team assets, not set assets: any member reads and writes
them, and so does a whole-team token; a set-scoped token never reaches them (`403
{"error":"team_token_required"}`, like `/v1/uploads`, since its set does not own them), and a
read-only token only reads them. Another team's id is `404`.
Adding a URL to the library stores the URL only, nothing is downloaded.

API token writes (`POST`, `PUT`, `PATCH`, `DELETE`) take an optional `Idempotency-Key` header,
1 to 255 printable ASCII characters (else `422 invalid_idempotency_key`). Keys belong to the
token's team. A retry with the same key, method, path and body gets the first answer again with
`Idempotent-Replayed: true`, or `409 idempotency_in_progress` while the first still runs; the
same key with anything else is `422 idempotency_key_reused`. 5xx and 429 answers are not kept,
so a retry runs again; every other answer is kept for 30 days. A first run unfinished after 10
minutes is taken as crashed and runs again. Sessions ignore the header; so do the two routes whose
answer carries a secret (`POST /v1/api-tokens`, `PUT /v1/team/webhook`), which are never stored,
so neither a replay nor `GET /v1/idempotency/{key}` can hand a secret out.

Connections are the current team's social accounts. Members list them; owners and admins connect,
regroup and disconnect them. Tokens are sealed with `ENCRYPTION_KEY` and never returned. Every
account sits in the team's default set, which `PUT /v1/connections/{id}/sets` cannot drop
(`422 default_set_required`). Bluesky needs no app: brain resolves the handle to a DID
(`public.api.bsky.app`), the DID to its PDS (`plc.directory` or the domain's `did.json`), then
opens a session there with the app password, which is sent only to that PDS over https with
redirects off. A wrong password and an account password get the same `invalid_credentials`. Errors:
`invalid_handle`, `unsupported_pds`, `invalid_credentials` (all 422), `rate_limited`,
`bluesky_unreachable` (502). Attempts count like sign-in: per IP, 5 a minute per user, and 30
a day per user (handles that do not resolve included), 10 a day per account (DID) in one team, and 20 refused passwords a day per
account across all teams, which a team already holding the account is exempt from. The DID
document must list the handle (`alsoKnownAs`), or the answer is `invalid_handle`. Bluesky hosts must resolve to public addresses (`unsupported_pds`), and
responses over 64 KiB are dropped.

Threads (when `THREADS_APP_ID` and `THREADS_APP_SECRET` are set) connects by OAuth. The web app
navigates to `GET /connections/threads/redirect`, which needs an owner or admin of the current
team (5 a minute per user) and sends the browser to `threads.com/oauth/authorize` with the
scopes `threads_basic`, `threads_content_publish`, `threads_manage_replies` and `threads_delete`. The attempt (the state's
SHA-256, the team and the user) is kept in Postgres for 10 minutes and used once; the browser
holds the state in an HttpOnly cookie scoped to `/connect/threads`, compared in constant time.
The callback needs the same signed-in user, still an owner or admin of that team, swaps the code
at `graph.threads.com/oauth/access_token` for a 60-day token (`th_exchange_token`), reads `me`
(id, username, name, picture) and saves a `threads` account in that team's default set; a
reconnect updates the same row. It lands on `{WEB_URL}/app/connections?connected=threads`, or
`?connect_error=` `not_configured`, `unauthorized`, `forbidden`, `rate_limited`, `expired`,
`cancelled`, `threads_failed` or `internal` with `&provider=threads`, never with details. A daily
job extends tokens with 30 days or less left and not yet expired (`th_refresh_token`).

A Threads post is a container (`TEXT`, `IMAGE`, `VIDEO`, or `CAROUSEL` of item containers)
made with `POST {user}/threads`, polled until `FINISHED`, then published with
`threads_publish` after a 30-second wait (a finished text container still failed when published
sooner). Each thread part replies to the one before (`reply_to_id`). The permalink is looked up
after publishing; a failed lookup only leaves the link out. A takedown deletes each part, then
the root (`DELETE /v1.0/{id}`, 100 a day per profile). One post may take up to 6 minutes.
Threads downloads media itself, so brain hands it `{BRAIN_URL}/media/<sealed key>.<ext>`: the
stored file's key sealed with `ENCRYPTION_KEY`, served only while the file is stored (until the
post settles). `BRAIN_URL` must be reachable from the internet for Threads posts with media.

LinkedIn (when `LINKEDIN_CLIENT_ID` and `LINKEDIN_CLIENT_SECRET` are set) connects a member's
own profile through the same OAuth checks as Threads (state cookie `sr_linkedin`, scoped to
`/connect/linkedin`). The app needs the products Sign In with LinkedIn using OpenID Connect and
Share on LinkedIn. The callback swaps the code at `www.linkedin.com/oauth/v2/accessToken` for a
token (about 60 days), reads `GET /v2/userinfo` (`sub`, name, picture) and saves a `linkedin`
account (`external_id` is the `sub`, the author is `urn:li:person:{sub}`) in the team's Default
set. Only partner apps get a refresh token; when there is one it is sealed in the account's
`meta` and a daily job renews tokens with 14 days or less left. Without one the token simply
runs out: the account shows its `token_expires_at`, publishing fails with "Reconnect the account
under Connections" and the member signs in again. Error code `linkedin_failed` besides the
Threads ones.

Company Pages connect through a second LinkedIn app (`LINKEDIN_PAGES_CLIENT_ID` and
`LINKEDIN_PAGES_CLIENT_SECRET`, or the LinkedIn Pages card), because LinkedIn approves the
Community Management API only for an app with no other product. Its token renews with that app, and
each Page is a `linkedin` account whose `external_id` is `urn:li:organization:<id>`.

A LinkedIn post (3000 characters, up to 20 JPEG, PNG or GIF images, one MP4 video, or one PDF; no
threads) goes out with the Posts API (`POST /rest/posts`, `LinkedIn-Version` `202610`, see
`services/connectors/linkedin.rs`): text only, one image as `content.media`, several as
`content.multiImage`, a video or a document as `content.media`. Images go through `POST /rest/images?action=
initializeUpload` and a `PUT` of the bytes; a video through the Videos API (initialize, a `PUT`
per part, finalize, poll until `AVAILABLE`). The text is escaped for LinkedIn's "little" format
(hashtags stay links). A PDF is a document (the swipeable carousel): `POST /rest/documents?action=
initializeUpload`, a `PUT` of the bytes, poll `GET /rest/documents/{urn}` until `AVAILABLE`, then
`content.media` `{id, title}`. The title is the body's first non-empty line cut to 100 graphemes,
else `Document`. LinkedIn takes up to 100 MB and 300 pages; brain does not count pages, so a file
LinkedIn refuses fails the target with LinkedIn's reason. A document post takes exactly one PDF:
a PDF with any other file fails the target ("A LinkedIn document post takes exactly one PDF and
nothing else."), as it is only known once the files are stored (types come from their first
bytes, not their names). Every other platform fails a PDF's target ("Image N is a PDF. Only
LinkedIn posts take a PDF, as a document."). Taking the post down deletes the post URN only; the
document asset stays. The post URN comes from the `x-restli-id` header and is saved first; the
permalink is `https://www.linkedin.com/feed/update/{urn}`. A takedown is `DELETE
/rest/posts/{encoded urn}`. brain uploads the stored bytes itself, so LinkedIn needs no public
media link.

YouTube (when `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` are set, the same Google client as
sign-in) connects one channel per consent through the same OAuth checks as Threads, with its own
redirect URI `{BRAIN_URL}/connect/youtube/callback`, state and cookie (`sr_youtube`, scoped to
`/connect/youtube`), so it never signs anyone in. Add the three YouTube scopes to the OAuth
consent screen and enable the YouTube Data API v3 in the Google Cloud project. The callback swaps
the code at `oauth2.googleapis.com/token`, needs the refresh token `prompt=consent` brings, reads
`GET /youtube/v3/channels?part=snippet&mine=true` (id, title, `@handle`, thumbnail) and saves a
`youtube` account (`external_id` is the channel id) in the team's default set. Google always shows its
account chooser (`prompt=select_account consent`), which lists Brand Account channels too, so
pick the channel there; connect again for another. Error codes `youtube_failed`, `no_channel` (the Google account has no channel) and
`missing_scopes` (granular consent: the token Google returned lacks one of the three scopes, so
nothing is saved) besides the Threads ones. The access token lasts an hour and is stored with its expiry; the
refresh token is sealed in the account's `meta`. Before each publish or take down, a token with
under 20 minutes left is renewed and saved first, and one that ends during a long upload is renewed once and the upload goes on (there is no daily job). A refused refresh
token (revoked access) or a refused call (`401`, `insufficientPermissions`) fails the target with
"Reconnect the channel under Connections".

A YouTube post is one MP4 or MOV video (no threads; `media_required` without one,
`too_many_images` with several). The first line of the body is the title (at most 100
characters, required: `empty_post` without one) and the rest the description (at most 5000
bytes); `too_long` over either, and `invalid_text` for a `<` or `>`, which YouTube refuses. Shorts
are just vertical videos up to three minutes, so there is no separate call. brain downloads the
video into its storage (1 GiB at most) and uploads the bytes itself: `POST
/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status` with the metadata
(`privacyStatus` from the post's settings, `selfDeclaredMadeForKids` `false`), then the bytes to the
session URL from the `Location` header, 8 MiB a `PUT` with its `Content-Range`, each read from storage as it goes (`308` until the last, which answers the video). brain sends the token only to a session URL that is https
on `googleapis.com`. The video id is saved the moment YouTube answers, before anything else; the
permalink is `https://www.youtube.com/watch?v={id}`; no chunk is sent again blindly: after one with no answer or a `5xx`, brain asks the session how far it got (`Content-Range: bytes */total`) and goes on from there, at most 4 times in a row without progress, so nothing posts twice. A YouTube
post may carry `youtube`: `{"privacy"}` (saved as `posts.youtube`, returned on the post), the
video's visibility: `private`, `unlisted` or `public`. Without `youtube`, or without `privacy`,
the video is `private`. Another value is `422 invalid_youtube_privacy`, and other platforms answer
`youtube_not_supported`. A group takes `youtube` for its YouTube post only, with an override
(`overrides.youtube.youtube`). Since 2 November 2026 a project Google has not audited may upload
`unlisted` and `public` videos too; when YouTube still answers `private`, the post says so. Google
counts uploads apart from the rest: 100 a day for the project, shared by every team on the install,
beside 10,000 units a day for the other calls (a first comment costs 50, `commentThreads.insert`);
the audit is only for more than that. When Google answers `quotaExceeded` the target fails with a message saying so. A takedown
is `DELETE /youtube/v3/videos?id={id}` (a video already gone counts as down; a channel connected
before `youtube.force-ssl` was requested must reconnect).

What YouTube's developer policies ask of stored data: a disconnect (also by deleting the team or
the account) ends the grant at Google (`POST https://oauth2.googleapis.com/revoke`), unless another
team has the same channel, and deletes the channel's comments and numbers at once; nothing is kept
for a later connect. Google ends everything that person granted this Google client, so a Drive for
media on the same Google account asks for a reconnect. Comments and video titles are deleted after
30 days, numbers are confirmed every 25 days and emptied when they could not be for 30, and a
channel's name and picture are read again every 25 days, which also finds a channel whose access
was taken away at Google.

TikTok (when `TIKTOK_CLIENT_KEY` and `TIKTOK_CLIENT_SECRET` are set) connects an account through
the same OAuth checks as Threads, with its own redirect URI `{BRAIN_URL}/connect/tiktok/callback`,
state and cookie (`sr_tiktok`, scoped to `/connect/tiktok`). The callback swaps the code at
`open.tiktokapis.com/v2/oauth/token/`, needs the refresh token and all three scopes (error code
`missing_scopes` when the user unticks one; `tiktok_failed` besides the Threads codes), reads
`GET /v2/user/info/` (open id, name, picture) and the account's `@username` from the creator info
call, and saves a `tiktok` account (`external_id` is the open id) in the team's default set. The
access token lasts a day and is stored with its expiry; the refresh token (a year) is sealed in the
account's `meta`. Before each publish, a token with under ten minutes left is renewed and saved
first under a lock on the account row, with the new refresh token saved in the same transaction (there is no daily job). A refused refresh
token or a refused call (`401`, `access_token_invalid`, `scope_not_authorized`) fails the target
with "Reconnect the account under Connections".

**TikTok settings.** TikTok's Content Sharing Guidelines for Direct Post make the user choose
how a post goes out, so a TikTok post may carry `tiktok`: `{"privacy_level","allow_comment","allow_duet","allow_stitch","commercial_content","your_brand","branded_content","ai_generated"}`
(saved as `posts.tiktok`, returned on the post; every switch defaults to off). `privacy_level` is
required, has no default, and must be one of the account's `privacy_level_options`
(`GET /v1/connections/{id}/tiktok`); brain checks the four known values on save
(`tiktok_privacy_required`, `invalid_tiktok_privacy`) and that the account is offered the chosen
one at publish, failing the target before anything is sent otherwise. Comment, duet and stitch map
to `disable_comment`, `disable_duet` and `disable_stitch`, and stay off when the creator turned
them off in TikTok; a photo post has no duet or stitch. The disclosure is `commercial_content`
with `your_brand` ("Promotional content", `brand_organic_toggle`), `branded_content` ("Paid
partnership", `brand_content_toggle`) or both: the switch needs one of them
(`tiktok_disclosure_incomplete`), the two need the switch (`invalid_tiktok_disclosure`), and branded
content cannot be `SELF_ONLY` (`tiktok_branded_content_private`). `ai_generated` sends `is_aigc`
(in `post_info` for a video, beside it for photos, as TikTok documents it). Other platforms answer
`tiktok_not_supported`. A group takes `tiktok` for its TikTok post only, with an override
(`overrides.tiktok.tiktok`). The video length against `max_video_post_duration_sec` is not
checked by brain (it does not read the video); TikTok refuses a longer one.

A TikTok post is one MP4 or MOV video, or 1 to 35 JPEG or WebP photos (no threads, no text-only
posts: `media_required` without media; the caption is the body, at most 2200 UTF-16 code units, so an emoji counts two). brain
does not upload: TikTok downloads the media from brain's unguessable `/media/` links
(`PULL_FROM_URL`, so the media domain must be verified under the TikTok app's URL properties).
The post is `POST /v2/post/publish/video/init/` (or `content/init/` for photos, with the first
line of the body as the photo title) as a direct post, then the publish status is asked every
three seconds for up to 4.5 minutes until TikTok says `PUBLISH_COMPLETE` (or `FAILED`, with its
reason); a status call that errors is asked again, since the post already exists, and after the
4.5 minutes the target fails with "check the account before posting again". A post without `tiktok` settings (made through the API) goes out with the most
public privacy level the account is offered and comments, duets and stitches off. Until TikTok audits the app, it only lets it post privately
(`SELF_ONLY`) and from private accounts: when TikTok refuses a level for that reason and offers
`SELF_ONLY`, the init is asked again with it (the refused one made no post); the video then has
no public id and no link (a branded content post is never asked again, it cannot be private). The saved
id is the publish id; the permalink is `https://www.tiktok.com/@{username}/video/{id}` when the
video is public. TikTok gives apps no way to delete a post, so a take down fails with a message
that says to delete it in the TikTok app and the post stays `published`.

Pinterest (when `PINTEREST_APP_ID` and `PINTEREST_APP_SECRET` are set) connects an account through
the same OAuth checks as Threads, with its own redirect URI
`{BRAIN_URL}/connect/pinterest/callback`, state and cookie (`sr_pinterest`, scoped to
`/connect/pinterest`). The callback swaps the code at `POST api.pinterest.com/v5/oauth/token`
(HTTP Basic with the app id and secret, `continuous_refresh=true`), needs the refresh token and
all five scopes (error code
`missing_scopes` when one is missing; `pinterest_failed` besides the Threads codes), reads
`GET /v5/user_account` (id, username, name, picture) and saves a `pinterest` account
(`external_id` is Pinterest's id) in the team's default set. Pinterest lists `boards:write` beside
the others for creating a pin, so brain asks for and requires it; brain never creates or changes a board. The
access token lasts 30 days, the refresh token 60 days from the last refresh: a token with under an
hour left is renewed before a call under a lock on the account row (the refresh token Pinterest
sends back is saved in the same transaction), and a daily job renews every account with 10 days or
less left, so an account nobody posts to does not lose its refresh token. A refused refresh, or a
`401`, flags the account for a reconnect.

**Pinterest settings.** A Pinterest post is a pin: the body is the description (at most 800
characters), the media 1 to 5 JPEG or PNG images (2 or more make a carousel; a WebP is turned
into a JPEG) or one MP4 or MOV video, never both (`media_required` without any; no threads, first
comment or cover). The post may carry `pinterest`: `{"board_id","title","link"}` (saved as
`posts.pinterest`, returned on the post): `board_id` is one of the account's boards
(`GET /v1/connections/{id}/pinterest/boards`), else the account's default board (`PUT
/v1/connections/{id}/pinterest`, kept across a reconnect); `title` at most 100 characters
(`pinterest_title_too_long`); `link` an http or https address of at most 2048 characters
(`invalid_pinterest_link`); a board id that is not digits is `invalid_pinterest_board`. A post
with no board named, for a set that holds a Pinterest account with no default board, is
`422 pinterest_board_required` naming that `social_account_id`. The pin's alt text is the first
non-blank alt text of its images, cut to Pinterest's 500 characters (a pin has one: a second
text, or the cut, is noted in the target's `alt_error`). A board id belongs to one account, so a post for several Pinterest accounts should name none and use each account's default board. Other platforms answer
`pinterest_not_supported`. A group takes `pinterest` for its Pinterest post only, with an override
(`overrides.pinterest.pinterest`). Feeds cannot post to Pinterest (an item has no image).

Images are not uploaded: Pinterest downloads each from brain's unguessable `/media/` links
(`image_url`, or `multiple_image_urls` for a carousel), in the `POST /v5/pins` call. A video is
registered (`POST /v5/media`), uploaded as a form to the storage address Pinterest names (a
streamed file read from brain's store, no bearer token sent there), asked about
(`GET /v5/media/{id}`) every three seconds for up to four minutes until it is processed, then
pinned (`media_source` `video_id`, with a cover taken from the first second); a video that is
still processing then fails the target with nothing posted. The saved id is the pin id and the
permalink `https://www.pinterest.com/pin/{id}/`. A take down is `DELETE /v5/pins/{id}` (a pin
already gone counts as down). A `429` fails the target as "nothing was posted" and so gets the
one automatic retry; a `403` naming a scope asks for a reconnect.

Pinterest has no comment or message API brain can poll, so there is no inbox or automation for
it. **Access tiers.** A new Pinterest app has Trial access, which is not live: every pin or board
it creates is only visible to the account that made it, and a Trial app may make 1,000 requests a
day and 300 writes (pin creates and deletes) a day in all, for every user of the app. Standard
access (an upgrade request with a screen recording of the OAuth flow and a pin made through the
app) makes pins public and limits writes to 100 a minute per user. Brain's calls are the same in
both; only Pinterest's rules differ.

Mastodon needs no app credentials: it is always offered
(`GET /v1/connections/providers` says `configured: true`), and SocialReins registers itself on
each server the first time an account there is connected (`POST /api/v1/apps`, client name
`SocialReins`, website `https://socialreins.com`, redirect `{BRAIN_URL}/connect/mastodon/callback/{server}`).
The client id and the sealed secret are kept per server in `mastodon_apps` and reused by every
later connect on that server (a changed `BRAIN_URL` or a new set of scopes, `mastodon_apps.scopes`, registers again; a server that no longer
knows the app, `invalid_client` at the code swap, has its row dropped so the next connect
registers again). `GET /connections/mastodon/redirect?host=` takes the server as typed
(`mastodon.social`, `https://mastodon.social/@ann` or `@ann@mastodon.social`) and normalises it:
lower case, IDNA (punycode), no scheme, path, port or userinfo, never an address literal,
`localhost` or a name without a dot (`invalid_host`). Each attempt counts against daily caps of
30 per user and 20 per team and server (`rate_limited`), before any call to the server. Every
call to a server goes through `PublicOnly` (a name that resolves to a private, loopback or
reserved address is refused, and brain connects to exactly the checked addresses), with redirects
off, and reads at most 1 MB of an answer. The server must answer `GET /api/v2/instance` as
Mastodon does (a `domain` and `configuration.statuses`; else `not_mastodon`). Then the shared
OAuth flow runs with PKCE: the server, the client id, its limits and the verifier are sealed
together with the state (`sr_mastodon` cookie scoped to `/connect/mastodon`), and the callback
swaps the code at `POST /oauth/token`, reads `GET /api/v1/accounts/verify_credentials` and saves
a `mastodon` account: `external_id` `<account id>@<server>`, `handle` `@user@server`, the name
and picture, `meta.host` the server and `meta.limits` its limits (answered as `mastodon_limits`,
`{"max_characters","max_media_attachments","image_size_limit","video_size_limit"}`, on
`GET /v1/connections`, for the composer). The `profile` scope needs
Mastodon 4.3 or later. Mastodon tokens do not expire, so there is no renewal; a token the server
refuses (`401`) fails the target and flags the account for a reconnect. Other fediverse servers
that copy the API may work but are not promised.

**Mastodon posts.** A status is the body with up to 4 JPEG, PNG, WebP or GIF images, or one MP4 or
MOV video or GIF (a GIF goes alone: Mastodon makes it a video), public, with no thread, first
comment or cover. Saving holds a post to Mastodon's defaults: 500 characters, where a link counts
23 and a mention of `@user@server` counts as `@user` (`post::mastodon_length`), 4 media, images
16 MB (a larger still image is shrunk when it publishes) and a video 99 MB. Each server's own
limits (`configuration.statuses.max_characters`, `max_media_attachments`,
`configuration.media_attachments.image_size_limit` and `video_size_limit`) are read at connect
and again daily (the `tokens` job, `http::handlers::mastodon::refresh_limits`), and publishing holds
a status to them before anything is uploaded; a server that still refuses it (`422`) fails the
target with its own reason, and a `429` as "nothing was posted". Each file is uploaded with its
alt text (`POST /api/v2/media`, `description`), every upload first, then each one still
processing is asked about (`GET /api/v1/media/{id}`, `206` while it works) every two seconds for
up to three minutes (more for a large video). The status is `POST /api/v1/statuses` with
`visibility: public` and an `Idempotency-Key` of `socialreins-<target id>`, so a repeat of the
same target cannot post twice. The saved id is the status id and the link the status's `url`. A
take down is `DELETE /api/v1/statuses/{id}` (a status already gone counts as down).

**Mastodon inbox.** Every 5 minutes brain reads the account's mentions
(`GET /api/v1/notifications?types[]=mention&include_filtered=true`, scope `read:notifications`) into
the inbox: a reply to one of its statuses is a `comment`, any other a `mention`. A private mention
(`visibility: direct`) is a `dm`, in the conversation with whoever wrote it. Mastodon filters the
private mentions of people the account does not follow by default, so filtered ones are read too,
except from an account the server's moderators limited; anything else that was filtered is left out.
A `dm` is answered in private (`direct`), by a person only: automations and broadcasts leave it
alone. Everyone a private reply names with `@` can read it. The first read goes back 7 days; later ones ask for what is newer than the
last one read (`min_id`), so none is skipped. While an item is unanswered the account's newest
statuses are read too, and a reply or message it wrote on Mastodon answers the item. A reply sent from here is
as visible as the status it answers, starts with its author's `@handle` unless the text already
names them (it counts against the server's limit, else `too_long`), and carries an
`Idempotency-Key` made of the item and the text, so trying the same reply again cannot post it
twice; `mastodon_unsure` says it may be up. An account connected before this scope was asked for
answers `replies_denied` on `GET /v1/connections` until it is connected again; posting and stats
do not need it. Nothing is liked here yet.

Automations on Mastodon take `comment_received` and `mention_received` with every condition, and
answer with a public reply (plain or AI), `tag_contact`, `assign`, `notify_team` or
`stop_automations`. With only Mastodon accounts in scope, any other trigger is refused at save and in
"Test this automation" (`mastodon_unsupported_trigger`), and so are a DM (`mastodon_no_dm`) and a like
or hide (`mastodon_replies_only`); on a scope with other networks they are skipped per item, and the
fallback public reply answers for the DM. Never answered: what an account's first read finds,
anything older than a day when first read, a bot's post (`account.bot`), a reply already answered on
Mastodon, and any connected Mastodon account, found by its handle since each server has its own id for
the same person (`own_account`, `connected_account`).

Telegram needs no app of ours and has no OAuth: a team makes a bot with @BotFather, adds it to
its channel or group, and connects the chat with `POST /v1/connections/telegram`
(`{"bot_token","chat"}`, owner or admin). Both are checked for shape before anything leaves brain
(`invalid_token`: not `<digits>:<secret>`; `invalid_chat`: neither `@username`, a `t.me/username`
link nor a numeric chat id), then the Bot API is asked three things: `getMe` (`invalid_token` when
Telegram does not know the token), `getChat` (`chat_not_found`; `chat_not_supported` for a private
chat with a person) and `getChatMember` for the bot itself (`bot_cannot_post`). In a channel the
bot must be an administrator with the right to post messages. In a group an administrator always
may send, and so may a plain member unless the group's default permissions, or the bot's own
restrictions, hold back text, photos or videos. A private channel or group has no username and is
named by its numeric id (`-100...`). The account is a `telegram` one in the team's default set:
`external_id` is the chat id, `handle` the chat's `@username` when it has one, `display_name` its
title. `avatar_url` is always null: a chat photo can only be read through a file link that holds
the bot token, so none is fetched. The token is sealed like every credential, is in no answer, no
error and no log line (the Bot API puts it in the path of every call, so request addresses are
never logged or returned, and Telegram's own words are stripped of it before they are stored), and
does not expire. One bot can serve several chats; each chat is its own account, and connecting a
chat again replaces its token and clears a reconnect flag. Attempts count like the Bluesky
connect: per IP, 5 a minute per user, and 30 a day per user (an outage is not counted).

A Telegram post is plain text (no `parse_mode`, so nothing in it is read as markup) of at most
4096 characters, counted in UTF-16 code units (an emoji is two), with up to 10 JPEG, PNG or WebP
images or MP4 videos (a WebP becomes a JPEG; a GIF or MOV is `media_type_not_supported`; a video
over 50 MB is `media_too_large`; a still image over 10 MB is shrunk when it publishes). There are
no threads, first comments, covers or alt texts. Text alone is `sendMessage`; one file is
`sendPhoto` or `sendVideo` with the text as its caption; 2 to 10 files are one album
(`sendMediaGroup`) with the caption on the first. Files are uploaded from brain's store, never
given to Telegram as links. A caption takes 1024 characters: a longer text goes out as its own
message, a reply to the (first) media message. If Telegram refuses that text, the media is deleted
again and the target fails with nothing left up; a short flood limit on it is waited out in place.
The target's `remote_id` holds every message id the post made, comma separated, and its
`remote_url` is `https://t.me/<username>/<first message id>` for a chat with a username; a private
chat has no public link, so it is null. A `401`, a bot that was removed from the chat and a lost
right to post fail the target with a message that asks to connect the chat again, and flag the
account `reconnect`. A flood limit (`429`, with Telegram's `retry_after` in the message) fails the
target as "nothing was posted" and so gets the one automatic retry. A call Telegram never answered,
or answered with a server error, "may have posted" and is not retried. A take down deletes every message of the post
(`deleteMessage`, the newest first; one already gone counts as down). Telegram lets a bot delete a
message only for 48 hours after it was sent: after that the take down answers
`422 takedown_failed` with Telegram's reason and the post stays as it is. Telegram has no comment
or message polling here, so there is no inbox, automation or analytics for it.

X (when `X_CLIENT_ID` and `X_CLIENT_SECRET` are set) connects an account through the same OAuth
checks as Threads (state cookie `sr_x`, scoped to `/connect/x`), as a confidential Web App client
with PKCE. The app needs User authentication settings with read and write permission and the
redirect URI above. `GET /connections/x/redirect` makes a fresh code verifier and keeps it with
the state, sealed with `ENCRYPTION_KEY` like the tokens (the URL carries only its S256
challenge). The callback swaps the code and the verifier at `POST api.x.com/2/oauth2/token` with
the client id and secret in HTTP Basic auth, reads `GET /2/users/me` (id, username, name,
picture) and saves an `x` account (`external_id` is the user id, `handle` the username) in the
team's default set. Error codes `x_failed` and `missing_scopes` (the consent screen let the user
untick a scope, so nothing is saved) besides the Threads ones.

An access token lasts two hours and is stored with its expiry; the refresh token is sealed in the
account's `meta`. X refresh tokens are single use, so renewing locks the account row
(`SELECT ... FOR UPDATE`) and saves the new access and refresh token in the same transaction: two
publishes renewing at once call X once and both use the result. A response without a new refresh
token keeps the current one. A token with under 15 minutes left is renewed before a publish, before
each part of a thread and before each delete of a take down (a post can take minutes, so a long
run never reuses a token that ran out), and a job every 15 minutes (one instance at a time, advisory lock) renews tokens with
30 minutes or less left. A refresh X refuses (revoked access, a spent token) sets `meta.reconnect`;
the account then fails every publish with "Reconnect the account under Connections" without
calling X, `GET /v1/connections` shows `reconnect: true`, and connecting it again clears the flag.
A network or server error while renewing changes nothing. If the process dies between X's answer
and the commit, the new refresh token is lost and the account asks for a reconnect.

An X post (280 weighted characters, up to 4 JPEG, PNG or WebP images, or one GIF, or one MP4 or
MOV video, not a mix; threads of up to 25 follow-up posts) goes out with API v2
(`services/connectors/x.rs`). Length is counted the X way (`socialreins_core::post::x_weight`): most
Latin, Greek and Cyrillic characters count 1, CJK and emoji 2, every link 23. The count is
conservative: a bare domain counts as a link even where X would not, so a post may be refused
(`too_long`) that X would take, never the reverse. A text over 280 is held to an account's plan: the
user's setting (`PUT /v1/connections/{id}/plan`, kept across reconnects and token renewals) when there
is one, else the `subscription_type` X reported at connect or at the next renewal; an account with
neither counts as free. Media is uploaded first with
`POST /2/media/upload/initialize` (`media_type`, `total_bytes`, `media_category` `tweet_image`,
`tweet_gif` or `tweet_video`), one `POST .../{id}/append` per 4 MB chunk (multipart, `segment_index`
and `media`), `POST .../{id}/finalize`, and `GET /2/media/upload?command=STATUS` until a video is
processed; images are at most 5 MB (a larger still image is shrunk first), a GIF 15 MB, a video 512 MB, each chunk read from storage as it goes. Then
`POST /2/tweets` with `text`, `media.media_ids` and, for a thread part, `reply.in_reply_to_tweet_id`
set to the part before it. Each tweet id is saved the moment X answers, before the next part is
sent; a part that fails keeps the ones before it up, and nothing is retried. The permalink is
`https://x.com/{username}/status/{id}`. A takedown is `DELETE /2/tweets/{id}` per part, last
first, then the root (a tweet already gone counts as down). X bills API use by credits: when X
answers `402`, or an error whose type, title or detail speaks of credits, the target fails with
"X says this app is out of API credits ... Add credits in the X developer console". A `429`
fails it with the reset time from `x-rate-limit-reset` ("resets at 2026-11-04 12:30 UTC. It was
not retried."), and a `429` of type `usage-capped` says the usage cap is reached. A `403` shows X's
own reason (for example duplicate content). A `401` is a dead token and asks for a reconnect.

Automation flows: an automation holds either `actions` (all sent at once, as before) or `steps`,
never both (`422 actions_and_steps`; neither is `invalid_actions`). `steps` is an ordered list
of 1 to 10 of `{"type":"send_dm","text","buttons":[{"label","payload"}]}`,
`{"type":"reply_publicly","text"}`, `{"type":"wait","minutes"}` (1 to 10080, 7 days) and
`{"type":"tag_contact","tag"}` (tags the author's contact as the action does; whatever comes
of it, the flow goes on). A flow never starts or ends with a `wait` and holds at least one
send, a step must be one the trigger takes (`reply_publicly` and
`{page}` for `comment_received` and `mention_received` only), and `fallback_public_reply` is
for `actions` only (`422 invalid_steps`, `invalid_text`, `invalid_fallback`). `buttons` are
optional, at most 3, with a `label` of 1 to 20 characters (trimmed) and a `payload` of 1 to 64
of `a-z`, `0-9`, `_` and `-`. A flow answers with `actions: []`; an automation with actions
with `steps: null`.

A run goes through the steps in order. At a `wait` it is stored `waiting` with `step_index`
(the wait) and `resume_at`, and a tick every minute (`automations::tick`, its own advisory lock,
100 runs a round) takes it up from the next step once that time has come. The first send that
is skipped or fails (say `dm_not_allowed`, or `outside_window` when the wait outlasted Meta's
24 hours) ends the run with that status and reason, and the later steps never run; a run whose
every step went out is `sent`. `results` holds one entry per send tried, in order, and
`step_index` the last step tried. An item still runs an automation once, and each step is
claimed before it is sent and never retried: a run cut off mid-send fails as `interrupted`.
The daily cap of 500 counts each send step, and a step past it ends the run `skipped:
daily_cap`. Switching a flow off, changing its steps or deleting it ends its waiting runs
(`skipped: automation_changed`; a delete removes them with the automation); switching it on
again brings none back. A run also keeps the hash of the steps it started on
(`automation_runs.steps_hash`) and checks it, and that the flow is on, before every step and
before it parks, so a run caught mid-flight by a change ends the same way and never sends a
step of the new list. The tick holds its lock for the claim only, starts the runs it took for
at most 5 minutes and hands the rest back to `waiting`; a run taken up and never started is
put back by the stuck-run sweep, not failed. On Facebook and Instagram a comment takes one private reply, so a second
`send_dm` in a `comment_received` flow ends the run as `already_replied`.

Buttons go out as quick replies on Messenger and Instagram (`title` the label, `payload` the
payload). A click comes back through the webhook as a DM item with `button_payload`, and runs
the `button_clicked` automations whose `payloads` hold it (conditions: the scope and
`payloads`; `send_dm` only), never `dm_received` ones, like a story reply. Bluesky has no
buttons: the labels follow the text as numbered lines ("1. Label"), and an answer there is an
ordinary DM, so match it with a `dm_received` automation and `keywords`, not with a button.

Meta (when `META_APP_ID` and `META_APP_SECRET` are set) connects Facebook Pages and the
Instagram professional accounts linked to them with one Facebook Login, through the same OAuth
checks as Threads (state cookie `sr_meta` scoped to `/connect/meta`). The dialog is
`www.facebook.com/{META_GRAPH_VERSION}/dialog/oauth` (default `v26.0`) with the publishing scopes
(`pages_show_list`, `pages_read_engagement`, `pages_manage_posts`, `business_management`,
`instagram_basic`, `instagram_content_publish`, `instagram_manage_contents`) and those comment
automations will need. The callback swaps the code for a short-lived user token, then a
long-lived one (`fb_exchange_token`), and reads `me/accounts` (up to 1000 Pages, following the
cursor). Accounts the team already has get the new Page token at once. When anything is left,
the Pages with their tokens are sealed with `ENCRYPTION_KEY` for 15 minutes (one pick per user
and team) and the browser lands on `?pick=meta`, where web lists them from
`GET /v1/connections/meta/pick` and connects the chosen ones with `POST`. A Page becomes a
`facebook` account holding the Page token; an Instagram account becomes an `instagram` account
holding its Page's token with `meta.page_id`. Both have no expiry: Page tokens from a long-lived
user token do not expire, so there is no refresh job, and reconnecting renews them. Errors:
`meta_failed` and `no_pages` besides the Threads codes.

Facebook posts go to the Page: text to `{page}/feed`, one image to `{page}/photos`, several as
unpublished photos attached to one feed post, one video as a Reel (`video_reels` start, upload
from its URL to `rupload.facebook.com`, poll, finish); a video cannot be mixed with other media.
Instagram posts are a container (`image_url`, `REELS` for one video, a `CAROUSEL` of `IMAGE`
and `VIDEO` items for several), polled until `FINISHED`, then `media_publish`; the permalink is
looked up after. Both fetch media from brain's `/media/` link, take no thread parts
(`thread_not_supported`), and come down with `DELETE /{id}` on the Page token. One post may take
up to 7 minutes.

Meta's inbox (`POST /webhooks/meta`, `app/src/services/meta_inbox.rs`): Facebook Page comments (`feed`,
`item=comment`, `verb=add`, replies to comments included) and Messenger messages
(`entry.messaging`), and Instagram `comments` and `messages`, are stored in `inbox_items` for
every connected account named by the entry (a Page id for `facebook`, the Instagram account id
for `instagram`), in every team that connected it. The unique key is the account and the
comment or message id, so a repeated delivery adds nothing. Skipped: unknown accounts, what the
account wrote itself (its id is the entry's, or `is_echo`), and events that are not comments or
messages. A comment's `parent_remote_id` is the post (or the comment it answers) and
`root_remote_id` the post, so conditions and web can tell which post; a DM's `convo_id` is the
sender's id. Names, the Instagram link and automations come after the `200`: a DM sender's
profile is read once, an Instagram comment's link is the media permalink, and new items run
the team's automations. An Instagram message with `reply_to.story` is stored as a DM with
`story_reply` set (and the story's `id` and `url`); it runs `story_reply` automations, not
`dm_received` ones. Connecting (and reconnecting) a Page calls `POST {page}/subscribed_apps`
with the fields of `WEBHOOK_FIELDS` (`pages_manage_metadata`); a refusal never fails the
connect, it is logged and kept as `webhook_error` on the connection. When that list grows, the
hourly read subscribes the Pages connected before again. Disconnecting the last
account of a Page (in any team) unsubscribes it, best effort. Replies: a comment gets a public
reply (`{comment}/comments` on Facebook, `{comment}/replies` on Instagram), a DM item a message
from the Page (`{page}/messages`, `recipient.id`, `messaging_type=RESPONSE`, within 24 hours of
the person's last message; Instagram goes through its linked Page). An automation's `send_dm`
on a comment is Meta's private reply (`recipient.comment_id`): within 7 days of the comment and
once per comment. Neither is ever retried. Reasons not sent: `outside_window`, `already_replied`,
`dm_unavailable` (these skip the DM and let the fallback public reply go), `rate_limited`.
Opening a DM item in the reader marks the conversation seen on Messenger or Instagram
(`sender_action=mark_seen` on `{page}/messages`, the same call for a linked Instagram account):
at most once a minute for a conversation, never from a list, and in the background, so a refusal
is logged and never fails the read. A permission the account's token lacks (an account connected
before messaging, or one a person unticked) is logged once and left alone for that account for
the day.
A message with `message.quick_reply.payload` (a click on a quick reply button) is stored as a DM
with `button_payload` set (at most 200 characters); it runs `button_clicked` automations, not
`dm_received` ones.
Permissions: `pages_manage_metadata` (subscribe), `pages_read_user_content` and
`pages_read_engagement` (comments), `pages_manage_engagement` (Facebook public reply),
`pages_messaging` (Messenger messages and private replies), `instagram_manage_comments`
(Instagram comments and replies), `instagram_manage_messages` (Instagram messages).

Threads' inbox (`app/src/services/threads_inbox.rs`): replies to a connected profile's posts (`comment`) and
public posts that tag it (`mention`) are polled into `inbox_items` (unique on the account and the
reply's id), since Threads delivers webhooks only to an approved app. A fast pass every 5 minutes
reads the last 2 days of the profile's posts that have replies (`/{user}/threads`, then
`/{post}/conversation`) and its mentions (`/{user}/mentions`); an hourly pass reads the whole 7
days again (gap recovery) and probes `/{user}/replies` for the permission; a new connection reads
7 days once and stores every item as already automated, and so is anything older than a day when
first read, so no automation answers old items. A pass reads the 10 newest of those posts first and the
others in turn, at most 40, so one it had no time for is read by a later pass. A reply to a post older than 7 days is not read. A reply is kept when it is directly under the
post or under one of the profile's own replies (`is_reply_owned_by_me`), and the profile's own
are skipped. Threads names an author by username only, so the username is the contact's key (a
private profile is its own contact). `threads_read_replies` reads replies and
`threads_manage_mentions` mentions; an account connected before them gets `replies_denied` on its
connection (the web says "reconnect to enable replies") and is left alone until it reconnects.
Replies go out as posts with `reply_to_id` (500 characters, an emoji counted as its UTF-8 bytes,
about 30 seconds like any Threads post), once, never retried. `POST /v1/inbox-items/{id}/actions`
with `hide_reply` or `unhide_reply` (owners and admins, confirmed and logged) calls
`/{reply}/manage_reply` for a reply directly under a post of the profile. Threads has no
direct messages and apps cannot like, repost, follow, mute or block there: a DM is refused
(`threads_no_dm`) and any other action `threads_no_action`. `GET /v1/inbox-items/{id}/thread` reads
the posts above a reply or mention live. Refusals say what to do: `threads_reconnect_required`,
`threads_permission_missing`, `rate_limited`, `threads_failed`. Permissions in the connect flow:
`threads_basic`, `threads_content_publish`, `threads_manage_replies`, `threads_delete`,
`threads_read_replies`, `threads_manage_mentions`, `threads_manage_insights`.
Automations on Threads take `comment_received` and `mention_received` with every condition (post
ids as Threads media ids, keywords, first reply of a person, weekdays and hours, language, link,
question, mood), and these actions: a public reply (plain or AI, 500 bytes with an emoji counted
whole), `hide_comment` (a reply directly under our post, else `threads_nested`), `tag_contact`,
`assign`, `notify_team`, `stop_automations`. A DM or private reply is refused at save and in
"Test this automation" (`threads_no_dm`), a like too (`threads_no_like`), any other trigger
`threads_unsupported_trigger`. On an account scope with other networks they are skipped per item
with the same reasons. The loop guard finds a Threads author by handle (Threads gives no author
id): a reply from any connected Threads account, of the team or another, is `own_account` or
`connected_account`. A mention whose post only its own author takes replies to is skipped
`threads_replies_closed`. "Test this automation" cannot judge two things a run can: whether a
reply is nested (it assumes directly under the post) and a mention's reply control. The handle the
loop guard matches is read again every hour. The pause switch, cool-down, daily caps and run log apply as everywhere.

Webhooks: a team may set one public `https://` URL (at most 2000 characters, no credentials,
not `localhost` or a private address). Each post target fires `post.target.publishing` when it
is claimed, then `post.target.published`, `post.target.failed` or `post.target.deleted`, at most
once each for every try (a retry, by hand or the automatic one, fires `publishing` again and then
its own outcome), so a post that went out to some accounts and not others shows as one event per
account, and a consumer can tell a leg on its way from one still scheduled. Every delivery is a `POST` of
JSON with these headers: `SocialReins-Event` (the type), `SocialReins-Delivery` (the delivery
id, the same on retries) and `SocialReins-Signature: t=<unix seconds>,v1=<hex>`. The body:

```json
{"id": "<delivery id>", "type": "post.target.published", "created_at": "<time>",
 "data": {"post_id": "...", "post_number": 48213, "group_id": null, "target_id": "...", "social_account_id": "...",
          "platform": "bluesky", "status": "published", "remote_url": "https://...", "error": null}}
```

A 2xx answer within 10 seconds counts as delivered; redirects are not followed and the body is
not read. Otherwise brain tries again after 1 minute, 5 minutes, 30 minutes, 2, 6, 12 and 24
hours, then gives up. A round every minute sends what is due for up to 45 seconds, the teams taking
turns: up to 50 deliveries at once, then up to 10 at a time per team. A receiver that takes over 2 seconds,
answers 429, or fails more than 1 in 10 tries or over half of a batch, gets the rest from the next round on. A
`Retry-After` (seconds or a date) with a 429 or 503 holds everything queued for that receiver that long, for an hour
at most, and never brings a retry forward; events over a day old are not held. A delivery can arrive more
than once, always with the same `SocialReins-Delivery` id. Brain only connects to public addresses, checked when the name resolves.
`group_id` ties the posts of one `POST /v1/post-groups` call and is `null` for a single post. To verify a delivery, compute HMAC-SHA256 with
the whole secret (`whsec_...`) as the key over `<t>.<raw body>` and compare it with `v1`;
refuse a `t` more than 5 minutes old:

```python
import hashlib, hmac, time
t, v1 = (p.split("=", 1)[1] for p in header.split(","))
mac = hmac.new(secret.encode(), f"{t}.".encode() + raw_body, hashlib.sha256).hexdigest()
assert hmac.compare_digest(mac, v1) and abs(time.time() - int(t)) < 300
```

## Rate limits

Short bursts (sign-in links, invitations, exports, uploads, the contact form, review login,
publish calls, public pages, API tokens) are fixed windows kept in Postgres, table
`rate_limit_windows`: one row per bucket (the limit's name and the network, user, team or token it
counts) with the window's start and its count. A check is one atomic upsert under the row lock, so
every replica counts the same window and two cannot both pass the cap; the window starts at its
first hit, a refused check counts but does not move it, and the window rolls when it ends. A
database error allows the request and logs a warning, so a limiter that cannot be read never stops
traffic. Rows are swept a day after their window began. A request with no client address (a server
with no socket peer) is counted per instance. The daily caps stay rows in `rate_limit_hits` (see
Teams), so deletes and restarts do not reset those either. Every number is per limit and unchanged,
and each route documents its own.

## Inbox retention

Inbox items are kept for `INBOX_RETENTION_DAYS` days (365 by default, `0` keeps everything). Once a
day brain deletes the items created longer ago than that, 1000 rows a statement, each in its own
short transaction under its own advisory lock, so a large delete never holds a long transaction
and two instances never delete the same batch (a run that finds the lock held stops early and the
other carries on). Only the items and what belongs to them go: their replies (`inbox_replies`),
automation runs and automation misses cascade. Contacts and their tags, notes and opt-outs stay,
as do posts and media, and the inbox lists and counts read whatever remains. Action history
(`inbox_actions`) keeps its rows with the item unset. A person whose items all aged out is still
a contact, with the profile of their newest item.

## Feeds

A feed (`/v1/feeds`) is an RSS 2.0 or Atom URL whose new items become posts on their own. Every
member and a read-only token read feeds; only owners, admins and full tokens write them, since a
feed posts without anyone looking. A set token sees and writes the feeds of its own set.

- `url`: a public `https://` URL up to 2048 characters, no user or password. `platforms`: not
  empty, each one the set has an account for; TikTok and YouTube are refused (an item has no
  video). `template`: 1 to 2000 characters, default `{title}\n{link}`, with `{title}`, `{link}`
  and `{summary}` (the item's description as plain text, 300 characters at most). `mode`:
  `draft`, `queue` or `now`. At most 20 feeds per team.
- Adding a feed (or giving one a new `url`) reads it once. One that cannot be read or parsed is
  `422 feed_unreadable` with a short `reason` (`HTTP 404`, `timed out`, `over 1 MB`,
  `not an RSS or Atom feed`, ...). Every item it holds then is marked seen and never posted.
- The scheduler checks each active feed every 15 minutes (`feeds::tick`, one instance at a time).
  A round checks 8 feeds at once, the longest unchecked first, and starts no check after 5
  minutes: feeds it did not reach are first in the next round.
  The read is as careful as a media download: public addresses only (names are resolved by
  brain, so a name pointing at a private address is refused), at most 3 redirects, each checked
  the same way, 10 seconds and 1 MB at most, and `If-None-Match` or `If-Modified-Since` when the
  feed gave an `ETag` or `Last-Modified`.
- `{link}` is the item's link only when that is an absolute `http` or `https` URL; otherwise
  the feed's own site link when that is one, else nothing. A `javascript:`, `data:`, `ftp:` or
  relative link never reaches a post.
- A feed the parser breaks on is a failed check (`The feed could not be read`), like any other.
- An item is new when its guid (else its link) was not seen for this feed. A check posts at most
  5 new items, oldest first; the rest wait for the next check. Each becomes one post group of
  the feed's set and platforms: a `draft`, a post at the set's next free `queue` slot (a draft
  when the queue has no slot, which `last_error` says), or one scheduled `now`. The template is
  filled in per platform: over the platform's limit (X: 280) the summary is cut first, then the
  title, never the link. The item's image (an image enclosure or `media:content`, https only)
  is the posts' media; Instagram is left out of an item without one, and a platform that
  refuses the item is left out while the others post.
- A feed posts as a manager: where the team requires approval its posts are `approved`.
- The group and the mark that the item was seen are saved in one transaction, so no item posts
  twice. An item whose posts are all refused sets `last_error` and is tried again by the next
  check, 3 times in all, then given up.
- A check that cannot read or parse the feed sets `last_error`; 10 such checks in a row set
  `active` to `false`. `PUT` with `"active": true` switches it back on. `PUT` with
  `"active": false` on the same set and platforms works while an account of them is gone.

## Analytics

Brain reads how published posts did from the platforms that say so with the access an account
already has: Bluesky, Facebook Pages, Instagram, Mastodon, Pinterest, Threads and YouTube. Threads needs
`threads_manage_insights` (not approved on Cloud yet; accounts reconnect once it is).
LinkedIn, TikTok and X are read only once their tick is on (Admin, Social apps): LinkedIn with the
Community Management API (Pages only: a profile's token lacks `r_member_postAnalytics`), TikTok with the Display API (`video.list`), X because it bills about
$0.005 for each post read. None of the three, nor Pinterest, has been tried on a real account yet.
One latest set of numbers is kept per target
(`post_metrics`), no history.

- Every target of a post carries `metrics`: `null` before the first read and on the other
  platforms, else `{"likes","comments","shares","views","fetched_at"}`. A number the platform
  does not give is `null`: Bluesky and Mastodon have no views (shares are reposts and quotes together),
  YouTube no shares, Facebook no views (likes are every reaction), Instagram no shares and no
  views, Threads reposts, quotes and shares together as shares, and no likes when the account
  hides them, Pinterest saves as shares and impressions as views, LinkedIn impressions as views,
  X reposts and quotes together as shares, TikTok only for a public video. Of a thread only the
  root post is counted.
- The scheduler reads every 15 minutes (`metrics::tick`, one instance at a time): a target
  published in the last 30 days that was never read, or last tried over an hour ago while the
  post is under 48 hours old, over 12 hours ago after that. A round takes at most 500 targets,
  the longest unread first, grouped by account and asked in one call per 25 (Bluesky,
  `app.bsky.feed.getPosts`) or 50 (YouTube `videos.list?part=statistics`); Graph, Threads and
  Mastodon take one post a call (Graph v26 has no `/?ids=`, Threads insights is per media,
  Mastodon servers before 4.3 have no batch). 8 accounts
  at once, and starts no call after 5 minutes. X (50 a call) and LinkedIn (4 calls for a profile's
  post, one for up to 50 of a Page's) are read once a UTC day instead, from an hour after publishing
  for 7 days. X stops for the month at `X_STATS_MONTHLY_READS` posts, all accounts together
  (`x_stats_usage`), Refresh stats included.
- A read that fails keeps the numbers of the one before and waits twice as long per failed try,
  a day at most. A post the platform does not show keeps its last numbers and is asked for
  again a week later, 4 times; an account that needs a reconnect is skipped, and connecting it
  again clears the errors of its posts, so they are read in the next round. One post Graph
  refuses (a Reel has no reactions or shares, so it is asked for its likes and comments) never
  fails the others of its call. `fetched_at` is the last try, failed or not.
- `POST /v1/posts/{id}/metrics/refresh` reads one post now, waiting up to 20 seconds for its
  platforms, at most once a minute per post.
- `GET /v1/analytics` sums the `published` posts whose `published_at` falls on the days `from` to
  `to` (UTC, both included). A missing number counts as 0 and a post on several accounts counts
  once, with the numbers of all of them. `social_set_id` narrows it to one set (the default set
  is every set, as with posts); a set token only sees its own set. `by_platform` lists every
  platform with a post in the range, by name, those without metrics with `"supported": false`
  and zeros; `by_day` lists every day of the range, oldest first; `top_posts` holds up to 10
  posts, as `/v1/posts` gives them, by likes, comments and shares together, the most first,
  without those that have none.
- A token (the API and MCP) gets no LinkedIn numbers, as LinkedIn's terms keep them out of other
  products: `metrics` of a LinkedIn target is `null`, `linkedin` is not in `supported` and adds
  only its posts and clicks to the sums, and `best-times` answers `422 unsupported_platform`. They
  are deleted when the LinkedIn account is disconnected, as YouTube's are with its channel.
- `clicks` (in `totals`, each `by_platform` and each `by_day` entry, and on every post) is the
  sum of the clicks counted on the posts' short links, all days together, under the day the post
  was published like the other numbers. It is `null`, not 0, where no post has a short link, so
  a reader can tell "none counted" from "nothing to count". Every platform has it, whether or
  not `supported` says the platform gives metrics: the clicks are counted by brain.

## A person behind each YouTube action

YouTube asks that a person approve each action on a channel, so an API token (what an assistant, the MCP server or a script holds) cannot act there by itself. A YouTube post it creates or edits with a time is `pending` and waits for an owner or admin to approve it, whether or not the team requires approval. On a YouTube post a token cannot approve, publish, repeat, retry, retry the cover, refresh the numbers, take down, or put it in a list, nor rename a list that has a playlist or retry one (`403 youtube_needs_person`). It reads no YouTube comments (not those kept as testimonials either) and no YouTube numbers. An automation's reply on YouTube is not sent: it waits as the comment's draft (`held_for_approval`) until a member sends it. What a signed-in member does is unchanged. A post a token had scheduled before this rule (10:00 UTC, 29 December 2026) was let go once, unless the team requires approval.

## Approvals

A team with `require_approval` on (`PATCH /v1/team`, owner or admin, off by default) holds its
members' posts back until an owner or admin approves them. Every post carries `approval`
(`null`, `pending`, `approved` or `rejected`), `approval_note`, `approval_by` (the user's id)
and `approval_at`.

- While the switch is on, a create or an update that leaves the post `scheduled` (by
  `scheduled_at` or the queue) sets `approval`: `pending` for a member, `approved` for an owner
  or admin, with `approval_by` and `approval_at`. An API token acts as an admin, because only
  owners and admins make tokens and a token ends when its maker stops managing the team: its
  posts are `approved` with `approval_by` null. A draft has `approval: null`.
- Every edit is a new version: a member's edit of an `approved` or `rejected` post puts it back
  to `pending`, a manager's leaves it `approved`, and the note is cleared. A repeat rule is the
  exception (see [Repeating posts](#repeating-posts)): it never moves a `rejected` post.
- The scheduler skips a `scheduled` post that is `pending` or `rejected`. Once approved it goes
  out on the next round, even when its time has passed by up to an hour. Later than that a
  `pending` post has gone back to `draft` with `approval: null`, and needs a new time. A member
  cannot publish one now either (`403 approval_required`). An owner, admin or token that publishes a `pending` post now
  approves it by doing so.
- A rejection is final until someone acts on it: a `rejected` post is never published, by the
  scheduler or by publish now (`403 approval_required` for anyone), whether or not the team
  still requires approval. Approve it, or edit it (an edit sets `approval` again as above, so
  with the switch off it becomes `null` and the post can go out).
- Switching `require_approval` off releases every `pending` post: they publish at their time
  (at once when it has passed), and new saves set `approval: null`. `rejected` posts stay held.
  A post scheduled before the switch went on has `approval: null` and is never held.
- Mail: a member's save into `pending` mails the team's owners and admins (never the author)
  once per round, with the team, who wrote it, the post's number, the first line of its text and
  a link. An approve or reject mails the author once (the note too), never the person who
  decided. Saving the same post again while it still waits sends nothing new, and neither does
  deciding it again. A new round starts when the post waits again after a decision, a manager's
  save or its return to draft: it is mailed again, and so is the next decision. A repeat rule
  that puts posts back to `pending`, and a repeat's copy that waits, are mailed the same way.

## Repeating posts

A `scheduled` post may carry a rule in `repeat` (`PUT /v1/posts/{id}/repeat`, cleared with
`DELETE`): `every` (`day`, `week` or `month`), `interval` (1 to 12), `until` (a date in the
set's queue time zone, UTC without one, or `null`) and `remaining` (how many more copies will be made after this post, 1 to 100, or `null`).
With both `null` it repeats until the rule is removed.

- When the post is taken to publish, by the scheduler or by publish now, brain schedules the
  next copy in the same transaction and clears the post's own rule, so a post yields one copy at
  most, whether it then publishes or fails. The rule lives on the one upcoming copy:
  `GET /v1/posts?repeat=true` lists a team's series.
- The copy is a new post with the same set, platform, body, media, thread, first comment, cover,
  YouTube settings, author and `approval`. It is in no list and has no public page. Copies of
  the posts of one group share one new `group_id`.
- Its time is the post's `scheduled_at` plus the interval: that many days, weeks or months
  on, at the same time of day in the set's queue time zone (UTC without one), so a daily
  9:00 post stays at 9:00 when the clocks change. A month keeps the day of the month, or uses the
  month's last day when it is shorter (January 31, February 28, March 31). A time already
  past is skipped, so a post held back for a week yields one copy, not seven. Publish now counts from the time the post was
  scheduled at, not from now.
- The copy carries the rule with `remaining` one lower, and the copy of a post with
  `remaining: 1` carries no rule: `remaining: N` makes N copies in all. No copy is made when the
  next time is after the end of `until`, or when the team has 2000 posts that still need something done.
- A copy that cannot be made is logged and ends the series; the post itself still publishes.
- Setting or clearing a rule covers the other `scheduled` posts of the post's group. Setting one
  is an edit: while the team requires approval, a member's puts those posts back to `pending`,
  but a `rejected` post stays rejected, note and all. Clearing one leaves `approval` as it is.
- An edit (`PUT /v1/posts/{id}`) keeps the rule, unless it makes the post a draft, a TikTok
  post or a YouTube post. TikTok and YouTube posts never repeat: both want a person behind every upload.
- At most 200 posts with a rule per team.

## Tasks

A team's to-do list (`/v1/tasks`) holds a title, optional notes, `open` or `done`, an assignee
from the team, an optional due date, and the inbox item or post it came from. Every member reads
and edits it. Giving a task to someone new mails them once, about the task, the team, its due
date, who gave it and the tasks page. `GET /v1/tasks/counts` answers how many tasks each chip of
the web page opens (`open`, `done`, `overdue`, `due_today`, `mine_open`) in one statement, with
the same filters and the reader's `tz` day as the list, so a count always equals the list's
length.

Besides that, brain reminds people about what is due: once a day a job
(`task_mail::digest`, the scheduler's `task digest` loop) queues one mail a person, for every
person with at least one open task due today or overdue, and mails the queue with the same
retries as an assignment notice (a provider that is down is tried again, and a reminder is never
mailed twice). The round that queues the mail is at 08:00 UTC, because 08:00 in each reader's own
zone is not possible from one round, and the mail says which zone it counts days in: UTC. A task
is overdue when its due date is before today in UTC and due today when it is today. Only open
tasks are listed, so a task that is done, has no due date or is due later is never in the mail.
A person with tasks in more than one team gets one mail, grouped by team, each group with the
team's tasks page link and the tasks' titles and due dates.

## Local development

You need Rust (stable) and Docker.

```sh
docker compose up -d postgres
export DATABASE_URL=postgres://brain:brain@localhost:5432/socialreins_brain
export MAIL_LOG=true                  # sign-in links go to the log
export ENCRYPTION_KEY=$(openssl rand -base64 32)
# or: cp .env.example .env and load it with your shell or direnv
cargo run -p socialreins-brain  # http://localhost:8080
cargo test --workspace                # uses the same DATABASE_URL
cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings
```

The published image runs `brain-laravel`, brain on the Laravel Rust router (the `app/` crate; the
handlers and domain code live in `app/`). There is no other server binary.

Port 5432 taken? Run `PG_PORT=55433 docker compose up -d postgres` and use that port in
`DATABASE_URL`.

## Environment

| Variable | Required | Default |
|---|---|---|
| `DATABASE_URL` | yes | |
| `DATABASE_STATEMENT_TIMEOUT_SECONDS` | no | `300` (0 for none, else 5 to 86400). Postgres `statement_timeout` of every connection the app uses (not migrations, which run first on their own connections without it). A statement that runs longer is cancelled with an error. Migrations do carry a fixed 15 second `lock_timeout`: one that cannot take its table lock that soon fails the boot instead of queueing every writer behind it (a migration that wants less says so with `SET LOCAL lock_timeout`; the wait for another instance's migrations is not bounded). |
| `DATABASE_IDLE_IN_TRANSACTION_TIMEOUT_SECONDS` | no | `1800` (0 for none, else 5 to 86400). Postgres `idle_in_transaction_session_timeout` of the same connections: a transaction left open and idle this long loses its session, so a stuck background round cannot hold a connection (and its lock) for ever. Keep it above the longest round that holds a lock transaction while it works elsewhere (the inbox, feeds, webhook and token rounds take minutes). |
| `DATABASE_MAX_CONNECTIONS` | no | `20` (5 to 500). The most connections one brain process opens to Postgres; a request waits 5 seconds for one, then fails. Keep it under Postgres's `max_connections` divided by the number of replicas (and leave room for other clients): a pool larger than the database allows turns into connection errors at boot |
| `DB_MAX_CONNECTIONS` | no | `5` (1 to 100). The most connections the Laravel connection opens, on top of `DATABASE_MAX_CONNECTIONS`: tables move to it one at a time, and the old pool shrinks as they do. It uses the same `DATABASE_URL`, timeouts and five second wait. Count both pools against Postgres's `max_connections`. |
| `ENCRYPTION_KEY` | yes | Encrypts platform tokens and Bluesky app passwords at rest (AES-256-GCM). 32 bytes, base64: `openssl rand -base64 32` (the URL-safe alphabet and a missing `=` tail are taken too). brain refuses to start without a valid one. **The key must never change.** Keep it with your database backups. At start brain opens a value it sealed earlier with the key (a check row, `key_check`, written the first time the database starts; an older database is checked on a few of its sealed values and gets the row then) and refuses to start with `ENCRYPTION_KEY does not match the key that sealed this database: nothing was changed. Use the original key.` when it does not open, before anything is read or written with the key. If the original key is lost, saved logins cannot be recovered: see `ACCEPT_NEW_ENCRYPTION_KEY`, then reconnect every account and save the admin settings again |
| `ACCEPT_NEW_ENCRYPTION_KEY` | no | `false`. Only when the original `ENCRYPTION_KEY` is lost: start once with `true` and a new key, and brain takes it instead of refusing. What the old key sealed (connected accounts, saved secrets) stays unreadable until each account is connected again and each secret setting is saved again. Remove the variable after that start, or a wrong key would be accepted later too |
| `PORT` | no | `8080` |
| `CORS_ORIGINS` | no | The origin of `WEB_URL`. Comma-separated; hosted sets `https://socialreins.com,https://www.socialreins.com` |
| `TRUST_PROXY` | no | `false`. Set `true` on Railway so the rate limit keys on the real client IP from `X-Forwarded-For`; leave it off anywhere a client could reach brain directly |
| `TERMS_REQUIRED` | no | `true`. Whether each person must accept the Terms of Service and Privacy Policy before using the app. Those texts are the hosted service's, so a private self-host sets `false`: brain then leaves `terms` out of `GET /auth/me` and sign-in answers, and the web app goes straight in. Also the admin console's `server.terms_required` (Admin, Settings, Server): a saved value beats this variable, at once and with no restart, and removing it brings this one back. While people are asked and no address of the operator's own is set (`TERMS_URL`, `PRIVACY_URL`), the admin overview warns that the hosted texts are shown (never on socialreins.com itself) |
| `TERMS_URL`, `PRIVACY_URL` | no | none. The addresses (`http://` or `https://`) of your own Terms of Service and Privacy Policy. Set, `GET /auth/providers` says them (`terms_url`, `privacy_url`) and the web app's sign-up line, accept screen and footer link there instead of to the hosted pages. Also `server.terms_url` and `server.privacy_url` in the console, which beat these. SocialReins writes no legal text for an operator |
| `WEB_SERVER_KEY` | no | unset. At least 32 characters (`openssl rand -hex 32`), the same value as the web app's `WEB_SERVER_KEY`. The web server sends it as `X-Web-Key` on its own reads of a public link in bio page, so those (all from one address) do not use up the 120 a minute per IP of `GET /v1/public/bio/{handle}`; compared in constant time. Unset: no request is exempt |
| `BRAIN_URL` | no | `http://localhost:8080`. Public URL of this API: emailed links point here, sign-in posts must come from its origin, and an `http://` value drops the cookie's `Secure` flag |
| `WEB_URL` | no | `http://localhost:3000`. Public URL of the web app: sign-in redirects there. At start brain warns (log, and `config_warnings` in `GET /v1/admin/overview`) when either address is still `localhost` on a server that is clearly not local, when `WEB_URL` is `http://` with `TRUST_PROXY=true`, and when the two are not on one registrable domain while `BRAIN_PROXY_URL` (the web app's single-address setting; brain only checks that it is set) is not. Warnings never stop the server An admin can hide a warning that is right for this server (`PUT /v1/admin/config-warnings/{id}`, saved for every admin): `config_warnings` then leaves it out, `config_warning_items` still lists every warning with its `id` and `hidden`, and a warning whose text changes shows again. |
| `SHORT_LINK_BASE` | no | `WEB_URL`. Where short links live: a post with short links on publishes each link as `{SHORT_LINK_BASE}/l/<code>`, and the web app at that address answers `/l/<code>` by asking `GET /v1/public/short-links/{code}`. Hosted sets `https://socialreins.com`. Changing it does not move links already published: they keep the address they went out with |
| `PASSKEY_RP_ID` | no | The host of `PASSKEY_RP_ORIGIN`. WebAuthn relying party id: the domain web and brain share, e.g. `socialreins.com`. When `WEB_URL` is an IP address (`http://192.168.1.10:3000`) passkeys do not work, as they need a domain name; everything else does |
| `PASSKEY_RP_ORIGIN` | no | The origin of `WEB_URL`. Where the browser runs the passkey ceremonies |
| `REGISTRATION_DISABLED` | no | `false`. `true` closes sign-up: only `OWNER_EMAIL` and invited emails can sign up (with no `OWNER_EMAIL`, the first account to sign up, then invited emails); existing users still sign in. Replaced by rules saved in the admin console (see sign-up rules) |
| `SIGNUP_DOMAINS` | no | Comma-separated email domains and email addresses, e.g. `example.org,socialreins.com,jane@example.com` (trimmed, any case). When set, a new account's email domain must be one of the domains exactly (a subdomain does not count) or its whole address one of the emails; `OWNER_EMAIL` and invited emails are exempt, existing users still sign in, and anyone else who signs up goes on the waitlist (see sign-up rules). An entry with an `@` must be a valid email address, any other must be a plain domain, else startup fails. Unset or blank: anyone. Replaced by rules saved in the admin console (see sign-up rules) |
| `OWNER_EMAIL` | no | With `REGISTRATION_DISABLED=true`, the one new email allowed to sign up besides invited ones, any case. Recommended for personal installs: otherwise whoever signs up first owns the install. This person is also an admin (the admin console, `is_admin: true`) without being in `ADMIN_EMAILS`, so an install set up with only `OWNER_EMAIL` can reach the Social apps page. The operator digest goes to every admin, this one included |
| `RESEND_API_KEY` | no | Send mail through the Resend HTTPS API (works where outbound SMTP is blocked, like Railway). Or set it in the admin panel (Settings, Email): a saved key replaces this, with no restart |
| `SMTP_URL` | no | Send mail through any SMTP server, e.g. `smtps://user:pass@smtp.example.com`. Used when `RESEND_API_KEY` is unset. Or set it in the admin panel (Settings, Email) |
| `MAIL_LOG` | no | `false`. When `true` and there is no provider, sign-in links are written to the log at info level (a single-user self-host, or the first sign-in before mail is set up). With no provider anywhere (neither here nor saved in the admin panel) and no `MAIL_LOG`, brain still starts, warns once, and sending mail fails with a clear error: nothing is written to the log. Once mail is saved in the admin panel (Settings, Email) you can remove `MAIL_LOG`; no restart is needed to turn mail on |
| `MAIL_FROM` | with mail | Sender, e.g. `SocialReins <login@example.com>`. Or set it in the admin panel (Settings, Email) |
| `RAILWAY_GIT_COMMIT_SHA` | no | Commit `/version` reports (Railway sets it) |
| `GIT_COMMIT` | no | Used when `RAILWAY_GIT_COMMIT_SHA` is unset; baked into published images. Else `dev` |
| `APP_VERSION` | no | The release tag `/version` reports (`v0.4.1`); baked into release images. Else `dev` |
| `RUST_LOG` | no | `info,sqlx::query=warn` (every SQL statement is a log line at info, so they are turned down; slow ones still warn). Set `info` to see them all |
| `META_APP_ID`, `META_APP_SECRET` | no | Both to connect Facebook Pages and Instagram accounts (redirect URI `{BRAIN_URL}/connect/meta/callback`). Publishing with connected accounts needs neither. Or set the app in the admin panel (Social apps), no restart; a saved app replaces these |
| `META_GRAPH_VERSION` | no | `v26.0`. The Graph API version for Meta calls |
| `META_HUMAN_AGENT` | no | Or tick "Meta approved the Human Agent feature" on the Meta card (Admin, Settings, Social apps): a saved tick replaces this. `true` once Meta granted the app the Human Agent feature (App Review). A person's inbox reply may then go out up to 7 days after the person's last message, with the `HUMAN_AGENT` tag; without it, 24 hours. Automations never use the tag |
| `META_WEBHOOK_VERIFY_TOKEN` | no | Any secret string, typed into the Meta app's webhook setup too. Turns on `GET /webhooks/meta`; `POST /webhooks/meta` is signed with `META_APP_SECRET`. Or save it with the app in the admin panel |
| `THREADS_APP_ID`, `THREADS_APP_SECRET` | no | Both to connect Threads accounts (redirect URI `{BRAIN_URL}/connect/threads/callback`). Publishing with connected accounts needs neither. Or set the app in the admin panel (Social apps) |
| `THREADS_WEBHOOK_VERIFY_TOKEN` | no | Any secret string, typed into the Threads app's webhook setup too. Turns on `/webhooks/threads` (an early read of the accounts a delivery names; brain polls replies and mentions every 5 minutes without it) |
| `LINKEDIN_CLIENT_ID`, `LINKEDIN_CLIENT_SECRET` | no | Both to connect LinkedIn profiles (redirect URI `{BRAIN_URL}/connect/linkedin/callback`). Publishing with connected accounts needs neither. Or set the app in the admin panel (Social apps) |
| `LINKEDIN_PAGES_CLIENT_ID`, `LINKEDIN_PAGES_CLIENT_SECRET` | no | Both, with `LINKEDIN_COMMUNITY_API`, to connect LinkedIn Company Pages: a second LinkedIn app whose only product is the Community Management API (redirect URI `{BRAIN_URL}/connect/linkedin-pages/callback`). Or set the app in the admin panel (Social apps) |
| `X_CLIENT_ID`, `X_CLIENT_SECRET` | no | Both to connect X accounts (a Web App client, redirect URI `{BRAIN_URL}/connect/x/callback`). Publishing with a live token needs neither, renewing one does. Or set the app in the admin panel (Social apps) |
| `LINKEDIN_COMMUNITY_API` | no | Or tick "LinkedIn approved the Community Management API" on the LinkedIn Pages card (Admin, Settings, Social apps): a saved tick replaces this. `true` only after LinkedIn approved the Community Management API for the Pages app (default false). Off, no Page can be connected, no LinkedIn comment is read or answered and automations cannot be saved on a LinkedIn account (`linkedin_needs_approval`). On, a LinkedIn **Page** connected with `r_organization_social_feed` and `w_organization_social_feed` is polled every 3 hours (its 5 newest posts, at most 80 reads and 100 calls a day) and the replies under up to 5 comments with new ones are read too, and a person can answer and like its comments; no automation runs on them (`linkedin_no_automations`), their text is deleted after two days, and a personal profile's cannot be read (`linkedin_personal_profile`). If you back up the database yourself, add `--exclude-table-data=public.inbox_texts` to `pg_dump`: that table holds the text. |
| `X_POST_STATS` | no | `true` reads the likes, replies, reposts and views of X posts published here (default false). X bills about $0.005 for each post read. Or tick it on the X card (Admin, Social apps): a saved tick replaces this. See "Analytics" |
| `X_STATS_MONTHLY_READS` | no | X posts read for their stats in a UTC month, all accounts together (0 to 1000000, default 1000, about $5) |
| `TIKTOK_VIDEO_LIST` | no | `true` only after TikTok approved the Display API (`video.list`) for the app (default false): connecting asks for it, and post stats of public videos are read. Set too early, TikTok refuses every connect. Or tick it on the TikTok card (Admin, Social apps): a saved tick replaces this |
| `YOUTUBE_INBOX_UNITS` | no | YouTube quota units a day (0 to 10000, default 4000) that every channel together may spend reading comments in the inbox, out of Google's 10,000 a day for the whole project, so reading never uses up what the other calls need. Resets at midnight Pacific time. Replies and moderation (50 units each) of all channels together have a second share of the same size in any 24 hours, never less than one channel's 2000 |
| `TIKTOK_CLIENT_KEY`, `TIKTOK_CLIENT_SECRET` | no | Connect TikTok accounts (redirect URI `{BRAIN_URL}/connect/tiktok/callback`). Or set the app in the admin panel (Social apps) |
| `PINTEREST_SANDBOX` | no | `true` sends every Pinterest call to `api-sandbox.pinterest.com`, the only place an app with Trial access can make pins (seen only by their creator). Connect Pinterest accounts again after changing it. Video pins do not work there |
| `PINTEREST_APP_ID`, `PINTEREST_APP_SECRET` | no | Both to connect Pinterest accounts (redirect URI `{BRAIN_URL}/connect/pinterest/callback`). Publishing with a live token needs neither, renewing one does. Or set the app in the admin panel (Social apps) |
| `TELEGRAM_API_URL` | no | The Bot API brain calls for Telegram, default `https://api.telegram.org`. Set it for a local Bot API server; tests point it at a mock. No app id or secret: each team brings its own bot token |
| `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET` | no | Both or neither. Turn on Google sign-in (OAuth client of type Web application, redirect URI `{BRAIN_URL}/auth/google/callback`). They also turn on connecting YouTube channels (add the redirect URI `{BRAIN_URL}/connect/youtube/callback` to the same client). Or set the app in the admin panel (Social apps): sign-in and YouTube both follow a save with no restart |
| `TURNSTILE_SITE_KEY`, `TURNSTILE_SECRET_KEY` | no | Both or neither. Turn on a Cloudflare Turnstile captcha: `POST /auth/link` and `/v1/contact` then need a `turnstile_token`. Off when unset. Or set them in the admin panel (Admin console, Spam protection): they take effect after a restart |
| `ADMIN_EMAILS` | no | Comma-separated emails, any case, whose signed-in users may use the admin console, `/v1/admin/*` (and get `is_admin: true` from `/auth/me`; `OWNER_EMAIL` does too, and so do the admins named in the admin console, **Admins**). With none of these set, the oldest account is the admin, so a new install has one. Every admin (these, `OWNER_EMAIL`, the admins named in the console, or the oldest account while nobody is named) gets the operator digest: one mail a day at 08:00 Asia/Dhaka, about the last 24 hours across all teams (failed, part failed and late posts by network, top error reasons, teams affected, posts stuck publishing, accounts to reconnect, age of the newest `db-backup` dump, and with billing on, subscriptions that differ between Stripe and brain), nothing when all is zero except an all-clear line on Mondays. Without a `db-backup` job (no `backups/latest.json` was ever written) the backup line is left out and is no problem |
| `REVIEW_LOGIN_TOKEN` | no | Turns on `GET /review-login/{token}`, a sign-in to a demo account for Meta App Review. Unset (the default) the route is a `404`; shorter than 32 characters, brain refuses to start. Remove it after the review: see [App Review login](#app-review-login) |
| `MEDIA_DIR` | no | `./media` (`/var/lib/brain/media` in the image). Where post media is kept when no bucket is set: files an upload (`POST /v1/uploads`) stored, and the copies brain downloads while a post publishes. An upload stays for as long as a draft, scheduled or queued post names it, and a copy goes once its post settles. So keep the folder on a volume that survives a restart and an upgrade (`docker compose up -d` that recreates the container deletes an unmounted one), or use the `S3_*` bucket: after a wipe, publishing a post whose upload is gone fails with `HTTP 404`. A download cut off by a restart leaves a temp file, which the hourly sweep removes once it is an hour old. Files assume a single brain instance, so use the `S3_*` bucket with more than one replica. A team's publish places, post claims and short rate limits are shared through Postgres; the 8 post and 8 target slots are per process |
| `S3_BUCKET`, `S3_ENDPOINT`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY` | no | All or none. Or set them in the admin panel (Admin console, Media storage; also `S3_REGION`): a bucket saved there replaces these after a restart, and the page has a Test storage button. Keep post media in an S3-compatible bucket instead of `MEDIA_DIR`, path-style. Cloudflare R2: `S3_ENDPOINT=https://<account>.r2.cloudflarestorage.com`; AWS S3: `https://s3.<region>.amazonaws.com` with `S3_REGION`. Files are written as multipart uploads, which brain aborts when a download fails; give the bucket a lifecycle rule that aborts incomplete multipart uploads after a day (R2 does so after 7 days by default) for the ones a restart cuts off. Kept pictures (`pictures/`, see `GET /pictures/{name}`) live in the same store and are meant to stay: give the bucket no rule that expires objects, and with `MEDIA_DIR` keep the directory on a disk that survives a deploy. A picture the store lost is copied again by the next sync |
| `S3_REGION` | no | `auto` (what R2 wants) |
| `MEDIA_MAX_BYTES` | no | `1073741824` (1 GiB), which is also the most. The largest video a post may carry, in bytes. Videos are streamed to and from storage, so this is disk or bucket space, not memory. It caps videos only, whatever its value: images and PDFs stay at 100 MB. A video over it is refused when the post is saved (`422 media_too_large` with `limit` and `actual`) where its server says its size, else when it publishes Also `server.media_max_bytes` in the console (Admin, Settings, Server, shown in MB): a saved value beats this variable and applies after the next restart. It cannot pass what a reverse proxy or CDN in front lets through (nginx allows 1 MB by default, Cloudflare's free plan 100 MB); the web app passes uploads on with no limit of its own |
| `INBOX_RETENTION_DAYS` | no | `365` (0 keeps every inbox item, else 1 to 3650). How long inbox items are kept: a daily job deletes items created longer ago than this, in batches of 1000, with their replies and automation runs. Contacts, their tags and notes, posts and media stay (see "Inbox retention"). Also `server.inbox_retention_days` in the console: a saved value beats this variable and the next daily run uses it, with no restart. Lowering it deletes the older items at that run |
| `TEAM_STORAGE_BYTES` | no | `5368709120` (5 GiB), `0` for unlimited, at most `1099511627776` (1 TiB). The uploads a team may keep on top of the 200-file cap: past it a new upload is refused (`413 storage_limit` with `used` and `budget`), never the stored ones. One file is still capped by `MEDIA_MAX_BYTES`; a larger video goes in as a link. An admin may set a different budget for one team in the console (`PUT /v1/admin/teams/{id}/storage-budget`, `null` back to this). Also `server.team_storage_bytes` in the console (shown in GB): a saved value beats this variable, at once |
| `CONTACT_TO` | no | Turn on `POST /v1/contact`, which mails each message to this address (Reply-To: the sender). Off when unset. Or set it in the admin panel (Spam protection): it takes effect after a restart |
| `ANTHROPIC_API_KEY` | no | The server's own key for AI (reply suggestions, AI steps in automations), for teams that use "SocialReins AI" in place of their own key. Or set it in the admin panel (Admin console, AI): it works at once with no restart |
| `AI_DAILY_CAP` | no | `200`. AI calls a team may use a day on `ANTHROPIC_API_KEY` while billing is off (0 is no cap, up to 100000). Or set it in the admin panel (AI) |
| `BILLING_ENABLED` | no | `false`. `true` makes a team's plan decide what it may use (Cloud billing). Or switch it in the admin panel (Admin console, Billing): it works at once with no restart |
| `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`, `STRIPE_PRICE_SCHEDULER`, `STRIPE_PRICE_SCHEDULER_YEARLY`, `STRIPE_PRICE_AUTOMATION`, `STRIPE_PRICE_AUTOMATION_YEARLY`, `STRIPE_PRICE_AGENCY`, `STRIPE_PRICE_AGENCY_YEARLY`, `STRIPE_PRICE_X100`, `STRIPE_PRICE_X500` | no | Stripe for Cloud billing (shapes checked at start: `sk_`/`rk_`, `whsec_`, `price_`; the Agency prices go together). Or set them in the admin panel (Billing): they work at once with no restart |

Error tracking (Sentry) is not set here: save the DSN in the admin panel (Settings, Error tracking). Nothing is sent until you do.

## App Review login

Meta App Review needs a reviewer to sign in without receiving email. To allow it:

1. Set `REVIEW_LOGIN_TOKEN` to a long random value (`openssl rand -hex 32`; brain refuses to start with fewer than 32 characters) and redeploy.
2. Give the reviewer `{BRAIN_URL}/review-login/<token>`. Opening it signs the browser in to the
   demo user `review@socialreins.com` ("App Review Demo", the owner of its own team with the
   default social set, nothing connected) and lands on `{WEB_URL}/app`. The reviewer connects
   their own test accounts from there.
3. Once the review is over, remove `REVIEW_LOGIN_TOKEN` and redeploy: the route is a `404` again.
   On every start without the variable brain ends the demo user's sessions, deletes its passkeys,
   and revokes every API token and deletes every pending invitation of each team the demo user
   is in, whoever made them. The demo user, its teams and their other members stay until you
   remove them; brain logs a warning when such a team has other members, so check its Team page.
   The cleanup runs once, at start: a link opened on the old instance while the new one was
   starting outlives it, so restart brain once more after that deploy is live.

A wrong token and an unset one both give the same bare `404`, and the token is compared in
constant time and never logged. The route shares the per-IP sign-in rate limit. The demo user
signs in even with `REGISTRATION_DISABLED=true`, is never an admin, and brain refuses (with a
warning in the log) if `review@socialreins.com` is listed in `ADMIN_EMAILS`. Anyone holding the
link has full use of the demo account, so treat it like a password. In a team it owns, the demo
user cannot be demoted, removed or leave (`403 forbidden`), so nobody signed in through the link
can hand the demo team to another account and out of that cleanup. Keep the demo user out of
your own teams: the cleanup revokes the tokens and invitations of every team it is in.

## Media

A post's `media` are URLs: public `https://` links, Google Drive share links
(`/file/d/<id>/view`, `open?id=`, `uc?id=`) or Dropbox share links to one file (`/s/<id>/<name>`,
`/scl/fi/<id>/<name>`); the file must be shared with anyone with the link.
**Uploads.** A file uploaded with `POST /v1/uploads` is streamed into the same storage under
`uploads/<team>/<id>`, typed by its first bytes (never by its name or `Content-Type`), and
answered with brain's unguessable link to it (`/media/<sealed>.<ext>`, served with its real type
and `nosniff`, for the composer's preview). A post holds that link like any other: saving checks
that it is an upload of the post's team, probing reads the stored file, and publishing copies it
inside the storage to the post's own files, so it is never downloaded. An upload is kept a day,
then for as long as a draft, scheduled or queued post of its team names it; the hourly sweep
deletes the rest, file and row. Publishing an upload deleted since fails that target (`HTTP 404`).

Nothing is fetched when a post is saved. When it publishes, brain downloads each URL once into
its storage (`MEDIA_DIR` or the `S3_*` bucket): names must resolve to public addresses, at most 3
redirects, each to a public https URL, 4 at a time, streamed to storage in 5 MB parts (a download
holds about 15 MB however large the file) and typed by its first bytes. A video may be up to 1 GiB
(`MEDIA_MAX_BYTES` lowers it; Bluesky takes 100 MB and X 512 MB), any other file 100 MB; a file
over its cap is refused by its `Content-Length`, else the moment its bytes pass it, and nothing of
it stays stored. Each download has 60 seconds plus the bytes that came so far at 2 MB a second (about 3.5 minutes
for 300 MB; the size its server claims earns nothing, so a slow one ends early), all of a post's 12 minutes together, and a server silent for 30 seconds fails at
once. Posts of one group that carry the same video download it once: the others copy it inside
the storage (per brain instance). Types are JPEG, PNG, WebP, GIF, MP4, MOV and PDF (only LinkedIn
takes a PDF). A still image (JPEG, PNG or WebP) over the platform's limit for one image (Bluesky
1 MB, X 5 MB; `post::IMAGE_LIMITS`) is re-encoded as a JPEG that fits: quality 90, 80, then 70 at
its own size, then scaled down at quality 80, its shape kept (Bluesky: longest side at most 2000
px), transparency on white, turned upright by its EXIF orientation, its RGB colour profile kept.
One within the limit keeps its bytes. A GIF is never re-encoded, nor an animated WebP or PNG, and
an image that cannot be shrunk (those, one that does not decode or is over 25 megapixels) fails
its target with the reason. Platforms are then served from the stored copy: LinkedIn, YouTube, X and Bluesky get a video read
from storage a part at a time, and Threads, Facebook, Instagram and TikTok fetch it from its
`/media/` link, which streams it and honours `Range` (`206` with `Content-Range`, `416` past the
end). A publish with a video gets more time: its platform's limit plus the bytes at 2 MB a second
and 50 seconds per 100 MB, 14 minutes at most, and the platform's processing poll one more check
per 100 MB. A URL that fails fails its
target naming the image, before anything goes out. A post's files are deleted once it settles
(published, failed or deleted); an hourly sweep deletes any left a week later whose post no
longer waits to publish, whether or not a row still names it. Uploads wait in the storage for their
posts, so the `MEDIA_DIR` folder must survive restarts and upgrades (a volume), or use the bucket.
Local-disk storage assumes one brain instance; run more replicas only with an S3-compatible bucket.

## Deploy

Railway builds the `Dockerfile` (see `railway.json`) and health-checks `/health`. Migrations
run when the server starts; applied ones are recorded and skipped, so restarts and upgrades are
safe.

Self-hosters use the published image, `ghcr.io/socialreins/brain` (`linux/amd64` and
`linux/arm64`): `:main` and `:<commit sha>` follow `main`, `:vX.Y.Z` and `:latest` follow
releases (`.github/workflows/image.yml`). The install guide lives in
[socialreins/socialreins](https://github.com/socialreins/socialreins#self-host).

## License

[AGPL-3.0](LICENSE).
