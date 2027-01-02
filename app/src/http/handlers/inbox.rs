//! Inboxes and their items, for the current team. Members read inboxes, reply to items,
//! mark them done and assign them; owners and admins create, change and delete inboxes, as with sets. Every
//! team has an "All" inbox (made on first use) that holds every item and cannot be changed or
//! deleted. A custom inbox holds the items of its accounts (`inbox_accounts`; an account may be
//! in several), narrowed by its `filters`.
use crate::http::extract::State;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::database::{
    action_lock, ConnectionTrait, DatabaseTransaction, DbBackend, DbErr, Statement,
    TransactionTrait, Value,
};
use axum::{
    extract::{rejection::QueryRejection, FromRequestParts, Query},
    http::{request::Parts, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use laravel::db;
use laravel::model::{create, update};
use socialreins_core::team;
use uuid::Uuid;

use crate::http::handlers::api_tokens::Actor;
use crate::http::handlers::auth::{internal, Body, FromWeb};
use crate::http::handlers::teams::InTeam;
use crate::http::handlers::waitlist::error;
use crate::http::requests::inbox::{
    BulkChange, BulkModerateInput, CommentCountsQuery, ConversationQuery, CountQuery, InboxInput,
    ItemChange, ItemQuery, ModerateInput, ReactionInput,
};
use crate::http::resources::inbox::{
    Assignee, Author, BulkChanged, BulkItemResult, BulkModerated, BulkModeratedItem, CommentCounts,
    Conversation, ConversationPage, Count, ForeignIds, Inbox, Item, ItemPage, Moderation,
    PendingReply, PostCount, PostSummary, Reaction, Refreshed, Reply, ReplyInput, ReplyItems,
    ReplyJob, ReplyTo, ReplyWindow, StillThere, ThreadContext, ThreadPost, Video,
};
use crate::http::resources::waitlist::Error;
use crate::models::InboxReaction;
use crate::modules::billing::handlers::plan_limit;
use crate::modules::billing::{self, Limit};
use crate::services::connectors::{
    bluesky::{self, InboxError},
    meta::Moderate,
};
use crate::services::inbox::{self, filter_sql, Filters, Via};
use crate::services::meta_inbox;
use crate::services::numbered::{self, InboxId, ItemId, ID_PARAM};
use crate::services::team_turn::team_turn;
use crate::services::youtube_inbox;
use crate::{
    models::{
        chrono_of, db_err, Inbox as InboxRow, InboxItem, InboxReply, SocialAccount,
        Team as TeamRow, User,
    },
    state::AppState,
};

/// Most inboxes one team holds, "All" included.
const MAX_INBOXES: u64 = 50;
const PAGE: u64 = 50;
const MAX_PAGE: u64 = 100;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn forbidden() -> Response {
    reply(StatusCode::FORBIDDEN, "forbidden")
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

fn inbox_json(i: InboxRow, account_ids: Vec<Uuid>) -> Inbox {
    Inbox {
        id: i.id,
        number: i.number,
        name: i.name,
        is_all: i.is_all,
        account_ids,
        filters: serde_json::from_value(i.filters).unwrap_or_default(),
        created_at: chrono_of(i.created_at),
        updated_at: chrono_of(i.updated_at),
        open_count: None,
        open_dm_count: None,
        open_comment_count: None,
    }
}

/// The inbox whose accounts hold its items: `None` for "All", which holds every one.
fn accounts_of(i: &InboxRow) -> Option<Uuid> {
    (!i.is_all).then_some(i.id)
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The accounts of each of the team's inboxes, sorted.
async fn accounts_by_inbox(
    db: &impl ConnectionTrait,
    team_id: Uuid,
) -> Result<HashMap<Uuid, Vec<Uuid>>, DbErr> {
    let rows = db
        .query_all_raw(sql(
            "SELECT ia.inbox_id, ia.social_account_id FROM inbox_accounts ia \
             JOIN inboxes b ON b.id = ia.inbox_id WHERE b.team_id = $1 \
             ORDER BY ia.social_account_id",
            vec![team_id.into()],
        ))
        .await?;
    let mut out: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for r in rows {
        let (inbox, account) = (
            r.try_get("", "inbox_id")?,
            r.try_get("", "social_account_id")?,
        );
        out.entry(inbox).or_default().push(account);
    }
    Ok(out)
}

/// Makes `accounts` (checked by `checked`) the inbox's accounts. Run in a `db::transaction`.
async fn set_accounts(inbox: Uuid, accounts: &[Uuid]) -> laravel::Result<()> {
    db::query!("DELETE FROM inbox_accounts WHERE inbox_id = {inbox}")
        .update()
        .await?;
    let ids = serde_json::to_string(accounts).unwrap_or_else(|_| "[]".to_owned());
    db::query!(
        "INSERT INTO inbox_accounts (inbox_id, social_account_id) \
         SELECT {inbox}, id FROM social_accounts \
         WHERE id IN (SELECT jsonb_array_elements_text({ids}::jsonb)::uuid)"
    )
    .insert()
    .await?;
    Ok(())
}

fn url_of(remote_id: &str) -> Option<String> {
    bluesky::post_url(remote_id)
}

/// Each contact's tags, by name.
pub(crate) async fn tags_of(
    db: &impl ConnectionTrait,
    contacts: impl IntoIterator<Item = Uuid>,
) -> Result<HashMap<Uuid, Vec<String>>, DbErr> {
    let mut values = Vec::new();
    let p = inbox::placeholders(&mut values, contacts.into_iter().map(Into::into));
    let mut tags: HashMap<Uuid, Vec<String>> = HashMap::new();
    if values.is_empty() {
        return Ok(tags);
    }
    let sql =
        format!("SELECT contact_id, tag FROM contact_tags WHERE contact_id IN ({p}) ORDER BY tag");
    let stmt = Statement::from_sql_and_values(DbBackend::Postgres, sql, values);
    for r in db.query_all_raw(stmt).await? {
        let (id, tag) = (r.try_get("", "contact_id")?, r.try_get("", "tag")?);
        tags.entry(id).or_default().push(tag);
    }
    Ok(tags)
}

/// The team's custom inboxes, each with its filters, oldest first.
async fn custom_inboxes(team_id: Uuid) -> Result<Vec<(Uuid, Filters)>, DbErr> {
    let rows = InboxRow::query()
        .filter(InboxRow::team_id.eq(team_id) & InboxRow::is_all.eq(false))
        .order_by(InboxRow::created_at.asc())
        .order_by(InboxRow::id.asc())
        .get()
        .await
        .map_err(db_err)?;
    Ok(rows
        .into_iter()
        .map(|i| {
            let f = serde_json::from_value(i.filters).unwrap_or_default();
            (i.id, f)
        })
        .collect())
}

/// For each of `items`, a column `c<n>` telling whether the n-th of `inboxes` holds it, decided
/// by `filter_sql` (ILIKE included) exactly as the inbox's list decides it.
pub fn held_sql(items: &[Uuid], inboxes: &[(Uuid, Filters)]) -> Statement {
    let mut values: Vec<Value> = Vec::new();
    let ids = inbox::placeholders(&mut values, items.iter().map(|&i| i.into()));
    let cols: String = inboxes
        .iter()
        .enumerate()
        .map(|(n, (id, f))| {
            let cond = filter_sql(Some(*id), f, &mut values);
            format!(", COALESCE(TRUE{cond}, false) AS c{n}")
        })
        .collect();
    let sql = format!("SELECT i.id{cols} FROM inbox_items i WHERE i.id IN ({ids})");
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The custom inboxes that hold each of `items`.
async fn held_by(
    db: &impl ConnectionTrait,
    items: &[InboxItem],
) -> Result<HashMap<Uuid, Vec<Uuid>>, DbErr> {
    let mut out: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    let Some(first) = items.first() else {
        return Ok(out);
    };
    let inboxes = custom_inboxes(first.team_id).await?;
    if inboxes.is_empty() {
        return Ok(out);
    }
    let ids: Vec<Uuid> = items.iter().map(|i| i.id).collect();
    for r in db.query_all_raw(held_sql(&ids, &inboxes)).await? {
        let mut held = Vec::new();
        for (n, (id, _)) in inboxes.iter().enumerate() {
            if r.try_get::<bool>("", &format!("c{n}"))? {
                held.push(*id);
            }
        }
        out.insert(r.try_get("", "id")?, held);
    }
    Ok(out)
}

/// The latest message each person (of the Meta DMs in `rows`) wrote to each account.
async fn last_messages(
    rows: &[InboxItem],
) -> Result<HashMap<(Uuid, String), DateTime<FixedOffset>>, DbErr> {
    let meta_dm =
        |i: &&InboxItem| i.kind == "dm" && matches!(i.platform.as_str(), "facebook" | "instagram");
    let dms: Vec<_> = rows.iter().filter(meta_dm).collect();
    if dms.is_empty() {
        return Ok(HashMap::new());
    }
    let accounts: Vec<Uuid> = dms.iter().map(|i| i.social_account_id).collect();
    let authors: Vec<String> = dms.iter().map(|i| i.author_id.clone()).collect();
    let found = laravel::db::query!(
        "SELECT social_account_id, author_id, max(received_at) AS last FROM inbox_items \
         WHERE kind = 'dm' AND social_account_id IN ({...accounts}) AND author_id IN ({...authors}) \
         GROUP BY social_account_id, author_id"
    )
    .select()
    .await
    .map_err(db_err)?;
    let mut latest = Vec::new();
    for r in found {
        let (account, author, last): (Uuid, String, laravel::time::Timestamp) = (
            r.try_get("social_account_id").map_err(db_err)?,
            r.try_get("author_id").map_err(db_err)?,
            r.try_get("last").map_err(db_err)?,
        );
        latest.push((account, author, chrono_of(last)));
    }
    Ok(latest.into_iter().map(|(a, p, t)| ((a, p), t)).collect())
}

/// The videos (by id) the YouTube items in `rows` sit under, and the parent comments (by account and id) that the
/// replies among `rows` answer, on any network.
async fn thread_context(
    db: &impl ConnectionTrait,
    rows: &[InboxItem],
) -> Result<(HashMap<String, Video>, HashMap<(Uuid, String), ReplyTo>), DbErr> {
    let yt: Vec<&InboxItem> = rows.iter().filter(|i| i.platform == "youtube").collect();
    let ids: Vec<String> = yt.iter().filter_map(|i| i.root_remote_id.clone()).collect();
    let videos = if yt.is_empty() {
        HashMap::new()
    } else {
        db.query_all_raw(sql(
            "SELECT video_id, title, thumbnail FROM youtube_videos WHERE video_id = ANY($1)",
            vec![ids.into()],
        ))
        .await?
        .iter()
        .map(|r| {
            let id: String = r.try_get("", "video_id")?;
            let url = crate::services::connectors::youtube::watch_url(&id);
            let video = Video {
                id: id.clone(),
                title: r.try_get("", "title")?,
                thumbnail_url: r.try_get("", "thumbnail")?,
                url,
            };
            Ok((id, video))
        })
        .collect::<Result<_, DbErr>>()?
    };
    let replies: Vec<&InboxItem> = rows
        .iter()
        .filter(|i| matches!(i.kind.as_str(), "comment" | "mention"))
        .filter(|i| i.parent_remote_id.is_some() && i.parent_remote_id != i.root_remote_id)
        .collect();
    let parents = if replies.is_empty() {
        HashMap::new()
    } else {
        let accounts: Vec<Uuid> = replies.iter().map(|i| i.social_account_id).collect();
        let remotes: Vec<String> = replies
            .iter()
            .filter_map(|i| i.parent_remote_id.clone())
            .collect();
        let mut held = InboxItem::query()
            .filter(InboxItem::social_account_id.is_in(accounts))
            .filter(InboxItem::remote_id.is_in(remotes))
            .filter(InboxItem::kind.is_in(vec!["comment".to_owned(), "mention".to_owned()]))
            .get()
            .await
            .map_err(db_err)?;
        crate::services::linkedin_inbox::fill(db, &mut held).await?;
        held.into_iter()
            .map(|p| {
                let to = ReplyTo {
                    id: p.id,
                    author_name: p.author_name.or(p.author_handle),
                    text: p.text,
                    replied_at: p.replied_at.map(chrono_of),
                    liked: p.moderation["liked"].as_bool() == Some(true),
                };
                ((p.social_account_id, p.remote_id), to)
            })
            .collect()
    };
    Ok((videos, parents))
}

/// The posts the comments and mentions in `rows` sit under: ours by `post_id` (with this
/// account's published link and time), else the cached `inbox_posts` row of the thread's first
/// post. Two reads for the whole page; no network call.
///
/// A post's picture is the one its network gave (`inbox_posts.media_url`, read once by the inbox
/// sync), for ours as well, as brain's own kept copy of it once the sync made one
/// (`kept_pictures.url`, a `/pictures/` link that does not expire). `posts.media` and `posts.cover` hold the addresses the files were
/// read from at publish time (a share link to a video file, a signed link that expires, an upload
/// brain deletes once the post settles), and brain keeps no copy of its own, so none of them is a
/// picture to show later. One of ours the network gave no picture for has none.
async fn post_context(
    db: &impl ConnectionTrait,
    rows: &[InboxItem],
) -> Result<
    (
        HashMap<(Uuid, Uuid), PostSummary>,
        HashMap<(Uuid, String), PostSummary>,
    ),
    DbErr,
> {
    let root = |i: &InboxItem| {
        i.root_remote_id
            .clone()
            .unwrap_or_else(|| i.remote_id.clone())
    };
    let talk: Vec<&InboxItem> = rows
        .iter()
        .filter(|i| i.kind == "comment" || i.kind == "mention")
        .collect();
    let mut by_root = HashMap::new();
    // What the network showed for each post, ours included: (account, post) to its picture.
    let mut pictures: HashMap<(Uuid, String), String> = HashMap::new();
    if !talk.is_empty() {
        let accounts: Vec<Uuid> = talk.iter().map(|i| i.social_account_id).collect();
        let roots: Vec<String> = talk.iter().map(|i| root(i)).collect();
        // Brain's own copy of the picture (`pictures.rs`) when it has one: the network's link
        // is signed and dies in days, the copy does not.
        let found = db
            .query_all_raw(sql(
                "SELECT p.social_account_id, p.remote_id, p.text, \
                 COALESCE(k.url, p.media_url) AS media_url, p.url, p.posted_at \
                 FROM inbox_posts p LEFT JOIN kept_pictures k \
                   ON k.social_account_id = p.social_account_id AND k.kind = 'post' \
                   AND k.remote_id = p.remote_id \
                 WHERE p.social_account_id = ANY($1) AND p.remote_id = ANY($2)",
                vec![accounts.into(), roots.into()],
            ))
            .await?;
        for r in found {
            let account: Uuid = r.try_get("", "social_account_id")?;
            let remote: String = r.try_get("", "remote_id")?;
            let summary = PostSummary {
                id: None,
                number: None,
                remote_id: Some(remote.clone()),
                text: r.try_get("", "text")?,
                media_url: r.try_get("", "media_url")?,
                posted_at: r.try_get("", "posted_at")?,
                url: r.try_get("", "url")?,
            };
            if let Some(picture) = &summary.media_url {
                pictures.insert((account, remote.clone()), picture.clone());
            }
            // A read that failed, or a post with nothing to show: the item keeps what it had
            // before the caption existed rather than an empty post over it.
            if summary.text.is_empty() && summary.media_url.is_none() && summary.url.is_none() {
                continue;
            }
            by_root.insert((account, remote), summary);
        }
    }
    let ours: Vec<&InboxItem> = talk
        .iter()
        .copied()
        .filter(|i| i.post_id.is_some())
        .collect();
    let mut by_post = HashMap::new();
    if !ours.is_empty() {
        let posts: Vec<Uuid> = ours.iter().filter_map(|i| i.post_id).collect();
        let accounts: Vec<Uuid> = ours.iter().map(|i| i.social_account_id).collect();
        let found = db
            .query_all_raw(sql(
                "SELECT p.id, p.number, p.body, p.published_at, \
                 t.social_account_id, t.remote_id, t.remote_url, t.published_at AS target_at \
                 FROM posts p JOIN post_targets t ON t.post_id = p.id \
                 WHERE p.id = ANY($1) AND t.social_account_id = ANY($2)",
                vec![posts.into(), accounts.into()],
            ))
            .await?;
        for r in found {
            let id: Uuid = r.try_get("", "id")?;
            let account: Uuid = r.try_get("", "social_account_id")?;
            let at: Option<DateTime<FixedOffset>> = r.try_get("", "target_at")?;
            let remote_id: Option<String> = r.try_get("", "remote_id")?;
            // By the id its comments name, the one the sync read it by (a Reel's comments name
            // its post while its target keeps the video's id).
            let picture = ours
                .iter()
                .filter(|i| i.post_id == Some(id) && i.social_account_id == account)
                .find_map(|i| pictures.get(&(account, root(i))).cloned());
            let summary = PostSummary {
                id: Some(id),
                number: r.try_get("", "number")?,
                remote_id,
                text: r.try_get("", "body")?,
                media_url: picture,
                posted_at: at.or(r.try_get("", "published_at")?),
                url: r.try_get("", "remote_url")?,
            };
            by_post.insert((account, id), summary);
        }
    }
    Ok((by_post, by_root))
}

pub(crate) async fn items_json(
    db: &impl ConnectionTrait,
    mut rows: Vec<InboxItem>,
    human_agent: bool,
) -> Result<Vec<Item>, DbErr> {
    crate::services::linkedin_inbox::fill(db, &mut rows).await?;
    let mut held = held_by(db, &rows).await?;
    let last = last_messages(&rows).await?;
    let comment_chats = meta_inbox::comment_chat(db, &rows).await?;
    let (videos, parents) = thread_context(db, &rows).await?;
    let (by_post, by_root) = post_context(db, &rows).await?;
    let tags = tags_of(db, rows.iter().filter_map(|i| i.contact_id)).await?;
    let contacts =
        numbered::numbers(db, "contacts", rows.iter().filter_map(|i| i.contact_id)).await?;
    let names: HashMap<Uuid, String> = User::query()
        .filter(
            User::id.is_in(
                rows.iter()
                    .filter_map(|i| i.assigned_to)
                    .collect::<Vec<_>>(),
            ),
        )
        .get()
        .await
        .map_err(db_err)?
        .into_iter()
        .map(|u| (u.id, u.name))
        .collect();
    let replies = InboxReply::query()
        .filter(InboxReply::inbox_item_id.is_in(rows.iter().map(|i| i.id).collect::<Vec<_>>()))
        .order_by(InboxReply::created_at.asc())
        .order_by(InboxReply::id.asc())
        .get()
        .await
        .map_err(db_err)?;
    let reactions = InboxReaction::query()
        .filter(
            InboxReaction::inbox_item_id.is_in(rows.iter().map(|i| i.id).collect::<Vec<_>>())
                | InboxReaction::inbox_reply_id
                    .is_in(replies.iter().map(|r| r.id).collect::<Vec<_>>()),
        )
        .order_by(InboxReaction::reacted_at.asc())
        .order_by(InboxReaction::id.asc())
        .get()
        .await
        .map_err(|e| DbErr::Custom(e.to_string()))?;
    // By the message or the reply they are on.
    let mut by_reaction: HashMap<Uuid, Vec<Reaction>> = HashMap::new();
    for r in reactions {
        let Some(on) = r.inbox_item_id.or(r.inbox_reply_id) else {
            continue;
        };
        by_reaction.entry(on).or_default().push(Reaction {
            name: r.author_name,
            handle: r.author_handle,
            emoji: if r.emoji.is_empty() {
                r.reaction
            } else {
                r.emoji
            },
            reacted_at: crate::models::chrono_of(r.reacted_at),
        });
    }
    let mut by_item: HashMap<Uuid, Vec<Reply>> = HashMap::new();
    for r in replies {
        by_item.entry(r.inbox_item_id).or_default().push(Reply {
            id: r.id,
            remote_url: r.remote_id.as_deref().and_then(url_of),
            kind: r.kind,
            text: r.text,
            remote_id: r.remote_id,
            sent_by: r.sent_by,
            automation_id: r.automation_id,
            created_at: chrono_of(r.created_at),
            elsewhere: r.elsewhere,
            origin: r.origin,
            edit_ratio: r.edit_ratio,
            reactions: by_reaction.remove(&r.id).unwrap_or_default(),
        });
    }
    // The reply queued or sending for each item, so a reloaded page keeps showing it.
    let mut pending: HashMap<Uuid, PendingReply> = HashMap::new();
    let ids: Vec<Uuid> = rows.iter().map(|i| i.id).collect();
    if !ids.is_empty() {
        let active = db
            .query_all_raw(sql(
                "SELECT id, inbox_item_id, state, CAST(input AS text) AS input FROM reply_jobs \
                 WHERE inbox_item_id = ANY($1) AND state IN ('queued', 'sending') \
                 ORDER BY created_at ASC",
                vec![ids.into()],
            ))
            .await?;
        for r in active {
            let input = serde_json::from_str::<ReplyInput>(&r.try_get::<String>("", "input")?)
                .map_err(|e| DbErr::Custom(format!("reply job input: {e}")))?;
            pending.insert(
                r.try_get("", "inbox_item_id")?,
                PendingReply {
                    id: r.try_get("", "id")?,
                    state: r.try_get("", "state")?,
                    input,
                },
            );
        }
    }
    let now = chrono::Utc::now();
    Ok(rows
        .into_iter()
        .map(|i| Item {
            moderation: matches!(
                i.platform.as_str(),
                "facebook" | "instagram" | "youtube" | "linkedin"
            )
            .then(|| i.kind == "comment")
            .filter(|comment| *comment)
            .map(|_| {
                let flag = |k: &str| i.moderation[k].as_bool() == Some(true);
                let youtube = i.platform == "youtube";
                Moderation {
                    // A YouTube comment is hidden while held for review, deleted once rejected.
                    hidden: flag(if youtube { "held" } else { "hidden" }),
                    liked: flag("liked"),
                    deleted: flag(if youtube { "rejected" } else { "deleted" }),
                    can: if youtube {
                        crate::services::youtube_inbox::moderations(&i)
                    } else if i.platform == "linkedin" {
                        crate::services::linkedin_inbox::moderations(&i)
                    } else {
                        meta_inbox::moderations(&i)
                    }
                    .into_iter()
                    .map(String::from)
                    .collect(),
                }
            }),
            video: i
                .root_remote_id
                .as_ref()
                .and_then(|v| videos.get(v))
                .cloned(),
            post: match i.post_id {
                Some(p) => by_post.get(&(i.social_account_id, p)).cloned(),
                None => {
                    let root = i
                        .root_remote_id
                        .clone()
                        .unwrap_or_else(|| i.remote_id.clone());
                    by_root.get(&(i.social_account_id, root)).cloned()
                }
            },
            reply_to: i
                .parent_remote_id
                .as_ref()
                .filter(|_| i.parent_remote_id != i.root_remote_id)
                .and_then(|p| parents.get(&(i.social_account_id, p.clone())))
                .cloned(),
            reply_window: last
                .get(&(i.social_account_id, i.author_id.clone()))
                .map(|t| {
                    let w = meta_inbox::window(*t, human_agent);
                    ReplyWindow {
                        last_message_at: *t,
                        open: w.closes_at > now,
                        closes_at: w.closes_at,
                        human_agent_until: w.human_agent_until,
                    }
                })
                .filter(|_| i.kind == "dm"),
            inbox_ids: held.remove(&i.id).unwrap_or_default(),
            replies: by_item.remove(&i.id).unwrap_or_default(),
            pending_reply: pending.remove(&i.id),
            reactions: by_reaction.remove(&i.id).unwrap_or_default(),
            my_reaction: meta_inbox::my_reaction(&i),
            can_react: meta_inbox::reactable(&i) && !comment_chats.contains(&i.id),
            react_blocked: comment_chats.contains(&i.id).then_some("comment_chat"),
            id: i.id,
            number: i.number,
            social_account_id: i.social_account_id,
            remote_url: meta_inbox::instagram_comment_link(&i)
                .or(i.permalink)
                .or_else(|| url_of(&i.remote_id)),
            platform: i.platform,
            kind: i.kind,
            remote_id: i.remote_id,
            parent_remote_id: i.parent_remote_id,
            root_remote_id: i.root_remote_id,
            convo_id: i.convo_id,
            post_id: i.post_id,
            author: Author {
                id: i.author_id,
                handle: i.author_handle,
                name: i.author_name,
                avatar_url: i.author_avatar,
            },
            text: i.text,
            received_at: chrono_of(i.received_at),
            state: i.state,
            replied_at: i.replied_at.map(chrono_of),
            read_by_them_at: i.read_by_them_at.map(chrono_of),
            story_reply: i.story_reply,
            story_id: i.story_id,
            story_url: i.story_url,
            button_payload: i.button_payload,
            attachments: serde_json::from_value(i.attachments).unwrap_or_default(),
            contact_tags: i
                .contact_id
                .and_then(|c| tags.get(&c).cloned())
                .unwrap_or_default(),
            ai_draft: i.ai_draft,
            contact_id: i.contact_id,
            contact_number: i.contact_id.and_then(|c| contacts.get(&c).copied()),
            assigned_to: i.assigned_to.and_then(|id| {
                let name = names.get(&id)?.clone();
                Some(Assignee { id, name })
            }),
            conversation: None,
        })
        .collect())
}

async fn item_json(
    db: &impl ConnectionTrait,
    i: InboxItem,
    human_agent: bool,
) -> Result<Item, DbErr> {
    let mut list = items_json(db, vec![i], human_agent).await?;
    list.pop()
        .ok_or_else(|| DbErr::RecordNotFound("item vanished".into()))
}

async fn find_inbox(team_id: Uuid, id: Uuid) -> Result<Option<InboxRow>, DbErr> {
    InboxRow::query()
        .filter(InboxRow::id.eq(id) & InboxRow::team_id.eq(team_id))
        .first()
        .await
        .map_err(db_err)
}

async fn find_item(
    db: &impl ConnectionTrait,
    team_id: Uuid,
    id: Uuid,
) -> Result<Option<InboxItem>, DbErr> {
    // On `db`, so a bulk change inside a transaction sees what the transaction already changed.
    let row = db
        .query_one_raw(sql(
            "SELECT * FROM inbox_items WHERE id = $1 AND team_id = $2",
            vec![id.into(), team_id.into()],
        ))
        .await?;
    row.map(|r| InboxItem::from_result(&r)).transpose()
}

/// Who reads and answers the inbox: a signed-in member, or a token that may (`ApiToken.inbox`),
/// which acts for the member who made it. A token sees nothing of LinkedIn (its terms keep its
/// members' data out of other apps) or of YouTube (which wants a person behind each action).
pub struct InboxCaller {
    pub team: TeamRow,
    pub user: Uuid,
    pub token: bool,
}

impl InboxCaller {
    /// `403 inbox_not_allowed` for a token without the permission.
    #[allow(clippy::result_large_err)]
    pub fn of(a: &Actor) -> Result<Self, Response> {
        let user = match &a.token {
            None => a.user_id,
            Some(t) => t.created_by.filter(|_| t.inbox),
        };
        let user = user.ok_or_else(|| reply(StatusCode::FORBIDDEN, "inbox_not_allowed"))?;
        Ok(Self {
            team: a.team.clone(),
            user,
            token: a.token.is_some(),
        })
    }

    async fn find_item(
        &self,
        db: &impl ConnectionTrait,
        id: Uuid,
    ) -> Result<Option<InboxItem>, DbErr> {
        let item = find_item(db, self.team.id, id).await?;
        Ok(item.filter(|i| !self.token || !closed_to_tokens(&i.platform)))
    }
}

impl<S: Send + Sync> FromRequestParts<S> for InboxCaller {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, s: &S) -> Result<Self, Response> {
        Self::of(&Actor::from_request_parts(parts, s).await?)
    }
}

fn closed_to_tokens(platform: &str) -> bool {
    matches!(platform, "linkedin" | "youtube")
}

/// Makes the team's "All" inbox when it is missing.
async fn make_all_inbox(team: Uuid) -> Result<(), DbErr> {
    // `WHERE NOT EXISTS`: a proposed row takes a number from the identity, kept or not.
    let all_id = Uuid::now_v7();
    db::query!(
        "INSERT INTO inboxes (id, team_id, name, is_all) SELECT {all_id}, {team}, 'All', true \
         WHERE NOT EXISTS (SELECT 1 FROM inboxes WHERE team_id = {team} AND is_all) \
         ON CONFLICT (team_id) WHERE is_all DO NOTHING"
    )
    .insert()
    .await
    .map_err(db_err)?;
    Ok(())
}

/// The team's "All" inbox, made when it is missing: nobody may have opened the Inbox yet.
pub(crate) async fn all_inbox(team_id: Uuid) -> Result<Option<Uuid>, DbErr> {
    make_all_inbox(team_id).await?;
    let found = InboxRow::query()
        .filter(InboxRow::team_id.eq(team_id) & InboxRow::is_all.eq(true))
        .first()
        .await
        .map_err(db_err)?;
    Ok(found.map(|i| i.id))
}

/// A `WHERE` built at run time: conditions joined by `AND`, each with its own values, numbered
/// from wherever the statement it goes into has got to.
#[derive(Default)]
struct Cond {
    parts: Vec<String>,
    values: Vec<Value>,
}

impl Cond {
    /// Adds `sql`, whose `?`s take `values` in order.
    fn and(mut self, sql: &str, values: Vec<Value>) -> Self {
        self.parts.push(sql.to_owned());
        self.values.extend(values);
        self
    }

    /// The condition with its `?`s numbered from `$first`.
    fn sql(&self, first: usize) -> String {
        let mut next = first;
        let mut out = String::new();
        for (i, part) in self.parts.iter().enumerate() {
            if i > 0 {
                out.push_str(" AND ");
            }
            for c in part.chars() {
                if c == '?' {
                    out.push_str(&format!("${next}"));
                    next += 1;
                } else {
                    out.push(c);
                }
            }
        }
        out
    }
}

/// The items of `item`'s conversation: every DM of its account and contact, or `item` alone when
/// it is no DM or has no contact.
fn conversation_of(item: &InboxItem) -> Cond {
    let own = Cond::default().and("team_id = ?", vec![item.team_id.into()]);
    match item.contact_id {
        Some(contact) if item.kind == "dm" => own
            .and("kind = 'dm'", vec![])
            .and("social_account_id = ?", vec![item.social_account_id.into()])
            .and("contact_id = ?", vec![contact.into()]),
        _ => own.and("id = ?", vec![item.id.into()]),
    }
}

/// A read of the items that match `cond`, on `db` (a transaction as well as the pool); `tail` is
/// what follows (`ORDER BY`, `LIMIT`).
async fn items_where(
    db: &impl ConnectionTrait,
    cond: Cond,
    tail: &str,
) -> Result<Vec<InboxItem>, DbErr> {
    let sql = format!("SELECT * FROM inbox_items WHERE {} {tail}", cond.sql(1));
    db.query_all_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        cond.values,
    ))
    .await?
    .iter()
    .map(InboxItem::from_result)
    .collect()
}

/// A checked inbox input.
struct Checked {
    name: String,
    /// Sorted, no repeats.
    account_ids: Vec<Uuid>,
    filters: Filters,
}

/// The input, checked; `Err` holds the 422 reply (`invalid_name`, `invalid_accounts` for none,
/// over 100, or one that is not the team's or has no inbox, `invalid_filters`).
async fn checked(team_id: Uuid, input: InboxInput) -> Result<Result<Checked, Response>, DbErr> {
    let refuse = |code| Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, code)));
    let Some(name) = team::name(&input.name) else {
        return refuse("invalid_name");
    };
    let filters = match input.filters.checked() {
        Ok(f) => f,
        Err(code) => return refuse(code),
    };
    let mut account_ids = input.account_ids;
    account_ids.sort();
    account_ids.dedup();
    if account_ids.is_empty() || account_ids.len() > inbox::MAX_INBOX_ACCOUNTS {
        return refuse("invalid_accounts");
    }
    let platforms: Vec<String> = inbox::INBOX_PLATFORMS
        .iter()
        .map(|p| (*p).to_owned())
        .collect();
    let found = SocialAccount::query()
        .filter(SocialAccount::team_id.eq(team_id))
        .filter(SocialAccount::id.is_in(account_ids.clone()))
        // A LinkedIn Page, not a personal profile (nothing can be read from one).
        .filter(
            SocialAccount::provider.is_in(platforms)
                | laravel::db::raw!(
                    "provider = 'linkedin' AND meta->>'organization' LIKE 'urn:li:organization:%'"
                ),
        )
        .count()
        .await
        .map_err(db_err)?;
    if found != account_ids.len() as u64 {
        return refuse("invalid_accounts");
    }
    Ok(Ok(Checked {
        name,
        account_ids,
        filters,
    }))
}

