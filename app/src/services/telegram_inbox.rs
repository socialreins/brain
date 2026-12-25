//! Telegram in the inbox: what people write to the team's own bot,
//! and answering it. Everything arrives by webhook (`http/handlers/telegram_webhook.rs`); there is
//! no polling, and Telegram has no way to read a chat's history, so an inbox starts the day it
//! is switched on (`PUT /connections/{id}/telegram-inbox`).
//!
//! What becomes an item:
//! - `dm`: a message to the bot in a private chat (`convo_id` is the person's chat id);
//! - `comment`: a message in the discussion group linked to a connected channel that answers the
//!   automatic copy of a channel post, and, in a connected group, a message that answers one of
//!   the bot's messages or mentions the bot.
//!
//! Everything else is skipped: other bots, the channel's own posts and comments, anonymous
//! administrators (they write as the group), edits, service messages,
//! plain group chatter. An item's `remote_id` is `<chat id>:<message id>`, which is all a reply
//! needs. No file is ever read from Telegram (its links carry the bot token), so a picture,
//! sticker or voice message shows as the attachment placeholder.
//!
//! A bot has one webhook, so the account that was switched on last owns it (its id is in the
//! webhook's address). An update is stored under the account of the same team and bot that holds
//! its chat (a group by its id, a discussion group by `meta.inbox.linked_chat`), and a private
//! chat under the owner. Only accounts whose own switch is on take items.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value as Sql};
use chrono::{DateTime, FixedOffset, Utc};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    models::{InboxItem, SocialAccount},
    state::AppState,
};

use crate::services::automations;

use crate::services::connectors::{
    bluesky::{Author, InboxError},
    telegram::Error as TelegramError,
};

use crate::services::inbox::{self, Fresh};

use crate::services::meta_inbox::{self, Reacted};

/// The update kinds the webhook asks for.
pub const ALLOWED_UPDATES: [&str; 2] = ["message", "message_reaction"];

/// Fields of a message that carry something other than text.
const MEDIA: [&str; 12] = [
    "photo",
    "video",
    "document",
    "sticker",
    "voice",
    "audio",
    "animation",
    "video_note",
    "contact",
    "location",
    "venue",
    "poll",
];

/// The bot an account speaks as (`meta.bot_id`, `meta.bot_username`).
pub struct Bot {
    pub id: i64,
    pub username: Option<String>,
}

impl Bot {
    pub fn of(account: &SocialAccount) -> Option<Self> {
        Some(Self {
            id: account.meta["bot_id"].as_i64()?,
            username: account.meta["bot_username"].as_str().map(str::to_owned),
        })
    }
}

/// What an update holds that the inbox keeps.
pub enum Event {
    Message {
        chat: i64,
        private: bool,
        fresh: Box<Fresh>,
    },
    Reaction {
        chat: i64,
        private: bool,
        reacted: Reacted,
    },
}

/// `<chat id>:<message id>`, the id an item is stored with.
pub fn remote_id(chat: i64, message: i64) -> String {
    format!("{chat}:{message}")
}

/// The chat and message of an item's `remote_id`.
pub fn split(remote_id: &str) -> Option<(i64, i64)> {
    let (chat, message) = remote_id.split_once(':')?;
    Some((chat.parse().ok()?, message.parse().ok()?))
}

fn when(unix: Option<i64>) -> DateTime<FixedOffset> {
    unix.and_then(|s| DateTime::from_timestamp(s, 0))
        .unwrap_or_else(Utc::now)
        .fixed_offset()
}

