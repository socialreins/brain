# Database backups

A small job that copies the brain Postgres database off the platform: `pg_dump` (custom format), encrypted with [age](https://age-encryption.org) to a public key, uploaded to an S3-compatible bucket (Cloudflare R2, MinIO, S3). The server never holds the private key, so a leaked bucket or token exposes nothing readable.

Run it as a cron job every 6 hours (`0 */6 * * *`). Each run:

1. dumps the database (`pg_dump --format=custom`) and checks the archive reads back (`pg_restore --list`). The rows of `inbox_texts` are left out: they are the words of LinkedIn members' comments, which LinkedIn allows to be kept for 48 hours, and a dump lives for weeks. After a restore those comments show without their text,
2. encrypts it, deletes the plaintext, uploads `backups/db/socialreins-<UTC time>.dump.age` with its sha256 stored as object metadata, and checks the stored size,
3. writes `backups/latest.json` (`time`, `key`, `size`, `sha256`, `seconds`),
4. prunes: every dump for 2 days, then the first of each UTC day until 14 days, then the first of each ISO week until 30 days, then nothing (`prune.sh`, tested by `prune_test.sh`). Only keys named `socialreins-<UTC time>.dump.age` under `backups/db/` are ever deleted.
5. pings `HEARTBEAT_URL` if set.

Any failure exits non-zero. The recovery point is therefore at most 6 hours, plus the length of one run (a minute or less at 250 MB).

## Variables

| Variable | Meaning |
|---|---|
| `DATABASE_URL` | Postgres to dump. On Railway reference the database service: `${{Postgres.DATABASE_URL}}` (private network, nothing copied). |
| `AGE_RECIPIENT` | The age **public** key (`age1...`). Not a secret. |
| `S3_ENDPOINT`, `S3_BUCKET`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY`, `S3_REGION` | The bucket. The same names brain uses for media (`S3_REGION` is `auto` on R2). |
| `BACKUP_PREFIX` | Optional, default `backups`. Brain's media cleanup only reads `posts/`, so keep this off that prefix. |
| `HEARTBEAT_URL` | Optional. Pinged after a good run (a [healthchecks.io](https://healthchecks.io) free check, UptimeRobot heartbeat, ...). A monitor that alerts when the ping is missing also catches a job that stopped running. |
| `DUMP_TIMEOUT` | Optional seconds, default 1800. |
| `MIN_DUMP_BYTES` | Optional, default 1. A run whose encrypted dump is smaller fails before uploading (a wrong or empty database must not replace good history). Set it to about a tenth of a normal dump. |

## Keys

```sh
age-keygen -o backup-age.key        # prints the public key; keep the file OFF the server
```

Put the `age1...` line into `AGE_RECIPIENT` and the file in a password manager and one offline copy. Without it no backup can be read. To rotate: make a new key, set the new `AGE_RECIPIENT`, and keep the old private key until the last dump encrypted to it has been pruned (30 days). Dumps are not re-encrypted.

## Run on Railway

New service from this repository: **Root Directory** `ops/backup` (the Dockerfile is found there), **Cron Schedule** `0 */6 * * *` (UTC), **Restart Policy** Never, **Watch Paths** `/ops/backup/**` (so brain commits do not rebuild it), no public domain, the variables above. A cron service starts the container at each tick, runs it once and stops; a run still going at the next tick is skipped, and a deploy does not run it (it waits for the next tick; to run now set the cron to `*/5 * * * *`, redeploy, and set it back). A non-zero exit shows the run as **Crashed** (checked: a bad `AGE_RECIPIENT` made `age` fail and the deployment showed CRASHED, nothing uploaded). Turn on deploy-crash notifications for the project (Railway, Settings, Notifications, or a webhook on `Deployment.crashed`) so you are told.

## Run anywhere else

```sh
docker build -t backup ops/backup
docker run --rm --env-file backup.env backup      # cron it every 6 hours
```

The dump is written to the container's temp dir, so it needs room for the compressed database.

## Check it can be read

A backup nobody has decrypted is a guess. `verify.sh` proves the newest one: it reads `backups/latest.json` (how old, how big, which key and sha256), fetches that dump, compares its sha256, decrypts it with the private key and lists the archive. The sha256 is what proves the bytes are exactly what the job uploaded; the listing proves the decrypted file is a Postgres archive rather than noise. It restores nothing and writes nothing to the bucket, so it is safe to run against production at any time.

```sh
AGE_KEY=backup-age.key ./verify.sh
# latest: backups/db/socialreins-20261202T120004Z.dump.age, 2 hours old, 812345 bytes
# ok: <the 64 hex digits from latest.json>, 812345 bytes, 41 tables, decrypts with backup-age.key
```

It exits non-zero at the first thing that is wrong, and names it: `latest.json` missing or lacking a time, key, size or 64-character sha256; a time that is not `YYYY-MM-DDTHH:MM:SSZ`, or in the future; a dump over `MAX_AGE_HOURS` old (default 7, the age limit this release checklist uses before a migration); a size or sha256 that differs from what the job recorded; a key that does not match; or an archive with no table data.

`verify.sh --dump FILE.age --sha256 HEX` checks a dump already on disk. The file must be the encrypted `.age` one, not a decrypted `.dump`, and it needs no `S3_*` variables. Without `--sha256` it still decrypts and lists the archive but says plainly that the bytes were not compared.

Run it after the private key is first stored somewhere safe, after a key rotation, and whenever a restore is being planned.

## Restore

```sh
aws --endpoint-url "$S3_ENDPOINT" s3 cp s3://BUCKET/backups/db/socialreins-STAMP.dump.age .
sha256sum socialreins-STAMP.dump.age                       # matches backups/latest.json, or the object's sha256 metadata
age -d -i backup-age.key socialreins-STAMP.dump.age > db.dump
createdb socialreins_restore
pg_restore --no-owner --no-acl --exit-on-error --jobs=4 --dbname socialreins_restore db.dump
```

Then follow the restore runbook (reconcile due posts before a brain starts on it) and delete `db.dump`. Restore with a `pg_restore` of the server's major version or newer.

## Where to look when it fails

- Railway, the backup service, Deployments: the last run's log has `backup ok: ...` or ends at the failing command.
- `backups/latest.json` in the bucket: its `time` is the last good run. Older than 7 hours means the job is not working.
