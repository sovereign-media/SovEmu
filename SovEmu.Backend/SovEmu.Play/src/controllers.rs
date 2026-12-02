//! Button mappings per controller model, shared by every client. The IDs and input names are
//! in docs/CONTROLLERS.md (`sovemu_controllers`); this module only stores mappings.
//!
//! A user's mapping for a model is, in order: their own (saved from any client), else the
//! default from the environment (`SovEmu__Controllers__<n>__Id` / `__NAME` / `__BINDINGS`), else
//! an admin's default (saved from the admin page), else the clients' built-in defaults (no
//! mapping at all). The environment wins over the admin page, which shows those models locked
//! and offers its own defaults as environment lines.

use std::collections::BTreeMap;

use sovemu_controllers::{Binding, ControllerSpec, bindings_line, check, system_key};

use crate::Error;
use crate::Play;
use sovemu_identity::User;

/// Mappings a user may keep, across controller models and systems.
const MAX_MAPPINGS: i64 = 256;

/// Where a mapping comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "graphql", derive(async_graphql::Enum))]
pub enum MappingSource {
    /// The user's own.
    User,
    /// An admin's default, from the admin page.
    Admin,
    /// A default from `SovEmu__Controllers__<n>__…`, which an admin cannot change (locked).
    Environment,
}

/// A mapping for one controller model, on one system or on every system.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "graphql", derive(async_graphql::SimpleObject))]
pub struct ControllerMapping {
    /// `keyboard`, a known model (`xbox`, `dualsense` …) or `pad:<vendor>:<product>`.
    pub controller: String,
    /// The system it is for, or null for every system.
    pub system: Option<String>,
    /// What the controller called itself when the mapping was saved, for lists.
    pub name: String,
    pub bindings: Vec<Binding>,
    pub source: MappingSource,
}

#[derive(sqlx::FromRow)]
struct Row {
    controller: String,
    system: String,
    name: String,
    bindings: String,
}

/// A system id as the API gives it (null for every system) and as the tables keep it ('').
fn scope(system: &str) -> Option<String> {
    (!system.is_empty()).then(|| system.to_owned())
}

impl Row {
    fn into_mapping(self, source: MappingSource) -> ControllerMapping {
        // Only this module writes the column, so it parses; an empty list is the safe fallback.
        let bindings = serde_json::from_str(&self.bindings).unwrap_or_default();
        ControllerMapping {
            controller: self.controller,
            system: scope(&self.system),
            name: self.name,
            bindings,
            source,
        }
    }
}

/// A default from the environment, as a mapping.
fn env_mapping(spec: &ControllerSpec) -> ControllerMapping {
    ControllerMapping {
        controller: spec.controller.clone(),
        system: scope(&spec.system),
        name: spec.name.clone(),
        bindings: spec.bindings.clone(),
        source: MappingSource::Environment,
    }
}

type Key = (String, String);

/// Every default, for every system and for single systems: the environment's, then an admin's
/// where the environment leaves a controller and system alone.
pub async fn defaults(state: &Play) -> crate::Result<Vec<ControllerMapping>> {
    let mut out: BTreeMap<Key, ControllerMapping> = admin_defaults(state)
        .await?
        .into_iter()
        .map(|m| ((m.controller.clone(), m.system.clone().unwrap_or_default()), m))
        .collect();
    for spec in &state.config.controllers {
        out.insert((spec.controller.clone(), spec.system.clone()), env_mapping(spec));
    }
    Ok(out.into_values().collect())
}

async fn admin_defaults(state: &Play) -> crate::Result<Vec<ControllerMapping>> {
    let rows = sqlx::query_as::<_, Row>(
        "SELECT controller, system, name, bindings FROM controller_defaults
         ORDER BY controller, system",
    )
    .fetch_all(&state.db)
    .await?;
    Ok(rows.into_iter().map(|r| r.into_mapping(MappingSource::Admin)).collect())
}

