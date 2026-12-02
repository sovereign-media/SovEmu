//! Cheat codes per user and game. Enabled codes are sent to the game's session whenever it
//! starts and whenever they change.

use serde::Serialize;
use sovemu_ipc::Request;

use crate::Error;
use crate::Play;
use sovemu_identity::User;

/// A cheat code for a game, this user's.
#[derive(Debug, Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "graphql", derive(async_graphql::SimpleObject))]
pub struct Cheat {
    pub id: i64,
    pub description: String,
    pub code: String,
    pub enabled: bool,
}

/// The enabled codes for a user's game, in the order they were added.
pub async fn enabled_codes(
    state: &Play,
    user_id: i64,
    game_id: i64,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT code FROM cheats WHERE user_id = ? AND game_id = ? AND enabled ORDER BY id",
    )
    .bind(user_id)
    .bind(game_id)
    .fetch_all(&state.db)
    .await
}

/// Sends the current codes to the user's session, if it is playing this game.
async fn push(state: &Play, user_id: i64, game_id: i64) -> crate::Result<()> {
    let Some(session) = state.workers.for_user(user_id).filter(|s| s.info().game_id == game_id)
    else {
        return Ok(());
    };
    let codes = enabled_codes(state, user_id, game_id).await?;
    session
        .request(|id| Request::SetCheats { id, codes })
        .await
        .map_err(|e| Error::bad_gateway(format!("{e:#}")))?;
    Ok(())
}

async fn list_for(state: &Play, user_id: i64, game_id: i64) -> crate::Result<Vec<Cheat>> {
    Ok(sqlx::query_as::<_, Cheat>(
        "SELECT id, description, code, enabled FROM cheats WHERE user_id = ? AND game_id = ? ORDER BY id",
    )
    .bind(user_id)
    .bind(game_id)
    .fetch_all(&state.db)
    .await?)
}

pub async fn list(state: &Play, user: &User, game_id: i64) -> crate::Result<Vec<Cheat>> {
    list_for(state, user.id, game_id).await
}

/// Adds a cheat (enabled) and returns the game's cheats.
pub async fn add(
    state: &Play,
    user: &User,
    game_id: i64,
    code: &str,
    description: &str,
) -> crate::Result<Vec<Cheat>> {
    let code = code.trim();
    if code.is_empty() || code.len() > 256 {
        return Err(Error::bad_request("a cheat needs a code (up to 256 characters)"));
    }
    sovemu_catalog::games::require_game(&state.catalog, game_id).await?;
    sqlx::query("INSERT INTO cheats (user_id, game_id, description, code) VALUES (?, ?, ?, ?)")
        .bind(user.id)
        .bind(game_id)
        .bind(description.trim())
        .bind(code)
        .execute(&state.db)
        .await?;
    push_saved(state, user.id, game_id).await;
    list_for(state, user.id, game_id).await
}

/// Turns a cheat on or off and returns the game's cheats.
pub async fn set_enabled(
    state: &Play,
    user: &User,
    game_id: i64,
    cheat_id: i64,
    enabled: bool,
) -> crate::Result<Vec<Cheat>> {
    let changed =
        sqlx::query("UPDATE cheats SET enabled = ? WHERE id = ? AND user_id = ? AND game_id = ?")
            .bind(enabled)
            .bind(cheat_id)
            .bind(user.id)
            .bind(game_id)
            .execute(&state.db)
            .await?
            .rows_affected();
    if changed == 0 {
        return Err(Error::not_found("cheat"));
    }
    push_saved(state, user.id, game_id).await;
    list_for(state, user.id, game_id).await
}

pub async fn remove(state: &Play, user: &User, game_id: i64, cheat_id: i64) -> crate::Result<()> {
    let removed = sqlx::query("DELETE FROM cheats WHERE id = ? AND user_id = ? AND game_id = ?")
        .bind(cheat_id)
        .bind(user.id)
        .bind(game_id)
        .execute(&state.db)
        .await?
        .rows_affected();
    if removed == 0 {
        return Err(Error::not_found("cheat"));
    }
    push_saved(state, user.id, game_id).await;
    Ok(())
}

/// Hands the saved cheats to a running session. The change is already saved, so a session that
/// cannot take them (it ended, its worker is busy) is logged, not the caller's error: the next
/// session starts with them.
async fn push_saved(state: &Play, user_id: i64, game_id: i64) {
    if let Err(e) = push(state, user_id, game_id).await {
        tracing::warn!(game_id, error = %e.message(), "cheats saved, not applied to the session");
    }
}
