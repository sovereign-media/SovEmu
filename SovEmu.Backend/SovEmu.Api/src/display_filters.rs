//! Each user's display filter per system (docs/DISPLAY_FILTERS.md).

use super::*;
use sovemu_play::display_filters::DisplayFilter;

/// A system's filter for the user.
#[derive(SimpleObject)]
pub(super) struct SystemDisplayFilter {
    system: ID,
    filter: DisplayFilter,
}

impl From<sovemu_play::display_filters::SystemDisplayFilter> for SystemDisplayFilter {
    fn from(f: sovemu_play::display_filters::SystemDisplayFilter) -> Self {
        Self { system: f.system.into(), filter: f.filter }
    }
}

#[derive(Default)]
pub(super) struct DisplayFiltersQuery;

#[Object]
impl DisplayFiltersQuery {
    /// The display filter this user chose for each system they chose one for. A system missing
    /// here is drawn `SHARP`.
    async fn display_filters(&self, ctx: &Context<'_>) -> Result<Vec<SystemDisplayFilter>> {
        let user = user(ctx).await?;
        let filters = sovemu_play::display_filters::list(&state(ctx).play, &user).await.api()?;
        Ok(filters.into_iter().map(Into::into).collect())
    }
}

#[derive(Default)]
pub(super) struct DisplayFiltersMutation;

#[Object]
impl DisplayFiltersMutation {
    /// Chooses this user's display filter for a system, on every client they sign in to.
    /// `SHARP` is the default, so choosing it forgets the choice. `BAD_REQUEST` for a system
    /// that is not one.
    async fn set_display_filter(
        &self,
        ctx: &Context<'_>,
        system: ID,
        filter: DisplayFilter,
    ) -> Result<SystemDisplayFilter> {
        let user = user(ctx).await?;
        sovemu_play::display_filters::set(&state(ctx).play, &user, &system, filter)
            .await
            .api()
            .map(Into::into)
    }
}
