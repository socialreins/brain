//! Analytics of the current team: the metrics `metrics.rs` keeps for published posts, summed
//! over a range of days. Any member reads it, and so does a token (a set token for its set).
use crate::http::extract::State;
use std::collections::{BTreeMap, HashMap};

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};
use axum::{
    extract::{rejection::QueryRejection, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, Timelike, Utc};
use chrono_tz::Tz;
use uuid::Uuid;

use crate::http::handlers::api_tokens::Actor;
use crate::http::handlers::auth::internal;
use crate::http::handlers::posts;
use crate::http::handlers::waitlist::error;
use crate::http::requests::analytics::{AnalyticsQuery, BestTimesQuery};
use crate::http::resources::analytics::{
    Analytics, BestTimes, DayTotals, PlatformTotals, Slot, Totals,
};
use crate::http::resources::waitlist::Error;
use crate::services::metrics::supported_for;
use crate::{models::Post as PostRow, state::AppState};

/// Most days one call covers.
const MAX_DAYS: i64 = 366;
const TOP: usize = 10;

impl Totals {
    fn add(&mut self, s: &Totals) {
        self.posts += s.posts;
        self.likes += s.likes;
        self.comments += s.comments;
        self.shares += s.shares;
        self.views += s.views;
        if let Some(n) = s.clicks {
            self.clicks = Some(self.clicks.unwrap_or(0) + n);
        }
    }
}

fn invalid_range() -> Response {
    error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_range").into_response()
}

/// The first and last day asked for; `None` for a date that is not one, a range that ends
/// before it starts or one over `MAX_DAYS`.
fn range(q: &AnalyticsQuery) -> Option<(NaiveDate, NaiveDate)> {
    let day = |s: &String| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok();
    let to = match &q.to {
        Some(s) => day(s)?,
        None => Utc::now().date_naive(),
    };
    let from = match &q.from {
        Some(s) => day(s)?,
        None => to - Duration::days(29),
    };
    let days = (to - from).num_days() + 1;
    (1..=MAX_DAYS).contains(&days).then_some((from, to))
}

/// Totals, per platform and per day, and the top posts of a range. Dates are UTC days of the
/// post's `published_at`; the default is the last 30 days. `422 invalid_range` for a date that
/// is not `YYYY-MM-DD`, a `to` before `from` or more than 366 days.
#[utoipa::path(get, path = "/analytics", tag = "analytics",
    security(("session" = []), ("api_token" = [])), params(AnalyticsQuery),
    responses((status = 200, body = Analytics), (status = 401, body = Error),
        (status = 422, body = Error)))]
pub async fn show(
    State(app): State<AppState>,
    a: Actor,
    q: Result<Query<AnalyticsQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query").into_response();
    };
    get_analytics(&app, &a, q).await
}

/// The caller's published posts of the range, each with the numbers of its targets together
/// and the clicks on its short links (null for a post with none).
/// `$4` is a set token's set, `$5` the set asked for and `$6` a label; each may be null.
/// `$7` is false for a token, which gets no LinkedIn numbers (`metrics::supported_for`) and no
/// YouTube post at all (Developer Policies III.I.15).
const SCOPED: &str = "WITH scoped AS (SELECT p.id, p.platform, p.published_at, \
    COALESCE(sum(m.likes), 0)::bigint AS likes, COALESCE(sum(m.comments), 0)::bigint AS comments, \
    COALESCE(sum(m.shares), 0)::bigint AS shares, COALESCE(sum(m.views), 0)::bigint AS views, \
    (SELECT CASE WHEN count(l.id) > 0 THEN COALESCE(sum(c.clicks), 0) END::bigint \
       FROM short_links l LEFT JOIN short_link_clicks c ON c.link_id = l.id \
       WHERE l.post_id = p.id) AS clicks \
    FROM posts p LEFT JOIN post_metrics m ON m.post_id = p.id \
      AND ($7 OR p.platform NOT IN ('linkedin', 'youtube')) \
    WHERE p.team_id = $1 AND p.status = 'published' AND p.published_at >= $2 \
      AND p.published_at < $3 AND ($7 OR p.platform <> 'youtube') \
      AND p.social_set_id IN (SELECT id FROM social_sets WHERE deleted_at IS NULL) \
      AND ($4::uuid IS NULL OR p.social_set_id = $4) \
      AND ($5::uuid IS NULL OR p.social_set_id = $5) \
      AND ($6::uuid IS NULL OR EXISTS (SELECT 1 FROM post_labels pl \
           WHERE pl.post_id = p.id AND pl.label_id = $6)) \
    GROUP BY p.id)";