/// Each inbox's `open_count`, in one query that reads the team's open items once. Each inbox is
/// its `accounts_of` and its filters.
pub fn open_counts_sql(team_id: Uuid, inboxes: &[(Option<Uuid>, Filters)]) -> Statement {
    let mut values: Vec<Value> = vec![team_id.into()];
    let counts: Vec<String> = inboxes
        .iter()
        .enumerate()
        .map(|(n, (accounts, f))| {
            let held = filter_sql(*accounts, f, &mut values);
            format!(
                "COUNT(*) FILTER (WHERE TRUE{held}) AS c{n}, \
                 COUNT(*) FILTER (WHERE i.kind = 'dm'{held}) AS d{n}, \
                 COUNT(*) FILTER (WHERE i.kind IN ('comment', 'mention'){held}) AS m{n}"
            )
        })
        .collect();
    let sql = format!(
        "SELECT {} FROM inbox_items i WHERE i.team_id = $1 AND i.state = 'open' \
         AND i.kind NOT IN ('follow', 'like', 'repost')",
        if counts.is_empty() {
            "1".into()
        } else {
            counts.join(", ")
        }
    );
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The team's inboxes, "All" first, then oldest first, each with its `account_ids` and
/// `open_count`. Makes "All" when it is missing.
#[utoipa::path(get, path = "/inboxes", tag = "inbox",
    responses((status = 200, body = [Inbox]), (status = 401, body = Error)))]
