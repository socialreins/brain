#!/usr/bin/env bash
# Runs the whole test suite as N shards at once, on this runner, and fails unless every test ran.
#
# Why not one `cargo test`: the request suite is one binary whose tests are all #[serial] (they share one
# database), so it ran one test at a time on a 4 core runner, about 10 of the 13 minutes of testing.
# Here every test name goes to exactly one shard (a hash of its name), and each shard runs its tests the
# way `cargo test` does (same binaries, same #[serial] order inside the shard) against a database of its
# own, so shards never see each other's rows. Nothing is skipped: the last step counts the tests that ran
# and fails when the sum differs from the number of tests the binaries list.
#
# Usage: .github/scripts/test-shards.sh <shards>   (DATABASE_URL names the base database, as in ci.yml)
# The environment passes through, so the coverage job sets RUSTFLAGS and friends (cargo llvm-cov show-env) first.
set -euo pipefail

shards=${1:?usage: test-shards.sh <shards>}
work=$(mktemp -d)
base=${DATABASE_URL%/*}
database=${DATABASE_URL##*/}

echo "Runner CPUs: $(nproc)"
cargo test --workspace --no-run

# Every test of every binary, one name per line (a name that exists in two binaries is listed twice).
cargo test --workspace --lib --bins --tests -- --list 2> /dev/null | sed -n 's/: test$//p' > "$work/all"
total=$(wc -l < "$work/all")
if [ "$total" -eq 0 ]; then
  echo "No tests listed" >&2
  exit 1
fi
echo "Tests listed: $total, shards: $shards"

# A hash of the name picks the shard, so a new test lands in some shard without any list to keep.
awk -v shards="$shards" -v dir="$work" '
  BEGIN { for (i = 1; i < 256; i++) ord[sprintf("%c", i)] = i }
  {
    h = 0
    for (i = 1; i <= length($0); i++) h = (h * 131 + ord[substr($0, i, 1)]) % 1000003
    print $0 > (dir "/names-" (h % shards + 1))
  }' "$work/all"

pids=()
for k in $(seq 1 "$shards"); do
  if [ ! -s "$work/names-$k" ]; then
    echo "Shard $k has no tests"
    continue
  fi
  psql "$base/postgres" -q -c "CREATE DATABASE ${database}_$k"
  mapfile -t names < "$work/names-$k"
  echo "Shard $k: ${#names[@]} tests"
  DATABASE_URL="$base/${database}_$k" \
    cargo test --workspace --lib --bins --tests --no-fail-fast -- --exact "${names[@]}" > "$work/log-$k" 2>&1 &
  pids+=($!)
done

status=0
for pid in "${pids[@]}"; do
  wait "$pid" || status=1
done

for log in "$work"/log-*; do
  echo "::group::${log##*/}"
  cat "$log"
  echo "::endgroup::"
done
if [ "$status" -ne 0 ]; then
  echo "Failed tests:"
  grep -hE '^test .+ FAILED$' "$work"/log-* || true
  exit 1
fi

# Every listed test must have been run (or counted as ignored), in some shard.
ran=$(cat "$work"/log-* | sed -n 's/^test result: [a-z]*\. \([0-9]*\) passed; \([0-9]*\) failed; \([0-9]*\) ignored; \([0-9]*\) measured.*/\1 \2 \3 \4/p' | awk '{ n += $1 + $2 + $3 + $4 } END { print n + 0 }')
echo "Tests run or ignored: $ran of $total listed"
if [ "$ran" -ne "$total" ]; then
  echo "The shards did not cover the suite" >&2
  exit 1
fi

# Doc tests have no names to list; there are none today, and a new one runs here.
cargo test --workspace --doc
