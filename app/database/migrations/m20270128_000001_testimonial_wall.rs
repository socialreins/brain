use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A testimonial on a team's public wall (`/wall/<team>` in the web app). Nothing is published by
// itself: `published` is only ever set true for a testimonial whose `permission` is `granted`, and
// `published_at` is when it went on the wall, kept while it stays on. Moving the permission away
// from granted takes it off the wall, and so does deleting it.
const UP: &str = "ALTER TABLE testimonials ADD COLUMN published boolean NOT NULL DEFAULT false;
ALTER TABLE testimonials ADD COLUMN published_at timestamptz;
CREATE INDEX testimonials_wall ON testimonials (team_id, published_at DESC, id DESC)
    WHERE published;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