pub async fn list(State(app): State<AppState>, t: InTeam) -> Response {
    let found = async {
        let team = t.team.id;
        make_all_inbox(team).await?;
        let rows = InboxRow::query()
            .filter(InboxRow::team_id.eq(team))
            .order_by(InboxRow::is_all.desc())
            .order_by(InboxRow::created_at.asc())
            .order_by(InboxRow::id.asc())
            .get()
            .await
            .map_err(db_err)?;
        let mut accounts = accounts_by_inbox(&app.db, t.team.id).await?;
        let filtered: Vec<(Option<Uuid>, Filters)> = rows
            .iter()
            .map(|i| {
                let f = serde_json::from_value(i.filters.clone()).unwrap_or_default();
                (accounts_of(i), f)
            })
            .collect();
        let list: Vec<Inbox> = rows
            .into_iter()
            .map(|i| {
                let ids = accounts.remove(&i.id).unwrap_or_default();
                inbox_json(i, ids)
            })
            .collect();
        let counts = app
            .db
            .query_one_raw(open_counts_sql(t.team.id, &filtered))
            .await?;
        list.into_iter()
            .enumerate()
            .map(|(n, i)| {
                let get = |col: &str| match &counts {
                    Some(r) => r.try_get("", &format!("{col}{n}")),
                    None => Ok(0),
                };
                Ok(Inbox {
                    open_count: Some(get("c")?),
                    open_dm_count: Some(get("d")?),
                    open_comment_count: Some(get("m")?),
                    ..i
                })
            })
            .collect::<Result<Vec<_>, DbErr>>()
    };
    match found.await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "inbox list"),
    }
}

/// Creates an inbox of 1 to 100 of the team's Bluesky, Facebook and Instagram accounts. Owners
/// and admins; at most 50 per team ("All" included), and with billing on at most the plan's
/// `inboxes` besides "All" (`402 plan_limit`).
#[utoipa::path(post, path = "/inboxes", tag = "inbox", request_body = InboxInput,
    responses((status = 201, body = Inbox), (status = 401, body = Error),
        (status = 402, body = Error), (status = 403, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
pub async fn create(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(input): Body<InboxInput>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let made = async {
        let c = match checked(t.team.id, input).await? {
            Ok(v) => v,
            Err(res) => return Ok(Err(res)),
        };
        let team = t.team.id;
        let limits = billing::limits_of(app.billing.on(), &app.db, team).await?;
        let (id, name, filters) = (Uuid::now_v7(), c.name, serde_json::json!(c.filters));
        let account_ids = c.account_ids;
        let ids = account_ids.clone();
        let _turn = team_turn(team).await?;
        let made = db::transaction(async |_| {
            // The team row lock keeps concurrent creates under the caps.
            db::query!("SELECT 1 FROM teams WHERE id = {team} FOR NO KEY UPDATE")
                .select()
                .await?;
            let all = InboxRow::query().filter(InboxRow::team_id.eq(team));
            if let Some(max) = limits.inboxes {
                let custom = InboxRow::query()
                    .filter(InboxRow::team_id.eq(team) & InboxRow::is_all.eq(false))
                    .count()
                    .await?;
                if custom as i64 >= max {
                    return Ok(Err(plan_limit(Limit::Inboxes)));
                }
            }
            if all.count().await? >= MAX_INBOXES {
                return Ok(Err(reply(StatusCode::CONFLICT, "too_many_inboxes")));
            }
            create!(InboxRow {
                id,
                team_id: team,
                name,
                is_all: false,
                filters,
            })
            .await?;
            set_accounts(id, &ids).await?;
            let row = InboxRow::find(id)
                .await?
                .ok_or_else(|| laravel::Error::msg("inbox vanished"))?;
            Ok(Ok(row))
        })
        .await
        .map_err(db_err)?;
        Ok::<_, DbErr>(made.map(|row| inbox_json(row, account_ids)))
    };
    match made.await {
        Ok(Ok(i)) => (StatusCode::CREATED, Json(i)).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "inbox insert"),
    }
}

/// Replaces an inbox's name, accounts and filters. Owners and admins; "All" is `409 all_inbox`.
#[utoipa::path(put, path = "/inboxes/{id}", tag = "inbox", request_body = InboxInput,
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Inbox), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
pub async fn update(
    _: FromWeb,
    t: InTeam,
    InboxId(id): InboxId,
    Body(input): Body<InboxInput>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let saved = async {
        let Some(found) = find_inbox(t.team.id, id).await? else {
            return Ok(Err(not_found()));
        };
        if found.is_all {
            return Ok(Err(reply(StatusCode::CONFLICT, "all_inbox")));
        }
        let c = match checked(t.team.id, input).await? {
            Ok(v) => v,
            Err(res) => return Ok(Err(res)),
        };
        let (name, filters) = (c.name, serde_json::json!(c.filters));
        let account_ids = c.account_ids;
        let ids = account_ids.clone();
        let saved = db::transaction(async |_| {
            update!(InboxRow::query().filter(InboxRow::id.eq(id)) { name, filters }).await?;
            set_accounts(id, &ids).await?;
            InboxRow::find(id).await
        })
        .await
        .map_err(db_err)?;
        Ok::<_, DbErr>(match saved {
            Some(row) => Ok(inbox_json(row, account_ids)),
            None => Err(not_found()),
        })
    };
    match saved.await {
        Ok(Ok(i)) => Json(i).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "inbox update"),
    }
}

/// Deletes an inbox (its items stay, in the other inboxes). Owners and admins; "All" is
/// `409 not_deletable`.
#[utoipa::path(delete, path = "/inboxes/{id}", tag = "inbox", params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 409, body = Error)))]
pub async fn destroy(_: FromWeb, t: InTeam, InboxId(id): InboxId) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let found = match find_inbox(t.team.id, id).await {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox read"),
    };
    if found.is_all {
        return reply(StatusCode::CONFLICT, "not_deletable");
    }
    match InboxRow::query().filter(InboxRow::id.eq(id)).delete().await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(db_err(e), "inbox delete"),
    }
}

/// What narrows one page of items beyond the inbox's filters.
#[derive(Default)]
pub struct Narrow<'a> {
    pub state: Option<&'a str>,
    pub kind: Option<&'a str>,
    /// Searched in the text and the author's name and handle.
    pub q: Option<&'a str>,
    /// A tag of the author's contact.
    pub tag: Option<&'a str>,
    /// Assigned to this member, or (`Some(None)`) to nobody.
    pub assigned: Option<Option<Uuid>>,
    /// Of this account.
    pub account: Option<Uuid>,
    /// Of this network.
    pub platform: Option<&'a str>,
    /// Of any of these accounts (besides `account`).
    pub accounts: &'a [Uuid],
    /// Of any of these networks (besides `platform`).
    pub platforms: &'a [String],
    /// Under this post of ours.
    pub post: Option<Uuid>,
    /// Received at or after, and before.
    pub from: Option<DateTime<FixedOffset>>,
    pub to: Option<DateTime<FixedOffset>>,
    /// Hidden on Facebook or Instagram, held on YouTube.
    pub hidden: bool,
    /// `Some(true)`: not replied to from SocialReins; `Some(false)`: replied to.
    pub unanswered: Option<bool>,
    pub cursor: Option<Uuid>,
}

/// What the open list asks of a group, as `narrow_sql` writes it into `rest`.
const IS_OPEN: &str = " AND i.conv_open > 0";

/// The two halves of a `WHERE` over `inbox_items i`, written for the alias `i`: `scope`, what an
/// item must be to be in the inbox at all (its accounts and filters, the kind, account, network
/// and tag asked for), then `rest`, what narrows the rows a caller lists (`state`, `q`,
/// `assigned`, `cursor`). `hit` is what a search matches, `TRUE` when there is none; the
/// grouped page reads it per conversation. `values` already holds what came before, `$1` the
/// team. The item pages and the count are narrowed here, so they cannot disagree.
fn narrow_sql(
    accounts_of: Option<Uuid>,
    filters: &Filters,
    n: &Narrow<'_>,
    values: &mut Vec<Value>,
    grouped: bool,
) -> (String, String, String) {
    let Narrow {
        state,
        kind,
        q,
        tag,
        assigned,
        account,
        platform,
        accounts,
        platforms,
        post,
        from,
        to,
        hidden,
        unanswered,
        cursor,
    } = *n;
    let mut scope = filter_sql(accounts_of, filters, values);
    let mut rest = String::new();
    let mut hit = String::from("TRUE");
    if kind == Some("activity") {
        scope += " AND i.kind IN ('follow', 'like', 'repost')";
    } else if kind == Some("comments") {
        scope += " AND i.kind IN ('comment', 'mention')";
    } else if let Some(kind) = kind {
        values.push(kind.to_owned().into());
        scope += &format!(" AND i.kind = ${}", values.len());
    } else if filters.follows {
        scope += " AND i.kind NOT IN ('like', 'repost')";
    } else {
        scope += inbox::NOT_ACTIVITY;
    }
    if let Some(account) = account {
        values.push(account.into());
        scope += &format!(" AND i.social_account_id = ${}", values.len());
    }
    if let Some(platform) = platform {
        values.push(platform.to_owned().into());
        scope += &format!(" AND i.platform = ${}", values.len());
    }
    if !accounts.is_empty() {
        let p = inbox::placeholders(values, accounts.iter().map(|a| (*a).into()));
        scope += &format!(" AND i.social_account_id IN ({p})");
    }
    if !platforms.is_empty() {
        let p = inbox::placeholders(values, platforms.iter().map(|x| x.clone().into()));
        scope += &format!(" AND i.platform IN ({p})");
    }
    if let Some(post) = post {
        values.push(post.into());
        scope += &format!(" AND i.post_id = ${}", values.len());
    }
    if let Some(from) = from {
        values.push(from.into());
        scope += &format!(" AND i.received_at >= ${}", values.len());
    }
    if let Some(to) = to {
        values.push(to.into());
        scope += &format!(" AND i.received_at < ${}", values.len());
    }
    if hidden {
        scope += " AND (i.moderation->>'hidden' = 'true' OR i.moderation->>'held' = 'true')";
    }
    match unanswered {
        Some(true) => scope += " AND i.replied_at IS NULL",
        Some(false) => scope += " AND i.replied_at IS NOT NULL",
        None => {}
    }
    if let Some(tag) = tag {
        values.push(tag.to_owned().into());
        scope += &format!(
            " AND EXISTS (SELECT 1 FROM contact_tags ct WHERE ct.contact_id = i.contact_id \
             AND ct.tag = ${})",
            values.len()
        );
    }
    match state {
        Some("open") if grouped => rest += IS_OPEN,
        Some(_) if grouped => rest += " AND i.conv_open = 0",
        Some(state) => {
            values.push(state.to_owned().into());
            rest += &format!(" AND i.state = ${}", values.len());
        }
        None => {}
    }
    if let Some(q) = q {
        values.push(format!("%{}%", inbox::escape_like(q)).into());
        let p = values.len();
        hit = format!(
            "(i.text ILIKE ${p} OR i.author_name ILIKE ${p} OR i.author_handle ILIKE ${p})"
        );
        rest += &if grouped {
            " AND i.conv_hit".to_owned()
        } else {
            format!(" AND {hit}")
        };
    }
    match assigned {
        Some(Some(user)) => {
            values.push(user.into());
            rest += &format!(" AND i.assigned_to = ${}", values.len());
        }
        Some(None) => rest += " AND i.assigned_to IS NULL",
        None => {}
    }
    if let Some(c) = cursor {
        values.push(c.into());
        let n = values.len();
        rest += &format!(
            " AND (i.received_at, i.id) < \
             (SELECT c.received_at, c.id FROM inbox_items c WHERE c.id = ${n} AND c.team_id = $1)"
        );
    }
    (scope, rest, hit)
}

