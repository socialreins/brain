# How brain is organised

A map for contributors. brain is written in the folder layout of [Laravel Rust](https://crates.io/crates/laravel-rust) (routes, handlers, requests, resources, models, services, mail, jobs, console, config, providers). Three snapshots pin the routes, the API document and the schema (see "Tests"), so a change that alters one is a change you meant to make.

## Where brain fits

SocialReins is three processes:

```
browser ──► web (Next.js, socialreins/socialreins) ──► brain (this repo, Rust) ──► Postgres
                 │                                        │
                 └─ with BRAIN_PROXY_URL it passes        └─ talks to each network (Meta, X, Bluesky ...)
                    brain's paths on, so one address         and to mail, S3 storage, Stripe, Anthropic
                    serves both
```

web is the website and the signed-in app. brain is the whole API: sign-in, teams, posts, the inbox, automations, the connections to the networks and the workers that publish. Postgres is the only state brain needs (uploads can also live in a bucket). brain is one binary (`brain-laravel`); the scheduler that publishes and polls runs inside it, so there is no cron or queue to set up.

## One request, start to finish

1. The web app (or an API client, or an AI assistant over MCP) sends `GET /v1/...` with a session cookie or an API token.
2. `app/src/bootstrap.rs` composes the router: it looks the path up in the table of every route (`routes::all`), so a known path with the wrong method is a 405 and an unknown one a 404, then hands the request to the Laravel router.
3. The route file for the area (`app/src/routes/<area>.rs`) names the handler, the body limit and the flow: `V1` strips the `/v1` prefix and honours `Idempotency-Key`, `Plain` is for everything else (sign-in, OAuth callbacks, webhooks).
4. The handler (`app/src/http/handlers/<area>.rs`) checks who is asking (`http/extract.rs`: session, API token, team role), parses the request, calls a service and shapes the answer (`http/resources`).
5. Services (`app/src/services/`) hold the rules and talk to the database through the models (`app/src/models/`) and to the networks through the connectors (`app/src/services/connectors/`).

## Top-level layout

| Path | What is in it |
|---|---|
| `app/src/routes/` | One file per area: every path, its handler, body limit and flow. |
| `app/src/http/` | `handlers/` (one per area), `middleware/`, `requests/` and `resources/` (what comes in and goes out), `openapi.rs` (the `/openapi.json` document, built from the `utoipa::path` annotations on handlers). |
| `app/src/services/` | The rules: publishing, the inbox, automations, billing, settings, media. `connectors/` has one file per network. |
| `app/src/models/` | Database tables as Rust types. |
| `app/src/jobs/`, `app/src/console/` | Background work. `console/kernel.rs` lists every scheduled round, in start order; `jobs/scheduled/` has one module per round. |
| `app/src/mcp/` | The MCP server at `/mcp`; its tools call the same services as the `/v1` routes. |
| `app/src/config/` | `Config::from_env`, the one place environment variables are read and defaulted. |
| `app/src/mail/` | Outgoing mail (Resend, SMTP, or the log with `MAIL_LOG=true`) and the digests. |
| `app/database/migrations/` | One file per migration, run in name order on every boot, forward only. |
| `crates/core/` | Framework-free domain rules (email checks, tokens). It never depends on `axum` or `sea-orm`. |
| `app/tests/` | Request tests against a real Postgres, plus `snapshots/`. |
| `ops/backup/` | An optional database backup job (own Dockerfile and README). |

## Where to add things

- **An API route.** Add the handler in `http/handlers/<area>.rs` with a `utoipa::path` annotation, list the path in `routes/<area>.rs`, add a request test in `app/tests/`, then refresh the snapshots (`UPDATE_SNAPSHOTS=1 cargo test`) and update the README's endpoint list.
- **A network connector.** `services/connectors/<network>.rs` (publish, refresh tokens, read the inbox), a route file with `/connections/<network>/redirect` and `/connect/<network>/callback`, its handler, an entry in `NETWORKS` of `services/provider_apps.rs` so an admin can paste the app's keys in the console, and the env fallback in `config/`. Use the nearest existing network as the template (Pinterest or Mastodon are small).
- **An admin setting.** An entry in `DEFS` (and `GROUPS` if it is a new group) in `services/settings.rs`: its words, whether it is a secret, the env variable it replaces, whether it needs a restart. The web app's Admin console reads them from the API.
- **A migration.** A new file in `app/database/migrations/`, `m<yyyymmdd>_<nnnnnn>_<what>.rs`, with `pub async fn migrate(tx)` running SQL. It must work while the previous brain version still runs.
- **A scheduled job.** A module in `jobs/scheduled/` with `NAME`, `PERIOD` and `handle`, listed in `console/kernel.rs`.

## Tests and CI

- `app/tests/*.rs` are integration tests: each starts the app against the Postgres in `DATABASE_URL`, makes real requests and asserts status, JSON and rows. `app/tests/support/` has the helpers that build teams, users and accounts. Unit tests sit beside the code in `#[cfg(test)]` modules.
- `snapshots/` (`routes.txt`, `openapi.json`, `schema.txt`) pin the route table, the API document and the database schema, so an accidental change fails a test.
- CI (`.github/workflows/ci.yml`): **lint** (no em dashes, `cargo fmt --check`, clippy with `-D warnings`, and the backup prune rule test), **coverage** (the whole suite with `cargo test --workspace` on Postgres 17, under coverage instrumentation; each part of the code has a floor in `.github/coverage-floor.json`), **image** (the Docker image builds, boots, serves `/health`). `scripts/check.sh` runs lint and the plain test suite locally. `audit.yml` checks dependencies; `image.yml` publishes `ghcr.io/socialreins/brain` on every push to `main` and on tags.
