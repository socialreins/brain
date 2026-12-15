## What changed and why

<!-- One change per pull request. Link the issue: "Closes #123". -->

## How I tested it

<!-- Commands you ran, requests you made, what the logs showed. -->

## Checklist

- [ ] `scripts/check.sh` passes (em-dash check, `cargo fmt --check`, clippy, `cargo test --workspace`)
- [ ] A new or changed endpoint has a request test in `app/tests/`; a bug fix has a test that fails without it
- [ ] No secrets, and no em dashes (the long dash) anywhere, commit messages and this description included
- [ ] The README's endpoint list and `docs/` are updated if the API or the layout changed
- [ ] The snapshots in `app/tests/snapshots/` changed only if the routes, OpenAPI or schema changed on purpose
- [ ] A new migration: forward only, and it works while the previous brain version still runs; take a database backup just before merging
- [ ] A change that needs the web app too: link its pull request here (do not move web's `brain` pin by hand)
- [ ] I read the rules in `AGENTS.md` that apply to what I touched
