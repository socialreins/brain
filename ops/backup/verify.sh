#!/usr/bin/env bash
# Proves the newest backup can be read: how old it is, that its bytes are exactly what the job
# recorded, and that the private key turns it into a readable archive. Read only: nothing is
# restored, nothing in the bucket changes. Exits non-zero at the first thing that is wrong.
# See README.md.
set -euo pipefail

usage() {
  cat <<'EOF'
usage: verify.sh                          check the newest dump in the bucket
       verify.sh --dump FILE.age [--sha256 HEX]   check an encrypted dump already on disk

  AGE_KEY        private key to decrypt with (default ./backup-age.key)
  MAX_AGE_HOURS  how old the newest dump may be (default 7)
  S3_ENDPOINT, S3_BUCKET, S3_ACCESS_KEY_ID, S3_SECRET_ACCESS_KEY, S3_REGION, BACKUP_PREFIX
                 the bucket, the same names backup.sh takes; not needed with --dump
EOF
}

fail() { echo "$*" >&2; exit 1; }

prefix=${BACKUP_PREFIX:-backups}
max_age_hours=${MAX_AGE_HOURS:-7}
dump=""
expected_sha=""
while [[ $# -gt 0 ]]; do
  case $1 in
    --dump)
      [[ $# -ge 2 && $2 != --* ]] || { usage >&2; exit 2; }
      dump=$2
      shift 2
      ;;
    --sha256)
      [[ $# -ge 2 && $2 != --* ]] || { usage >&2; exit 2; }
      expected_sha=$2
      shift 2
      ;;
    -h | --help) usage; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

[[ $max_age_hours =~ ^[0-9]+$ ]] || fail "MAX_AGE_HOURS must be a whole number of hours, not '$max_age_hours'"
[[ -z $expected_sha ]] || [[ $expected_sha =~ ^[0-9a-f]{64}$ ]] || fail "--sha256 must be 64 hex characters"
: "${AGE_KEY:=./backup-age.key}"
[[ -r $AGE_KEY ]] || fail "no private key at $AGE_KEY (set AGE_KEY)"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# sha256sum on Linux, shasum on macOS; both print the bare digest the job stored.
sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }

# The job writes %FT%TZ. Strict shape first, so Linux and macOS agree instead of GNU date taking
# offsets or fractions that BSD date then refuses.
iso_epoch() {
  [[ $1 =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$ ]] || return 1
  local e
  e=$(date -u -d "$1" +%s 2>/dev/null || true)
  [[ -n $e ]] || e=$(date -u -j -f "%Y-%m-%dT%H:%M:%SZ" "$1" +%s 2>/dev/null || true)
  [[ -n $e ]] || return 1
  echo "$e"
}

if [[ -z $dump ]]; then
  : "${S3_ENDPOINT:?}" "${S3_BUCKET:?}" "${S3_ACCESS_KEY_ID:?}" "${S3_SECRET_ACCESS_KEY:?}"
  export AWS_ACCESS_KEY_ID=$S3_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY=$S3_SECRET_ACCESS_KEY
  export AWS_DEFAULT_REGION=${S3_REGION:-auto} AWS_EC2_METADATA_DISABLED=true
  s3() { aws --endpoint-url "$S3_ENDPOINT" "$@"; }

  s3 s3 cp --only-show-errors "s3://$S3_BUCKET/$prefix/latest.json" "$work/latest.json" ||
    fail "no $prefix/latest.json in s3://$S3_BUCKET: the job has never run, or the bucket and key are wrong"
  time=$(jq -r '.time // empty' "$work/latest.json")
  key=$(jq -r '.key // empty' "$work/latest.json")
  expected_sha=$(jq -r '.sha256 // empty' "$work/latest.json")
  expected_size=$(jq -r '.size // 0' "$work/latest.json")
  [[ -n $time && -n $key ]] || fail "$prefix/latest.json has no time or key: $work/latest.json"
  [[ $expected_sha =~ ^[0-9a-f]{64}$ ]] || fail "$prefix/latest.json has no sha256 to check the bytes against"
  [[ $expected_size =~ ^[0-9]+$ ]] || fail "$prefix/latest.json has a size that is not a number: '$expected_size'"
  epoch=$(iso_epoch "$time") || fail "$prefix/latest.json time '$time' is not YYYY-MM-DDTHH:MM:SSZ"
  age_hours=$((($(date -u +%s) - epoch) / 3600))
  ((age_hours >= 0)) || fail "$prefix/latest.json time '$time' is in the future, so the job or a clock is wrong"
  ((age_hours <= max_age_hours)) || fail "newest backup is ${age_hours} hours old, over ${max_age_hours}"
  echo "latest: $key, ${age_hours} hours old, $expected_size bytes"
  dump="$work/db.dump.age"
  s3 s3 cp --only-show-errors "s3://$S3_BUCKET/$key" "$dump" || fail "could not download s3://$S3_BUCKET/$key"
fi

size=$(wc -c <"$dump" | tr -d ' ')
if [[ -n ${expected_size:-} ]] && ((expected_size > 0)) && ((size != expected_size)); then
  fail "dump is $size bytes, latest.json says $expected_size"
fi
got=$(sha256 "$dump")
if [[ -n $expected_sha && $got != "$expected_sha" ]]; then
  fail "dump sha256 is $got, latest.json says $expected_sha"
fi
[[ -n $expected_sha ]] || echo "note: no --sha256, so the bytes are not compared; only decryption and the archive are checked" >&2

# A key that does not match the recipient fails here, with age's own words.
age -d -i "$AGE_KEY" -o "$work/db.dump" "$dump" || fail "age could not decrypt $dump with $AGE_KEY"
tables=$(pg_restore --list "$work/db.dump" | grep -c 'TABLE DATA' || true)
((tables > 0)) || fail "the archive lists no table data: $dump decrypts but is not a dump"

echo "ok: $got, $size bytes, $tables tables, decrypts with $AGE_KEY"
