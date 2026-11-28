//! Each user's display filter per system (docs/DISPLAY_FILTERS.md): what the clients draw the
//! game's picture through. The filters themselves are the clients' shaders; the server only
//! keeps the choice, so a TV, a phone and a browser signed in to one account agree.

use std::str::FromStr;

use crate::AppState;
use crate::auth::User;
use crate::error::{ApiError, ApiResult};

/// A way of drawing the game's picture. A system without a choice is drawn `SHARP`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, async_graphql::Enum)]
pub(crate) enum DisplayFilter {
    /// Crisp square pixels, each the same width at any scale.
    Sharp,
    /// Bilinear: soft edges.
    Smooth,
    /// Dark gaps between the lines, nothing else.
    Scanlines,
    /// A television: beams that bloom with brightness, and an aperture grille.
    Crt,
    /// A handheld's panel: a fine grid between the pixels.
    Lcd,
    /// A composite signal: colour bleeds along each line, dithering blends.
    Composite,
}

impl DisplayFilter {
    fn as_str(self) -> &'static str {
        match self {
            Self::Sharp => "sharp",
            Self::Smooth => "smooth",
            Self::Scanlines => "scanlines",
            Self::Crt => "crt",
            Self::Lcd => "lcd",
            Self::Composite => "composite",
        }
    }
}

impl FromStr for DisplayFilter {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "sharp" => Self::Sharp,
            "smooth" => Self::Smooth,
            "scanlines" => Self::Scanlines,
            "crt" => Self::Crt,
            "lcd" => Self::Lcd,
            "composite" => Self::Composite,
            other => return Err(format!("{other:?} is not a display filter")),
        })
    }
}

/// A system's filter for the user.
#[derive(Debug, Clone, PartialEq, Eq, async_graphql::SimpleObject)]
pub(crate) struct SystemDisplayFilter {
    pub(crate) system: async_graphql::ID,
    pub(crate) filter: DisplayFilter,
}

/// The user's filter for every system they chose one for. Others are `SHARP`.
pub(crate) const LIST: &str = "SELECT system, filter FROM display_filters WHERE user_id = ?";

/// The user's choices, by system. A row the server no longer knows (a filter taken out) is left
/// out, so the system is drawn sharp.
pub(crate) async fn list(state: &AppState, user: &User) -> ApiResult<Vec<SystemDisplayFilter>> {
    let rows: Vec<(String, String)> =
        sqlx::query_as(LIST).bind(user.id).fetch_all(&state.db).await?;
    let mut out: Vec<SystemDisplayFilter> = rows
        .into_iter()
        .filter_map(|(system, filter)| {
            Some(SystemDisplayFilter { system: system.into(), filter: filter.parse().ok()? })
        })
        .collect();
    out.sort_by(|a, b| a.system.cmp(&b.system));
    Ok(out)
}

/// Chooses the user's filter for a system. `SHARP`, the default, removes the choice.
pub(crate) async fn set(
    state: &AppState,
    user: &User,
    system: &str,
    filter: DisplayFilter,
) -> ApiResult<SystemDisplayFilter> {
    let system = sovemu_library::systems::by_id(system.trim())
        .map(|s| s.id)
        .ok_or_else(|| ApiError::bad_request(format!("{system:?} is not a system")))?;
    if filter == DisplayFilter::Sharp {
        sqlx::query("DELETE FROM display_filters WHERE user_id = ? AND system = ?")
            .bind(user.id)
            .bind(system)
            .execute(&state.db)
            .await?;
    } else {
        sqlx::query(
            "INSERT INTO display_filters (user_id, system, filter) VALUES (?, ?, ?)
             ON CONFLICT(user_id, system) DO UPDATE SET filter = excluded.filter,
               updated_at = datetime('now')",
        )
        .bind(user.id)
        .bind(system)
        .bind(filter.as_str())
        .execute(&state.db)
        .await?;
    }
    Ok(SystemDisplayFilter { system: system.into(), filter })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_filter_is_stored_as_the_name_it_is_read_back_by() {
        for f in [
            DisplayFilter::Sharp,
            DisplayFilter::Smooth,
            DisplayFilter::Scanlines,
            DisplayFilter::Crt,
            DisplayFilter::Lcd,
            DisplayFilter::Composite,
        ] {
            assert_eq!(f.as_str().parse::<DisplayFilter>(), Ok(f));
        }
        assert!("xbr".parse::<DisplayFilter>().is_err());
    }
}