/// The body of `GET /analytics`, shared with the MCP `get-analytics` tool. The sums are
/// Postgres's, per platform and day; only the top posts are loaded.
pub async fn get_analytics(app: &AppState, a: &Actor, q: AnalyticsQuery) -> Response {
    let Some((from, to)) = range(&q) else {
        return invalid_range();
    };
    let found = async {
        let start = from.and_time(NaiveTime::MIN).and_utc();
        let end = (to + Duration::days(1)).and_time(NaiveTime::MIN).and_utc();
        let set = posts::narrowed(a, q.social_set_id).await?;
        let query = |rest: &str| {
            Statement::from_sql_and_values(
                DbBackend::Postgres,
                format!("{SCOPED} {rest}"),
                [
                    a.team.id.into(),
                    start.into(),
                    end.into(),
                    a.set_id().into(),
                    set.into(),
                    q.label_id.into(),
                    a.token.is_none().into(),
                ],
            )
        };
        let sums = "SELECT platform, (published_at AT TIME ZONE 'UTC')::date AS day, \
            count(*) AS posts, sum(likes)::bigint AS likes, sum(comments)::bigint AS comments, \
            sum(shares)::bigint AS shares, sum(views)::bigint AS views, \
            sum(clicks)::bigint AS clicks \
            FROM scoped GROUP BY 1, 2";
        let mut totals = Totals::default();
        let mut platforms: BTreeMap<String, Totals> = BTreeMap::new();
        let mut days: BTreeMap<NaiveDate, Totals> = from
            .iter_days()
            .take_while(|d| *d <= to)
            .map(|d| (d, Totals::default()))
            .collect();
        for r in app.db.query_all_raw(query(sums)).await? {
            let s = Totals {
                posts: r.try_get("", "posts")?,
                likes: r.try_get("", "likes")?,
                comments: r.try_get("", "comments")?,
                shares: r.try_get("", "shares")?,
                views: r.try_get("", "views")?,
                clicks: r.try_get("", "clicks")?,
            };
            let platform: String = r.try_get("", "platform")?;
            let day: NaiveDate = r.try_get("", "day")?;
            for to in [
                &mut totals,
                platforms.entry(platform).or_default(),
                days.entry(day).or_default(),
            ] {
                to.add(&s);
            }
        }
        let top = format!(
            "SELECT id FROM scoped WHERE likes + comments + shares > 0 \
             ORDER BY likes + comments + shares DESC, published_at DESC, id LIMIT {TOP}"
        );
        let mut ids = Vec::new();
        for r in app.db.query_all_raw(query(&top)).await? {
            ids.push(r.try_get::<Uuid>("", "id")?);
        }
        let mut top = PostRow::select_on(
            &app.db,
            "SELECT * FROM posts WHERE id = ANY($1)",
            vec![ids.clone().into()],
        )
        .await?;
        top.sort_by_key(|p| ids.iter().position(|id| *id == p.id));
        let read = supported_for(app, a.token.is_some());
        Ok::<_, DbErr>(Analytics {
            supported: read.iter().map(|p| (*p).to_owned()).collect(),
            totals,
            by_platform: platforms
                .into_iter()
                .map(|(platform, totals)| PlatformTotals {
                    supported: read.contains(&platform.as_str()),
                    platform,
                    totals,
                })
                .collect(),
            by_day: days
                .into_iter()
                .map(|(d, totals)| DayTotals {
                    date: d.to_string(),
                    totals,
                })
                .collect(),
            top_posts: posts::posts_json(&app.db, a, top).await?,
        })
    };
    match found.await {
        Ok(body) => Json(body).into_response(),
        Err(e) => internal(e, "analytics"),
    }
}