/// The count of an inbox's items under the narrowing its list takes: one statement, the same
/// `WHERE`, without the paging. `state` absent counts open and done alike, so the caller that
/// wants the open badge asks for `state=open`.
pub fn count_sql(
    team_id: Uuid,
    accounts_of: Option<Uuid>,
    filters: &Filters,
    n: &Narrow<'_>,
) -> Statement {
    let mut values: Vec<Value> = vec![team_id.into()];
    let (scope, rest, _) = narrow_sql(accounts_of, filters, n, &mut values, false);
    let sql = format!("SELECT COUNT(*) FROM inbox_items i WHERE i.team_id = $1{scope}{rest}");
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The Comments chips' numbers in one statement over the same scope the Comments list reads:
/// `all`, `unanswered`, `assigned_to_me`, `hidden`, and `all` per network. The filters a chip
/// counts are left out of the `WHERE`, so each number is the length of the list its chip opens.
fn comment_counts_sql(team_id: Uuid, me: Uuid, n: &Narrow<'_>) -> Statement {
    let mut values: Vec<Value> = vec![team_id.into()];
    let (scope, rest, _) = narrow_sql(None, &Filters::default(), n, &mut values, false);
    values.push(me.into());
    let me = values.len();
    let sql = format!(
        "SELECT COALESCE(SUM(c.total), 0)::bigint AS total, \
         COALESCE(SUM(c.unanswered), 0)::bigint AS unanswered, \
         COALESCE(SUM(c.assigned_to_me), 0)::bigint AS assigned_to_me, \
         COALESCE(SUM(c.hidden), 0)::bigint AS hidden, \
         COALESCE(jsonb_object_agg(c.platform, c.total), '{{}}'::jsonb) AS by_network \
         FROM (SELECT i.platform, COUNT(*) AS total, \
               COUNT(*) FILTER (WHERE i.replied_at IS NULL) AS unanswered, \
               COUNT(*) FILTER (WHERE i.assigned_to = ${me}) AS assigned_to_me, \
               COUNT(*) FILTER (WHERE i.moderation->>'hidden' = 'true' \
                 OR i.moderation->>'held' = 'true') AS hidden \
               FROM inbox_items i WHERE i.team_id = $1{scope}{rest} \
               GROUP BY i.platform) c"
    );
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The start of `day` in `tz`, as an instant.
fn day_start(day: NaiveDate, tz: Tz) -> DateTime<Utc> {
    let local = day.and_hms_opt(0, 0, 0).expect("midnight is a time");
    tz.from_local_datetime(&local)
        .earliest()
        .or_else(|| {
            tz.from_local_datetime(&(local + chrono::Duration::hours(1)))
                .earliest()
        })
        .map(|at| at.to_utc())
        .unwrap_or_else(|| Utc.from_utc_datetime(&local))
}

/// The SQL for one page of an inbox's items, newest first; fetches `limit + 1` rows to tell
/// whether another page follows. Follows only when `kind` asks for them.
///
/// `grouped`: one row per DM conversation (the `dm` items of one account and contact), its
/// latest item, with `conv_count`, `conv_open` and `conv_first` over the items in the inbox's
/// scope; every other item is a group of its own. `state`, `q` and `assigned` then narrow the
/// groups, not the items.
pub fn items_sql(
    team_id: Uuid,
    accounts_of: Option<Uuid>,
    filters: &Filters,
    n: &Narrow<'_>,
    limit: u64,
    grouped: bool,
) -> Statement {
    let mut values: Vec<Value> = vec![team_id.into()];
    let state = n.state;
    let (scope, rest, hit) = narrow_sql(accounts_of, filters, n, &mut values, grouped);
    values.push(((limit + 1) as i64).into());
    let n = values.len();
    if grouped {
        return Statement::from_sql_and_values(
            DbBackend::Postgres,
            grouped_sql(&scope, &rest, &hit, n, state),
            values,
        );
    }
    let sql = format!(
        "SELECT i.* FROM inbox_items i WHERE i.team_id = $1{scope}{rest} \
         ORDER BY i.received_at DESC, i.id DESC LIMIT ${n}"
    );
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// How many items the filters leave on each of `posts`, and how many of them are unanswered. The
/// same scope and narrowing as the list, without its paging, grouped by post.
fn post_counts_sql(
    team_id: Uuid,
    accounts_of: Option<Uuid>,
    filters: &Filters,
    n: &Narrow<'_>,
    posts: &[Uuid],
) -> Statement {
    let mut values: Vec<Value> = vec![team_id.into()];
    let (scope, rest, _) = narrow_sql(accounts_of, filters, n, &mut values, false);
    let p = inbox::placeholders(&mut values, posts.iter().map(|id| (*id).into()));
    let sql = format!(
        "SELECT i.post_id, count(*) AS comments, \
         count(*) FILTER (WHERE i.replied_at IS NULL) AS unanswered \
         FROM inbox_items i WHERE i.team_id = $1{scope}{rest} AND i.post_id IN ({p}) \
         GROUP BY i.post_id"
    );
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// `scope` (written for the alias `i`) for another alias of `inbox_items`.
fn scope_as(scope: &str, alias: &str) -> String {
    scope
        .replace(" i.", &format!(" {alias}."))
        .replace("(i.", &format!("({alias}."))
}

/// The grouped page: two arms, each ordered and cut at `$limit` on its own so Postgres reads the
/// newest items first and stops once a page is found, not the team's whole inbox (a window over
/// every item was 1.1 s at 400,000 items, on every load and every 30 s refresh).
/// - singles: every item that is not a DM from a known contact is a group of its own;
/// - conversations: the DMs of one account and contact. The head is the newest DM of the scope
///   that no newer DM of the scope follows (one probe of `inbox_items_conversation_idx`), and
///   `conv_*` are counted over that conversation's items in the scope for the page's heads only.
///   For `state` `open` the conversations are found from the open DMs (a conversation is open
///   when one of its items is), so the work follows the open conversations, not the whole history
///   (a team with very many open conversations still reads each one's latest item; without a
///   search, `conv_*` are counted only after the page is cut).
///   Otherwise, for a search (`hit` is not `TRUE`), a head must also have a DM of its
///   conversation that matches (which `rest` demands anyway through `conv_hit`): Postgres can
///   then find the few conversations that match through the trigram indexes on `text`,
///   `author_name` and `author_handle`, or probe a conversation at a time when most match. A
///   search among open conversations is left as it was: its work already follows the open ones.
///
/// `state`, `q` and `assigned` (`rest`) narrow the groups after their `conv_*` are known.
fn grouped_sql(scope: &str, rest: &str, hit: &str, limit: usize, state: Option<&str>) -> String {
    let (h, n, o) = (
        scope_as(scope, "h"),
        scope_as(scope, "n"),
        scope_as(scope, "o"),
    );
    let single = "NOT (i.kind = 'dm' AND i.contact_id IS NOT NULL)";
    // A single is open or done by its own state: said plainly, so the open index can serve it.
    let single_state = match state {
        Some("open") => " AND i.state = 'open'",
        Some(_) => " AND i.state <> 'open'",
        None => "",
    };
    let count = format!(
        "SELECT count(*) AS conv_count, \
         count(*) FILTER (WHERE i.state = 'open') AS conv_open, \
         min(i.received_at) AS conv_first, bool_or({hit}) AS conv_hit \
         FROM inbox_items i WHERE i.team_id = $1{scope} AND i.kind = 'dm' \
         AND i.contact_id = h.contact_id AND i.social_account_id = h.social_account_id"
    );
    let heads = if state == Some("open") {
        let open = format!(
            "FROM (SELECT DISTINCT o.social_account_id, o.contact_id FROM inbox_items o \
             WHERE o.team_id = $1{o} AND o.kind = 'dm' AND o.contact_id IS NOT NULL \
             AND o.state = 'open') k \
             CROSS JOIN LATERAL (SELECT h.* FROM inbox_items h WHERE h.team_id = $1{h} \
               AND h.kind = 'dm' AND h.contact_id = k.contact_id \
               AND h.social_account_id = k.social_account_id \
               ORDER BY h.received_at DESC, h.id DESC LIMIT 1) h"
        );
        let page = if hit == "TRUE" {
            // Every conversation here has an open DM in the scope, so `conv_open > 0` holds.
            let rest = rest.replace(IS_OPEN, "");
            format!(
                "FROM (SELECT i.* FROM (SELECT h.* {open}) i WHERE TRUE{rest} \
                 ORDER BY i.received_at DESC, i.id DESC LIMIT ${limit}) h"
            )
        } else {
            open
        };
        format!("{page} CROSS JOIN LATERAL ({count}) c")
    } else {
        // A search: the head's conversation must have a DM in scope that matches, which `rest`
        // demands anyway through `conv_hit`. Said here too, Postgres can start from the few
        // matches (the trigram indexes) instead of every conversation.
        let matching = if hit == "TRUE" {
            String::new()
        } else {
            format!(
                " AND EXISTS (SELECT 1 FROM inbox_items o WHERE o.team_id = $1{o} AND o.kind = 'dm' \
                 AND o.contact_id = h.contact_id AND o.social_account_id = h.social_account_id \
                 AND {})",
                scope_as(hit, "o")
            )
        };
        format!(
            "FROM inbox_items h CROSS JOIN LATERAL ({count}) c \
             WHERE h.team_id = $1{h} AND h.kind = 'dm' AND h.contact_id IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM inbox_items n WHERE n.team_id = $1{n} \
               AND n.kind = 'dm' AND n.contact_id = h.contact_id \
               AND n.social_account_id = h.social_account_id \
               AND (n.received_at, n.id) > (h.received_at, h.id)){matching}"
        )
    };
    format!(
        "SELECT i.* FROM (\
         (SELECT i.* FROM (SELECT i.*, 1::bigint AS conv_count, \
            (CASE WHEN i.state = 'open' THEN 1 ELSE 0 END)::bigint AS conv_open, \
            i.received_at AS conv_first, {hit} AS conv_hit \
            FROM inbox_items i WHERE i.team_id = $1{scope} AND {single}{single_state}) i \
          WHERE TRUE{rest} ORDER BY i.received_at DESC, i.id DESC LIMIT ${limit}) \
         UNION ALL \
         (SELECT i.* FROM (SELECT h.*, c.conv_count, c.conv_open, c.conv_first, c.conv_hit \
            {heads}) i \
          WHERE TRUE{rest} ORDER BY i.received_at DESC, i.id DESC LIMIT ${limit})\
         ) i ORDER BY i.received_at DESC, i.id DESC LIMIT ${limit}"
    )
}

/// The lists of a query, checked: `None` is the `422 invalid_query` reply. At most 100 account ids
/// and every network known.
struct Lists {
    accounts: Vec<Uuid>,
    platforms: Vec<String>,
}

fn lists(account_ids: Option<&str>, platforms: Option<&str>) -> Option<Lists> {
    let parts = |t: Option<&str>| -> Vec<String> {
        t.map(|t| {
            t.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
    };
    let accounts = parts(account_ids)
        .iter()
        .map(|a| a.parse().ok())
        .collect::<Option<Vec<Uuid>>>()?;
    let platforms = parts(platforms);
    (accounts.len() <= 100
        && platforms.len() <= inbox::PLATFORMS.len()
        && platforms
            .iter()
            .all(|p| inbox::PLATFORMS.contains(&p.as_str())))
    .then_some(Lists {
        accounts,
        platforms,
    })
}

/// What a list or a count narrows by, checked; `None` is the `422 invalid_query` reply.
/// `search` comes back trimmed, `tag` cleaned by `inbox::tag`, `assigned` resolved to the member
/// asked for. `state`, `kind` and `platform` pass as they were sent once they hold their rules.
struct Narrowing<'a> {
    search: Option<&'a str>,
    tag: Option<String>,
    assigned: Option<Option<Uuid>>,
}

fn checked_narrow<'a>(
    user: Uuid,
    state: Option<&'a str>,
    kind: Option<&'a str>,
    search: Option<&'a str>,
    platform: Option<&'a str>,
    tag: Option<&'a str>,
    assigned: Option<&'a str>,
) -> Option<Narrowing<'a>> {
    let state_ok = state.is_none_or(|s| s == "open" || s == "done");
    let kind_ok = kind.is_none_or(|k| {
        matches!(k, "comment" | "mention" | "comments" | "dm" | "activity")
            || inbox::ACTIVITY.contains(&k)
    });
    let search = search.map(str::trim);
    let search_ok = search.is_none_or(|s| (1..=100).contains(&s.chars().count()));
    let platform_ok = platform.is_none_or(|p| inbox::PLATFORMS.contains(&p));
    let cleaned = tag.map(inbox::tag);
    let tags_ok = cleaned.as_ref().is_none_or(Option::is_some);
    let who = assigned.map(|a| match a {
        "me" => Some(Some(user)),
        "none" => Some(None),
        id => id.parse().ok().map(Some),
    });
    let who_ok = who.as_ref().is_none_or(Option::is_some);
    (state_ok && kind_ok && search_ok && platform_ok && tags_ok && who_ok).then_some(Narrowing {
        search,
        tag: cleaned.flatten(),
        assigned: who.flatten(),
    })
}

/// An inbox's items, newest first, a page at a time. A token needs `inbox` (`403
/// inbox_not_allowed`) and gets nothing of LinkedIn.
#[utoipa::path(get, path = "/inboxes/{id}/items", tag = "inbox",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), ItemQuery),
    responses((status = 200, body = ItemPage), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn items(
    State(app): State<AppState>,
    t: InboxCaller,
    InboxId(id): InboxId,
    q: Result<Query<ItemQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let limit = q.limit.unwrap_or(PAGE);
    let Some(Narrowing {
        search,
        tag,
        assigned,
    }) = checked_narrow(
        t.user,
        q.state.as_deref(),
        q.kind.as_deref(),
        q.q.as_deref(),
        q.platform.as_deref(),
        q.tag.as_deref(),
        q.assigned.as_deref(),
    )
    else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    if !(1..=MAX_PAGE).contains(&limit) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let Some(mut wide) = lists(q.account_ids.as_deref(), q.platforms.as_deref()) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    if t.token {
        if wide.platforms.is_empty() {
            wide.platforms = inbox::PLATFORMS.map(str::to_owned).to_vec();
        }
        wide.platforms.retain(|p| !closed_to_tokens(p));
        if wide.platforms.is_empty() {
            return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
        }
    }
    let grouped = match q.group.as_deref() {
        None => false,
        Some("conversations") => true,
        Some(_) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"),
    };
    let found = async {
        let Some(found) = find_inbox(t.team.id, id).await? else {
            return Ok(None);
        };
        let filters: Filters = serde_json::from_value(found.filters.clone()).unwrap_or_default();
        // Kept before `found` is shadowed by the page's rows below.
        let inbox_scope = accounts_of(&found);
        let narrow = Narrow {
            state: q.state.as_deref(),
            kind: q.kind.as_deref(),
            q: search,
            tag: tag.as_deref(),
            assigned,
            account: q.account_id,
            platform: q.platform.as_deref(),
            accounts: &wide.accounts,
            platforms: &wide.platforms,
            post: q.post_id,
            from: q.from,
            to: q.to,
            hidden: q.hidden == Some(true),
            unanswered: q.unanswered,
            cursor: q.cursor,
        };
        let stmt = items_sql(
            t.team.id,
            accounts_of(&found),
            &filters,
            &narrow,
            limit,
            grouped,
        );
        // A search is planned for its own pattern. After five runs of one statement Postgres
        // reuses a generic plan, which cannot tell a rare term from a common one: measured at
        // 400,000 items it took 8 to 11 s for a rare term (0.3 ms planned for it).
        let mut found = if search.is_some() || !filters.keywords.is_empty() {
            let tx = app.db.begin().await?;
            tx.execute_unprepared("SET LOCAL plan_cache_mode = force_custom_plan")
                .await?;
            let rows = tx.query_all_raw(stmt).await?;
            tx.commit().await?;
            rows
        } else {
            app.db.query_all_raw(stmt).await?
        };
        let more = found.len() as u64 > limit;
        found.truncate(limit as usize);
        let mut rows = Vec::new();
        let mut conversations = Vec::new();
        for r in &found {
            let row = InboxItem::from_result(r)?;
            if grouped {
                conversations.push(if row.kind == "dm" {
                    Some(Conversation {
                        count: r.try_get("", "conv_count")?,
                        open_count: r.try_get("", "conv_open")?,
                        first_at: r.try_get("", "conv_first")?,
                        last_at: chrono_of(row.received_at),
                    })
                } else {
                    None
                });
            }
            rows.push(row);
        }
        let next_cursor = more.then(|| rows.last().map(|r| r.id)).flatten();
        // The whole post's counts under the same filters, for the posts this page shows: the
        // group header must not say 3 when the post holds 40 and the page cut it.
        let posts: Vec<Uuid> = rows
            .iter()
            .filter_map(|r| r.post_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let post_counts = if posts.is_empty() {
            HashMap::new()
        } else {
            let mut counts_narrow = narrow;
            counts_narrow.cursor = None;
            let stmt = post_counts_sql(t.team.id, inbox_scope, &filters, &counts_narrow, &posts);
            // The same custom plan as the list for a search: a generic plan cannot tell a rare
            // term from a common one, and this statement runs on every load and refresh.
            let rows = if search.is_some() || !filters.keywords.is_empty() {
                let tx = app.db.begin().await?;
                tx.execute_unprepared("SET LOCAL plan_cache_mode = force_custom_plan")
                    .await?;
                let rows = tx.query_all_raw(stmt).await?;
                tx.commit().await?;
                rows
            } else {
                app.db.query_all_raw(stmt).await?
            };
            let mut counts = HashMap::new();
            for r in rows {
                let post: Uuid = r.try_get("", "post_id")?;
                counts.insert(
                    post,
                    PostCount {
                        comments: r.try_get("", "comments")?,
                        unanswered: r.try_get("", "unanswered")?,
                    },
                );
            }
            counts
        };
        let mut items = items_json(&app.db, rows, app.connectors.meta.human_agent()).await?;
        for (item, c) in items.iter_mut().zip(conversations) {
            item.conversation = Some(c);
        }
        Ok::<_, DbErr>(Some(ItemPage {
            items,
            next_cursor,
            post_counts,
        }))
    };
    match found.await {
        Ok(Some(page)) => Json(page).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox items"),
    }
}

/// An inbox's count under the same narrowing its list takes (`state`, `kind`, `q`, `tag`,
/// `assigned`, `account_id`, `platform`): one statement over the list's `WHERE`, without its
/// paging, so a narrowed view can badge itself with what it shows. The inbox list's
/// `open_count` stays the unfiltered total; `state=open` here answers the open badge. Every
/// member; `404` for another team's inbox.
#[utoipa::path(get, path = "/inboxes/{id}/count", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM), CountQuery),
    responses((status = 200, body = Count), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn count(
    State(app): State<AppState>,
    t: InTeam,
    InboxId(id): InboxId,
    q: Result<Query<CountQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let Some(Narrowing {
        search,
        tag,
        assigned,
    }) = checked_narrow(
        t.current.0.id,
        q.state.as_deref(),
        q.kind.as_deref(),
        q.q.as_deref(),
        q.platform.as_deref(),
        q.tag.as_deref(),
        q.assigned.as_deref(),
    )
    else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let Some(wide) = lists(q.account_ids.as_deref(), q.platforms.as_deref()) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let found = async {
        let Some(found) = find_inbox(t.team.id, id).await? else {
            return Ok(None);
        };
        let filters: Filters = serde_json::from_value(found.filters.clone()).unwrap_or_default();
        let narrow = Narrow {
            state: q.state.as_deref(),
            kind: q.kind.as_deref(),
            q: search,
            tag: tag.as_deref(),
            assigned,
            account: q.account_id,
            platform: q.platform.as_deref(),
            accounts: &wide.accounts,
            platforms: &wide.platforms,
            post: q.post_id,
            from: q.from,
            to: q.to,
            hidden: q.hidden == Some(true),
            unanswered: q.unanswered,
            cursor: None,
        };
        let stmt = count_sql(t.team.id, accounts_of(&found), &filters, &narrow);
        // A search is planned for its own pattern, as the list is.
        let row = if search.is_some() || !filters.keywords.is_empty() {
            let tx = app.db.begin().await?;
            tx.execute_unprepared("SET LOCAL plan_cache_mode = force_custom_plan")
                .await?;
            let row = tx.query_one_raw(stmt).await?;
            tx.commit().await?;
            row
        } else {
            app.db.query_one_raw(stmt).await?
        };
        let count = row
            .map(|r| r.try_get::<i64>("", "count"))
            .transpose()?
            .unwrap_or(0);
        Ok::<_, DbErr>(Some(Count { count }))
    };
    match found.await {
        Ok(Some(c)) => Json(c).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox count"),
    }
}

/// The numbers beside the Comments filter chips: each is the length of the list its chip opens,
/// read in one statement over the comments and mentions of the team's All inbox. The filters a
/// chip counts are not taken here: a chip's number never depends on the chip being on.
#[utoipa::path(get, path = "/comments/counts", tag = "inbox",
    params(CommentCountsQuery),
    responses((status = 200, body = CommentCounts), (status = 401, body = Error),
        (status = 422, body = Error)))]
pub async fn comment_counts(
    State(app): State<AppState>,
    t: InTeam,
    q: Result<Query<CommentCountsQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let state = q.state.as_deref();
    let state_ok = state.is_none_or(|s| s == "open" || s == "done");
    let search = q.q.as_deref().map(str::trim);
    let search_ok = search.is_none_or(|s| (1..=100).contains(&s.chars().count()));
    let Some(wide) = lists(q.account_ids.as_deref(), None) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let tag = q.tag.as_deref().map(inbox::tag);
    let tag_ok = tag.as_ref().is_none_or(Option::is_some);
    let tag = tag.flatten();
    if !(state_ok && search_ok && tag_ok) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let tz = match q.tz.as_deref() {
        Some(zone) => match zone.parse::<Tz>() {
            Ok(tz) => tz,
            Err(_) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_time_zone"),
        },
        None => Tz::UTC,
    };
    let from = q.from.map(|day| day_start(day, tz).fixed_offset());
    let to =
        q.to.map(|day| day_start(day.succ_opt().unwrap_or(day), tz).fixed_offset());
    let narrow = Narrow {
        state,
        kind: Some("comments"),
        q: search,
        tag: tag.as_deref(),
        assigned: None,
        account: None,
        platform: None,
        accounts: &wide.accounts,
        platforms: &[],
        post: q.post_id,
        from,
        to,
        hidden: false,
        unanswered: None,
        cursor: None,
    };
    let found = async {
        let stmt = comment_counts_sql(t.team.id, t.current.0.id, &narrow);
        // A search is planned for its own pattern, as the list's is.
        let row = if search.is_some() {
            let tx = app.db.begin().await?;
            tx.execute_unprepared("SET LOCAL plan_cache_mode = force_custom_plan")
                .await?;
            let row = tx.query_one_raw(stmt).await?;
            tx.commit().await?;
            row
        } else {
            app.db.query_one_raw(stmt).await?
        };
        let Some(row) = row else {
            return Err(DbErr::RecordNotFound("comment counts".to_owned()));
        };
        let by_network: BTreeMap<String, i64> =
            serde_json::from_value(row.try_get("", "by_network")?)
                .map_err(|e| DbErr::Custom(format!("comment counts by network: {e}")))?;
        Ok::<_, DbErr>(CommentCounts {
            all: row.try_get("", "total")?,
            unanswered: row.try_get("", "unanswered")?,
            assigned_to_me: row.try_get("", "assigned_to_me")?,
            hidden: row.try_get("", "hidden")?,
            by_network,
        })
    };
    match found.await {
        Ok(counts) => Json(counts).into_response(),
        Err(e) => internal(e, "comment counts"),
    }
}

/// One item with the replies sent from SocialReins. A token needs `inbox`.
#[utoipa::path(get, path = "/inbox-items/{id}", tag = "inbox", params(("id" = String, Path, description = ID_PARAM)),
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = Item), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
pub async fn show_item(
    State(app): State<AppState>,
    t: InboxCaller,
    ItemId(id): ItemId,
) -> Response {
    let found = async {
        match t.find_item(&app.db, id).await? {
            Some(i) => {
                // Opening a Meta DM marks its conversation seen on the person's phone. The read
                // never waits for it, and a refusal there never reaches this answer.
                // An app that reads it is nobody who saw it.
                if !t.token {
                    let seen = (app.clone(), i.clone());
                    crate::http::task::spawn(async move {
                        meta_inbox::mark_seen(&seen.0, &seen.1).await
                    });
                }
                item_json(&app.db, i, app.connectors.meta.human_agent())
                    .await
                    .map(Some)
            }
            None => Ok(None),
        }
    };
    match found.await {
        Ok(Some(i)) => Json(i).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item read"),
    }
}

/// A DM item's conversation: every DM item of the same account and contact, each with its
/// `replies`. The newest page first, oldest first within it; `before` (the first item's id)
/// pages back. `422 not_a_conversation` for an item that is no DM. A token needs
/// `inbox`.
#[utoipa::path(get, path = "/inbox-items/{id}/conversation", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM), ConversationQuery),
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = ConversationPage), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn conversation(
    State(app): State<AppState>,
    t: InboxCaller,
    ItemId(id): ItemId,
    q: Result<Query<ConversationQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let limit = q.limit.unwrap_or(PAGE);
    if !(1..=MAX_PAGE).contains(&limit) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let found = async {
        let Some(item) = t.find_item(&app.db, id).await? else {
            return Ok(Err(not_found()));
        };
        if item.kind != "dm" {
            let code = "not_a_conversation";
            return Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, code)));
        }
        let mut cond = conversation_of(&item);
        if let Some(before) = q.before {
            cond = cond.and(
                "(received_at, id) < (SELECT c.received_at, c.id FROM inbox_items c \
                 WHERE c.id = ? AND c.team_id = ?)",
                vec![before.into(), t.team.id.into()],
            );
        }
        let tail = format!("ORDER BY received_at DESC, id DESC LIMIT {}", limit + 1);
        let mut rows = items_where(&app.db, cond, &tail).await?;
        let has_more = rows.len() as u64 > limit;
        rows.truncate(limit as usize);
        rows.reverse();
        let items = items_json(&app.db, rows, app.connectors.meta.human_agent()).await?;
        Ok::<_, DbErr>(Ok(ConversationPage { items, has_more }))
    };
    match found.await {
        Ok(Ok(page)) => Json(page).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "inbox conversation"),
    }
}