/// The mapping in force for each controller model a user has one for, on `system` (or, with
/// none, on every system). For each model, the first of: their own for the system, their own
/// for every system, the default for the system, the default for every system. A model missing
/// here uses the clients' built-in defaults.
pub async fn list(
    state: &Play,
    user: &User,
    system: Option<&str>,
) -> crate::Result<Vec<ControllerMapping>> {
    let system = system_key(system).map_err(Error::bad_request)?;
    let rows = sqlx::query_as::<_, Row>(
        "SELECT controller, system, name, bindings FROM controller_mappings WHERE user_id = ?",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    let own: Vec<ControllerMapping> =
        rows.into_iter().map(|r| r.into_mapping(MappingSource::User)).collect();
    let defaults = defaults(state).await?;
    // Most specific last, so it is the one kept.
    let mut out: BTreeMap<String, ControllerMapping> = BTreeMap::new();
    let mut layers: Vec<(&[ControllerMapping], &str)> = vec![(&defaults, "")];
    if !system.is_empty() {
        layers.push((&defaults, &system));
    }
    layers.push((&own, ""));
    if !system.is_empty() {
        layers.push((&own, &system));
    }
    for (mappings, scope) in layers {
        for m in mappings.iter().filter(|m| m.system.as_deref().unwrap_or("") == scope) {
            out.insert(m.controller.clone(), m.clone());
        }
    }
    Ok(out.into_values().collect())
}

/// The admin's defaults as environment lines, numbered after the ones already there, to make
/// them part of the configuration.
pub async fn environment_lines(state: &Play) -> crate::Result<Vec<String>> {
    let configured = &state.config.controllers;
    let mut lines = Vec::new();
    let mut n = configured.len();
    for m in admin_defaults(state).await? {
        let system = m.system.clone().unwrap_or_default();
        if configured.iter().any(|c| c.controller == m.controller && c.system == system) {
            continue;
        }
        lines.push(format!("SovEmu__Controllers__{n}__Id={}", m.controller));
        if !system.is_empty() {
            lines.push(format!("SovEmu__Controllers__{n}__System={system}"));
        }
        if !m.name.is_empty() {
            lines.push(format!("SovEmu__Controllers__{n}__Name={}", m.name));
        }
        lines.push(format!("SovEmu__Controllers__{n}__Bindings={}", bindings_line(&m.bindings)));
        n += 1;
    }
    Ok(lines)
}

/// Saves (replaces) the default for a controller model on a system (or every system), for
/// every user without their own.
pub async fn save_default(
    state: &Play,
    controller: &str,
    system: Option<&str>,
    name: &str,
    bindings: Vec<Binding>,
) -> crate::Result<ControllerMapping> {
    let name = name.trim();
    check(controller, name, &bindings).map_err(Error::bad_request)?;
    let system = system_key(system).map_err(Error::bad_request)?;
    if state.config.controllers.iter().any(|c| c.controller == controller && c.system == system) {
        return Err(Error::conflict(format!(
            "{controller}'s default is set in the environment (SovEmu__Controllers)"
        )));
    }
    let json = serde_json::to_string(&bindings).map_err(Error::internal)?;
    sqlx::query(
        "INSERT INTO controller_defaults (controller, system, name, bindings) VALUES (?, ?, ?, ?)
         ON CONFLICT(controller, system) DO UPDATE SET name = excluded.name,
           bindings = excluded.bindings, updated_at = datetime('now')",
    )
    .bind(controller)
    .bind(&system)
    .bind(name)
    .bind(&json)
    .execute(&state.db)
    .await?;
    Ok(ControllerMapping {
        controller: controller.to_owned(),
        system: scope(&system),
        name: name.to_owned(),
        bindings,
        source: MappingSource::Admin,
    })
}

/// Forgets an admin's default for a controller model on a system (or every system). Returns
/// whether there was one.
pub async fn reset_default(
    state: &Play,
    controller: &str,
    system: Option<&str>,
) -> crate::Result<bool> {
    let system = system_key(system).map_err(Error::bad_request)?;
    let removed =
        sqlx::query("DELETE FROM controller_defaults WHERE controller = ? AND system = ?")
            .bind(controller)
            .bind(&system)
            .execute(&state.db)
            .await?
            .rows_affected();
    Ok(removed > 0)
}

/// Saves (replaces) the user's mapping for a controller model on a system (or every system).
pub async fn save(
    state: &Play,
    user: &User,
    controller: &str,
    system: Option<&str>,
    name: &str,
    bindings: Vec<Binding>,
) -> crate::Result<ControllerMapping> {
    let name = name.trim();
    check(controller, name, &bindings).map_err(Error::bad_request)?;
    let system = system_key(system).map_err(Error::bad_request)?;
    let json = serde_json::to_string(&bindings).map_err(Error::internal)?;
    let mut tx = sovemu_db::write_tx(&state.db).await?;
    let (count, exists): (i64, bool) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(MAX(controller = ? AND system = ?), 0)
         FROM controller_mappings WHERE user_id = ?",
    )
    .bind(controller)
    .bind(&system)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    if !exists && count >= MAX_MAPPINGS {
        return Err(Error::bad_request("too many controller mappings: reset one first"));
    }
    sqlx::query(
        "INSERT INTO controller_mappings (user_id, controller, system, name, bindings)
         VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(user_id, controller, system) DO UPDATE SET name = excluded.name,
           bindings = excluded.bindings, updated_at = datetime('now')",
    )
    .bind(user.id)
    .bind(controller)
    .bind(&system)
    .bind(name)
    .bind(&json)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ControllerMapping {
        controller: controller.to_owned(),
        system: scope(&system),
        name: name.to_owned(),
        bindings,
        source: MappingSource::User,
    })
}

/// Forgets the user's mapping for a controller model on a system (or every system), so the
/// next layer applies (docs/CONTROLLERS.md). Returns whether there was one.
pub async fn reset(
    state: &Play,
    user: &User,
    controller: &str,
    system: Option<&str>,
) -> crate::Result<bool> {
    let system = system_key(system).map_err(Error::bad_request)?;
    let removed = sqlx::query(
        "DELETE FROM controller_mappings WHERE user_id = ? AND controller = ? AND system = ?",
    )
    .bind(user.id)
    .bind(controller)
    .bind(&system)
    .execute(&state.db)
    .await?
    .rows_affected();
    Ok(removed > 0)
}
