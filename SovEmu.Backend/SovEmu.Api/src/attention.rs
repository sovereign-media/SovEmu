//! The library's problems (`attention`): duplicates, games missing a part, and files the last
//! scan could not place. What games lack in information and media is `gameInformation`'s.

use super::*;
use sovemu_catalog::attention::Kind;

/// A kind of problem the library has.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(super) enum AttentionKind {
    /// The same title and tags in two or more files of a system.
    Duplicate,
    /// A multi-part game with a part missing.
    MissingParts,
    /// A file the last scan could not place as a game.
    Unrecognised,
}

impl From<AttentionKind> for Kind {
    fn from(k: AttentionKind) -> Self {
        match k {
            AttentionKind::Duplicate => Self::Duplicate,
            AttentionKind::MissingParts => Self::MissingParts,
            AttentionKind::Unrecognised => Self::Unrecognised,
        }
    }
}

impl From<Kind> for AttentionKind {
    fn from(k: Kind) -> Self {
        match k {
            Kind::Duplicate => Self::Duplicate,
            Kind::MissingParts => Self::MissingParts,
            Kind::Unrecognised => Self::Unrecognised,
        }
    }
}

/// A game (or file) needing attention.
#[derive(SimpleObject)]
pub(super) struct AttentionItem {
    /// Null for a file that is not a game.
    pub(super) game_id: Option<i64>,
    /// Empty for a file in a folder no system uses.
    pub(super) system: String,
    /// Empty for a file that is not a game.
    pub(super) title: String,
    /// Relative to the library.
    pub(super) path: String,
    /// The tags it shares, the parts missing, or why a file was skipped.
    pub(super) detail: String,
}

/// How many of a kind a system has.
#[derive(SimpleObject)]
pub(super) struct AttentionCount {
    pub(super) kind: AttentionKind,
    /// Empty for a folder no system uses.
    pub(super) system: String,
    pub(super) count: i32,
}

const MAX_ITEMS: i32 = 1000;

#[derive(Default)]
pub(super) struct AttentionQuery;

#[Object]
impl AttentionQuery {
    /// Admins: the games (or files) of one kind needing attention, one system's or all, by
    /// system and title (at most `limit`, up to 1000).
    async fn games_needing_attention(
        &self,
        ctx: &Context<'_>,
        kind: AttentionKind,
        system: Option<ID>,
        #[graphql(default = 200)] limit: i32,
    ) -> Result<Vec<AttentionItem>> {
        admin(ctx).await?;
        let limit = limit.clamp(1, MAX_ITEMS) as u32;
        let items = sovemu_catalog::attention::items(
            &state(ctx).db,
            kind.into(),
            system.as_ref().map(|s| s.as_str()),
            limit,
        )
        .await
        .map_err(ApiError::from)
        .api()?;
        Ok(items
            .into_iter()
            .map(|i| AttentionItem {
                game_id: i.game_id,
                system: i.system,
                title: i.title,
                path: i.path,
                detail: i.detail,
            })
            .collect())
    }

    /// Admins: how many games (or files) of each kind need attention, per system.
    async fn attention_counts(&self, ctx: &Context<'_>) -> Result<Vec<AttentionCount>> {
        admin(ctx).await?;
        let counts = sovemu_catalog::attention::counts(&state(ctx).db)
            .await
            .map_err(ApiError::from)
            .api()?;
        Ok(counts
            .into_iter()
            .map(|(kind, system, count)| AttentionCount {
                kind: kind.into(),
                system,
                count: count as i32,
            })
            .collect())
    }
}