/// The most replies `GET /inbox-items/{id}/replies` returns, and how deep it follows them.
const MAX_REPLIES: u64 = 200;
const MAX_REPLY_DEPTH: i32 = 10;

/// The replies under a comment or mention that are items of their own: every item of the same
/// account whose chain of `parent_remote_id` leads to it, open or done, oldest first. Replies the
/// team sent are the item's `replies`, not here. A DM or any other kind has none.
#[utoipa::path(get, path = "/inbox-items/{id}/replies", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = ReplyItems), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn item_replies(State(app): State<AppState>, t: InTeam, ItemId(id): ItemId) -> Response {
    let found = async {
        let Some(item) = find_item(&app.db, t.team.id, id).await? else {
            return Ok(None);
        };
        if !matches!(item.kind.as_str(), "comment" | "mention") {
            return Ok(Some(Vec::new()));
        }
        // UNION, not UNION ALL, and the depth cap: a loop of parents (never expected) ends.
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "WITH RECURSIVE r AS ( \
               SELECT c.id, c.remote_id, 1 AS depth FROM inbox_items c \
               WHERE c.team_id = $1 AND c.social_account_id = $2 AND c.parent_remote_id = $3 \
                 AND c.id <> $4 \
               UNION \
               SELECT c.id, c.remote_id, r.depth + 1 FROM inbox_items c JOIN r \
                 ON c.parent_remote_id = r.remote_id \
               WHERE c.team_id = $1 AND c.social_account_id = $2 AND c.id <> $4 AND r.depth < $5) \
             SELECT DISTINCT id FROM r",
            [
                t.team.id.into(),
                item.social_account_id.into(),
                item.remote_id.clone().into(),
                item.id.into(),
                MAX_REPLY_DEPTH.into(),
            ],
        );
        let ids: Vec<Uuid> = app
            .db
            .query_all_raw(stmt)
            .await?
            .iter()
            .map(|r| r.try_get("", "id"))
            .collect::<Result<_, _>>()?;
        let rows = InboxItem::query()
            .filter(InboxItem::team_id.eq(t.team.id))
            .filter(InboxItem::id.is_in(ids))
            .order_by(InboxItem::received_at.asc())
            .order_by(InboxItem::id.asc())
            .limit(MAX_REPLIES)
            .get()
            .await
            .map_err(db_err)?;
        Ok::<_, DbErr>(Some(
            items_json(&app.db, rows, app.connectors.meta.human_agent()).await?,
        ))
    };
    match found.await {
        Ok(Some(items)) => Json(ReplyItems { items }).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item replies"),
    }
}

/// What a comment, mention, like or repost sits under, read from Bluesky (or, for a Threads or
/// Mastodon reply or mention, from there) as the account sees it: the parent post and the earlier replies
/// above it. `422 not_a_thread` for a DM or a
/// follow, `422 post_unavailable` when the post is gone, blocked or hidden, `429 rate_limited` past 60 reads a minute per user, and the other send errors (`429`,
/// `reconnect_required`) when Bluesky cannot be read.
#[utoipa::path(get, path = "/inbox-items/{id}/thread", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = ThreadContext), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn thread(State(app): State<AppState>, t: InTeam, ItemId(id): ItemId) -> Response {
    let item = match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    if matches!(item.platform.as_str(), "threads" | "mastodon")
        && matches!(item.kind.as_str(), "comment" | "mention")
    {
        return posts_above(&app, &t, &item).await;
    }
    // The post to read upwards from: the item's own, or what a like or repost points at.
    let uri = match item.kind.as_str() {
        "comment" | "mention" => Some(item.remote_id.clone()),
        "like" | "repost" => item.parent_remote_id.clone(),
        _ => None,
    };
    let Some(uri) = uri.filter(|_| item.platform == "bluesky") else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "not_a_thread");
    };
    if !app.limiters.live.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let account = match SocialAccount::find(item.social_account_id)
        .await
        .map_err(crate::models::db_err)
    {
        Ok(Some(a)) => a,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "account read"),
    };
    let with_post = matches!(item.kind.as_str(), "like" | "repost");
    let found = inbox::thread_above(&app, &account, &uri, with_post).await;
    match found {
        Ok(thread) => Json(ThreadContext {
            truncated: thread.truncated,
            posts: thread
                .posts
                .into_iter()
                .map(|p| ThreadPost {
                    url: bluesky::post_url(&p.uri),
                    uri: p.uri,
                    author: Author {
                        id: p.author.did,
                        handle: p.author.handle,
                        name: p.author.display_name,
                        avatar_url: p.author.avatar,
                    },
                    text: p.text,
                    created_at: p.at,
                    attachments: p.attachments,
                })
                .collect(),
        })
        .into_response(),
        Err(e) => send_error(&e),
    }
}

