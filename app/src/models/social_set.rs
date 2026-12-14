use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A group of a team's connected accounts a post goes to (`http::handlers::social_sets`).
#[model(table = "social_sets")]
pub struct SocialSet {
    pub id: Uuid,
    pub team_id: Uuid,
    pub name: String,
    /// The team's one pinned default set, which holds every connected account.
    #[default]
    pub is_default: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// When it was deleted; it can be restored for 30 days, then the scheduler purges it.
    pub deleted_at: Option<Timestamp>,
}

impl SocialSet {
    /// The team's set `id`, if it exists and is not deleted.
    pub async fn live(team_id: Uuid, id: Uuid) -> laravel::Result<Option<Self>> {
        Self::query()
            .filter(Self::id.eq(id))
            .filter(Self::team_id.eq(team_id))
            .filter(Self::deleted_at.is_null())
            .first()
            .await
    }
}