fn text_of(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Whether `text` names the bot (`@name`, not as the start of a longer name).
fn mentions(text: &str, bot: &Bot) -> bool {
    let Some(name) = bot.username.as_deref() else {
        return false;
    };
    let (text, tag) = (text.to_lowercase(), format!("@{}", name.to_lowercase()));
    text.match_indices(&tag).any(|(at, _)| {
        text[at + tag.len()..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

/// The item or reaction an update holds, if any. Only a new `message` and a `message_reaction`
/// count: an edit, a channel post and anything else are `None`.
pub fn parse(update: &Value, bot: &Bot) -> Option<Event> {
    if let Some(r) = update.get("message_reaction") {
        return reaction(r);
    }
    let m = update.get("message")?;
    let chat = m["chat"]["id"].as_i64()?;
    let message = m["message_id"].as_i64()?;
    let kind = m["chat"]["type"].as_str()?;
    let from = &m["from"];
    let user = from["id"].as_i64()?;
    // A person may write in a group as their own channel: `from` is then a stand-in bot and
    // `sender_chat` the channel. As the group itself, it is an anonymous administrator.
    let channel = Some(&m["sender_chat"])
        .filter(|c| c["type"].as_str() == Some("channel"))
        .and_then(|c| Some((c, c["id"].as_i64()?)));
    // Bots (the group's stand-in included), the bot itself, and the automatic copy of a channel
    // post in its discussion group.
    if (from["is_bot"].as_bool() == Some(true) && channel.is_none())
        || user == bot.id
        || m["is_automatic_forward"].as_bool() == Some(true)
    {
        return None;
    }
    let said = text_of(&m["text"]).or_else(|| text_of(&m["caption"]));
    let text = match said {
        Some(t) => t,
        None if MEDIA.iter().any(|k| !m[*k].is_null()) => inbox::ATTACHMENT_ONLY.to_owned(),
        None => return None,
    };
    let private = kind == "private";
    let replied = &m["reply_to_message"];
    let (item, parent, root, convo) = if private {
        ("dm", None, None, Some(chat.to_string()))
    } else if matches!(kind, "group" | "supergroup") {
        let to = replied["message_id"].as_i64();
        let parent = to.map(|id| remote_id(chat, id));
        if replied["is_automatic_forward"].as_bool() == Some(true) {
            // A comment on a channel post: the post is what the copy was made from.
            let origin = &replied["forward_origin"];
            let post = origin["message_id"].as_i64().map(|p| p.to_string());
            ("comment", parent, post, None)
        } else if (to.is_some() && replied["from"]["id"].as_i64() == Some(bot.id))
            || mentions(&text, bot)
        {
            // An answer to the bot, or a message that names it.
            ("comment", parent.clone(), parent, None)
        } else {
            return None;
        }
    } else {
        return None;
    };
    let (author, names) = match channel {
        Some((c, id)) => ((id, c), [c["title"].as_str(), None]),
        None => (
            (user, from),
            [from["first_name"].as_str(), from["last_name"].as_str()],
        ),
    };
    let name = names.into_iter().flatten().collect::<Vec<_>>().join(" ");
    let username = text_of(&author.1["username"]);
    let permalink = text_of(&m["chat"]["username"]).map(|u| format!("https://t.me/{u}/{message}"));
    Some(Event::Message {
        chat,
        private,
        fresh: Box::new(Fresh {
            kind: item,
            remote_id: remote_id(chat, message),
            remote_cid: None,
            parent,
            root: (root, None),
            convo_id: convo,
            author: Author {
                did: author.0.to_string(),
                handle: username,
                display_name: Some(name).filter(|n| !n.is_empty()),
                avatar: None,
            },
            text,
            at: when(m["date"].as_i64()),
            permalink,
            story: None,
            button_payload: None,
            attachments: Vec::new(),
        }),
    })
}

/// A person's reaction on a message (the bot must be an administrator to hear of it): their
/// first current emoji, or its removal. Reactions from channels and anonymous admins have no
/// `user` and are skipped.
fn reaction(r: &Value) -> Option<Event> {
    let chat = r["chat"]["id"].as_i64()?;
    let message = r["message_id"].as_i64()?;
    let user = r["user"]["id"].as_i64()?;
    if r["user"]["is_bot"].as_bool() == Some(true) {
        return None;
    }
    let emoji = r["new_reaction"].as_array()?.iter().find_map(|e| {
        (e["type"] == "emoji")
            .then(|| text_of(&e["emoji"]))
            .flatten()
    });
    Some(Event::Reaction {
        chat,
        private: r["chat"]["type"].as_str() == Some("private"),
        reacted: Reacted {
            mid: remote_id(chat, message),
            author_id: user.to_string(),
            reaction: emoji.clone(),
            emoji,
            at: when(r["date"].as_i64()),
        },
    })
}

fn sql(sql: &str, values: Vec<Sql>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The account that takes what happens in `chat`, among the team's accounts of `owner`'s bot
/// whose inbox is on: the one that is the chat, else the one whose channel's discussion group is
/// it. A private chat is the owner's.
async fn route(
    app: &AppState,
    owner: &SocialAccount,
    chat: i64,
    private: bool,
) -> Result<Option<SocialAccount>, DbErr> {
    if private {
        return Ok(Some(owner.clone()));
    }
    let stmt = sql(
        "SELECT * FROM social_accounts WHERE team_id = $1 AND provider = 'telegram' \
         AND meta->'inbox'->>'enabled' = 'true' AND meta->>'bot_id' = $2 \
         AND (external_id = $3 OR meta->'inbox'->>'linked_chat' = $3) \
         ORDER BY (external_id = $3) DESC, created_at LIMIT 1",
        vec![
            owner.team_id.into(),
            owner.meta["bot_id"]
                .as_i64()
                .map(|b| b.to_string())
                .unwrap_or_default()
                .into(),
            chat.to_string().into(),
        ],
    );
    app.db
        .query_one_raw(stmt)
        .await?
        .map(|r| SocialAccount::from_result(&r))
        .transpose()
}

/// The discussion group and the channel it belongs to, when `update` shows them: Telegram copies
/// each channel post into the group, and a comment answers that copy.
fn discussion(update: &Value) -> Option<(i64, i64)> {
    let m = update.get("message")?;
    let copy = [m, &m["reply_to_message"]]
        .into_iter()
        .find(|c| c["is_automatic_forward"].as_bool() == Some(true))?;
    Some((
        m["chat"]["id"].as_i64()?,
        copy["forward_origin"]["chat"]["id"].as_i64()?,
    ))
}

/// Remembers a discussion group given to its channel, or changed, after the inbox was switched
/// on: `switch_on` reads it once, and Telegram does not say when it changes.
async fn learn_group(app: &AppState, owner: &SocialAccount, update: &Value) -> Result<(), DbErr> {
    let (Some(bot), Some((group, channel))) = (Bot::of(owner), discussion(update)) else {
        return Ok(());
    };
    let stmt = sql(
        "UPDATE social_accounts SET meta = jsonb_set(meta, '{inbox,linked_chat}', to_jsonb($4::bigint)) \
         WHERE team_id = $1 AND provider = 'telegram' AND meta->>'bot_id' = $2 \
         AND external_id = $3 AND meta->'inbox'->>'enabled' = 'true' \
         AND meta->'inbox'->>'linked_chat' IS DISTINCT FROM ($4::bigint)::text",
        vec![
            owner.team_id.into(),
            bot.id.to_string().into(),
            channel.to_string().into(),
            group.into(),
        ],
    );
    app.db.execute_raw(stmt).await?;
    Ok(())
}

/// Stores what `update` holds, for `owner`'s bot, adding each new item (with its account) to
/// `fresh` for the automations. Idempotent: a repeated delivery adds nothing.
pub async fn ingest(
    app: &AppState,
    owner: &SocialAccount,
    update: &Value,
    fresh: &mut Vec<(SocialAccount, InboxItem)>,
) -> Result<(), DbErr> {
    let Some(bot) = Bot::of(owner) else {
        return Ok(());
    };
    learn_group(app, owner, update).await?;
    match parse(update, &bot) {
        None => {}
        Some(Event::Message {
            chat,
            private,
            fresh: item,
        }) => {
            let Some(account) = route(app, owner, chat, private).await? else {
                return Ok(());
            };
            // The connected channel writing in its own group is the team, not a visitor.
            if item.author.did == account.external_id {
                return Ok(());
            }
            if let Some(item) = inbox::store(&app.db, &account, *item, app.billing.on()).await? {
                fresh.push((account, item));
            }
        }
        Some(Event::Reaction {
            chat,
            private,
            reacted,
        }) => {
            if let Some(account) = route(app, owner, chat, private).await? {
                meta_inbox::record_reaction(app, &account, &reacted).await?;
            }
        }
    }
    Ok(())
}

/// Runs the automations over new items, oldest first. An item whose run fails keeps no
/// `automated_at`, so the sweep takes it again.
pub async fn follow_up(app: &AppState, fresh: Vec<(SocialAccount, InboxItem)>) {
    for (account, item) in fresh {
        if let Err(e) = automations::run(app, &account, &item).await {
            tracing::error!(error = %e, item = %item.id, "automations failed");
        }
    }
}

/// Answers `item` as the bot, once: a DM in the person's private chat, a comment in its group
/// as a reply to it (plain text, Telegram's 4096 characters). The id of what went out.
pub async fn send(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    text: &str,
) -> Result<String, InboxError> {
    let Some((chat, message)) = split(&item.remote_id) else {
        return Err(InboxError::Invalid("not_repliable"));
    };
    let Some(token) = inbox::secret(app, account) else {
        return Err(InboxError::TelegramReconnect);
    };
    let to = (item.kind != "dm").then_some(message);
    let sent = app
        .connectors
        .telegram
        .send_message(&token, chat, text, to)
        .await?;
    Ok(remote_id(chat, sent))
}

/// Reacts to a message of the inbox as the bot with an emoji, or takes the reaction back,
/// and keeps it on the item (`moderation.reacted`, shown as `my_reaction`). The inner `Err`
/// says why nothing was done; Telegram only allows its own set of reaction emoji and a bot
/// that is an administrator of the chat in groups.
pub async fn react(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    emoji: Option<&str>,
) -> Result<Result<(), InboxError>, DbErr> {
    let Some((chat, message)) = split(&item.remote_id) else {
        return Ok(Err(InboxError::Invalid("not_supported")));
    };
    let Some(token) = inbox::secret(app, account) else {
        return Ok(Err(InboxError::TelegramReconnect));
    };
    if let Err(e) = app
        .connectors
        .telegram
        .set_reaction(&token, chat, message, emoji)
        .await
    {
        return Ok(Err(e));
    }
    let stmt = match emoji {
        Some(e) => sql(
            "UPDATE inbox_items SET moderation = moderation || $2::jsonb WHERE id = $1",
            vec![item.id.into(), serde_json::json!({ "reacted": e }).into()],
        ),
        None => sql(
            "UPDATE inbox_items SET moderation = moderation - 'reacted' WHERE id = $1",
            vec![item.id.into()],
        ),
    };
    app.db.execute_raw(stmt).await?;
    Ok(Ok(()))
}

/// The webhook's address for an account: `{BRAIN_URL}/webhooks/telegram/{id}`, only for a public
/// `https` address (Telegram calls nothing else).
pub fn webhook_url(brain_url: &str, account: Uuid) -> Option<String> {
    let base = brain_url.trim_end_matches('/');
    let host = base.strip_prefix("https://")?.split('/').next()?;
    let local = host.starts_with("localhost")
        || host.starts_with("127.")
        || host.starts_with("10.")
        || host.starts_with("192.168.")
        || host.ends_with(".local")
        || host.starts_with('[');
    (!host.is_empty() && !local).then(|| format!("{base}/webhooks/telegram/{account}"))
}

/// Why the inbox could not be switched on or off.
#[derive(Debug)]
pub enum SwitchError {
    /// `BRAIN_URL` is not a public `https` address, which is all Telegram calls.
    NeedsPublicAddress,
    Telegram(TelegramError),
    Db(DbErr),
}

impl SwitchError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NeedsPublicAddress => "inbox_needs_public_address",
            Self::Telegram(e) => e.code(),
            Self::Db(_) => "internal",
        }
    }
}

impl From<DbErr> for SwitchError {
    fn from(e: DbErr) -> Self {
        Self::Db(e)
    }
}

/// The team's accounts of `bot` whose inbox is on, oldest first.
async fn on_for_bot(app: &AppState, team: Uuid, bot: i64) -> Result<Vec<SocialAccount>, DbErr> {
    let stmt = sql(
        "SELECT * FROM social_accounts WHERE team_id = $1 AND provider = 'telegram' \
         AND meta->>'bot_id' = $2 AND meta->'inbox'->>'enabled' = 'true' ORDER BY created_at, id",
        vec![team.into(), bot.to_string().into()],
    );
    app.db
        .query_all_raw(stmt)
        .await?
        .iter()
        .map(SocialAccount::from_result)
        .collect()
}

/// Makes `owner` the account Telegram calls for its bot: a new secret goes to Telegram and its
/// hash to every account of the team on that bot whose inbox is on, so any of them answers the
/// check. `owner` must already be marked on.
async fn point(app: &AppState, owner: &SocialAccount, bot: i64) -> Result<(), SwitchError> {
    let (Some(token), Some(url)) = (
        inbox::secret(app, owner),
        webhook_url(&app.site.brain_url, owner.id),
    ) else {
        return Err(match inbox::secret(app, owner) {
            Some(_) => SwitchError::NeedsPublicAddress,
            None => SwitchError::Telegram(TelegramError::InvalidToken),
        });
    };
    let secret = socialreins_core::token::new();
    app.connectors
        .telegram
        .set_webhook(&token, &url, &secret, &ALLOWED_UPDATES)
        .await
        .map_err(SwitchError::Telegram)?;
    let stmt = sql(
        "UPDATE social_accounts SET meta = jsonb_set(meta, '{inbox,secret_hash}', to_jsonb($3::text)) \
         WHERE team_id = $1 AND provider = 'telegram' AND meta->>'bot_id' = $2 \
         AND meta->'inbox'->>'enabled' = 'true'",
        vec![
            owner.team_id.into(),
            bot.to_string().into(),
            socialreins_core::token::hash(&secret).into(),
        ],
    );
    app.db.execute_raw(stmt).await?;
    Ok(())
}

/// Switches the inbox on for `account`: Telegram is pointed at brain (`setWebhook`, with a secret
/// brain keeps only the hash of) and the account's discussion group, if its channel has one, is
/// remembered. Nothing changes when Telegram refuses. Safe to repeat.
pub async fn switch_on(app: &AppState, account: &SocialAccount) -> Result<(), SwitchError> {
    let Some(bot) = Bot::of(account) else {
        return Err(SwitchError::Telegram(TelegramError::Failed));
    };
    let Some(token) = inbox::secret(app, account) else {
        return Err(SwitchError::Telegram(TelegramError::InvalidToken));
    };
    if webhook_url(&app.site.brain_url, account.id).is_none() {
        return Err(SwitchError::NeedsPublicAddress);
    }
    let linked = match account.external_id.parse::<i64>() {
        Ok(chat) => app.connectors.telegram.linked_chat(&token, chat).await,
        Err(_) => None,
    };
    // Marked on first (the secret's hash comes with `point`), so `point` finds it; put back
    // when Telegram refuses.
    let before = account.meta["inbox"].clone();
    let mark = sql(
        "UPDATE social_accounts SET meta = meta || jsonb_build_object('inbox', \
           COALESCE(meta->'inbox', '{}'::jsonb) || jsonb_build_object('enabled', true, \
           'linked_chat', $2::bigint)) WHERE id = $1",
        vec![account.id.into(), linked.into()],
    );
    app.db.execute_raw(mark).await?;
    let marked = SocialAccount::find(account.id)
        .await
        .map_err(crate::models::db_err)?
        .unwrap_or_else(|| account.clone());
    if let Err(e) = point(app, &marked, bot.id).await {
        let undo = sql(
            "UPDATE social_accounts SET meta = CASE WHEN $2::jsonb IS NULL OR $2::jsonb = 'null'::jsonb \
             THEN meta - 'inbox' ELSE jsonb_set(meta, '{inbox}', $2::jsonb) END WHERE id = $1",
            vec![account.id.into(), before.into()],
        );
        app.db.execute_raw(undo).await?;
        return Err(e);
    }
    Ok(())
}

/// Switches the inbox off for `account`. Telegram stops calling brain for the bot unless another
/// account of the team on the same bot still has its inbox on: the webhook then goes to that one.
pub async fn switch_off(app: &AppState, account: &SocialAccount) -> Result<(), SwitchError> {
    if account.meta["inbox"]["enabled"].as_bool() != Some(true) {
        return Ok(());
    }
    let off = sql(
        "UPDATE social_accounts SET meta = jsonb_set(meta, '{inbox}', \
         (meta->'inbox') - 'secret_hash' || '{\"enabled\": false}'::jsonb) WHERE id = $1",
        vec![account.id.into()],
    );
    app.db.execute_raw(off).await?;
    let Some(bot) = Bot::of(account) else {
        return Ok(());
    };
    let rest = on_for_bot(app, account.team_id, bot.id).await?;
    match rest.first() {
        Some(next) => point(app, next, bot.id).await,
        None => match inbox::secret(app, account) {
            Some(token) => app
                .connectors
                .telegram
                .delete_webhook(&token)
                .await
                .map_err(SwitchError::Telegram),
            None => Ok(()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BOT: i64 = 777;

    fn bot() -> Bot {
        Bot {
            id: BOT,
            username: Some("acme_bot".into()),
        }
    }

    fn person() -> Value {
        json!({"id": 42, "is_bot": false, "first_name": "Ada", "last_name": "Lovelace",
            "username": "ada"})
    }

    fn message(chat: Value, extra: Value) -> Value {
        let mut m = json!({"message_id": 9, "date": 1_765_000_000, "chat": chat,
            "from": person(), "text": "hello"});
        for (k, v) in extra.as_object().unwrap() {
            m[k] = v.clone();
        }
        json!({"update_id": 1, "message": m})
    }

    fn fresh(e: Option<Event>) -> (i64, bool, Fresh) {
        match e {
            Some(Event::Message {
                chat,
                private,
                fresh,
            }) => (chat, private, *fresh),
            _ => panic!("not a message"),
        }
    }

    #[test]
    fn a_private_message_to_the_bot_is_a_dm_in_the_persons_chat() {
        let u = message(json!({"id": 42, "type": "private"}), json!({}));
        let (chat, private, f) = fresh(parse(&u, &bot()));
        assert_eq!((chat, private, f.kind), (42, true, "dm"));
        assert_eq!(f.remote_id, "42:9");
        assert_eq!(f.convo_id.as_deref(), Some("42"));
        assert_eq!(f.text, "hello");
        assert_eq!(f.author.did, "42");
        assert_eq!(f.author.handle.as_deref(), Some("ada"));
        assert_eq!(f.author.display_name.as_deref(), Some("Ada Lovelace"));
        assert!(f.permalink.is_none());
        assert_eq!(split(&f.remote_id), Some((42, 9)));
    }

    #[test]
    fn a_comment_on_a_channel_post_is_a_comment_under_that_post() {
        let chat = json!({"id": -1001, "type": "supergroup", "username": "acme_talk"});
        let copy = json!({"message_id": 5, "is_automatic_forward": true,
            "forward_origin": {"type": "channel", "message_id": 31,
                "chat": {"id": -1002, "type": "channel"}}});
        let u = message(chat, json!({"reply_to_message": copy}));
        let (chat, private, f) = fresh(parse(&u, &bot()));
        assert_eq!((chat, private, f.kind), (-1001, false, "comment"));
        assert_eq!(f.remote_id, "-1001:9");
        assert_eq!(f.parent.as_deref(), Some("-1001:5"));
        assert_eq!(f.root.0.as_deref(), Some("31"));
        assert!(f.convo_id.is_none());
        assert_eq!(f.permalink.as_deref(), Some("https://t.me/acme_talk/9"));
        assert_eq!(split(&f.remote_id), Some((-1001, 9)));
    }

    #[test]
    fn a_group_message_is_an_item_only_when_it_answers_the_bot_or_names_it() {
        let group = || json!({"id": -1003, "type": "group"});
        let answer =
            json!({"reply_to_message": {"message_id": 4, "from": {"id": BOT, "is_bot": true}}});
        let (_, _, f) = fresh(parse(&message(group(), answer), &bot()));
        assert_eq!((f.kind, f.parent.as_deref()), ("comment", Some("-1003:4")));
        let named = json!({"text": "thanks @Acme_Bot, that works"});
        let (_, _, f) = fresh(parse(&message(group(), named), &bot()));
        assert_eq!((f.kind, f.parent), ("comment", None));
        // Chatter, a reply to someone else, and a longer name are not for the bot.
        for extra in [
            json!({}),
            json!({"reply_to_message": {"message_id": 4, "from": {"id": 5, "is_bot": false}}}),
            json!({"text": "@acme_bot_two hello"}),
        ] {
            assert!(parse(&message(group(), extra), &bot()).is_none());
        }
    }

    #[test]
    fn a_comment_written_as_a_channel_is_by_that_channel_and_one_as_the_group_is_skipped() {
        let group = || json!({"id": -1001, "type": "supergroup"});
        let copy = || {
            json!({"message_id": 5, "is_automatic_forward": true, "forward_origin":
            {"type": "channel", "message_id": 31, "chat": {"id": -1002, "type": "channel"}}})
        };
        let stand_in = |name: &str| json!({"id": 136_817_688, "is_bot": true, "first_name": name});
        let as_channel = json!({"from": stand_in("Channel"), "reply_to_message": copy(),
            "sender_chat": {"id": -1009, "type": "channel", "title": "Ada Writes",
                "username": "ada_writes"}});
        let (_, _, f) = fresh(parse(&message(group(), as_channel), &bot()));
        assert_eq!(f.kind, "comment");
        assert_eq!(f.author.did, "-1009");
        assert_eq!(f.author.handle.as_deref(), Some("ada_writes"));
        assert_eq!(f.author.display_name.as_deref(), Some("Ada Writes"));
        let as_group = json!({"from": stand_in("Group"), "reply_to_message": copy(),
            "sender_chat": {"id": -1001, "type": "supergroup", "title": "Acme talk"}});
        assert!(parse(&message(group(), as_group), &bot()).is_none());
    }

    #[test]
    fn bots_the_bot_itself_the_copy_of_a_post_and_edits_are_skipped() {
        let private = || json!({"id": 42, "type": "private"});
        let mut other = message(private(), json!({}));
        other["message"]["from"]["is_bot"] = json!(true);
        assert!(parse(&other, &bot()).is_none());
        let mut own = message(private(), json!({}));
        own["message"]["from"]["id"] = json!(BOT);
        assert!(parse(&own, &bot()).is_none());
        let copy = message(
            json!({"id": -1001, "type": "supergroup"}),
            json!({"is_automatic_forward": true, "text": "post"}),
        );
        assert!(parse(&copy, &bot()).is_none());
        let edit =
            json!({"update_id": 2, "edited_message": message(private(), json!({}))["message"]});
        assert!(parse(&edit, &bot()).is_none());
        // The channel's own posts, and a service message with nothing in it.
        let post = json!({"update_id": 3, "channel_post": {"message_id": 1, "chat": {"id": -1002,
            "type": "channel"}, "text": "news"}});
        assert!(parse(&post, &bot()).is_none());
        let mut joined = message(private(), json!({"new_chat_members": [{"id": 1}]}));
        joined["message"].as_object_mut().unwrap().remove("text");
        assert!(parse(&joined, &bot()).is_none());
    }

    #[test]
    fn a_picture_is_kept_as_the_placeholder_and_its_caption_as_the_text() {
        let mut u = message(
            json!({"id": 42, "type": "private"}),
            json!({"photo": [{"file_id": "x"}]}),
        );
        u["message"].as_object_mut().unwrap().remove("text");
        let (_, _, f) = fresh(parse(&u, &bot()));
        assert_eq!(f.text, inbox::ATTACHMENT_ONLY);
        u["message"]["caption"] = json!("look");
        assert_eq!(fresh(parse(&u, &bot())).2.text, "look");
    }

    #[test]
    fn a_reaction_is_the_persons_first_emoji_or_its_removal() {
        let r = |new: Value| {
            json!({"update_id": 4, "message_reaction": {"chat": {"id": 42, "type": "private"},
                "message_id": 9, "user": {"id": 42, "is_bot": false}, "date": 1_765_000_000,
                "old_reaction": [], "new_reaction": new}})
        };
        let Some(Event::Reaction {
            chat,
            private,
            reacted,
        }) = parse(&r(json!([{"type": "emoji", "emoji": "👍"}])), &bot())
        else {
            panic!("not a reaction");
        };
        assert_eq!((chat, private), (42, true));
        assert_eq!(reacted.mid, "42:9");
        assert_eq!(reacted.emoji.as_deref(), Some("👍"));
        let Some(Event::Reaction { reacted, .. }) = parse(&r(json!([])), &bot()) else {
            panic!("not a reaction");
        };
        assert!(reacted.emoji.is_none() && reacted.reaction.is_none());
    }

    #[test]
    fn the_webhook_address_is_public_https_only() {
        let id = Uuid::nil();
        let ok = format!("https://brain.example.com/webhooks/telegram/{id}");
        assert_eq!(webhook_url("https://brain.example.com/", id), Some(ok));
        for bad in [
            "http://brain.example.com",
            "https://localhost:8080",
            "https://127.0.0.1",
            "https://192.168.1.5",
            "https://nas.local",
            "",
        ] {
            assert_eq!(webhook_url(bad, id), None, "{bad}");
        }
    }
}