/// The thread context of a Threads or Mastodon reply or mention: the posts it answers, read as
/// the account sees them (`threads_inbox::above`, `mastodon_inbox::above`).
async fn posts_above(app: &AppState, t: &InTeam, item: &InboxItem) -> Response {
    if !app.limiters.live.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let account = match SocialAccount::find(item.social_account_id)
        .await
        .map_err(crate::models::db_err)
    {
        Ok(Some(a)) => a,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "account read"),
    };
    let found = if item.platform == "mastodon" {
        crate::services::mastodon_inbox::above(app, &account, item).await
    } else {
        crate::services::threads_inbox::above(app, &account, item).await
    };
    match found {
        Ok((posts, truncated)) => Json(ThreadContext {
            truncated,
            posts: posts
                .into_iter()
                .map(|p| ThreadPost {
                    uri: p.id,
                    url: p.permalink,
                    author: Author {
                        id: p.author.did,
                        handle: p.author.handle,
                        name: p.author.display_name,
                        avatar_url: p.author.avatar,
                    },
                    text: p.text,
                    created_at: Some(p.at),
                    attachments: p.attachments,
                })
                .collect(),
        })
        .into_response(),
        Err(e) => send_error(&e),
    }
}

/// Marks an item `done` or `open` again (`state`), assigns it to a member of the team or to
/// nobody (`assigned_to`), drops a held AI reply (`discard_draft`), or any of them; with `conversation: true` on a DM, every DM item of its
/// conversation in one statement. Every member. `422 invalid_state`, `invalid_assignee` (not
/// a member of the team), and `invalid_body` when neither field is sent. A token needs `inbox`.
#[utoipa::path(patch, path = "/inbox-items/{id}", tag = "inbox", request_body = ItemChange,
    params(("id" = String, Path, description = ID_PARAM)),
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = Item), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn change_item(
    State(app): State<AppState>,
    t: InboxCaller,
    ItemId(id): ItemId,
    Body(input): Body<ItemChange>,
) -> Response {
    let unprocessable = |code| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    if input.state.is_none() && input.assigned_to.is_none() && !input.discard_draft {
        return unprocessable("invalid_body");
    }
    if input
        .state
        .as_deref()
        .is_some_and(|s| s != "open" && s != "done")
    {
        return unprocessable("invalid_state");
    }
    let saved = async {
        let txn = app.db.begin().await?;
        // Held to the commit, so a removal of the member waits and then clears this too.
        if let Some(Some(user)) = input.assigned_to {
            let member = txn
                .query_one_raw(crate::database::Statement::from_sql_and_values(
                    crate::database::DbBackend::Postgres,
                    "SELECT 1 AS found FROM team_user WHERE team_id = $1 AND user_id = $2 FOR SHARE",
                    [t.team.id.into(), user.into()],
                ))
                .await?;
            if member.is_none() {
                return Ok(Err(unprocessable("invalid_assignee")));
            }
        }
        if t.find_item(&txn, id).await?.is_none() {
            return Ok(Ok(None));
        }
        let mut told = HashSet::new();
        let changed = change_one(&txn, t.team.id, t.user, id, &input, &mut told).await?;
        if changed.is_none() {
            return Ok(Ok(None));
        }
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(match find_item(&app.db, t.team.id, id).await? {
            Some(i) => Some(item_json(&app.db, i, app.connectors.meta.human_agent()).await?),
            None => None,
        }))
    };
    match saved.await {
        Ok(Ok(Some(i))) => Json(i).into_response(),
        Ok(Ok(None)) => not_found(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "inbox item change"),
    }
}

/// Applies one item change in `txn`: `id`'s row, or with `conversation` every DM of its
/// conversation. `Some(changed)` says whether the item's own row moved (the same change again
/// changes nothing); `None` says the id is not the team's. An assignment queues the mail the new
/// assignee gets, once per person in a request (`told`), about the oldest item they were not
/// already on. The single PATCH and the bulk change both go through here, so they validate and
/// act alike.
async fn change_one(
    txn: &DatabaseTransaction,
    team: Uuid,
    by: Uuid,
    id: Uuid,
    input: &ItemChange,
    told: &mut HashSet<Uuid>,
) -> Result<Option<bool>, DbErr> {
    let Some(item) = find_item(txn, team, id).await? else {
        return Ok(None);
    };
    // Giving it to someone new mails them once (inbox_mail), queued with the change. For a DM
    // conversation the oldest item that was not already theirs is the one mailed about.
    let notice = match input.assigned_to {
        Some(Some(user)) => {
            let candidates = if input.conversation {
                let cond =
                    conversation_of(&item).and("kind IN ('comment', 'mention', 'dm')", vec![]);
                items_where(txn, cond, "ORDER BY received_at ASC").await?
            } else if matches!(item.kind.as_str(), "comment" | "mention" | "dm") {
                vec![item.clone()]
            } else {
                Vec::new()
            };
            candidates
                .into_iter()
                .find(|i| i.assigned_to != Some(user))
                .map(|i| (i.id, user))
        }
        _ => None,
    };
    let mut sets: Vec<&str> = Vec::new();
    let mut values: Vec<Value> = Vec::new();
    if let Some(state) = &input.state {
        sets.push("state");
        values.push(state.clone().into());
    }
    if let Some(user) = input.assigned_to {
        sets.push("assigned_to");
        values.push(user.into());
    }
    if input.discard_draft {
        sets.push("ai_draft");
        values.push(None::<String>.into());
    }
    if !sets.is_empty() {
        let cond = if input.conversation {
            conversation_of(&item)
        } else {
            Cond::default().and("id = ? AND team_id = ?", vec![id.into(), team.into()])
        };
        let set = sets
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c} = ${}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "UPDATE inbox_items SET {set} WHERE {}",
            cond.sql(sets.len() + 1)
        );
        values.extend(cond.values);
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await?;
    }
    // Queued after the change, so the notice reads the new assignee; the guard above means only
    // an item that was not already theirs is mailed about.
    if let Some((item, user)) = notice {
        if told.insert(user) {
            crate::mail::inbox_mail::queue_assigned(txn, item, user, Some(by)).await?;
        }
    }
    let moved = input.state.as_deref().is_some_and(|s| item.state != s)
        || input
            .assigned_to
            .is_some_and(|user| item.assigned_to != user);
    Ok(Some(moved))
}

/// The most items one bulk change takes.
const MAX_BULK: usize = 200;

/// The reply the bulk change gives when one id is not the team's: the ids, so the page can name
/// them, and nothing changed.
fn not_found_ids(ids: &[Uuid]) -> Response {
    let body = ForeignIds {
        error: "not_found".to_owned(),
        ids: ids.to_vec(),
    };
    (StatusCode::NOT_FOUND, Json(body)).into_response()
}

/// Marks items `done` or `open` again, assigns them to a member or to nobody, or both, exactly as
/// `PATCH /inbox-items/{id}` does (`invalid_body`, `invalid_state`, `invalid_assignee`), in one
/// transaction: either every id changes or none does. `404` with the `ids` that are not the
/// team's refuses the whole request. `422 invalid_ids` for no ids or more than 200. The answer
/// carries one result per id, `changed: false` with `unchanged` for an item already as asked, so a
/// repeat changes nothing. The new assignee gets one mail, not one per item. Every member.
#[utoipa::path(patch, path = "/inbox-items/bulk", tag = "inbox", request_body = BulkChange,
    responses((status = 200, body = BulkChanged), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = ForeignIds), (status = 422, body = Error)))]
pub async fn bulk_change(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(input): Body<BulkChange>,
) -> Response {
    let unprocessable = |code| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    if input.state.is_none() && input.assigned_to.is_none() {
        return unprocessable("invalid_body");
    }
    if input
        .state
        .as_deref()
        .is_some_and(|s| s != "open" && s != "done")
    {
        return unprocessable("invalid_state");
    }
    if input.ids.is_empty() || input.ids.len() > MAX_BULK {
        return unprocessable("invalid_ids");
    }
    // Once each, in the order sent, so the answer's rows line up with the request.
    let mut ids: Vec<Uuid> = Vec::with_capacity(input.ids.len());
    for id in &input.ids {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    let saved = async {
        // One input for every id: the same rules as the single PATCH, which shares `change_one`.
        let one = ItemChange {
            state: input.state.clone(),
            assigned_to: input.assigned_to,
            discard_draft: false,
            conversation: input.conversation,
        };
        let txn = app.db.begin().await?;
        // Held to the commit, so a removal of the member waits and then clears this too.
        if let Some(Some(user)) = one.assigned_to {
            let member = txn
                .query_one_raw(crate::database::Statement::from_sql_and_values(
                    crate::database::DbBackend::Postgres,
                    "SELECT 1 AS found FROM team_user WHERE team_id = $1 AND user_id = $2 FOR SHARE",
                    [t.team.id.into(), user.into()],
                ))
                .await?;
            if member.is_none() {
                return Ok(Err(unprocessable("invalid_assignee")));
            }
        }
        let mut told = HashSet::new();
        let mut results = Vec::with_capacity(ids.len());
        let mut missing = Vec::new();
        let mut changed = 0;
        for id in &ids {
            match change_one(&txn, t.team.id, t.current.0.id, *id, &one, &mut told).await? {
                None => missing.push(*id),
                Some(moved) => {
                    if moved {
                        changed += 1;
                    }
                    results.push(BulkItemResult {
                        id: *id,
                        changed: moved,
                        error: (!moved).then(|| "unchanged".to_owned()),
                    });
                }
            }
        }
        // One id that is not the team's refuses the whole request: roll back what the earlier
        // ids changed, and name them.
        if !missing.is_empty() {
            txn.rollback().await?;
            return Ok(Err(not_found_ids(&missing)));
        }
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(BulkChanged { changed, results }))
    };
    match saved.await {
        Ok(Ok(body)) => Json(body).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "inbox bulk change"),
    }
}

/// The reply for a send that did not happen: `429` when Bluesky rate limits, else `422`
/// (never 502: a proxy may swap a 502 body for its own page) with what to do in `message`.
fn send_error(e: &InboxError) -> Response {
    let status = match e {
        InboxError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    let body = serde_json::json!({ "error": e.code(), "message": e.message() });
    (status, Json(body)).into_response()
}

/// Replies to an item from its account, once (never retried): a public reply in the thread for
/// a comment or mention, a DM in the conversation for a DM. `201` with the item and its
/// replies. A comment or mention is `done` once the reply went out (answered is not open work);
/// a DM's state is left alone, unless `conversation: true`: then every open item of its
/// conversation is `done` once the reply went out. Every member; at most 10 a minute per user, shared with publishing; `409
/// reply_in_progress` while another reply to the item is going out. Failures:
/// `422` with `error` (`reconnect_required`, `no_dm_access`, `dm_not_allowed`, `too_long`,
/// `not_repliable`, `bluesky_refused`, `bluesky_unreachable`; on Facebook and Instagram
/// `meta_reconnect_required`, `meta_failed`, `outside_window`, `dm_unavailable`; `threads_unsure`,
/// `mastodon_unsure` or, on any other network, `send_unsure` when the reply may have been sent) and a `message`, or `429`. A token needs `inbox`, and never
/// answers after Meta's 24 hours: only a person may.
#[utoipa::path(post, path = "/inbox-items/{id}/reply", tag = "inbox", request_body = ReplyInput,
    params(("id" = String, Path, description = ID_PARAM)),
    security(("session" = []), ("api_token" = [])),
    responses((status = 201, body = Item), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn send_reply(
    State(app): State<AppState>,
    t: InboxCaller,
    ItemId(id): ItemId,
    Body(input): Body<ReplyInput>,
) -> Response {
    match t.find_item(&app.db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    }
    reply_now(&app, t.team.id, (t.user, !t.token), id, input).await
}

/// The whole reply, from checks to the item answered: what `POST /inbox-items/{id}/reply` does
/// at once and what a queued reply does in the background (`reply_jobs`). `person` is false for a
/// token's reply: an app wrote it, so nothing is learned from it.
pub(crate) async fn reply_now(
    app: &AppState,
    team_id: Uuid,
    (user_id, person): (Uuid, bool),
    id: Uuid,
    input: ReplyInput,
) -> Response {
    let item = match find_item(&app.db, team_id, id).await {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    let via = if item.kind == "dm" {
        Via::Dm
    } else {
        Via::Public
    };
    let text = input.text.trim();
    // X's limit depends on the account's plan and Mastodon's on its server, so those are checked
    // once the account is read.
    let by_account = matches!(item.platform.as_str(), "x" | "mastodon");
    if !by_account && !inbox::fits_on(&item.platform, via, text) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_text");
    }
    if !app.limiters.post.hit(&app.db, user_id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let account = match SocialAccount::find(item.social_account_id)
        .await
        .map_err(crate::models::db_err)
    {
        Ok(Some(a)) => a,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "account read"),
    };
    if by_account && !inbox::fits_for(&account, via, text) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_text");
    }
    // Read and shrunk before the lock, so a slow picture does not hold it; a picture that fails
    // here sends nothing, and the answer says so.
    let images: Vec<_> = input.images.into_iter().map(|i| (i.url, i.alt)).collect();
    let pictures = if images.is_empty() {
        inbox::Attached::default()
    } else {
        match inbox::reply_attachments(app, team_id, (&item.platform, via), &images).await {
            Ok(p) => p,
            Err(e) => return send_error(&e),
        }
    };
    // One reply per item at a time, so a double click cannot send twice: held across the send,
    // without a database connection.
    let lock = match action_lock::take_reply(&app.db, item.id).await {
        Ok(Some(lock)) => lock,
        Ok(None) => return reply(StatusCode::CONFLICT, "reply_in_progress"),
        Err(e) => return internal(e, "inbox reply lock"),
    };
    // Nobody knows how the reply before this one ended: said once, before another goes out.
    if lock.cut_off() {
        lock.release().await;
        return send_error(&InboxError::Unsure(
            "This was not sent now, because the last reply here was cut off.".into(),
        ));
    }
    // Where the text came from, decided now from what was kept for the item: the client's hint
    // only says where to look.
    let claim = input.suggestion.as_ref().map(|s| (s.set_id, s.index));
    let origin = if person {
        crate::http::handlers::ai_settings::origin_of(&app.db, &item, text, claim).await
    } else {
        inbox::Origin::default()
    };
    let sending = inbox::send_as_person(
        app,
        &account,
        &item,
        via,
        text,
        (user_id, person, &pictures),
        origin,
    );
    let sent = lock.during(sending).await;
    // A database error may have come after the send, so the lock is dropped, not released: the
    // next reply is warned.
    if sent.is_ok() {
        lock.release().await;
    } else {
        drop(lock);
    }
    match sent {
        Ok(Ok(_)) if !person => {}
        Ok(Ok(_)) => crate::http::handlers::ai_settings::learn_sent(&app.db, &item, text).await,
        Ok(Err(e)) => return send_error(&e),
        Err(e) => return internal(e, "inbox reply"),
    }
    if input.conversation && item.kind == "dm" {
        let cond = conversation_of(&item).and("state = 'open'", vec![]);
        let done = app
            .db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                format!(
                    "UPDATE inbox_items SET state = 'done' WHERE {}",
                    cond.sql(1)
                ),
                cond.values,
            ))
            .await;
        if let Err(e) = done {
            return internal(e, "inbox conversation done");
        }
    }
    match find_item(&app.db, team_id, id).await {
        Ok(Some(i)) => match item_json(&app.db, i, app.connectors.meta.human_agent()).await {
            Ok(i) => (StatusCode::CREATED, Json(i)).into_response(),
            Err(e) => internal(e, "inbox item read"),
        },
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item read"),
    }
}

