# Contributing to brain

brain is the API server of [SocialReins](https://github.com/socialreins/socialreins), an open-source, self-hosted social media manager. This page is all you need to send a fix to brain. The web app has its own [CONTRIBUTING.md](https://github.com/socialreins/socialreins/blob/main/CONTRIBUTING.md) with the same rules.

## Ways to help

- **Fix something small**: a typo in the docs, a clear bug, a missing test. Open a pull request straight away.
- **Pick up an issue**: [`good first issue`](https://github.com/socialreins/brain/labels/good%20first%20issue) is small and well described, [`help wanted`](https://github.com/socialreins/brain/labels/help%20wanted) is anything we would like help with. Comment on the issue to say you are taking it, so two people do not do the same work.
- **Report a bug or ask a question**: [open an issue](https://github.com/socialreins/brain/issues/new/choose). A good bug report says what you did, what you expected and what happened, and the brain version (`GET /version`).
- **Bigger changes** (a feature, a new network, a change to how something works): open an issue first and wait for a maintainer to agree on the approach. It saves you from writing code we cannot merge.

Questions go in an issue with the `question` label. There is no chat to join.

## Get it running

You need Rust (stable, [rustup](https://rustup.rs)) and Docker.

```sh
git clone https://github.com/socialreins/brain && cd brain
docker compose up -d --wait postgres
DATABASE_URL=postgres://brain:brain@localhost:5432/socialreins_brain MAIL_LOG=true ENCRYPTION_KEY=$(openssl rand -base64 32) cargo run -p socialreins-brain
```

brain is now on http://localhost:8080 (`/health`, `/version`, the API under `/v1`, the OpenAPI document at `/openapi.json`). The first build takes a few minutes.

- **Throwaway data.** The database lives in a Docker volume. `docker compose down -v` deletes it; the next `up` is empty, and brain creates its tables itself when it starts. Port 5432 taken? `PG_PORT=55433 docker compose up -d --wait postgres` and use that port in `DATABASE_URL`.
- **Sign-in without mail.** `MAIL_LOG=true` writes each email, sign-in link included, to brain's log: ask for a link, then look for `/auth/magic/` in the output.
- **With the web app.** Start the web app from the [main repo](https://github.com/socialreins/socialreins) with `BRAIN_URL=http://localhost:8080 npm run dev` (its `CONTRIBUTING.md` has the one-command version), and open http://localhost:3000.
- **No social network app needed.** Most work does not touch a network. Bluesky connects with an app password, so it is the easiest network to try for real; the tests fake the others.

## Run the checks

One command runs everything CI's `lint` and `test` jobs run, in the same order:

```sh
scripts/check.sh
```

It checks for em dashes, runs `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` against the local Postgres. CI also builds the Docker image and measures coverage; those wait for your pull request.

A single test, while you work:

```sh
scripts/check.sh test my_test_name          # tests whose name contains it
cargo test -p socialreins-brain --test requests   # one test file of app/tests/
```

The tests need `DATABASE_URL` pointing at a Postgres, and create their own databases on it. `scripts/check.sh` sets that up; with `cargo test` by hand, export the three variables from the command above.

## Code and style

- **No em dashes, anywhere.** Not in code, comments, docs, commit messages or pull requests (the long dash, U+2014). Use a comma, a colon, a full stop or two sentences. It is a house style, and CI fails on one. An en dash in a number range is fine.
- `cargo fmt` decides formatting (`.rustfmt.toml`); [`.editorconfig`](.editorconfig) covers the rest.
- Clippy is strict (`-D warnings`). Log with `tracing`; `println!`, `eprintln!`, `dbg!`, `todo!` and `unimplemented!` are denied.
- No secrets in code, tests, logs or screenshots. `.env` is gitignored; `.env.example` holds names only.
- No new dependency without a reason in the pull request description.
- [docs/architecture.md](docs/architecture.md) says where things live. [AGENTS.md](AGENTS.md) holds the full rules and is written for AI coding assistants: point yours at it.

## Tests

Every new or changed endpoint gets a request test in `app/tests/`, against a real Postgres. A bug fix gets a test that fails without the fix. Coverage has a floor per part of the code in [`.github/coverage-floor.json`](.github/coverage-floor.json): raise one in the pull request that earns it, never lower one without saying why.

If you change the routes, the OpenAPI document or the database schema on purpose, the three snapshots in `app/tests/snapshots/` change too: run the tests with `UPDATE_SNAPSHOTS=1`, read the diff and commit it.

A new migration is a new file in `app/database/migrations/` named `m<yyyymmdd>_<nnnnnn>_<what>.rs` so it sorts after the last one. Migrations only move forward and must keep working while the previous brain version is still running (a deploy overlaps the two).

## Commits and pull requests

1. **Fork** the repo, create a branch from `main` named after the change (`fix/post-retry`, `docs/env-table`), and push it to your fork.
2. **One change per pull request.** Two unrelated fixes are two pull requests. Small ones get reviewed faster.
3. **Title it** as `Area: what changed`, in plain words: `Bluesky: a reply to a deleted post fails with a reason`. Pull requests are squash merged, so the title becomes the commit on `main`. Commits inside your branch can say anything; do not rewrite history once a review has started.
4. **Fill in the template**: what and why, how you tested it, the checklist.

## Review

CI must pass; on your first pull request a maintainer has to approve the run before it starts. A maintainer reviews, usually within a few days. Answer each comment, push fixes as new commits and ask for another look. A maintainer squash merges when it is green and approved, and the branch is deleted. A pull request with no reply 30 days after a review may be closed; you can reopen it.

## Security

Never report a vulnerability in an issue or pull request. Follow [SECURITY.md](SECURITY.md): use GitHub's private vulnerability reporting.

## brain and the web app: the submodule

The [web repo](https://github.com/socialreins/socialreins) contains this repo as the git submodule `brain/`, pinned to one commit, so a clone of web at a release builds exactly the brain that release ships. You can ignore all of that when you work here: **develop brain in this repo, from its own clone.** (A web clone is made with `git clone --recurse-submodules`; the `brain/` folder in it is a checkout of this repo that starts on a bare commit, so `git switch main` there before you work, or just use a separate clone.)

- A change that needs web too: send the brain pull request first and link it from the web one. Once it is merged here, Dependabot opens a pull request in web that moves the pin to brain's newest `main` (weekly), and releases are cut with `scripts/release.sh` in web, which checks the pin.
- **Never move the pin by hand** in a web pull request (`git submodule update --remote brain`) unless a maintainer asks. A stale or hand-picked pin breaks the tagged release.

## License and conduct

brain is licensed under [AGPL-3.0](LICENSE). By contributing you agree your contribution is licensed under the same terms. Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md).
