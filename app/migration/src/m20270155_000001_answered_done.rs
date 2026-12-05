use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Once, with the change that marks a comment answered on the network done (`inbox::answered_elsewhere`)
// and treats a comment by another connected account of the team as the team answering
// (`inbox::store_with`). Repeating it changes nothing.
//
// 1. An open comment or mention written by another account the team connected on the same network
//    (by its id there, or its handle in any case) is done and automated, and it answers the
//    comment it is under: kept there as a reply written elsewhere, which answers that comment from
//    its time on, and the comment's AI draft goes.
// 2. An open comment or mention with a reply written elsewhere is done, unless an open item was
//    written under it after its latest such reply (that newer comment stays open and unanswered).
pub const BACKFILL: &str = "
CREATE TEMP TABLE mate_fix ON COMMIT DROP AS
SELECT i.id, i.social_account_id AS acc, i.parent_remote_id AS parent, i.remote_id, i.text,
    i.received_at
FROM inbox_items i JOIN social_accounts a ON a.id = i.social_account_id
WHERE i.kind IN ('comment', 'mention') AND EXISTS (SELECT 1 FROM social_accounts o
    WHERE o.team_id = a.team_id AND o.provider = a.provider AND o.id <> a.id
    AND (o.external_id = i.author_id
        OR (i.author_handle IS NOT NULL AND lower(o.handle) = lower(i.author_handle))));

UPDATE inbox_items i SET state = 'done', automated_at = COALESCE(i.automated_at, now())
FROM mate_fix m WHERE i.id = m.id AND i.state = 'open';

CREATE TEMP TABLE mate_answers ON COMMIT DROP AS
SELECT p.id AS pid, m.text, m.remote_id, m.received_at
FROM mate_fix m JOIN inbox_items p ON p.social_account_id = m.acc AND p.remote_id = m.parent
    AND p.kind IN ('comment', 'mention')
WHERE NOT EXISTS (SELECT 1 FROM inbox_replies r WHERE r.inbox_item_id = p.id
    AND r.remote_id = m.remote_id);

INSERT INTO inbox_replies (id, inbox_item_id, kind, text, remote_id, created_at, elsewhere)
SELECT DISTINCT ON (pid, remote_id) gen_random_uuid(), pid, 'public', text, remote_id,
    received_at, true
FROM mate_answers;

UPDATE inbox_items i
SET replied_at = GREATEST(COALESCE(i.replied_at, a.at), a.at), ai_draft = NULL
FROM (SELECT pid, max(received_at) AS at FROM mate_answers GROUP BY pid) a
WHERE i.id = a.pid;

UPDATE inbox_items i SET state = 'done'
FROM (SELECT inbox_item_id AS id, max(created_at) AS at FROM inbox_replies WHERE elsewhere
    GROUP BY inbox_item_id) r
WHERE i.id = r.id AND i.state = 'open' AND i.kind IN ('comment', 'mention')
AND NOT EXISTS (SELECT 1 FROM inbox_items n WHERE n.social_account_id = i.social_account_id
    AND n.parent_remote_id = i.remote_id AND n.state = 'open' AND n.received_at > r.at);
";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared(BACKFILL)
            .await
            .map(|_| ())
    }

    // Data only: which items were open before is not kept, so nothing is put back.
    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
