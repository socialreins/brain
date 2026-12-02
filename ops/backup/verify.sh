#!/usr/bin/env bash
# Proves the newest backup can actually be read: how old it is, that its bytes match what the job
# recorded, and that the private key turns it into a complete archive. Read only: nothing is
# restored, nothing in the bucket changes. Exits non-zero at the first thing that is wrong.
# See README.md.
set -euo pipefail

usage() {
  cat <<'EOF'
usage: verify.sh                          check the newest dump in the bucket
       verify.sh --dump FILE [--sha256 HEX]   check a dump already on disk

  AGE_KEY        private key to decrypt with (default ./backup-age.key)
  MAX_AGE_HOURS  how old the newest dump may be (default 7)
  S3_ENDPOINT, S3_BUCKET, S3_ACCESS_KEY_ID, S3_SECRET_ACCESS_KEY, S3_REGION, BACKUP_PREFIX
                 the bucket, the same names backup.sh takes; not needed with --dump
EOF
}

prefix=${BACKUP_PREFIX:-backups}
max_age_hours=${MAX_AGE_HOURS:-7}
dump=""
expected_sha=""
expected_size="0"
while [[ $# -gt 0 ]]; do
  case $1 in
    --dump) dump=${2:?--dump needs a file}; shift 2 ;;
    --sha256) expected_sha=${2:?--sha256 needs a value}; shift 2 ;;
    -h | --help) usage; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

: "${AGE_KEY:=./backup-age.key}"
[[ -r $AGE_KEY ]] || { echo "no private key at $AGE_KEY (set AGE_KEY)" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# sha256sum on Linux, shasum on macOS; both print the bare digest the job stored.
sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }
# GNU date takes -d, BSD date takes -j -f. Both print UTC epoch seconds.
iso_epoch() { date -u -d "$1" +%s 2>/dev/null || date -u -j -f "%Y-%m-%dT%H:%M:%SZ" "$1" +%s; }

if [[ -z $dump ]]; then
  : "${S3_ENDPOINT:?}" "${S3_BUCKET:?}" "${S3_ACCESS_KEY_ID:?}" "${S3_SECRET_ACCESS_KEY:?}"
  export AWS_ACCESS_KEY_ID=$S3_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY=$S3_SECRET_ACCESS_KEY
  export AWS_DEFAULT_REGION=${S3_REGION:-auto} AWS_EC2_METADATA_DISABLED=true
  s3() { aws --endpoint-url "$S3_ENDPOINT" "$@"; }

  s3 s3 cp --only-show-errors "s3://$S3_BUCKET/$prefix/latest.json" "$work/latest.json"
  time=$(jq -r .time "$work/latest.json")
  key=$(jq -r .key "$work/latest.json")
  expected_sha=$(jq -r .sha256 "$work/latest.json")
  expected_size=$(jq -r .size "$work/latest.json")
  age_hours=$((($(date -u +%s) - $(iso_epoch "$time")) / 3600))
  ((age_hours <= max_age_hours)) || {
    echo "newest backup is ${age_hours} hours old, over ${max_age_hours}" >&2
    exit 1
  }
  echo "latest: $key, ${age_hours} hours old, $expected_size bytes"
  dump="$work/db.dump.age"
  s3 s3 cp --only-show-errors "s3://$S3_BUCKET/$key" "$dump"
fi

size=$(wc -c <"$dump" | tr -d ' ')
if ((expected_size > 0)) && ((size != expected_size)); then
  echo "dump is $size bytes, latest.json says $expected_size" >&2
  exit 1
fi
got=$(sha256 "$dump")
if [[ -n $expected_sha && $got != "$expected_sha" ]]; then
  echo "dump sha256 is $got, latest.json says $expected_sha" >&2
  exit 1
fi

# A key that does not match the recipient fails here, with age's own words.
age -d -i "$AGE_KEY" -o "$work/db.dump" "$dump" || {
  echo "age could not decrypt with $AGE_KEY" >&2
  exit 1
}
tables=$(pg_restore --list "$work/db.dump" | grep -c 'TABLE DATA' || true)
((tables > 0)) || {
  echo "the archive carries no table data" >&2
  exit 1
}

echo "ok: $got, $size bytes, $tables tables, decrypts with $AGE_KEY"
