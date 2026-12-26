//! Handing a page between rpg-engine and the vault, only by an explicit act
//! (rpg-engine's step 13 §3.4): adopting a pulled page binds it to the push
//! route's integration in Vault mode against the revision last pulled, and
//! detaching gives a pushed page to the app for good.

use super::state::{load_state, save_state, PushMapping, RouteState};
use super::{check_push_capabilities, RpgEngineApi, WriteResult};
use crate::AppError;
use serde::Serialize;

/// What adopting or detaching did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RpgBindReport {
    /// `adopt` or `detach`.
    pub action: String,
    pub route: String,
    pub local_path: String,
    pub page: String,
    /// The page's revision after the change; empty for a dry run.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub rev: String,
    pub dry_run: bool,
}

fn bound_state(
    paths: &vulcan_core::VaultPaths,
    route: &str,
    base_url: &str,
    wiki: &str,
) -> Result<RouteState, AppError> {
    let state = load_state(paths, route)?.unwrap_or_else(|| RouteState::new(base_url, wiki));
    if (state.base_url != base_url || state.wiki != wiki)
        && (!state.pages.is_empty() || !state.pushed.is_empty())
    {
        return Err(AppError::operation_with_code(
            "route_state_invalid",
            format!(
                "route `{route}` is bound to wiki `{}` at {}, not wiki `{wiki}` at {base_url}",
                state.wiki, state.base_url
            ),
        ));
    }
    Ok(state)
}

/// Adopts the page a pull route maps to `local_path` (or `page`, when the
/// note moved since it was pulled) into the push route `push_route`: the
/// page becomes Vault leads, bound to the push route's integration, and the
/// pull route stops pulling it. The vault's note is pushed on the push
/// route's next run.
///
/// # Errors
///
/// When the pull route maps no such page, the push route already maps the
/// note, the page changed since it was last pulled (pull first), or
/// rpg-engine refuses.
#[allow(clippy::too_many_arguments)]
pub fn adopt_rpgengine_page(
    paths: &vulcan_core::VaultPaths,
    api: &dyn RpgEngineApi,
    base_url: &str,
    wiki: &str,
    pull_route: &str,
    push_route: &str,
    local_path: &str,
    page: Option<&str>,
    dry_run: bool,
) -> Result<RpgBindReport, AppError> {
    if pull_route == push_route {
        return Err(AppError::operation(
            "adopt takes a page from a pull route into a different push route",
        ));
    }
    let mut pull = bound_state(paths, pull_route, base_url, wiki)?;
    let (id, mapping) = pull
        .pages
        .iter()
        .find(|(id, mapping)| match page {
            Some(page) => id.as_str() == page,
            None => mapping.local_path == local_path,
        })
        .map(|(id, mapping)| (id.clone(), mapping.clone()))
        .ok_or_else(|| {
            AppError::operation(format!(
                "pull route `{pull_route}` maps no page {}",
                page.map_or_else(|| format!("to `{local_path}`"), |page| format!("`{page}`"))
            ))
        })?;
    let mut push = bound_state(paths, push_route, base_url, wiki)?;
    if push.pushed.contains_key(local_path) {
        return Err(AppError::operation(format!(
            "push route `{push_route}` already pushes `{local_path}`"
        )));
    }
    let capabilities = api.capabilities()?;
    check_push_capabilities(&capabilities, wiki)?;
    let mut report = RpgBindReport {
        action: "adopt".to_string(),
        route: push_route.to_string(),
        local_path: local_path.to_string(),
        page: id.clone(),
        rev: String::new(),
        dry_run,
    };
    if dry_run {
        return Ok(report);
    }
    match api.set_mode(wiki, &id, &mapping.rev, "vault")? {
        WriteResult::Written(written) => {
            let entry = &written.page;
            push.pushed.insert(
                local_path.to_string(),
                PushMapping {
                    id: id.clone(),
                    created: true,
                    rev: entry.rev.clone(),
                    hash: entry.hash.clone(),
                    parent: entry.parent.clone(),
                    audience: entry.audience.clone(),
                    readers: if entry.readers == "all" {
                        "all".to_string()
                    } else {
                        "restricted".to_string()
                    },
                    title: entry.title.clone(),
                    page_type: Some(entry.page_type.clone()).filter(|kind| !kind.is_empty()),
                    files: entry.files.iter().map(|file| file.hash.clone()).collect(),
                    // Props are written against the hash the server holds,
                    // with what the pull left out of the note put back.
                    props_hash: entry.props_hash.clone(),
                    note_name: entry.note_name.clone(),
                    entity_id: entry.entity_id.clone(),
                    withheld: mapping.withheld.clone(),
                    // Nothing was sent yet: the note is pushed next run.
                    ..PushMapping::default()
                },
            );
            push.integration = capabilities.token.map(|token| token.integration);
            pull.pages.remove(&id);
            pull.detached.insert(id.clone());
            save_state(paths, push_route, &push)?;
            save_state(paths, pull_route, &pull)?;
            report.rev.clone_from(&written.page.rev);
            Ok(report)
        }
        WriteResult::Stale { .. } => Err(AppError::operation_with_code(
            "remote_changed",
            format!(
                "page `{id}` changed in rpg-engine since route `{pull_route}` last pulled it; run that route, review the note, and adopt again"
            ),
        )),
        WriteResult::Refused(refusal) => Err(AppError::operation_with_code(
            "rpgengine_refused",
            format!(
                "rpg-engine refused to adopt page `{id}` ({} {})",
                refusal.status, refusal.code
            ),
        )),
    }
}

