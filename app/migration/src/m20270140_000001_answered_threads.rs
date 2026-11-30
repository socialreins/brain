use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The thread lookup `meta_inbox::answered_targets` makes for every reply the account wrote on
// Facebook or Instagram: the comments under a comment.
const INDEX: &str = "CREATE INDEX IF NOT EXISTS inbox_items_parent_idx \
    ON inbox_items (social_account_id, parent_remote_id);";

// Once: replies found on Facebook or Instagram (`elsewhere`) that the first releases kept under
// the top comment, though they name someone who replied in that thread before them (Facebook: the
// name at the start; Instagram: `@handle`, the longest whole match). Such a reply answers every
// comment of that person in the thread instead, and leaves the comment it was kept under unless
// that is theirs too. Replies sent from SocialReins are never touched. Then each touched comment's
// `replied_at` is its latest reply's time, or none.
pub const REPAIR: &str = "
CREATE TEMP TABLE answered_fix ON COMMIT DROP AS
WITH r0 AS (
    SELECT r.id AS rid, r.inbox_item_id AS pid, r.text, r.remote_id, r.created_at,
        p.social_account_id AS acc, p.platform,
        CASE WHEN p.parent_remote_id = p.root_remote_id THEN p.remote_id
             ELSE p.parent_remote_id END AS top
    FROM inbox_replies r JOIN inbox_items p ON p.id = r.inbox_item_id
    WHERE r.elsewhere AND p.kind = 'comment' AND p.platform IN ('facebook', 'instagram')
), cand AS (
    SELECT r0.*, n.id AS nid,
        CASE WHEN r0.platform = 'facebook' THEN n.author_name ELSE lower(n.author_handle) END AS who
    FROM r0 JOIN inbox_items n ON n.social_account_id = r0.acc AND n.kind = 'comment'
        AND n.received_at <= r0.created_at AND (n.remote_id = r0.top OR n.parent_remote_id = r0.top)
), named AS (
    SELECT * FROM cand WHERE btrim(COALESCE(who, '')) <> '' AND (
        (platform = 'facebook' AND starts_with(text, who)
            AND (char_length(text) = char_length(who)
                OR substr(text, char_length(who) + 1, 1) ~ '^([[:space:]]|[[:punct:]])'))
        OR (platform = 'instagram' AND starts_with(lower(text), '@' || who)
            AND (char_length(text) = char_length(who) + 1
                OR substr(text, char_length(who) + 2, 1) ~ '^([[:space:]]|[!-\\-/:-@\\[-^`{-~])')))
), best AS (
    SELECT DISTINCT ON (rid) rid, who FROM named ORDER BY rid, char_length(who) DESC
)
SELECT n.rid, n.pid, n.nid, n.text, n.remote_id, n.created_at,
    NOT EXISTS (SELECT 1 FROM named m JOIN best b2 ON b2.rid = m.rid AND b2.who = m.who
        WHERE m.rid = n.rid AND m.nid = n.pid) AS shift
FROM named n JOIN best b ON b.rid = n.rid AND b.who = n.who;

INSERT INTO inbox_replies (id, inbox_item_id, kind, text, remote_id, created_at, elsewhere)
SELECT DISTINCT ON (f.nid, f.remote_id) gen_random_uuid(), f.nid, 'public', f.text, f.remote_id,
    f.created_at, true
FROM answered_fix f
WHERE NOT EXISTS (SELECT 1 FROM inbox_replies x WHERE x.inbox_item_id = f.nid AND x.remote_id = f.remote_id);

DELETE FROM inbox_replies WHERE id IN (SELECT rid FROM answered_fix WHERE shift);

UPDATE inbox_items i
SET replied_at = (SELECT max(created_at) FROM inbox_replies WHERE inbox_item_id = i.id),
    ai_draft = CASE WHEN i.replied_at IS NULL THEN NULL ELSE i.ai_draft END
WHERE i.id IN (SELECT nid FROM answered_fix UNION SELECT pid FROM answered_fix WHERE shift);
";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        db.execute_unprepared(INDEX).await?;
        db.execute_unprepared(REPAIR).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP INDEX IF EXISTS inbox_items_parent_idx;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
