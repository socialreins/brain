use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Public pages: `teams.public_pages` switches them on for a team, and `post_pages` holds one
// page per post or post group. `subject` is the post's `group_id` when it has one, else its
// `id` (no foreign key, it names either); `code` is the page's public address, 10 characters
// of the team code alphabet, never changed.

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let sql = "ALTER TABLE teams ADD COLUMN public_pages boolean NOT NULL DEFAULT false;
CREATE TABLE post_pages (
    id uuid PRIMARY KEY,
    team_id uuid NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    subject uuid NOT NULL UNIQUE,
    code text NOT NULL UNIQUE CHECK (code ~ '^[2-9a-hjkmnp-z]{10}$'),
    details text NOT NULL DEFAULT '',
    enabled boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);";
    tx.execute_unprepared(sql).await.map(|_| ())
}
