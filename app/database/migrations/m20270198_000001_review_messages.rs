use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A conversation on each post of a review link: what the client and the team write to each other,
// beside the client's answers (`review_decisions`). A client's comment queues one mail notice in
// the same statement, claimed by setting `sent_at` (`mail::review_mail`), as an answer's is.
// Additive: two new tables the old brain ignores.
const UP: &str = "CREATE TABLE review_messages (
    id uuid PRIMARY KEY,
    link_id uuid NOT NULL REFERENCES review_links(id) ON DELETE CASCADE,
    item_id uuid NOT NULL REFERENCES review_items(id) ON DELETE CASCADE,
    from_team boolean NOT NULL,
    user_id uuid REFERENCES users(id) ON DELETE SET NULL,
    body text NOT NULL CHECK (char_length(body) BETWEEN 1 AND 1000),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX review_messages_item ON review_messages (item_id, created_at);
CREATE TABLE review_message_notices (
    message_id uuid PRIMARY KEY REFERENCES review_messages(id) ON DELETE CASCADE,
    team_id uuid NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    sent_at timestamptz,
    tries integer NOT NULL DEFAULT 0,
    retry_at timestamptz
);
CREATE INDEX review_message_notices_unsent ON review_message_notices (created_at) \
    WHERE sent_at IS NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
