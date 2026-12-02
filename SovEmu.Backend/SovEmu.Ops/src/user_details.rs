//! One account as the admin's user page shows it: the account, when it joined, every browser and
//! app signed in as it (`sovemu_identity`'s sign-ins, each of which can be ended), what it has
//! played (the catalog's history), and its saves on disk.

use sovemu_catalog::games::Played;
use sovemu_identity::SignIn;

use crate::Error;
use crate::Ops;
use sovemu_identity::User;

#[derive(Debug)]
pub struct UserDetails {
    pub user: User,
    /// UTC, `YYYY-MM-DD HH:MM:SS`.
    pub joined_at: Option<String>,
    pub sign_ins: Vec<SignIn>,
    pub played: Played,
    /// Its saves on disk: bytes and files.
    pub saves: (u64, u64),
}

pub async fn details(state: &Ops, user_id: i64) -> crate::Result<UserDetails> {
    let user = state.identity.user(user_id).await?.ok_or_else(|| Error::not_found("user"))?;
    let played = sovemu_catalog::games::played(&state.catalog, user_id).await?;
    Ok(UserDetails {
        joined_at: state.identity.joined(user_id).await?,
        sign_ins: state.identity.sign_ins(Some(user_id)).await?,
        played,
        saves: crate::storage::user_saves(state, user_id).await?,
        user,
    })
}
