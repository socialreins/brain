//! SQL of one-off migrations that tests run on their own data: each module is the migration it
//! belongs to, the migration file calls the same constant.

/// `m20261123_000001_all_sets_name`.
pub mod all_sets_name {
    pub const UP: &str = "UPDATE social_sets s SET name = 'All sets' \
    WHERE s.is_default AND s.name = 'Default' AND NOT EXISTS ( \
        SELECT 1 FROM social_sets o WHERE o.team_id = s.team_id AND o.id <> s.id \
        AND o.deleted_at IS NULL AND lower(o.name) = 'all sets')";
}

/// `m20261124_000001_team_code`.
pub mod team_code {
    pub const BACKFILL: &str = "DO $$
DECLARE t uuid; c text;
BEGIN
  FOR t IN SELECT id FROM teams WHERE code IS NULL LOOP
    LOOP
      SELECT string_agg(substr('23456789abcdefghjkmnpqrstuvwxyz', 1 + floor(random() * 31)::int, 1), '')
        INTO c FROM generate_series(1, 6);
      BEGIN
        UPDATE teams SET code = c WHERE id = t;
        EXIT;
      EXCEPTION WHEN unique_violation THEN
      END;
    END LOOP;
  END LOOP;
END $$;";
}

/// `m20261205_000001_contacts`.
pub mod contacts {
    pub const BACKFILL_CONTACTS: &str = "INSERT INTO contacts (id, team_id, platform, external_id, \
    handle, display_name, avatar_url, first_seen_at, last_seen_at) \
    SELECT gen_random_uuid(), team_id, platform, author_id, \
    (array_agg(author_handle ORDER BY received_at DESC) FILTER (WHERE author_handle IS NOT NULL))[1], \
    (array_agg(author_name ORDER BY received_at DESC) FILTER (WHERE author_name IS NOT NULL))[1], \
    (array_agg(author_avatar ORDER BY received_at DESC) FILTER (WHERE author_avatar IS NOT NULL))[1], \
    min(received_at), max(received_at) FROM inbox_items WHERE contact_id IS NULL \
    GROUP BY team_id, platform, author_id \
    ON CONFLICT (team_id, platform, external_id) DO NOTHING";

    pub const BACKFILL_ITEMS: &str = "UPDATE inbox_items i SET contact_id = c.id FROM contacts c \
    WHERE i.contact_id IS NULL AND c.team_id = i.team_id AND c.platform = i.platform \
    AND c.external_id = i.author_id";
}

/// `m20261208_000001_broadcasts`.
pub mod broadcasts {
    pub const BACKFILL_OPT_OUTS: &str =
        "INSERT INTO contact_opt_outs (team_id, platform, external_id) \
    SELECT team_id, platform, author_id FROM (SELECT DISTINCT ON (team_id, platform, author_id) \
    team_id, platform, author_id, lower(btrim(text, E' \\t\\n\\r')) AS said FROM inbox_items \
    WHERE kind = 'dm' AND lower(btrim(text, E' \\t\\n\\r')) IN ('stop', 'unsubscribe', 'start') \
    ORDER BY team_id, platform, author_id, received_at DESC, id DESC) l \
    WHERE l.said <> 'start' ON CONFLICT DO NOTHING";
}

/// `m20270140_000001_answered_threads`.
pub mod answered_threads {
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
}

/// `m20270155_000001_answered_done`.
pub mod answered_done {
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
}

/// `m20270158_000001_replied_is_done`.
pub mod replied_is_done {
    pub const BACKFILL: &str = "
UPDATE inbox_items SET state = 'done'
WHERE state = 'open' AND kind IN ('comment', 'mention') AND replied_at IS NOT NULL;
";
}

/// `m20270164_000001_reply_setup`.
pub mod reply_setup {
    pub const ALREADY_USING: &str = "INSERT INTO ai_reply_layers (id, team_id, setup_at) \
  SELECT gen_random_uuid(), team_id, now() FROM team_ai \
  WHERE source <> 'off' AND comment_replies <> 'off' ON CONFLICT DO NOTHING";
}

/// `m20261217_000001_inbox_accounts`: the accounts an inbox holds, made from the old filters.
pub mod inbox_accounts {
    pub const UP: &str = r#"
CREATE TABLE inbox_accounts (
  inbox_id uuid NOT NULL REFERENCES inboxes (id) ON DELETE CASCADE,
  social_account_id uuid NOT NULL REFERENCES social_accounts (id) ON DELETE CASCADE,
  PRIMARY KEY (inbox_id, social_account_id));
CREATE INDEX inbox_accounts_account_idx ON inbox_accounts (social_account_id);
INSERT INTO inbox_accounts (inbox_id, social_account_id)
  SELECT i.id, a.id FROM inboxes i JOIN social_accounts a ON a.team_id = i.team_id
  WHERE NOT i.is_all AND a.provider IN ('bluesky', 'facebook', 'instagram')
    AND (jsonb_array_length(COALESCE(i.filters->'platforms', '[]')) = 0
         OR i.filters->'platforms' ? a.provider)
    AND (i.filters->>'social_set_id' IS NULL OR EXISTS (
      SELECT 1 FROM social_account_social_set m JOIN social_sets s ON s.id = m.social_set_id
      WHERE m.social_account_id = a.id AND s.deleted_at IS NULL
        AND s.id = (i.filters->>'social_set_id')::uuid))
    AND (jsonb_array_length(COALESCE(i.filters->'account_ids', '[]')) = 0
         OR i.filters->'account_ids' ? a.id::text);
ALTER TABLE inboxes ADD COLUMN filters_before_accounts jsonb;
UPDATE inboxes SET filters_before_accounts = filters,
  filters = filters - 'social_set_id' - 'account_ids' - 'platforms';
WITH made AS (
  INSERT INTO inboxes (id, team_id, name)
    SELECT gen_random_uuid(), t.id, 'Inbox' FROM teams t
    WHERE NOT EXISTS (SELECT 1 FROM inboxes i WHERE i.team_id = t.id AND NOT i.is_all)
    RETURNING id, team_id)
INSERT INTO inbox_accounts (inbox_id, social_account_id)
  SELECT made.id, a.id FROM made JOIN social_accounts a ON a.team_id = made.team_id
  WHERE a.provider IN ('bluesky', 'facebook', 'instagram');"#;
}