/// Queues a reply to an item: the same body as `POST /inbox-items/{id}/reply`, answered at once
/// with `202` and the job (`queued`); a worker sends it, and `GET /reply-jobs/{id}` says how it
/// went (`sent`, `failed` with the reason, or `unsure`). Every check of the reply route runs in
/// the worker, so a refusal comes back as a `failed` job, not here. A reply is never sent twice:
/// `409 reply_in_progress` while another reply to the item is queued or going out.
#[utoipa::path(post, path = "/inbox-items/{id}/reply-jobs", tag = "inbox", request_body = ReplyInput,
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 202, body = ReplyJob), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error)))]
pub async fn queue_reply(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    Body(input): Body<ReplyInput>,
) -> Response {
    match find_item(&app.db, t.team.id, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    }
    let job = Uuid::now_v7();
    let Ok(body) = serde_json::to_string(&input) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_text");
    };
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO reply_jobs (id, team_id, inbox_item_id, user_id, input) \
         VALUES ($1, $2, $3, $4, CAST($5 AS text)::jsonb)",
        [
            job.into(),
            t.team.id.into(),
            id.into(),
            t.current.0.id.into(),
            body.into(),
        ],
    );
    if let Err(e) = app.db.execute_raw(stmt).await {
        if e.to_string().contains("reply_jobs_active") {
            return reply(StatusCode::CONFLICT, "reply_in_progress");
        }
        return internal(e, "reply job insert");
    }
    crate::jobs::reply_jobs::start(&app, job);
    let queued = ReplyJob {
        id: job,
        inbox_item_id: id,
        state: "queued".into(),
        status: None,
        error: None,
        message: None,
        item: None,
    };
    (StatusCode::ACCEPTED, Json(queued)).into_response()
}

/// One queued reply of the team: where it stands, and for a refused one why.
#[utoipa::path(get, path = "/reply-jobs/{id}", tag = "inbox",
    params(("id" = Uuid, Path, description = "The reply job's id")),
    responses((status = 200, body = ReplyJob), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn show_reply_job(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
) -> Response {
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT inbox_item_id, state, status, error, message FROM reply_jobs \
         WHERE id = $1 AND team_id = $2",
        [id.into(), t.team.id.into()],
    );
    let row = match app.db.query_one_raw(stmt).await {
        Ok(Some(r)) => r,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "reply job read"),
    };
    let read = || -> Result<ReplyJob, DbErr> {
        Ok(ReplyJob {
            id,
            inbox_item_id: row.try_get("", "inbox_item_id")?,
            state: row.try_get("", "state")?,
            status: row.try_get("", "status")?,
            error: row.try_get("", "error")?,
            message: row.try_get("", "message")?,
            item: None,
        })
    };
    let mut job = match read() {
        Ok(job) => job,
        Err(e) => return internal(e, "reply job read"),
    };
    if job.state == "sent" {
        // The item with its reply on it, as the reply route answers, so the web app needs no second read.
        match find_item(&app.db, t.team.id, job.inbox_item_id).await {
            Ok(Some(i)) => match item_json(&app.db, i, app.connectors.meta.human_agent()).await {
                Ok(i) => job.item = Some(i),
                Err(e) => return internal(e, "inbox item read"),
            },
            Ok(None) => {}
            Err(e) => return internal(e, "inbox item read"),
        }
    }
    Json(job).into_response()
}

/// Asks Meta whether a Facebook or Instagram comment is still there (a read, nothing changes).
/// The web app asks when a comment is opened, so a comment gone on the network is told before a
/// reply is written. Every member; at most 60 a minute per user, shared with moderating.
#[utoipa::path(post, path = "/inbox-items/{id}/check", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = StillThere), (status = 401, body = Error),
        (status = 404, body = Error), (status = 429, body = Error)))]
pub async fn check_item(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
) -> Response {
    let (item, account) = match item_and_account(&app, t.team.id, id).await {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    if !app.limiters.moderate.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let exists = meta_inbox::still_there(&app, &account, &item).await;
    Json(StillThere { exists }).into_response()
}

/// Reads the team's Facebook and Instagram accounts now instead of at the next hourly read, so
/// what was done on the network itself (a reply sent there) shows up: `200` with how many
/// accounts were read and how many items were new, once the read is over (up to 40 seconds).
/// An account read in the last 20 seconds is skipped. `429 rate_limited` past 60 a minute per
/// team. Every member.
#[utoipa::path(post, path = "/inbox/refresh", tag = "inbox",
    responses((status = 200, body = Refreshed), (status = 401, body = Error),
        (status = 429, body = Error)))]
pub async fn refresh(_: FromWeb, State(app): State<AppState>, t: InTeam) -> Response {
    if !app.limiters.live.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    match meta_inbox::refresh_team(&app, t.team.id).await {
        Ok((accounts, added)) => Json(Refreshed { accounts, added }).into_response(),
        Err(e) => internal(e, "inbox refresh"),
    }
}

/// Marks a comment Meta no longer has as deleted and `done`, after asking Meta again: `200` with
/// the item, or `409 still_there` (or `unknown`) when Meta does not say it is gone. Every member.
#[utoipa::path(post, path = "/inbox-items/{id}/gone", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Item), (status = 401, body = Error),
        (status = 404, body = Error), (status = 409, body = Error), (status = 429, body = Error)))]
pub async fn settle_item_gone(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
) -> Response {
    let (item, account) = match item_and_account(&app, t.team.id, id).await {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    if !app.limiters.moderate.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    match meta_inbox::still_there(&app, &account, &item).await {
        Some(false) => {}
        Some(true) => return reply(StatusCode::CONFLICT, "still_there"),
        None => return reply(StatusCode::CONFLICT, "unknown"),
    }
    if let Err(e) = meta_inbox::settle_gone(&app, &item).await {
        return internal(e, "inbox item gone");
    }
    match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => match item_json(&app.db, i, app.connectors.meta.human_agent()).await {
            Ok(i) => Json(i).into_response(),
            Err(e) => internal(e, "inbox item read"),
        },
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item read"),
    }
}

async fn item_and_account(
    app: &AppState,
    team: Uuid,
    id: Uuid,
) -> Result<Option<(InboxItem, SocialAccount)>, DbErr> {
    let Some(item) = find_item(&app.db, team, id).await? else {
        return Ok(None);
    };
    let account = SocialAccount::find(item.social_account_id)
        .await
        .map_err(crate::models::db_err)?;
    Ok(account.map(|a| (item, a)))
}

/// Moderates a Facebook or Instagram comment on the platform: hide or show it, delete it (owners
/// and admins only; the item becomes `done` and cannot be answered), or like it as the Page
/// (Instagram as the account). A comment on a LinkedIn Page's post takes a like or its removal,
/// as the Page. Needs `pages_manage_engagement` (Facebook) or `instagram_manage_comments`
/// and, for a like, `instagram_manage_engagement` (Instagram). Every member for the rest; at most 60 a minute per user. `200` with the item. `422` with `invalid_action`, or `not_supported` for an
/// action the item cannot take (a Bluesky item), or a Meta refusal worded as
/// for a reply (`meta_reconnect_required`, `meta_denied`, `meta_failed`, `rate_limited`).
#[utoipa::path(post, path = "/inbox-items/{id}/moderate", tag = "inbox",
    request_body = ModerateInput, params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Item), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error),
        (status = 429, body = Error)))]
pub async fn moderate_item(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    Body(input): Body<ModerateInput>,
) -> Response {
    let item = match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    let youtube = item.platform == "youtube";
    let wanted = input.action.trim();
    let meta_action = Moderate::parse(wanted).filter(|_| !youtube);
    let yt_action = youtube_inbox::Moderate::parse(wanted).filter(|_| youtube);
    let delete_reply = youtube && wanted == "delete_reply" && input.reply_id.is_some();
    if meta_action.is_none() && yt_action.is_none() && !delete_reply {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_action");
    }
    // Deleting, rejecting, banning and deleting a reply are for owners and admins.
    let destructive = meta_action == Some(Moderate::Delete)
        || delete_reply
        || matches!(
            yt_action,
            Some(youtube_inbox::Moderate::Reject | youtube_inbox::Moderate::Ban)
        );
    if destructive && !t.role.manages() {
        return forbidden();
    }
    let account = match SocialAccount::find(item.social_account_id)
        .await
        .map_err(crate::models::db_err)
    {
        Ok(Some(a)) => a,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "account read"),
    };
    if !app.limiters.moderate.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let done = match (meta_action, yt_action, input.reply_id) {
        (Some(a @ (Moderate::Like | Moderate::Unlike)), _, _) if item.platform == "linkedin" => {
            let on = a == Moderate::Like;
            crate::services::linkedin_inbox::set_like(&app, &account, &item, on).await
        }
        (Some(a), _, _) => meta_inbox::moderate(&app, &account, &item, a).await,
        (_, Some(a), _) => youtube_inbox::moderate(&app, &account, &item, a).await,
        (_, _, Some(reply)) => youtube_inbox::delete_reply(&app, &account, &item, reply).await,
        _ => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_action"),
    };
    match done {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return send_error(&e),
        Err(e) => return internal(e, "inbox moderation"),
    }
    match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => match item_json(&app.db, i, app.connectors.meta.human_agent()).await {
            Ok(i) => Json(i).into_response(),
            Err(e) => internal(e, "inbox item read"),
        },
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item read"),
    }
}

/// Reacts to a person's DM on Facebook or Instagram as the account with an emoji, or takes the
/// reaction back (Meta's Send API `react` and `unreact`, `pages_messaging` and
/// `instagram_manage_messages`). Every member; at most 60 a minute per user, shared with
/// moderation. `200` with the item (`my_reaction`). `422` with `invalid_emoji`, `not_supported`
/// for an item that is not such a DM, `comment_chat` for the notice or comment copy of a chat
/// Facebook made from a comment (no message of theirs to react to until they write the Page),
/// `reaction_unavailable` when Meta says the person cannot be reached, or a Meta refusal worded
/// as for a reply (`meta_reconnect_required`, `meta_denied`, `meta_failed`), or `429`.
#[utoipa::path(post, path = "/inbox-items/{id}/reaction", tag = "inbox",
    request_body = ReactionInput, params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Item), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn react_item(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    Body(input): Body<ReactionInput>,
) -> Response {
    let emoji = input.emoji.as_deref().map(str::trim);
    if emoji.is_some_and(|e| !meta_inbox::valid_emoji(e)) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_emoji");
    }
    let item = match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    if !meta_inbox::reactable(&item) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "not_supported");
    }
    let account = match SocialAccount::find(item.social_account_id)
        .await
        .map_err(crate::models::db_err)
    {
        Ok(Some(a)) => a,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "account read"),
    };
    if !app.limiters.moderate.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let done = if item.platform == "telegram" {
        crate::services::telegram_inbox::react(&app, &account, &item, emoji).await
    } else {
        meta_inbox::react(&app, &account, &item, emoji).await
    };
    match done {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return send_error(&e),
        Err(e) => return internal(e, "inbox reaction"),
    }
    match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => match item_json(&app.db, i, app.connectors.meta.human_agent()).await {
            Ok(i) => Json(i).into_response(),
            Err(e) => internal(e, "inbox item read"),
        },
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item read"),
    }
}

/// Moderates several comments at once, as `POST /inbox-items/{id}/moderate` does one: `hide`,
/// `unhide` or `delete` on Facebook and Instagram, `hold` or `publish` on YouTube. Each comment is
/// its own call to the network, so one refusal does not stop the rest: the answer carries one
/// result per id, `hid`, `shown`, `deleted`, `held` or `published`, or `unchanged` (already as
/// asked: `already_hidden`, `already_visible`, `already_held`, `already_published`), `skipped`
/// (`already_deleted` on the network, `not_supported` for another network, a DM or a like) or
/// `failed` with the network's code (`internal` for a local failure). `delete` is for owners and
/// admins, as with the single call (`403` otherwise); every other action is for any member. At
/// most 200 ids, once each, all of the team's; `404` with the `ids` that are not, before anything
/// changes. The same 60 a minute per user as the single call: past that, the rest answer
/// `rate_limited` and a second run finishes them, so a batch of 200 takes three runs. YouTube
/// spends 50 quota units a call and allows 40 a channel a Pacific day: once one answers
/// `youtube_write_budget`, the rest of that channel's answer it without asking.
#[utoipa::path(post, path = "/inbox-items/bulk-moderate", tag = "inbox",
    request_body = BulkModerateInput,
    responses((status = 200, body = BulkModerated), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = ForeignIds),
        (status = 422, body = Error)))]