/// Fewer posts (not targets: one post sent to two accounts is one) with numbers than this on a
/// network and no time is suggested.
const MIN_POSTS: usize = 20;
/// A day and hour needs this many posts before it can be suggested.
const MIN_SLOT: usize = 3;
const SUGGEST: usize = 3;
/// The newest this many posts are read, from at most `WINDOW_DAYS` back.
const READ_LIMIT: i64 = 5000;
const WINDOW_DAYS: i64 = 180;
/// A post younger than this still collects its likes, so it is not compared yet.
const SETTLE_DAYS: i64 = 3;

fn median(v: &mut [f64]) -> f64 {
    v.sort_unstable_by(f64::total_cmp);
    let n = v.len();
    if n == 0 {
        0.0
    } else if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// Every day and hour (in `zone`) with a post, Monday 00:00 first, with its exact median, from
/// each post's time and its likes, comments and shares together.
fn slots(rows: &[(DateTime<Utc>, f64)], zone: Tz) -> Vec<(f64, Slot)> {
    let mut by: HashMap<(u32, u32), Vec<f64>> = HashMap::new();
    for (at, n) in rows {
        let t = at.with_timezone(&zone);
        by.entry((t.weekday().number_from_monday(), t.hour()))
            .or_default()
            .push(*n);
    }
    let mut slots: Vec<(f64, Slot)> = by
        .into_iter()
        .map(|((weekday, hour), mut v)| {
            let m = median(&mut v);
            let slot = Slot {
                weekday,
                hour,
                posts: v.len(),
                median: (m * 10.0).round() / 10.0,
            };
            (m, slot)
        })
        .collect();
    slots.sort_unstable_by_key(|(_, s)| (s.weekday, s.hour));
    slots
}

/// The slots whose posts' median beat the median of all posts, best first. A median, so one viral
/// post cannot lift a slot (or hide the others); only a slot with `MIN_SLOT` posts counts.
fn best_slots(rows: &[(DateTime<Utc>, f64)], zone: Tz) -> Vec<Slot> {
    let overall = median(&mut rows.iter().map(|r| r.1).collect::<Vec<_>>());
    let mut slots = slots(rows, zone);
    slots.retain(|(m, s)| s.posts >= MIN_SLOT && *m > overall);
    slots.sort_by(|(a, x), (b, y)| {
        (b, y.posts, x.weekday, x.hour)
            .partial_cmp(&(a, x.posts, y.weekday, y.hour))
            .unwrap()
    });
    slots.truncate(SUGGEST);
    slots.into_iter().map(|(_, s)| s).collect()
}

/// The days and hours a network's posts did best at, read from this team's own published posts
/// with numbers (posts 3 to 180 days old, at most the newest 5000; a post sent to several accounts
/// is one post: the average of its targets' numbers, at its earliest time). The numbers are each target's
/// last reading, which stops being refreshed 30 days after publishing. Likes, comments and shares
/// together, because no network here gives reach or followers. Nothing is suggested under 20
/// posts, and nothing is invented: the answer says how many posts and which days it rests on.
/// `422 unsupported_platform` or `invalid_tz`. Read only.
#[utoipa::path(get, path = "/analytics/best-times", tag = "analytics",
    security(("session" = []), ("api_token" = [])), params(BestTimesQuery),
    responses((status = 200, body = BestTimes), (status = 401, body = Error),
        (status = 422, body = Error)))]
