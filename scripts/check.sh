#!/usr/bin/env bash
# Every check CI runs, in CI's order, with one command:
#
#   scripts/check.sh              no em dashes, cargo fmt --check, clippy, the whole test suite
#   scripts/check.sh test         only the tests
#   scripts/check.sh test NAME    only tests whose name contains NAME (a single test)
#
# Needs Rust (stable), and Docker unless DATABASE_URL is already set: then that Postgres is used as it is.
# Otherwise it starts the local Postgres of docker-compose.yml (`docker compose up -d postgres`) and leaves it
# running. The tests create their own databases on it, so nothing here touches data you care about.
# CI also builds the Docker image and measures coverage (.github/workflows/ci.yml); those take a while and are
# left to the pull request.
set -euo pipefail

cd "$(dirname "$0")/.."

fail() { echo "check: $*" >&2; exit 1; }
command -v cargo >/dev/null 2>&1 || fail "cargo is not installed: https://rustup.rs"

mode=${1:-all}
case $mode in
  all | test) ;;
  *) fail "usage: scripts/check.sh [test [NAME]]" ;;
esac

if [ -z "${DATABASE_URL:-}" ]; then
  command -v docker >/dev/null 2>&1 || fail "Docker is not installed, and DATABASE_URL is not set"
  docker compose up -d --wait postgres >/dev/null
  export DATABASE_URL=postgres://brain:brain@localhost:${PG_PORT:-5432}/socialreins_brain
fi
# A throwaway key for the tests, and sign-in links in the log as CI has them.
export ENCRYPTION_KEY=${ENCRYPTION_KEY:-$(openssl rand -base64 32)}
export MAIL_LOG=true

if [ "$mode" = all ]; then
  echo "check: no em dashes"
  if git grep -nF "$(printf '\342\200\224')" -- . ':!LICENSE'; then
    fail "an em dash is in the lines above: use a comma, a colon or two sentences"
  fi
  echo "check: cargo fmt --check"
  cargo fmt --check
  echo "check: cargo clippy"
  cargo clippy --workspace --all-targets -- -D warnings
fi

echo "check: cargo test"
if [ "${2:-}" != "" ]; then
  cargo test --workspace -- "$2"
else
  cargo test --workspace
fi
echo "check: all passed"
