use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A team's to-do list next to its inbox. A task holds a title, an optional note, a status, an
// optional assignee from the team, an optional due date, and the comment, message or post it came
// from. Every member reads and edits the team's tasks; the source links go null with their item
// or post, so a task outlives both. `completed_at` is set while the task is done.
const UP: &str = "CREATE TABLE tasks (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    team_id uuid NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 200),
    notes text,
    status text NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'done')),
    assignee_id uuid REFERENCES users(id) ON DELETE SET NULL,
    due_at timestamptz,
    inbox_item_id uuid REFERENCES inbox_items(id) ON DELETE SET NULL,
    post_id uuid REFERENCES posts(id) ON DELETE SET NULL,
    created_by uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    completed_at timestamptz
);
CREATE INDEX tasks_team_status ON tasks (team_id, status);
CREATE INDEX tasks_assignee ON tasks (assignee_id);
CREATE INDEX tasks_due ON tasks (due_at);";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS tasks;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