/// Detaches the page push route `route` maps to `local_path`: the page
/// becomes the app's for good, keeps its text, and the note is never pushed
/// again by this route.
///
/// # Errors
///
/// When the route pushes no such note or rpg-engine refuses.
pub fn detach_rpgengine_page(
    paths: &vulcan_core::VaultPaths,
    api: &dyn RpgEngineApi,
    base_url: &str,
    wiki: &str,
    route: &str,
    local_path: &str,
    dry_run: bool,
) -> Result<RpgBindReport, AppError> {
    let mut state = bound_state(paths, route, base_url, wiki)?;
    let mapping = state.pushed.get(local_path).cloned().ok_or_else(|| {
        AppError::operation(format!("push route `{route}` does not push `{local_path}`"))
    })?;
    let capabilities = api.capabilities()?;
    check_push_capabilities(&capabilities, wiki)?;
    let mut report = RpgBindReport {
        action: "detach".to_string(),
        route: route.to_string(),
        local_path: local_path.to_string(),
        page: mapping.id.clone(),
        rev: String::new(),
        dry_run,
    };
    if dry_run {
        return Ok(report);
    }
    if mapping.created {
        let mut rev = mapping.rev.clone();
        let mut answered = None;
        for _ in 0..2 {
            match api.detach(wiki, &mapping.id, &rev)? {
                // Detaching hands the page to the app as it is, so an app
                // edit since does not stand in the way.
                WriteResult::Stale { rev: now, .. } => rev = now,
                other => {
                    answered = Some(other);
                    break;
                }
            }
        }
        match answered {
            Some(WriteResult::Written(written)) => report.rev.clone_from(&written.page.rev),
            Some(WriteResult::Refused(refusal)) if refusal.code == "sync.detached" => {}
            Some(WriteResult::Refused(refusal)) => {
                return Err(AppError::operation_with_code(
                    "rpgengine_refused",
                    format!(
                        "rpg-engine refused to detach page `{}` ({} {})",
                        mapping.id, refusal.status, refusal.code
                    ),
                ))
            }
            Some(WriteResult::Stale { .. }) | None => {
                return Err(AppError::operation_with_code(
                    "remote_changed",
                    format!(
                        "page `{}` kept changing in rpg-engine while it was detached; try again",
                        mapping.id
                    ),
                ))
            }
        }
    }
    state.pushed.remove(local_path);
    state.push_detached.insert(local_path.to_string());
    save_state(paths, route, &state)?;
    Ok(report)
}

#[cfg(test)]
mod tests;
