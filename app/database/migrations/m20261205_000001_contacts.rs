use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Contacts: one row per team, platform and author id, kept up by every stored inbox item
// (`inbox::store` upserts it in the item's own statement). Tags are a set per contact, at most 20,
// kept by the app under the contact's row lock. `inbox_items.assigned_to` is the member an item
// is handed to. Saved replies are snippets of a new kind, `reply`.
const UP: &str = r#"CREATE TABLE contacts (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  platform text NOT NULL,
  external_id text NOT NULL,
  handle text,
  display_name text,
  avatar_url text,
  notes text,
  first_seen_at timestamptz NOT NULL,
  last_seen_at timestamptz NOT NULL,
  UNIQUE (team_id, platform, external_id));
CREATE INDEX contacts_team_seen_idx ON contacts (team_id, last_seen_at DESC, id DESC);
CREATE TABLE contact_tags (
  contact_id uuid NOT NULL REFERENCES contacts (id) ON DELETE CASCADE,
  tag text NOT NULL,
  PRIMARY KEY (contact_id, tag));
ALTER TABLE inbox_items
  ADD COLUMN contact_id uuid REFERENCES contacts (id) ON DELETE SET NULL,
  ADD COLUMN assigned_to uuid REFERENCES users (id) ON DELETE SET NULL;
ALTER TABLE snippets DROP CONSTRAINT snippets_kind_check;
ALTER TABLE snippets ADD CONSTRAINT snippets_kind_check
  CHECK (kind IN ('caption', 'hashtags', 'reply'));"#;

/// The backfill, one statement per step, each safe to run again: a contact per author of the
/// items that have none yet (the newest handle, name and avatar that were given), then every
/// such item pointed at its contact. Items by the account itself were never stored, so every
/// author is a contact.
use crate::database::backfills::contacts::BACKFILL_CONTACTS;
use crate::database::backfills::contacts::BACKFILL_ITEMS;
// The backfill holds `inbox_items` for as long as it runs: split it into batches if the table grows.
// The index comes after it, so it is built once.
const INDEX: &str = "CREATE INDEX inbox_items_contact_idx ON inbox_items (contact_id)";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for sql in [UP, BACKFILL_CONTACTS, BACKFILL_ITEMS, INDEX] {
        tx.execute_unprepared(sql).await?;
    }
    Ok(())
}
