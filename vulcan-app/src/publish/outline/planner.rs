use super::{deterministic_remote_uuid, OutlineApi, OutlineDocumentMapping, OutlinePublishState};
use crate::export::outline::{
    planned_document_references_attachment, OutlinePublicationPlan, OutlineRemoteRenderIndex,
};
use crate::integrations::contract::{PlanAction, PlanVerb};
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OutlineConflictPolicy {
    overwrite_all: bool,
    overwrite_paths: BTreeSet<String>,
    retained_paths: BTreeSet<String>,
}

impl OutlineConflictPolicy {
    #[must_use]
    pub fn abort() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn overwrite_all() -> Self {
        Self {
            overwrite_all: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn overwrite_paths(paths: impl IntoIterator<Item = String>) -> Self {
        Self {
            overwrite_all: false,
            overwrite_paths: paths.into_iter().collect(),
            retained_paths: BTreeSet::new(),
        }
    }

    /// Leave the remote documents of these source notes alone although they
    /// are not in the publication, such as notes a publication gate skipped:
    /// they are neither updated nor archived.
    #[must_use]
    pub fn retaining_paths(mut self, paths: impl IntoIterator<Item = String>) -> Self {
        self.retained_paths.extend(paths);
        self
    }

    fn retains(&self, source_path: &str) -> bool {
        self.retained_paths.contains(source_path)
    }

    fn overwrites(&self, source_path: &str) -> bool {
        self.overwrite_all || self.overwrite_paths.contains(source_path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlineConflictKind {
    MissingRemoteDocument,
    RemoteDocumentDrift,
    RemovedRemoteDocumentMissing,
    RemovedRemoteDocumentDrift,
    /// A new document would be created next to an unmanaged remote document
    /// with the same title under the same parent: most likely the same
    /// document, published from a device without this profile's state.
    UnmanagedRemoteDuplicate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlineConflictDetail {
    pub kind: OutlineConflictKind,
    pub local: OutlineConflictSide,
    pub remote: OutlineConflictSide,
    pub base_content_hash: String,
    pub local_content_hash: Option<String>,
    pub remote_content_hash: Option<String>,
    pub base_title: String,
    pub local_title: Option<String>,
    pub remote_title: Option<String>,
    pub base_parent_remote_id: Option<String>,
    pub local_parent_remote_id: Option<String>,
    pub remote_parent_remote_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlineConflictSideState {
    Unchanged,
    Changed,
    Missing,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlineConflictField {
    Content,
    Title,
    Parent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlineConflictSide {
    pub state: OutlineConflictSideState,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed_fields: Vec<OutlineConflictField>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlinePublishActionKind {
    Create,
    Update,
    Move,
    UpdateAndMove,
    UploadAttachment,
    Archive,
    AdoptRemoteResult,
    Conflict,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePublishAction {
    pub kind: OutlinePublishActionKind,
    pub source_identity: Option<String>,
    pub source_path: Option<String>,
    pub remote_document_id: Option<String>,
    pub parent_source_path: Option<String>,
    pub desired_parent_remote_id: Option<String>,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<OutlineConflictDetail>,
    /// The title the document gets (its `title` property or filename).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The remote document's current title, when it differs from `title`:
    /// applying the action renames it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_title: Option<String>,
    /// For a create, the ID Vulcan asks Outline to use, which keeps a
    /// retried create idempotent. Outline may assign another; the created
    /// document's real ID is recorded after the readback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_remote_document_id: Option<String>,
}

impl PlanAction for OutlinePublishAction {
    fn verb(&self) -> PlanVerb {
        match self.kind {
            OutlinePublishActionKind::Create | OutlinePublishActionKind::UploadAttachment => {
                PlanVerb::Create
            }
            OutlinePublishActionKind::Update | OutlinePublishActionKind::UpdateAndMove => {
                PlanVerb::Update
            }
            OutlinePublishActionKind::Move => PlanVerb::Move,
            OutlinePublishActionKind::Archive => PlanVerb::Archive,
            OutlinePublishActionKind::AdoptRemoteResult => PlanVerb::Adopt,
            OutlinePublishActionKind::Conflict => PlanVerb::Conflict,
            OutlinePublishActionKind::Unchanged => PlanVerb::Unchanged,
        }
    }

    fn local_path(&self) -> Option<&str> {
        self.source_path.as_deref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePublishPlan {
    pub profile: String,
    pub collection_id: String,
    pub dry_run: bool,
    pub unmanaged_remote_documents: usize,
    pub overwritten_conflicts: usize,
    pub actions: Vec<OutlinePublishAction>,
}

impl OutlinePublishPlan {
    #[must_use]
    pub fn has_conflicts(&self) -> bool {
        self.actions
            .iter()
            .any(|action| action.kind == OutlinePublishActionKind::Conflict)
    }
}

#[allow(clippy::too_many_lines)]
pub fn plan_outline_reconciliation(
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    publication: &OutlinePublicationPlan,
    state: &OutlinePublishState,
    overwrite_conflicts: bool,
) -> Result<OutlinePublishPlan, AppError> {
    let conflict_policy = if overwrite_conflicts {
        OutlineConflictPolicy::overwrite_all()
    } else {
        OutlineConflictPolicy::abort()
    };
    plan_outline_reconciliation_with_policy(
        api,
        profile,
        collection_id,
        publication,
        state,
        &conflict_policy,
    )
}

/// The refusal for a publication with blocking diagnostics, listing them
/// (up to a bound) so the cause shows without a separate ZIP dry run.
fn blocking_diagnostics_message(publication: &OutlinePublicationPlan) -> String {
    const SHOWN: usize = 25;
    let blocking = publication
        .diagnostics
        .iter()
        .filter(|diagnostic| !diagnostic.is_warning())
        .collect::<Vec<_>>();
    let mut message = format!(
        "cannot publish an Outline hierarchy with {} blocking export diagnostic(s):",
        blocking.len()
    );
    for diagnostic in blocking.iter().take(SHOWN) {
        let kind = serde_json::to_value(&diagnostic.kind)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        message.push_str("\n  ");
        message.push_str(&kind);
        if let Some(source) = &diagnostic.source_path {
            message.push(' ');
            message.push_str(source);
        }
        if let Some(target) = &diagnostic.target {
            message.push_str(" -> ");
            message.push_str(target);
        }
        message.push_str(": ");
        message.push_str(&diagnostic.message);
    }
    if blocking.len() > SHOWN {
        message.push_str("\n  ... and ");
        message.push_str(&(blocking.len() - SHOWN).to_string());
        message.push_str(" more");
    }
    if blocking.iter().any(|diagnostic| {
        matches!(
            diagnostic.kind,
            crate::export::outline::OutlineDiagnosticKind::Collision
                | crate::export::outline::OutlineDiagnosticKind::DuplicateFolderNote
        )
    }) {
        message.push_str(
            "\nFolder-note conventions come only from the shared `.vulcan/config.toml`; a `[folder_notes]` table in `config.local.toml` or the device configuration is ignored. `vulcan export outline-zip --dry-run` shows the full plan.",
        );
    }
    message
}

#[allow(clippy::too_many_lines)]
pub fn plan_outline_reconciliation_with_policy(
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    publication: &OutlinePublicationPlan,
    state: &OutlinePublishState,
    conflict_policy: &OutlineConflictPolicy,
) -> Result<OutlinePublishPlan, AppError> {
    state.validate(profile, collection_id)?;
    if !publication.is_valid() {
        return Err(AppError::operation(blocking_diagnostics_message(
            publication,
        )));
    }
    let listed = api.list_collection_documents(collection_id)?;
    let listed_by_id = listed
        .iter()
        .map(|document| (document.id.as_str(), document))
        .collect::<BTreeMap<_, _>>();
    let managed_ids = state
        .documents
        .values()
        .map(|mapping| mapping.remote_document_id.as_str())
        .collect::<BTreeSet<_>>();
    let unmanaged_remote_documents = listed
        .iter()
        .filter(|document| !managed_ids.contains(document.id.as_str()))
        .count();

    let document_matches = match_local_documents(publication, state);
    let mut recovered_remote_ids = BTreeMap::new();
    for document in &publication.documents {
        let Some(source_identity) = document_matches.get(&document.source_path).copied() else {
            continue;
        };
        let mapping = &state.documents[source_identity];
        if listed_by_id.contains_key(mapping.remote_document_id.as_str()) {
            continue;
        }
        let Some(remote) = api.document_info_optional(&mapping.remote_document_id)? else {
            continue;
        };
        if remote_is_outside_active_collection(&remote, collection_id) {
            recovered_remote_ids.insert(
                document.source_path.clone(),
                deterministic_remote_uuid(
                    profile,
                    collection_id,
                    &format!(
                        "{}\0recover\0{}",
                        document.source_document_id, mapping.remote_document_id
                    ),
                ),
            );
        } else {
            return Err(AppError::operation(format!(
                "Outline profile `{profile}` cannot reconcile `{}`: document `{}` is active in target collection `{collection_id}` but was omitted from its collection listing; retry after Outline returns a consistent snapshot",
                document.source_path, mapping.remote_document_id
            )));
        }
    }
    let recovered_paths = recovered_remote_ids
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let remote_urls = state
        .documents
        .values()
        .filter(|mapping| !recovered_paths.contains(mapping.source_path.as_str()))
        .flat_map(|mapping| &mapping.attachments)
        .map(|(path, attachment)| (path.clone(), attachment.remote_url.clone()))
        .collect::<BTreeMap<_, _>>();
    let remote_document_ids = publication
        .documents
        .iter()
        .map(|document| {
            let remote_id = document_matches
                .get(&document.source_path)
                .and_then(|identity| state.documents.get(*identity))
                .map_or_else(
                    || {
                        deterministic_remote_uuid(
                            profile,
                            collection_id,
                            &document.source_document_id,
                        )
                    },
                    |mapping| {
                        recovered_remote_ids
                            .get(&document.source_path)
                            .cloned()
                            .unwrap_or_else(|| mapping.remote_document_id.clone())
                    },
                );
            (document.source_path.clone(), remote_id)
        })
        .collect::<BTreeMap<_, _>>();
    let render_index = OutlineRemoteRenderIndex::new(
        &publication.documents,
        &remote_document_ids,
        &publication.attachments,
        &remote_urls,
    );
    let mut matched_identities = BTreeSet::new();
    let mut actions = Vec::new();
    let mut overwritten_conflicts = 0;
    for document in &publication.documents {
        let mapped_identity = document_matches.get(&document.source_path).copied();
        let desired_parent_remote_id = document
            .parent_source_path
            .as_deref()
            .and_then(|parent| remote_document_ids.get(parent))
            .cloned();
        let Some(source_identity) = mapped_identity else {
            actions.push(OutlinePublishAction {
                title: None,
                requested_remote_document_id: None,
                remote_title: None,
                kind: OutlinePublishActionKind::Create,
                source_identity: None,
                source_path: Some(document.source_path.clone()),
                remote_document_id: remote_document_ids.get(&document.source_path).cloned(),
                parent_source_path: document.parent_source_path.clone(),
                desired_parent_remote_id,
                reason: "local document has no durable Outline mapping".to_string(),
                conflict: None,
            });
            continue;
        };
        matched_identities.insert(source_identity.to_string());
        let mapping = &state.documents[source_identity];
        let desired_content = render_index.render(document);
        let desired_hash = content_hash(&desired_content);
        if !listed_by_id.contains_key(mapping.remote_document_id.as_str()) {
            if let Some(recovered_remote_id) = recovered_remote_ids.get(&document.source_path) {
                actions.push(OutlinePublishAction {
title: None,
requested_remote_document_id: None,
remote_title: None,
                    kind: OutlinePublishActionKind::Create,
                    source_identity: Some(source_identity.to_string()),
                    source_path: Some(document.source_path.clone()),
                    remote_document_id: Some(recovered_remote_id.clone()),
                    parent_source_path: document.parent_source_path.clone(),
                    desired_parent_remote_id,
                    reason: "recover a mapping whose remote UUID belongs to another collection or a deleted document"
                        .to_string(),
                    conflict: None,
                });
                continue;
            }
            if mapping.pending_create || conflict_policy.overwrites(&document.source_path) {
                overwritten_conflicts += usize::from(!mapping.pending_create);
                actions.push(OutlinePublishAction {
                    title: None,
                    requested_remote_document_id: None,
                    remote_title: None,
                    kind: OutlinePublishActionKind::Create,
                    source_identity: Some(source_identity.to_string()),
                    source_path: Some(document.source_path.clone()),
                    remote_document_id: Some(mapping.remote_document_id.clone()),
                    parent_source_path: document.parent_source_path.clone(),
                    desired_parent_remote_id,
                    reason: if mapping.pending_create {
                        "resume a provisionally mapped document create"
                    } else {
                        "recreate a managed remote document missing from the collection"
                    }
                    .to_string(),
                    conflict: None,
                });
            } else {
                actions.push(conflict_action(
                    source_identity,
                    mapping,
                    &document.source_path,
                    document.parent_source_path.clone(),
                    desired_parent_remote_id.clone(),
                    "managed remote document is missing from the collection",
                    OutlineConflictDetail {
                        kind: OutlineConflictKind::MissingRemoteDocument,
                        local: changed_conflict_side([
                            (
                                desired_hash != mapping.last_published_content_hash,
                                OutlineConflictField::Content,
                            ),
                            (
                                document.title != mapping.last_published_title,
                                OutlineConflictField::Title,
                            ),
                            (
                                desired_parent_remote_id != mapping.remote_parent_id,
                                OutlineConflictField::Parent,
                            ),
                        ]),
                        remote: conflict_side(OutlineConflictSideState::Missing),
                        base_content_hash: mapping.last_published_content_hash.clone(),
                        local_content_hash: Some(desired_hash),
                        remote_content_hash: None,
                        base_title: mapping.last_published_title.clone(),
                        local_title: Some(document.title.clone()),
                        remote_title: None,
                        base_parent_remote_id: mapping.remote_parent_id.clone(),
                        local_parent_remote_id: desired_parent_remote_id.clone(),
                        remote_parent_remote_id: None,
                    },
                ));
            }
            continue;
        }
        let remote = listed_by_id[mapping.remote_document_id.as_str()];
        let remote_hash = content_hash(&remote.text);
        let remote_baseline = remote_baseline(mapping);
        // Field by field, a remote change conflicts only when it differs
        // from what is being published: a change that already matches the
        // local intent (such as our own move whose reply was lost) is not
        // drift to protect.
        let content_conflicts =
            remote_hash != remote_baseline.content_hash && remote_hash != desired_hash;
        let title_conflicts =
            remote.title != remote_baseline.title && remote.title != document.title;
        let parent_conflicts = remote.parent_document_id.as_deref()
            != remote_baseline.parent_document_id
            && remote.parent_document_id != desired_parent_remote_id;
        if content_conflicts || title_conflicts || parent_conflicts {
            if conflict_policy.overwrites(&document.source_path) {
                overwritten_conflicts += 1;
                let content_differs = remote_hash != desired_hash || remote.title != document.title;
                let parent_differs = remote.parent_document_id != desired_parent_remote_id;
                let kind = match (content_differs, parent_differs) {
                    (true, true) => OutlinePublishActionKind::UpdateAndMove,
                    (true, false) => OutlinePublishActionKind::Update,
                    (false, true) => OutlinePublishActionKind::Move,
                    (false, false) => OutlinePublishActionKind::AdoptRemoteResult,
                };
                actions.push(OutlinePublishAction {
                    title: None,
                    requested_remote_document_id: None,
                    remote_title: None,
                    kind,
                    source_identity: Some(source_identity.to_string()),
                    source_path: Some(document.source_path.clone()),
                    remote_document_id: Some(mapping.remote_document_id.clone()),
                    parent_source_path: document.parent_source_path.clone(),
                    desired_parent_remote_id,
                    reason: "overwrite remote drift with the canonical local document".to_string(),
                    conflict: None,
                });
            } else {
                actions.push(conflict_action(
                    source_identity,
                    mapping,
                    &document.source_path,
                    document.parent_source_path.clone(),
                    desired_parent_remote_id.clone(),
                    "remote content, title, or parent changed since the last successful publication",
                    OutlineConflictDetail {
                        kind: OutlineConflictKind::RemoteDocumentDrift,
                        local: changed_conflict_side([
                            (
                                desired_hash != mapping.last_published_content_hash,
                                OutlineConflictField::Content,
                            ),
                            (
                                document.title != mapping.last_published_title,
                                OutlineConflictField::Title,
                            ),
                            (
                                desired_parent_remote_id != mapping.remote_parent_id,
                                OutlineConflictField::Parent,
                            ),
                        ]),
                        remote: changed_conflict_side([
                            (
                                remote_hash != remote_baseline.content_hash,
                                OutlineConflictField::Content,
                            ),
                            (
                                remote.title != remote_baseline.title,
                                OutlineConflictField::Title,
                            ),
                            (
                                remote.parent_document_id.as_deref()
                                    != remote_baseline.parent_document_id,
                                OutlineConflictField::Parent,
                            ),
                        ]),
                        base_content_hash: mapping.last_published_content_hash.clone(),
                        local_content_hash: Some(desired_hash.clone()),
                        remote_content_hash: Some(remote_hash.clone()),
                        base_title: mapping.last_published_title.clone(),
                        local_title: Some(document.title.clone()),
                        remote_title: Some(remote.title.clone()),
                        base_parent_remote_id: mapping.remote_parent_id.clone(),
                        local_parent_remote_id: desired_parent_remote_id.clone(),
                        remote_parent_remote_id: remote.parent_document_id.clone(),
                    },
                ));
            }
            continue;
        }
        let remote_drift = remote_hash != remote_baseline.content_hash
            || remote.title != remote_baseline.title
            || remote.parent_document_id.as_deref() != remote_baseline.parent_document_id;
        // Once the remote moved toward the desired result, only what still
        // differs from it is left to do.
        let (local_content_changed, local_parent_changed) = if remote_drift {
            (
                remote_hash != desired_hash || remote.title != document.title,
                remote.parent_document_id != desired_parent_remote_id,
            )
        } else {
            (
                desired_hash != mapping.last_published_content_hash
                    || document.title != mapping.last_published_title,
                desired_parent_remote_id != mapping.remote_parent_id,
            )
        };
        let (kind, reason) = if remote_drift && !local_content_changed && !local_parent_changed {
            (
                OutlinePublishActionKind::AdoptRemoteResult,
                "remote already contains the desired result from an interrupted publication",
            )
        } else if local_content_changed && local_parent_changed {
            (
                OutlinePublishActionKind::UpdateAndMove,
                "local title or content and parent changed",
            )
        } else if local_content_changed {
            (
                OutlinePublishActionKind::Update,
                "local title or content changed",
            )
        } else if local_parent_changed {
            (OutlinePublishActionKind::Move, "local parent changed")
        } else {
            (
                OutlinePublishActionKind::Unchanged,
                "remote document matches the last publication",
            )
        };
        actions.push(OutlinePublishAction {
            title: None,
            requested_remote_document_id: None,
            remote_title: None,
            kind,
            source_identity: Some(source_identity.to_string()),
            source_path: Some(document.source_path.clone()),
            remote_document_id: Some(mapping.remote_document_id.clone()),
            parent_source_path: document.parent_source_path.clone(),
            desired_parent_remote_id,
            reason: reason.to_string(),
            conflict: None,
        });
    }

    let mapped_attachments = state
        .documents
        .values()
        .filter(|mapping| !recovered_paths.contains(mapping.source_path.as_str()))
        .flat_map(|mapping| &mapping.attachments)
        .collect::<BTreeMap<_, _>>();
    for attachment in &publication.attachments {
        let unchanged = mapped_attachments
            .get(&attachment.source_path)
            .is_some_and(|mapping| mapping.content_hash == attachment.content_hash);
        if unchanged {
            continue;
        }
        let owner = publication
            .documents
            .iter()
            .find(|document| planned_document_references_attachment(document, attachment));
        actions.push(OutlinePublishAction {
            title: None,
            requested_remote_document_id: None,
            remote_title: None,
            kind: OutlinePublishActionKind::UploadAttachment,
            source_identity: None,
            source_path: Some(attachment.source_path.clone()),
            remote_document_id: owner
                .and_then(|document| document_matches.get(&document.source_path))
                .and_then(|identity| state.documents.get(*identity))
                .map(|mapping| mapping.remote_document_id.clone()),
            parent_source_path: owner.map(|document| document.source_path.clone()),
            desired_parent_remote_id: None,
            reason: if mapped_attachments.contains_key(&attachment.source_path) {
                "local attachment content changed"
            } else {
                "referenced attachment has not been uploaded"
            }
            .to_string(),
            conflict: None,
        });
    }

    for (source_identity, mapping) in &state.documents {
        if matched_identities.contains(source_identity) {
            continue;
        }
        if !mapping.pending_archive && conflict_policy.retains(&mapping.source_path) {
            continue;
        }
        if mapping.pending_archive {
            actions.push(OutlinePublishAction {
                title: None,
                requested_remote_document_id: None,
                remote_title: None,
                kind: OutlinePublishActionKind::Archive,
                source_identity: Some(source_identity.clone()),
                source_path: Some(mapping.source_path.clone()),
                remote_document_id: Some(mapping.remote_document_id.clone()),
                parent_source_path: None,
                desired_parent_remote_id: None,
                reason: "resume an interrupted managed-document archive".to_string(),
                conflict: None,
            });
            continue;
        }
        if !listed_by_id.contains_key(mapping.remote_document_id.as_str()) {
            if conflict_policy.overwrites(&mapping.source_path) {
                overwritten_conflicts += 1;
                actions.push(OutlinePublishAction {
                    title: None,
                    requested_remote_document_id: None,
                    remote_title: None,
                    kind: OutlinePublishActionKind::AdoptRemoteResult,
                    source_identity: Some(source_identity.clone()),
                    source_path: Some(mapping.source_path.clone()),
                    remote_document_id: Some(mapping.remote_document_id.clone()),
                    parent_source_path: None,
                    desired_parent_remote_id: None,
                    reason:
                        "adopt the disappearance of a remotely missing, locally removed document"
                            .to_string(),
                    conflict: None,
                });
            } else {
                actions.push(conflict_action(
                    source_identity,
                    mapping,
                    &mapping.source_path,
                    None,
                    None,
                    "locally removed mapping points to a missing remote document",
                    OutlineConflictDetail {
                        kind: OutlineConflictKind::RemovedRemoteDocumentMissing,
                        local: conflict_side(OutlineConflictSideState::Removed),
                        remote: conflict_side(OutlineConflictSideState::Missing),
                        base_content_hash: mapping.last_published_content_hash.clone(),
                        local_content_hash: None,
                        remote_content_hash: None,
                        base_title: mapping.last_published_title.clone(),
                        local_title: None,
                        remote_title: None,
                        base_parent_remote_id: mapping.remote_parent_id.clone(),
                        local_parent_remote_id: None,
                        remote_parent_remote_id: None,
                    },
                ));
            }
            continue;
        }
        let remote = listed_by_id[mapping.remote_document_id.as_str()];
        let remote_baseline = remote_baseline(mapping);
        if remote.archived_at.is_some() {
            actions.push(OutlinePublishAction {
                title: None,
                requested_remote_document_id: None,
                remote_title: None,
                kind: OutlinePublishActionKind::AdoptRemoteResult,
                source_identity: Some(source_identity.clone()),
                source_path: Some(mapping.source_path.clone()),
                remote_document_id: Some(mapping.remote_document_id.clone()),
                parent_source_path: None,
                desired_parent_remote_id: None,
                reason: "remote document was already archived".to_string(),
                conflict: None,
            });
        } else if content_hash(&remote.text) != remote_baseline.content_hash
            || remote.title != remote_baseline.title
            || remote.parent_document_id.as_deref() != remote_baseline.parent_document_id
        {
            if conflict_policy.overwrites(&mapping.source_path) {
                overwritten_conflicts += 1;
                actions.push(OutlinePublishAction {
                    title: None,
                    requested_remote_document_id: None,
                    remote_title: None,
                    kind: OutlinePublishActionKind::Archive,
                    source_identity: Some(source_identity.clone()),
                    source_path: Some(mapping.source_path.clone()),
                    remote_document_id: Some(mapping.remote_document_id.clone()),
                    parent_source_path: None,
                    desired_parent_remote_id: None,
                    reason:
                        "archive the remotely changed document removed from the local selection"
                            .to_string(),
                    conflict: None,
                });
            } else {
                let remote_hash = content_hash(&remote.text);
                actions.push(conflict_action(
                    source_identity,
                    mapping,
                    &mapping.source_path,
                    None,
                    None,
                    "remote document changed after its local source was removed",
                    OutlineConflictDetail {
                        kind: OutlineConflictKind::RemovedRemoteDocumentDrift,
                        local: conflict_side(OutlineConflictSideState::Removed),
                        remote: changed_conflict_side([
                            (
                                remote_hash != remote_baseline.content_hash,
                                OutlineConflictField::Content,
                            ),
                            (
                                remote.title != remote_baseline.title,
                                OutlineConflictField::Title,
                            ),
                            (
                                remote.parent_document_id.as_deref()
                                    != remote_baseline.parent_document_id,
                                OutlineConflictField::Parent,
                            ),
                        ]),
                        base_content_hash: mapping.last_published_content_hash.clone(),
                        local_content_hash: None,
                        remote_content_hash: Some(remote_hash),
                        base_title: mapping.last_published_title.clone(),
                        local_title: None,
                        remote_title: Some(remote.title.clone()),
                        base_parent_remote_id: mapping.remote_parent_id.clone(),
                        local_parent_remote_id: None,
                        remote_parent_remote_id: remote.parent_document_id.clone(),
                    },
                ));
            }
        } else {
            actions.push(OutlinePublishAction {
                title: None,
                requested_remote_document_id: None,
                remote_title: None,
                kind: OutlinePublishActionKind::Archive,
                source_identity: Some(source_identity.clone()),
                source_path: Some(mapping.source_path.clone()),
                remote_document_id: Some(mapping.remote_document_id.clone()),
                parent_source_path: None,
                desired_parent_remote_id: None,
                reason: "previously managed local source is no longer selected".to_string(),
                conflict: None,
            });
        }
    }

    let titles = publication
        .documents
        .iter()
        .map(|document| (document.source_path.as_str(), document.title.as_str()))
        .collect::<BTreeMap<_, _>>();
    overwritten_conflicts += guard_unmanaged_duplicates(
        &mut actions,
        &titles,
        &listed,
        &managed_ids,
        conflict_policy,
    );
    // A create's ID is only requested until Outline answers, and so is the
    // parent ID of a document placed under one; report neither as known.
    let created_paths = actions
        .iter()
        .filter(|action| action.kind == OutlinePublishActionKind::Create)
        .filter_map(|action| action.source_path.clone())
        .collect::<BTreeSet<_>>();
    for action in &mut actions {
        if action.kind == OutlinePublishActionKind::Create {
            action.requested_remote_document_id = action.remote_document_id.take();
        }
        if action
            .parent_source_path
            .as_ref()
            .is_some_and(|parent| created_paths.contains(parent))
        {
            action.desired_parent_remote_id = None;
        }
    }
    for action in &mut actions {
        let Some(title) = action
            .source_path
            .as_deref()
            .and_then(|path| titles.get(path))
        else {
            continue;
        };
        action.title = Some((*title).to_string());
        action.remote_title = action
            .remote_document_id
            .as_deref()
            .and_then(|id| listed_by_id.get(id))
            .map(|remote| remote.title.clone())
            .filter(|remote_title| remote_title != title);
    }

    Ok(OutlinePublishPlan {
        profile: profile.to_string(),
        collection_id: collection_id.to_string(),
        dry_run: true,
        unmanaged_remote_documents,
        overwritten_conflicts,
        actions,
    })
}

/// Takes over unmanaged remote documents for selected notes that have no
/// mapping: the one active, unmanaged document with the note's title under the
/// place the note would be created, its children matched under it in turn. The
/// remote document's current state becomes the baseline, so the next plan
/// updates it where the vault differs. A note with two or more candidates is
/// left alone and stays a duplicate conflict. Returns `(path, remote ID)` for
/// each adoption.
pub(crate) fn adopt_unmanaged_documents(
    publication: &OutlinePublicationPlan,
    state: &mut OutlinePublishState,
    listed: &[super::OutlineRemoteDocument],
) -> Vec<(String, String)> {
    let managed_ids = state
        .documents
        .values()
        .map(|mapping| mapping.remote_document_id.clone())
        .collect::<BTreeSet<_>>();
    let mut candidates =
        BTreeMap::<(&str, Option<&str>), Vec<&super::OutlineRemoteDocument>>::new();
    for document in listed {
        if managed_ids.contains(&document.id)
            || document.archived_at.is_some()
            || document.deleted_at.is_some()
        {
            continue;
        }
        candidates
            .entry((
                document.title.as_str(),
                document.parent_document_id.as_deref(),
            ))
            .or_default()
            .push(document);
    }
    let mapped = match_local_documents(publication, state)
        .into_iter()
        .map(|(path, identity)| (path, state.documents[identity].remote_document_id.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut adopted = BTreeMap::<String, &super::OutlineRemoteDocument>::new();
    let mut taken = BTreeSet::<&str>::new();
    loop {
        let before = adopted.len();
        for document in &publication.documents {
            let path = document.source_path.as_str();
            if mapped.contains_key(path) || adopted.contains_key(path) {
                continue;
            }
            let parent = match document.parent_source_path.as_deref() {
                None => None,
                Some(parent) => match adopted.get(parent) {
                    Some(remote) => Some(remote.id.as_str()),
                    None => match mapped.get(parent) {
                        Some(remote_id) => Some(remote_id.as_str()),
                        // The parent is new too; its children wait for it.
                        None => continue,
                    },
                },
            };
            let Some([only]) = candidates
                .get(&(document.title.as_str(), parent))
                .map(Vec::as_slice)
            else {
                continue;
            };
            if taken.insert(only.id.as_str()) {
                adopted.insert(path.to_string(), only);
            }
        }
        if adopted.len() == before {
            break;
        }
    }
    let documents = publication
        .documents
        .iter()
        .map(|document| (document.source_path.as_str(), document))
        .collect::<BTreeMap<_, _>>();
    adopted
        .into_iter()
        .map(|(path, remote)| {
            let document = documents[path.as_str()];
            let remote_hash = content_hash(&remote.text);
            state.documents.insert(
                format!("outline-adopt:{}", remote.id),
                OutlineDocumentMapping {
                    source_path: path.clone(),
                    source_document_id: document.source_document_id.clone(),
                    remote_document_id: remote.id.clone(),
                    last_published_content_hash: remote_hash.clone(),
                    last_published_title: remote.title.clone(),
                    remote_parent_id: remote.parent_document_id.clone(),
                    last_observed_remote: Some(super::OutlineRemoteSnapshot {
                        content_hash: remote_hash,
                        title: remote.title.clone(),
                        parent_document_id: remote.parent_document_id.clone(),
                    }),
                    pending_create: false,
                    pending_archive: false,
                    attachments: BTreeMap::new(),
                },
            );
            (path, remote.id.clone())
        })
        .collect()
}

fn match_local_documents<'a>(
    publication: &OutlinePublicationPlan,
    state: &'a OutlinePublishState,
) -> BTreeMap<String, &'a str> {
    let mut document_matches = BTreeMap::new();
    let mut available = state
        .documents
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let by_document_id = mapping_index(state, |mapping| &mapping.source_document_id);
    let by_path = mapping_index(state, |mapping| &mapping.source_path);
    let by_content_hash = mapping_index(state, |mapping| &mapping.last_published_content_hash);
    for document in &publication.documents {
        let mapped_identity =
            unique_available_mapping(&available, &by_document_id, &document.source_document_id)
                .or_else(|| unique_available_mapping(&available, &by_path, &document.source_path))
                .or_else(|| {
                    unique_available_mapping(&available, &by_content_hash, &document.content_hash)
                });
        if let Some(source_identity) = mapped_identity {
            available.remove(source_identity);
            document_matches.insert(document.source_path.clone(), source_identity);
        }
    }
    document_matches
}

fn mapping_index<'a>(
    state: &'a OutlinePublishState,
    key: impl Fn(&'a OutlineDocumentMapping) -> &'a str,
) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut index = BTreeMap::<&str, BTreeSet<&str>>::new();
    for (identity, mapping) in &state.documents {
        index.entry(key(mapping)).or_default().insert(identity);
    }
    index
}

fn unique_available_mapping<'a>(
    available: &BTreeSet<&'a str>,
    index: &BTreeMap<&str, BTreeSet<&'a str>>,
    key: &str,
) -> Option<&'a str> {
    let mut matches = index
        .get(key)?
        .iter()
        .copied()
        .filter(|identity| available.contains(identity));
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn conflict_action(
    source_identity: &str,
    mapping: &OutlineDocumentMapping,
    source_path: &str,
    parent_source_path: Option<String>,
    desired_parent_remote_id: Option<String>,
    reason: &str,
    conflict: OutlineConflictDetail,
) -> OutlinePublishAction {
    OutlinePublishAction {
        title: None,
        requested_remote_document_id: None,
        remote_title: None,
        kind: OutlinePublishActionKind::Conflict,
        source_identity: Some(source_identity.to_string()),
        source_path: Some(source_path.to_string()),
        remote_document_id: Some(mapping.remote_document_id.clone()),
        parent_source_path,
        desired_parent_remote_id,
        reason: reason.to_string(),
        conflict: Some(conflict),
    }
}

struct RemoteBaseline<'a> {
    content_hash: &'a str,
    title: &'a str,
    parent_document_id: Option<&'a str>,
}

fn remote_baseline(mapping: &OutlineDocumentMapping) -> RemoteBaseline<'_> {
    mapping.last_observed_remote.as_ref().map_or_else(
        || RemoteBaseline {
            content_hash: &mapping.last_published_content_hash,
            title: &mapping.last_published_title,
            parent_document_id: mapping.remote_parent_id.as_deref(),
        },
        |snapshot| RemoteBaseline {
            content_hash: &snapshot.content_hash,
            title: &snapshot.title,
            parent_document_id: snapshot.parent_document_id.as_deref(),
        },
    )
}

/// Turns each create of a new document into a conflict when an unmanaged,
/// active remote document has the same title under the same parent, unless the
/// conflict policy overwrites that path. Returns how many it let through.
fn guard_unmanaged_duplicates(
    actions: &mut [OutlinePublishAction],
    titles: &BTreeMap<&str, &str>,
    listed: &[super::OutlineRemoteDocument],
    managed_ids: &BTreeSet<&str>,
    conflict_policy: &OutlineConflictPolicy,
) -> usize {
    let mut unmanaged = BTreeMap::<(&str, Option<&str>), Vec<&super::OutlineRemoteDocument>>::new();
    for document in listed {
        if managed_ids.contains(document.id.as_str())
            || document.archived_at.is_some()
            || document.deleted_at.is_some()
        {
            continue;
        }
        unmanaged
            .entry((
                document.title.as_str(),
                document.parent_document_id.as_deref(),
            ))
            .or_default()
            .push(document);
    }
    // Where a planned create matched an existing document, its children are
    // looked for under that document; parents come before their children,
    // so repeat until no more match.
    let mut matched = BTreeMap::<String, &super::OutlineRemoteDocument>::new();
    loop {
        let before = matched.len();
        for action in actions.iter() {
            if action.kind != OutlinePublishActionKind::Create || action.source_identity.is_some() {
                continue;
            }
            let Some(path) = action.source_path.as_deref() else {
                continue;
            };
            if matched.contains_key(path) {
                continue;
            }
            let Some(title) = titles.get(path) else {
                continue;
            };
            let parent = match action.parent_source_path.as_deref() {
                Some(parent) if matched.contains_key(parent) => Some(matched[parent].id.as_str()),
                _ => action.desired_parent_remote_id.as_deref(),
            };
            if let Some(existing) = unmanaged
                .get(&(*title, parent))
                .and_then(|documents| documents.first())
            {
                matched.insert(path.to_string(), existing);
            }
        }
        if matched.len() == before {
            break;
        }
    }
    let mut overwritten = 0;
    for action in actions.iter_mut() {
        if action.kind != OutlinePublishActionKind::Create || action.source_identity.is_some() {
            continue;
        }
        let Some(path) = action.source_path.clone() else {
            continue;
        };
        let Some(existing) = matched.get(&path).copied() else {
            continue;
        };
        let title = titles.get(path.as_str()).copied().unwrap_or_default();
        if conflict_policy.overwrites(&path) {
            overwritten += 1;
            continue;
        }
        action.kind = OutlinePublishActionKind::Conflict;
        action.reason = format!(
            "Outline already has an unmanaged document `{}` titled {title:?} at this place; \
             creating would duplicate it",
            existing.id
        );
        action.conflict = Some(OutlineConflictDetail {
            kind: OutlineConflictKind::UnmanagedRemoteDuplicate,
            local: changed_conflict_side([
                (true, OutlineConflictField::Content),
                (true, OutlineConflictField::Title),
                (true, OutlineConflictField::Parent),
            ]),
            remote: changed_conflict_side([
                (true, OutlineConflictField::Content),
                (true, OutlineConflictField::Title),
                (true, OutlineConflictField::Parent),
            ]),
            base_content_hash: String::new(),
            local_content_hash: None,
            remote_content_hash: Some(content_hash(&existing.text)),
            base_title: String::new(),
            local_title: Some(title.to_string()),
            remote_title: Some(existing.title.clone()),
            base_parent_remote_id: None,
            local_parent_remote_id: action.desired_parent_remote_id.clone(),
            remote_parent_remote_id: existing.parent_document_id.clone(),
        });
    }
    overwritten
}

fn conflict_side(state: OutlineConflictSideState) -> OutlineConflictSide {
    OutlineConflictSide {
        state,
        changed_fields: Vec::new(),
    }
}

fn changed_conflict_side(fields: [(bool, OutlineConflictField); 3]) -> OutlineConflictSide {
    let changed_fields = fields
        .into_iter()
        .filter_map(|(changed, field)| changed.then_some(field))
        .collect::<Vec<_>>();
    OutlineConflictSide {
        state: if changed_fields.is_empty() {
            OutlineConflictSideState::Unchanged
        } else {
            OutlineConflictSideState::Changed
        },
        changed_fields,
    }
}

fn content_hash(content: &str) -> String {
    blake3::hash(content.as_bytes()).to_hex().to_string()
}

fn remote_is_outside_active_collection(
    remote: &super::OutlineRemoteDocument,
    collection_id: &str,
) -> bool {
    remote.collection_id != collection_id
        || remote.archived_at.is_some()
        || remote.deleted_at.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::outline::{OutlinePlannedDocument, SUPPORTED_OUTLINE_VERSION};
    use crate::publish::outline::OutlineRemoteDocument;
    use std::cell::RefCell;

    #[derive(Default)]
    struct MockApi {
        documents: BTreeMap<String, OutlineRemoteDocument>,
        info_calls: RefCell<Vec<String>>,
    }

    impl OutlineApi for MockApi {
        fn list_collection_documents(
            &self,
            collection_id: &str,
        ) -> Result<Vec<OutlineRemoteDocument>, AppError> {
            Ok(self
                .documents
                .values()
                .filter(|document| {
                    document.collection_id == collection_id
                        && document.archived_at.is_none()
                        && document.deleted_at.is_none()
                })
                .cloned()
                .collect())
        }

        fn document_info(&self, id: &str) -> Result<OutlineRemoteDocument, AppError> {
            self.info_calls.borrow_mut().push(id.to_string());
            self.documents
                .get(id)
                .cloned()
                .ok_or_else(|| AppError::operation("missing mock document"))
        }

        fn document_info_optional(
            &self,
            id: &str,
        ) -> Result<Option<OutlineRemoteDocument>, AppError> {
            self.info_calls.borrow_mut().push(id.to_string());
            Ok(self.documents.get(id).cloned())
        }

        fn create_document(
            &self,
            _id: &str,
            _collection_id: &str,
            _parent_document_id: Option<&str>,
            _title: &str,
            _text: &str,
        ) -> Result<OutlineRemoteDocument, AppError> {
            unreachable!("dry-run planner must not mutate")
        }

        fn update_document(
            &self,
            _id: &str,
            _title: &str,
            _text: &str,
        ) -> Result<OutlineRemoteDocument, AppError> {
            unreachable!("dry-run planner must not mutate")
        }

        fn move_document(
            &self,
            _id: &str,
            _collection_id: &str,
            _parent_document_id: Option<&str>,
        ) -> Result<OutlineRemoteDocument, AppError> {
            unreachable!("dry-run planner must not mutate")
        }

        fn archive_document(&self, _id: &str) -> Result<OutlineRemoteDocument, AppError> {
            unreachable!("dry-run planner must not mutate")
        }

        fn upload_attachment(
            &self,
            _document_id: &str,
            _name: &str,
            _content_type: &str,
            _bytes: &[u8],
        ) -> Result<super::super::OutlineRemoteAttachment, AppError> {
            unreachable!("dry-run planner must not mutate")
        }
    }

    fn publication(documents: &[(&str, &str, Option<&str>)]) -> OutlinePublicationPlan {
        OutlinePublicationPlan {
            collection_title: "Wiki".to_string(),
            collection_directory: "Wiki".to_string(),
            outline_version: SUPPORTED_OUTLINE_VERSION.to_string(),
            documents: documents
                .iter()
                .map(|(path, content, parent)| OutlinePlannedDocument {
                    source_path: (*path).to_string(),
                    source_document_id: format!("cache-{path}"),
                    title: path.trim_end_matches(".md").to_string(),
                    archive_path: format!("Wiki/{path}"),
                    parent_source_path: parent.map(str::to_string),
                    content_hash: content_hash(content),
                    content: (*content).to_string(),
                })
                .collect(),
            attachments: Vec::new(),
            diagnostics: Vec::new(),
            link_transform: None,
        }
    }

    fn remote(id: &str, title: &str, text: &str, parent: Option<&str>) -> OutlineRemoteDocument {
        OutlineRemoteDocument {
            id: id.to_string(),
            title: title.to_string(),
            text: text.to_string(),
            collection_id: "collection".to_string(),
            parent_document_id: parent.map(str::to_string),
            archived_at: None,
            deleted_at: None,
            revision: None,
            updated_at: None,
        }
    }

    fn state_entry(path: &str, remote: &OutlineRemoteDocument) -> OutlineDocumentMapping {
        OutlineDocumentMapping {
            source_path: path.to_string(),
            source_document_id: format!("cache-{path}"),
            remote_document_id: remote.id.clone(),
            last_published_content_hash: content_hash(&remote.text),
            last_published_title: remote.title.clone(),
            remote_parent_id: remote.parent_document_id.clone(),
            last_observed_remote: Some(super::super::OutlineRemoteSnapshot {
                content_hash: content_hash(&remote.text),
                title: remote.title.clone(),
                parent_document_id: remote.parent_document_id.clone(),
            }),
            pending_create: false,
            pending_archive: false,
            attachments: BTreeMap::new(),
        }
    }

    #[test]
    fn initial_plan_creates_in_hierarchy_order_without_mutations() {
        let api = MockApi::default();
        let state = OutlinePublishState::empty("wiki", "collection");
        let publication = publication(&[
            ("Projects.md", "parent", None),
            ("Projects/Child.md", "child", Some("Projects.md")),
        ]);
        let plan =
            plan_outline_reconciliation(&api, "wiki", "collection", &publication, &state, false)
                .expect("initial plan");
        assert_eq!(
            plan.actions
                .iter()
                .map(|action| action.kind)
                .collect::<Vec<_>>(),
            vec![
                OutlinePublishActionKind::Create,
                OutlinePublishActionKind::Create
            ]
        );
        assert!(api.info_calls.borrow().is_empty());
    }

    #[test]
    fn plans_idempotent_update_move_archive_and_leaves_unmanaged_documents_untouched() {
        let parent = remote("parent", "Projects", "parent", None);
        let child = remote("child", "Projects/Child", "child", Some("parent"));
        let stale_remote = remote("stale", "Old", "old", None);
        let unmanaged = remote("unmanaged", "Personal", "remote", None);
        let api = MockApi {
            documents: [
                parent.clone(),
                child.clone(),
                stale_remote.clone(),
                unmanaged,
            ]
            .into_iter()
            .map(|document| (document.id.clone(), document))
            .collect(),
            info_calls: RefCell::new(Vec::new()),
        };
        let mut state = OutlinePublishState::empty("wiki", "collection");
        state.documents.insert(
            "source-parent".to_string(),
            state_entry("Projects.md", &parent),
        );
        state.documents.insert(
            "source-child".to_string(),
            state_entry("Projects/Child.md", &child),
        );
        state.documents.insert(
            "source-stale".to_string(),
            state_entry("Old.md", &stale_remote),
        );
        let publication = publication(&[
            ("Projects.md", "parent changed", None),
            ("Moved.md", "child", None),
        ]);
        let plan =
            plan_outline_reconciliation(&api, "wiki", "collection", &publication, &state, false)
                .expect("reconciliation plan");
        assert_eq!(plan.unmanaged_remote_documents, 1);
        assert_eq!(plan.actions[0].kind, OutlinePublishActionKind::Update);
        assert_eq!(
            plan.actions[1].kind,
            OutlinePublishActionKind::UpdateAndMove
        );
        assert_eq!(plan.actions[1].source_path.as_deref(), Some("Moved.md"));
        assert_eq!(plan.actions[2].kind, OutlinePublishActionKind::Archive);
        assert!(api.info_calls.borrow().is_empty());
    }

    #[test]
    fn retained_paths_are_neither_archived_nor_updated() {
        let kept = remote("kept", "Skipped", "skipped", None);
        let gone = remote("gone", "Removed", "removed", None);
        let api = MockApi {
            documents: [kept.clone(), gone.clone()]
                .into_iter()
                .map(|document| (document.id.clone(), document))
                .collect(),
            info_calls: RefCell::new(Vec::new()),
        };
        let mut state = OutlinePublishState::empty("wiki", "collection");
        state
            .documents
            .insert("source-kept".to_string(), state_entry("Skipped.md", &kept));
        state
            .documents
            .insert("source-gone".to_string(), state_entry("Removed.md", &gone));
        let plan = plan_outline_reconciliation_with_policy(
            &api,
            "wiki",
            "collection",
            &publication(&[]),
            &state,
            &OutlineConflictPolicy::abort().retaining_paths(["Skipped.md".to_string()]),
        )
        .expect("reconciliation plan");
        assert_eq!(plan.actions.len(), 1);
        assert_eq!(plan.actions[0].kind, OutlinePublishActionKind::Archive);
        assert_eq!(plan.actions[0].source_path.as_deref(), Some("Removed.md"));
    }

    #[test]
    fn remote_drift_is_a_conflict_but_an_interrupted_desired_result_is_adopted() {
        let original = remote("remote", "Home", "old", None);
        let mut state = OutlinePublishState::empty("wiki", "collection");
        state
            .documents
            .insert("source".to_string(), state_entry("Home.md", &original));

        let drifted = remote("remote", "Home", "someone else's edit", None);
        let api = MockApi {
            documents: BTreeMap::from([("remote".to_string(), drifted)]),
            info_calls: RefCell::new(Vec::new()),
        };
        let plan = plan_outline_reconciliation(
            &api,
            "wiki",
            "collection",
            &publication(&[("Home.md", "local edit", None)]),
            &state,
            false,
        )
        .expect("conflict plan");
        assert!(plan.has_conflicts());
        let conflict = plan.actions[0].conflict.as_ref().expect("conflict detail");
        assert_eq!(conflict.kind, OutlineConflictKind::RemoteDocumentDrift);
        assert_eq!(conflict.local.state, OutlineConflictSideState::Changed);
        assert_eq!(
            conflict.local.changed_fields,
            vec![OutlineConflictField::Content]
        );
        assert_eq!(conflict.remote.state, OutlineConflictSideState::Changed);
        assert_eq!(
            conflict.remote.changed_fields,
            vec![OutlineConflictField::Content]
        );
        assert_eq!(conflict.local_title.as_deref(), Some("Home"));
        assert_eq!(conflict.remote_title.as_deref(), Some("Home"));
        assert_ne!(conflict.local_content_hash, conflict.remote_content_hash);

        let desired = remote("remote", "Home", "local edit", None);
        let api = MockApi {
            documents: BTreeMap::from([("remote".to_string(), desired)]),
            info_calls: RefCell::new(Vec::new()),
        };
        let plan = plan_outline_reconciliation(
            &api,
            "wiki",
            "collection",
            &publication(&[("Home.md", "local edit", None)]),
            &state,
            false,
        )
        .expect("interrupted plan");
        assert_eq!(
            plan.actions[0].kind,
            OutlinePublishActionKind::AdoptRemoteResult
        );
    }

    #[test]
    fn overwrite_conflicts_plans_the_canonical_local_result() {
        let original = remote("remote", "Home", "old", None);
        let mut state = OutlinePublishState::empty("wiki", "collection");
        state
            .documents
            .insert("source".to_string(), state_entry("Home.md", &original));
        let drifted = remote(
            "remote",
            "Remote title",
            "remote edit",
            Some("remote-parent"),
        );
        let api = MockApi {
            documents: BTreeMap::from([("remote".to_string(), drifted)]),
            info_calls: RefCell::new(Vec::new()),
        };

        let plan = plan_outline_reconciliation(
            &api,
            "wiki",
            "collection",
            &publication(&[("Home.md", "local edit", None)]),
            &state,
            true,
        )
        .expect("overwrite plan");

        assert_eq!(plan.overwritten_conflicts, 1);
        assert_eq!(
            plan.actions[0].kind,
            OutlinePublishActionKind::UpdateAndMove
        );
        assert!(!plan.has_conflicts());
        assert!(api.info_calls.borrow().is_empty());
    }

    #[test]
    fn selective_conflict_policy_overwrites_only_named_source_paths() {
        let home = remote("home", "Home", "old home", None);
        let notes = remote("notes", "Notes", "old notes", None);
        let mut state = OutlinePublishState::empty("wiki", "collection");
        state
            .documents
            .insert("source-home".to_string(), state_entry("Home.md", &home));
        state
            .documents
            .insert("source-notes".to_string(), state_entry("Notes.md", &notes));
        let api = MockApi {
            documents: BTreeMap::from([
                (
                    "home".to_string(),
                    remote("home", "Home", "remote home", None),
                ),
                (
                    "notes".to_string(),
                    remote("notes", "Notes", "remote notes", None),
                ),
            ]),
            info_calls: RefCell::new(Vec::new()),
        };
        let policy = OutlineConflictPolicy::overwrite_paths(["Home.md".to_string()]);

        let plan = plan_outline_reconciliation_with_policy(
            &api,
            "wiki",
            "collection",
            &publication(&[
                ("Home.md", "local home", None),
                ("Notes.md", "local notes", None),
            ]),
            &state,
            &policy,
        )
        .expect("selective conflict plan");

        assert_eq!(plan.overwritten_conflicts, 1);
        assert_eq!(plan.actions[0].kind, OutlinePublishActionKind::Update);
        assert_eq!(plan.actions[1].kind, OutlinePublishActionKind::Conflict);
        assert_eq!(plan.actions[1].source_path.as_deref(), Some("Notes.md"));
    }

    #[test]
    fn moved_source_conflict_reports_current_local_path_and_three_way_parent_state() {
        let original = remote("remote", "Home", "old", Some("old-parent"));
        let mut state = OutlinePublishState::empty("wiki", "collection");
        state
            .documents
            .insert("source".to_string(), state_entry("Home.md", &original));
        let api = MockApi {
            documents: BTreeMap::from([(
                "remote".to_string(),
                remote("remote", "Home", "remote edit", Some("old-parent")),
            )]),
            info_calls: RefCell::new(Vec::new()),
        };
        let mut desired = publication(&[("Moved.md", "local edit", None)]);
        desired.documents[0].source_document_id = "cache-Home.md".to_string();

        let plan = plan_outline_reconciliation(&api, "wiki", "collection", &desired, &state, false)
            .expect("moved conflict plan");

        let action = &plan.actions[0];
        assert_eq!(action.source_path.as_deref(), Some("Moved.md"));
        assert_eq!(action.desired_parent_remote_id, None);
        let conflict = action.conflict.as_ref().expect("conflict detail");
        assert!(conflict
            .local
            .changed_fields
            .contains(&OutlineConflictField::Parent));
        assert!(!conflict
            .remote
            .changed_fields
            .contains(&OutlineConflictField::Parent));
        assert_eq!(
            conflict.base_parent_remote_id.as_deref(),
            Some("old-parent")
        );
        assert_eq!(conflict.local_parent_remote_id, None);
        assert_eq!(
            conflict.remote_parent_remote_id.as_deref(),
            Some("old-parent")
        );
    }

    #[test]
    fn interrupted_archive_is_resumed_without_requiring_collection_visibility() {
        let prior = remote("remote", "Home", "home", None);
        let mut mapping = state_entry("Home.md", &prior);
        mapping.pending_archive = true;
        let mut state = OutlinePublishState::empty("wiki", "collection");
        state.documents.insert("source".to_string(), mapping);
        let api = MockApi::default();
        let plan = plan_outline_reconciliation(
            &api,
            "wiki",
            "collection",
            &publication(&[]),
            &state,
            false,
        )
        .expect("resume archive plan");
        assert_eq!(plan.actions[0].kind, OutlinePublishActionKind::Archive);
        assert!(api.info_calls.borrow().is_empty());
    }
}