pub async fn best_times(
    State(app): State<AppState>,
    a: Actor,
    q: Result<Query<BestTimesQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query").into_response();
    };
    if !supported_for(&app, a.token.is_some()).contains(&q.platform.as_str()) {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "unsupported_platform").into_response();
    }
    let Ok(zone) = q.tz.parse::<Tz>() else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_tz").into_response();
    };
    let found = async {
        let set = posts::narrowed(&a, q.social_set_id).await?;
        // `m.team_id` repeats the post's team so Postgres reads this team's metrics through
        // `post_metrics_team_idx` instead of scanning every team's (checked with EXPLAIN on 330k rows).
        let sql = format!(
            "SELECT min(t.published_at) AS published_at, \
               avg(COALESCE(m.likes, 0) + COALESCE(m.comments, 0) + COALESCE(m.shares, 0))::float8 \
               AS engagement \
             FROM post_metrics m JOIN post_targets t ON t.id = m.target_id \
             JOIN posts p ON p.id = m.post_id \
             WHERE p.team_id = $1 AND m.team_id = $1 AND p.platform = $2 \
               AND p.status = 'published' AND t.status = 'published' AND m.error IS NULL \
               AND (m.likes IS NOT NULL OR m.comments IS NOT NULL OR m.shares IS NOT NULL) \
               AND t.published_at >= now() - interval '{WINDOW_DAYS} days' \
               AND t.published_at <= now() - interval '{SETTLE_DAYS} days' \
               AND p.social_set_id IN (SELECT id FROM social_sets WHERE deleted_at IS NULL) \
               AND ($3::uuid IS NULL OR p.social_set_id = $3) \
               AND ($4::uuid IS NULL OR p.social_set_id = $4) \
               AND ($5::uuid IS NULL OR t.social_account_id = $5) \
             GROUP BY p.id \
             ORDER BY min(t.published_at) DESC LIMIT {READ_LIMIT}"
        );
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [
                a.team.id.into(),
                q.platform.clone().into(),
                a.set_id().into(),
                set.into(),
                q.account_id.into(),
            ],
        );
        let mut rows = Vec::new();
        for r in app.db.query_all_raw(stmt).await? {
            rows.push((
                r.try_get::<DateTime<Utc>>("", "published_at")?,
                r.try_get::<f64>("", "engagement")?,
            ));
        }
        Ok::<_, DbErr>(rows)
    };
    let rows: Vec<(DateTime<Utc>, f64)> = match found.await {
        Ok(rows) => rows,
        Err(e) => return internal(e, "best times"),
    };
    let local = |at: DateTime<Utc>| at.with_timezone(&zone).date_naive().to_string();
    let suggestions = if rows.len() >= MIN_POSTS {
        best_slots(&rows, zone)
    } else {
        Vec::new()
    };
    let reason = match (rows.len() >= MIN_POSTS, suggestions.is_empty()) {
        (false, _) => Some("too_few_posts"),
        (true, true) => Some("no_clear_time"),
        _ => None,
    };
    Json(BestTimes {
        platform: q.platform,
        tz: q.tz,
        posts: rows.len(),
        from: rows.iter().map(|r| r.0).min().map(local),
        to: rows.iter().map(|r| r.0).max().map(local),
        min_posts: MIN_POSTS,
        suggestions,
        reason,
        grid: (q.grid == Some(true))
            .then(|| slots(&rows, zone).into_iter().map(|(_, s)| s).collect()),
    })
    .into_response()
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(show, best_times))]
pub struct Doc;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, day, hour, 0, 0).unwrap()
    }
    fn quiet(n: u32, hour: u32) -> Vec<(DateTime<Utc>, f64)> {
        (0..n).map(|i| (at(4 + i % 3, hour), 2.0)).collect()
    }

    #[test]
    fn a_slot_needs_three_posts_and_a_median_above_the_median_post() {
        // Three Monday 09:00 posts (10, 14, 12) beat the quiet posts' median of 2; a lone
        // Tuesday post of 100 and a pair on Wednesday are no slot.
        let mut rows = vec![
            (at(2, 9), 10.0),
            (at(9, 9), 14.0),
            (at(16, 9), 12.0),
            (at(3, 9), 100.0),
        ];
        rows.extend([(at(4, 10), 50.0), (at(11, 10), 50.0)]);
        rows.extend(quiet(12, 15));
        let got = best_slots(&rows, chrono_tz::UTC);
        assert_eq!(
            got,
            vec![Slot {
                weekday: 1,
                hour: 9,
                posts: 3,
                median: 12.0
            }]
        );
    }

    #[test]
    fn one_viral_post_neither_makes_a_slot_nor_hides_the_others() {
        // Friday 12:00 has a 5000 post among 1s: its mean is huge, its median is 1, the
        // overall median is 1, so it is not suggested. Monday 09:00 is steady at 6.
        let mut rows = vec![(at(6, 12), 5000.0), (at(13, 12), 1.0), (at(20, 12), 1.0)];
        rows.extend([(at(2, 9), 6.0), (at(9, 9), 6.0), (at(16, 9), 6.0)]);
        rows.extend(quiet(12, 15));
        let got = best_slots(&rows, chrono_tz::UTC);
        assert_eq!(
            got.iter().map(|s| (s.weekday, s.hour)).collect::<Vec<_>>(),
            [(1, 9)]
        );
    }

    #[test]
    fn hours_are_read_in_the_zone_asked_for() {
        let mut rows = vec![(at(2, 23), 5.0), (at(9, 23), 5.0), (at(16, 23), 5.0)];
        rows.extend(quiet(8, 12));
        // 23:00 UTC on a Monday is Tuesday 08:00 in Tokyo.
        let got = best_slots(&rows, chrono_tz::Asia::Tokyo);
        assert_eq!((got[0].weekday, got[0].hour), (2, 8));
    }

    #[test]
    fn a_post_at_the_same_local_time_before_and_after_a_dst_change_is_one_slot() {
        // Three Sundays at 03:30 in Berlin: 02:30 UTC on the 14th and 21st (CET), 01:30 UTC on
        // the 28th (CEST, the clocks went forward at 01:00 UTC).
        let utc = |d: u32, h: u32| Utc.with_ymd_and_hms(2027, 3, d, h, 30, 0).unwrap();
        let mut rows = vec![(utc(14, 2), 9.0), (utc(21, 2), 9.0), (utc(28, 1), 9.0)];
        rows.extend((0..9).map(|i| (Utc.with_ymd_and_hms(2027, 3, 2 + i, 20, 0, 0).unwrap(), 1.0)));
        let got = best_slots(&rows, chrono_tz::Europe::Berlin);
        assert_eq!(
            got,
            vec![Slot {
                weekday: 7,
                hour: 3,
                posts: 3,
                median: 9.0
            }]
        );
    }

    #[test]
    fn a_tie_goes_to_more_posts_then_the_earlier_day_and_hour() {
        let mut rows = Vec::new();
        for (day, hour, n) in [(3, 10, 3), (2, 11, 3), (2, 9, 4)] {
            rows.extend((0..n).map(|i| (at(day + 7 * i, hour), 8.0)));
        }
        rows.extend(quiet(12, 20));
        let got = best_slots(&rows, chrono_tz::UTC);
        let order: Vec<_> = got.iter().map(|s| (s.weekday, s.hour, s.posts)).collect();
        assert_eq!(order, [(1, 9, 4), (1, 11, 3), (2, 10, 3)]);
    }

    #[test]
    fn the_grid_holds_every_slot_with_a_post_in_week_order() {
        // Sunday 08:00 once, Monday 09:00 twice, Monday 07:00 once.
        let rows = [
            (at(8, 8), 3.0),
            (at(2, 9), 1.0),
            (at(9, 9), 4.0),
            (at(2, 7), 0.0),
        ];
        let got: Vec<_> = slots(&rows, chrono_tz::UTC)
            .into_iter()
            .map(|(_, s)| (s.weekday, s.hour, s.posts, s.median))
            .collect();
        assert_eq!(got, [(1, 7, 1, 0.0), (1, 9, 2, 2.5), (7, 8, 1, 3.0)]);
    }

    #[test]
    fn nothing_stands_out_when_every_slot_is_the_same() {
        let rows: Vec<_> = (0..12).map(|i| (at(2 + i % 2, 9), 4.0)).collect();
        assert!(best_slots(&rows, chrono_tz::UTC).is_empty());
    }
}