pub async fn bulk_moderate(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(input): Body<BulkModerateInput>,
) -> Response {
    let unprocessable = |code| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    // What the action is, and which network's call it goes to.
    enum Action {
        Meta(Moderate),
        Youtube(youtube_inbox::Moderate),
    }
    let action = match input.action.trim() {
        "hide" => Action::Meta(Moderate::Hide),
        "unhide" => Action::Meta(Moderate::Unhide),
        "delete" => Action::Meta(Moderate::Delete),
        "hold" => Action::Youtube(youtube_inbox::Moderate::Hold),
        "publish" => Action::Youtube(youtube_inbox::Moderate::Publish),
        _ => return unprocessable("invalid_action"),
    };
    // Deleting a comment is for owners and admins, as with the single call; holding a YouTube
    // comment for review is not.
    if matches!(action, Action::Meta(Moderate::Delete)) && !t.role.manages() {
        return forbidden();
    }
    if input.ids.is_empty() || input.ids.len() > MAX_BULK {
        return unprocessable("invalid_ids");
    }
    // Once each, in the order sent, so the answer's rows line up with the request.
    let mut ids: Vec<Uuid> = Vec::with_capacity(input.ids.len());
    for id in &input.ids {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    // Every id has to be the team's before anything changes on a network. One query, not one a
    // comment: a 200 id batch is the point of this call.
    let found = match InboxItem::query()
        .filter(InboxItem::team_id.eq(t.team.id))
        .filter(InboxItem::id.is_in(ids.clone()))
        .get()
        .await
    {
        Ok(rows) => rows,
        Err(e) => return internal(e, "inbox item read"),
    };
    let by_id: HashMap<Uuid, InboxItem> = found.into_iter().map(|i| (i.id, i)).collect();
    let missing: Vec<Uuid> = ids
        .iter()
        .filter(|id| !by_id.contains_key(id))
        .copied()
        .collect();
    if !missing.is_empty() {
        return not_found_ids(&missing);
    }
    // One read of the accounts they belong to, before anything goes to a network.
    let account_ids: HashSet<Uuid> = ids
        .iter()
        .filter_map(|id| by_id.get(id))
        .map(|i| i.social_account_id)
        .collect();
    let accounts: HashMap<Uuid, SocialAccount> = match SocialAccount::query()
        .filter(SocialAccount::id.is_in(account_ids.into_iter().collect::<Vec<_>>()))
        .get()
        .await
        .map_err(crate::models::db_err)
    {
        Ok(rows) => rows.into_iter().map(|a| (a.id, a)).collect(),
        Err(e) => return internal(e, "account read"),
    };
    let mut results = Vec::with_capacity(ids.len());
    let mut out_of_budget = false;
    // YouTube's own budget (40 write calls a channel a Pacific day) is per channel: once one
    // account says it is spent, the rest of that channel's comments are told so without asking,
    // and another channel is untouched.
    let mut youtube_spent: HashSet<Uuid> = HashSet::new();
    for id in &ids {
        let item = by_id.get(id).expect("checked above");
        let youtube_comment = item.platform == "youtube" && item.kind == "comment";
        let skip = |state: &str, error: &str| BulkModeratedItem {
            id: item.id,
            state: state.to_owned(),
            error: Some(error.to_owned()),
        };
        // Each action belongs to one network, and the item's own `can` says whether it applies,
        // exactly as the single call reads it.
        let wanted = match action {
            Action::Meta(a) => a.as_str(),
            Action::Youtube(a) => a.as_str(),
        };
        // The actions this item offers, worked out from what it stores, as the single call does.
        let can = match action {
            Action::Meta(_) => meta_inbox::moderations(item).contains(&wanted),
            Action::Youtube(_) => youtube_inbox::moderations(item).contains(&wanted),
        };
        if !can {
            // Already as asked is worth saying: nothing was missed.
            let flag = |k: &str| item.moderation.get(k).and_then(|v| v.as_bool()) == Some(true);
            let already = match action {
                Action::Meta(Moderate::Hide) => flag("hidden"),
                Action::Meta(Moderate::Unhide) => {
                    item.moderation.get("hidden").is_some() && !flag("hidden")
                }
                Action::Meta(Moderate::Delete) => flag("deleted"),
                Action::Youtube(youtube_inbox::Moderate::Hold) => flag("held"),
                Action::Youtube(youtube_inbox::Moderate::Publish) => {
                    item.moderation.get("held").is_some() && !flag("held")
                }
                // Not reachable: only the five actions above are parsed.
                _ => false,
            };
            let code = match action {
                Action::Meta(Moderate::Hide) => "already_hidden",
                Action::Meta(Moderate::Unhide) => "already_visible",
                Action::Meta(Moderate::Delete) => "already_deleted",
                Action::Youtube(youtube_inbox::Moderate::Hold) => "already_held",
                Action::Youtube(youtube_inbox::Moderate::Publish) => "already_published",
                _ => "not_supported",
            };
            // Gone on the network: as asked when the action was delete, skipped for anything else.
            let gone = flag("deleted") || flag("rejected");
            results.push(
                if gone && !matches!(action, Action::Meta(Moderate::Delete)) {
                    skip("skipped", "already_deleted")
                } else if already {
                    skip("unchanged", code)
                } else {
                    skip("skipped", "not_supported")
                },
            );
            continue;
        }
        if youtube_comment && youtube_spent.contains(&item.social_account_id) {
            results.push(skip("failed", "youtube_write_budget"));
            continue;
        }
        // The budget is checked once per comment, as the single call does; once it is spent the
        // rest are told so rather than half done.
        if out_of_budget || !app.limiters.moderate.hit(&app.db, t.current.0.id).await {
            out_of_budget = true;
            results.push(skip("failed", "rate_limited"));
            continue;
        }
        let Some(account) = accounts.get(&item.social_account_id) else {
            results.push(skip("skipped", "not_supported"));
            continue;
        };
        let done = match action {
            Action::Meta(a) => meta_inbox::moderate(&app, account, item, a).await.map(|r| {
                (
                    r,
                    match a {
                        Moderate::Hide => "hid",
                        Moderate::Unhide => "shown",
                        _ => "deleted",
                    },
                )
            }),
            Action::Youtube(a) => youtube_inbox::moderate(&app, account, item, a)
                .await
                .map(|r| {
                    (
                        r,
                        match a {
                            youtube_inbox::Moderate::Hold => "held",
                            _ => "published",
                        },
                    )
                }),
        };
        results.push(match done {
            Ok((Ok(()), state)) => BulkModeratedItem {
                id: item.id,
                state: state.to_owned(),
                error: None,
            },
            Ok((Err(e), _)) => {
                let code = e.code();
                if code == "youtube_write_budget" {
                    youtube_spent.insert(item.social_account_id);
                }
                BulkModeratedItem {
                    id: item.id,
                    state: "failed".to_owned(),
                    error: Some(code.to_owned()),
                }
            }
            // A local failure on one comment does not take the answer away for the rest.
            Err(e) => {
                tracing::error!(error = %e, id = %item.id, "inbox bulk moderation step failed");
                BulkModeratedItem {
                    id: item.id,
                    state: "failed".to_owned(),
                    error: Some("internal".to_owned()),
                }
            }
        });
    }
    Json(BulkModerated {
        action: input.action.trim().to_owned(),
        results,
    })
    .into_response()
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list,
    items,
    count,
    comment_counts,
    show_item,
    conversation,
    item_replies,
    thread,
    show_reply_job,
    create,
    update,
    destroy,
    change_item,
    bulk_change,
    send_reply,
    queue_reply,
    check_item,
    refresh,
    settle_item_gone,
    moderate_item,
    react_item,
    bulk_moderate
))]
pub struct Doc;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scope_of_a_grouped_page_is_written_for_every_alias_it_uses() {
        let mut values = Vec::new();
        let f = Filters {
            kinds: vec!["dm".into()],
            keywords: vec!["hi".into()],
            unanswered: true,
            ..Filters::default()
        };
        let scope = inbox::filter_sql(Some(Uuid::nil()), &f, &mut values)
            + inbox::NOT_ACTIVITY
            + " AND EXISTS (SELECT 1 FROM contact_tags ct WHERE ct.contact_id = i.contact_id)";
        for alias in ["h", "n"] {
            let other = scope_as(&scope, alias);
            assert!(!other.contains(" i.") && !other.contains("(i."), "{other}");
            assert!(other.contains(&format!("{alias}.contact_id")), "{other}");
            assert!(other.contains("ia.inbox_id"), "{other}");
        }
        for state in [None, Some("open"), Some("done")] {
            let sql = grouped_sql(&scope, " AND i.conv_open > 0", "TRUE", 51, state);
            assert!(sql.contains("UNION ALL") && sql.contains("LIMIT $51"));
            assert_eq!(sql.contains("SELECT DISTINCT o."), state == Some("open"));
        }
    }

    #[test]
    fn the_open_page_is_cut_before_its_conversations_are_counted() {
        let rest = " AND i.conv_open > 0 AND i.assigned_to = $2";
        let sql = grouped_sql("", rest, "TRUE", 51, Some("open"));
        let cut = "WHERE TRUE AND i.assigned_to = $2 \
                   ORDER BY i.received_at DESC, i.id DESC LIMIT $51) h CROSS JOIN LATERAL";
        assert!(sql.contains(cut), "{sql}");
        // A search narrows by what is counted, and the other lists count for their heads anyway.
        let searched = grouped_sql("", rest, "i.text ILIKE $3", 51, Some("open"));
        assert!(!searched.contains("LIMIT $51) h"), "{searched}");
        for state in [None, Some("done")] {
            let sql = grouped_sql("", "", "TRUE", 51, state);
            assert!(!sql.contains("LIMIT $51) h"), "{sql}");
        }
    }

    #[test]
    fn a_search_makes_every_conversation_prove_a_matching_dm() {
        let hit = "(i.text ILIKE $2 OR i.author_name ILIKE $2 OR i.author_handle ILIKE $2)";
        let mut values = Vec::new();
        let scope = inbox::filter_sql(Some(Uuid::nil()), &Filters::default(), &mut values)
            + inbox::NOT_ACTIVITY;
        let probe = "EXISTS (SELECT 1 FROM inbox_items o WHERE o.team_id = $1";
        for state in [None, Some("done")] {
            let sql = grouped_sql(&scope, " AND i.conv_hit", hit, 51, state);
            assert_eq!(sql.matches(probe).count(), 1, "{sql}");
            // The probe joins on the head's conversation, keeps the scope and tests `o`'s text.
            assert!(
                sql.contains(
                    "o.contact_id = h.contact_id AND o.social_account_id = h.social_account_id \
                     AND (o.text ILIKE $2 OR o.author_name ILIKE $2 OR o.author_handle ILIKE $2))"
                ),
                "{sql}"
            );
            assert!(
                sql.contains("o.kind NOT IN ('follow', 'like', 'repost')"),
                "{sql}"
            );
            // It sits in the conversations arm (before the closing of `heads`), and the head
            // is still the newest of the scope.
            assert!(sql.contains("(n.received_at, n.id) > (h.received_at, h.id)) AND EXISTS"));
            // No search: no probe, the page is what it was.
            let plain = grouped_sql(&scope, "", "TRUE", 51, state);
            assert!(!plain.contains(probe), "{plain}");
        }
        // Open conversations are found from their open DMs and left alone by a search.
        let open = grouped_sql(&scope, " AND i.conv_hit", hit, 51, Some("open"));
        assert!(
            open.contains("SELECT DISTINCT o.") && !open.contains(probe),
            "{open}"
        );
    }

    #[test]
    fn item_pages_filter_then_page() {
        let team = Uuid::now_v7();
        let f = Filters {
            kinds: vec!["dm".into()],
            ..Filters::default()
        };
        let n = Narrow {
            state: Some("open"),
            kind: Some("dm"),
            cursor: Some(Uuid::nil()),
            ..Narrow::default()
        };
        let stmt = items_sql(team, Some(Uuid::nil()), &f, &n, 50, false);
        assert_eq!(
            stmt.sql,
            "SELECT i.* FROM inbox_items i WHERE i.team_id = $1 AND EXISTS (SELECT 1 FROM \
             inbox_accounts ia WHERE ia.inbox_id = $2 AND ia.social_account_id = i.social_account_id) \
             AND i.kind IN ($3) AND i.kind = $4 AND i.state = $5 AND (i.received_at, i.id) < \
             (SELECT c.received_at, c.id FROM inbox_items c WHERE c.id = $6 AND c.team_id = $1) \
             ORDER BY i.received_at DESC, i.id DESC LIMIT $7"
        );
        let values = stmt.values;
        assert_eq!(values.len(), 7);
        assert_eq!(values[6], Value::from(51i64));
        // No kind: follows are left out. A search is one bound, escaped pattern.
        let n = Narrow {
            q: Some("50%_off"),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert_eq!(
            stmt.sql,
            "SELECT i.* FROM inbox_items i WHERE i.team_id = $1 AND i.kind NOT IN ('follow', 'like', 'repost') \
             AND (i.text ILIKE $2 OR i.author_name ILIKE $2 OR i.author_handle ILIKE $2) \
             ORDER BY i.received_at DESC, i.id DESC LIMIT $3"
        );
        assert_eq!(stmt.values[1], Value::from("%50\\%\\_off%".to_owned()));
        // A custom inbox that also lists new followers keeps them, and still leaves out likes
        // and reposts unless Activity is asked for.
        let with_follows = Filters {
            follows: true,
            ..Filters::default()
        };
        let stmt = items_sql(team, None, &with_follows, &Narrow::default(), 10, false);
        assert!(
            stmt.sql
                .contains(" AND i.kind NOT IN ('like', 'repost') ORDER BY"),
            "{}",
            stmt.sql
        );
        let count = count_sql(team, None, &with_follows, &Narrow::default());
        assert!(count.sql.contains(" AND i.kind NOT IN ('like', 'repost')"));
        // A contact tag and an assignee each narrow further.
        let n = Narrow {
            tag: Some("vip"),
            assigned: Some(None),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert!(stmt.sql.contains(
            " AND EXISTS (SELECT 1 FROM contact_tags ct WHERE ct.contact_id = i.contact_id \
             AND ct.tag = $2) AND i.assigned_to IS NULL ORDER BY"
        ));
        let n = Narrow {
            assigned: Some(Some(Uuid::nil())),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert!(stmt.sql.contains(" AND i.assigned_to = $2 ORDER BY"));
        // One account, within the inbox's.
        let n = Narrow {
            account: Some(Uuid::nil()),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert!(
            stmt.sql
                .contains(" AND i.kind NOT IN ('follow', 'like', 'repost') AND i.social_account_id = $2 ORDER BY"),
            "{}",
            stmt.sql
        );
        // One network, and one account of it.
        let n = Narrow {
            platform: Some("bluesky"),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert!(
            stmt.sql.contains(
                " AND i.kind NOT IN ('follow', 'like', 'repost') AND i.platform = $2 ORDER BY"
            ),
            "{}",
            stmt.sql
        );
        assert_eq!(stmt.values[1], Value::from("bluesky".to_owned()));
        let n = Narrow {
            account: Some(Uuid::nil()),
            platform: Some("bluesky"),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert!(
            stmt.sql
                .contains(" AND i.social_account_id = $2 AND i.platform = $3 ORDER BY"),
            "{}",
            stmt.sql
        );
    }

    #[test]
    fn the_count_takes_the_lists_where_without_its_paging() {
        let team = Uuid::now_v7();
        let f = Filters {
            kinds: vec!["dm".into()],
            ..Filters::default()
        };
        let n = Narrow {
            state: Some("open"),
            kind: Some("dm"),
            q: Some("hi"),
            tag: Some("vip"),
            assigned: Some(Some(Uuid::nil())),
            account: Some(Uuid::nil()),
            platform: Some("bluesky"),
            ..Narrow::default()
        };
        let list = items_sql(team, Some(Uuid::nil()), &f, &n, 50, false);
        let count = count_sql(team, Some(Uuid::nil()), &f, &n);
        // The same `WHERE` as the page, without its ORDER BY and LIMIT.
        let where_of = list.sql.split_once(" ORDER BY").unwrap().0;
        assert_eq!(count.sql, where_of.replace("SELECT i.*", "SELECT COUNT(*)"));
        // One bound value fewer: the page's `limit`.
        assert_eq!(count.values.len() + 1, list.values.len());
        // A grouped page narrows its conversations; a count never groups, so the grouped
        // spelling (`conv_open`, `conv_hit`) never reaches it.
        let count = count_sql(team, None, &Filters::default(), &Narrow::default());
        assert_eq!(
            count.sql,
            "SELECT COUNT(*) FROM inbox_items i WHERE i.team_id = $1 \
             AND i.kind NOT IN ('follow', 'like', 'repost')"
        );
    }

    #[test]
    fn held_sql_decides_each_inbox_like_its_list() {
        let f = Filters {
            keywords: vec!["Grüße".into()],
            ..Filters::default()
        };
        let stmt = held_sql(&[Uuid::nil()], &[(Uuid::nil(), f)]);
        assert_eq!(
            stmt.sql,
            "SELECT i.id, COALESCE(TRUE AND EXISTS (SELECT 1 FROM inbox_accounts ia \
             WHERE ia.inbox_id = $2 AND ia.social_account_id = i.social_account_id) \
             AND (i.text ILIKE $3), false) AS c0 FROM inbox_items i WHERE i.id IN ($1)"
        );
    }

    #[test]
    fn open_counts_are_one_query() {
        let f = Filters {
            kinds: vec!["dm".into()],
            ..Filters::default()
        };
        let stmt = open_counts_sql(
            Uuid::nil(),
            &[(None, Filters::default()), (Some(Uuid::nil()), f)],
        );
        assert_eq!(
            stmt.sql,
            "SELECT COUNT(*) FILTER (WHERE TRUE) AS c0, \
             COUNT(*) FILTER (WHERE i.kind = 'dm') AS d0, \
             COUNT(*) FILTER (WHERE i.kind IN ('comment', 'mention')) AS m0, \
             COUNT(*) FILTER (WHERE TRUE AND EXISTS (SELECT 1 FROM inbox_accounts ia \
             WHERE ia.inbox_id = $2 AND ia.social_account_id = i.social_account_id) \
             AND i.kind IN ($3)) AS c1, \
             COUNT(*) FILTER (WHERE i.kind = 'dm' AND EXISTS (SELECT 1 FROM inbox_accounts ia \
             WHERE ia.inbox_id = $2 AND ia.social_account_id = i.social_account_id) \
             AND i.kind IN ($3)) AS d1, \
             COUNT(*) FILTER (WHERE i.kind IN ('comment', 'mention') AND EXISTS (SELECT 1 \
             FROM inbox_accounts ia WHERE ia.inbox_id = $2 \
             AND ia.social_account_id = i.social_account_id) AND i.kind IN ($3)) AS m1 \
             FROM inbox_items i WHERE i.team_id = $1 AND i.state = 'open' AND i.kind NOT IN ('follow', 'like', 'repost')"
        );
    }
}
