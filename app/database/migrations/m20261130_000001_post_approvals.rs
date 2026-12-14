use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Post approvals: `teams.require_approval` holds a member's scheduled posts back until an owner
// or admin approves them. `posts.approval` is null (none asked), `pending`, `approved` or
// `rejected`; the publish tick reads it only while the team's switch is on.

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let sql = "ALTER TABLE teams ADD COLUMN require_approval boolean NOT NULL DEFAULT false;
ALTER TABLE posts
    ADD COLUMN approval text CHECK (approval IN ('pending', 'approved', 'rejected')),
    ADD COLUMN approval_note text,
    ADD COLUMN approval_by uuid REFERENCES users (id) ON DELETE SET NULL,
    ADD COLUMN approval_at timestamptz;";
    tx.execute_unprepared(sql).await.map(|_| ())
}
