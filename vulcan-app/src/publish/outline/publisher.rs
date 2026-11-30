use super::{
    deterministic_remote_uuid, load_outline_state, lock_outline_state,
    plan_outline_reconciliation_with_policy, OutlineApi, OutlineAttachmentMapping,
    OutlineConflictPolicy, OutlineDocumentMapping, OutlinePublishActionKind, OutlinePublishPlan,
    OutlineRemoteDocument, OutlineRemoteSnapshot,
};
use crate::export::outline::{
    planned_document_references_attachment, OutlineDiagnostic, OutlineLinkTransform,
    OutlinePlannedAttachment, OutlinePublicationPlan, OutlineRemoteRenderIndex,
};
use crate::pull::outline::OutlinePulledBinding;
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use ulid::Ulid;
use vulcan_core::VaultPaths;

/// An unmanaged remote document taken over for a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlineAdoptedDocument {
    pub source_path: String,
    pub remote_document_id: String,
    /// Vault attachments matched by content to an attachment the remote
    /// document already references, so they are not uploaded again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePublishReport {
    pub dry_run: bool,
    pub applied: bool,
    pub conflicts: usize,
    pub adopted_pull_bindings: usize,
    /// Unmanaged remote documents taken over by `--adopt-unmanaged`, as
    /// `(source path, remote document ID)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adopted_unmanaged_documents: Vec<OutlineAdoptedDocument>,
    pub diagnostics: Vec<OutlineDiagnostic>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_transform: Option<OutlineLinkTransform>,
    pub projections: Vec<OutlinePublishProjection>,
    #[serde(flatten)]
    pub plan: OutlinePublishPlan,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection_provision: Option<super::OutlineCollectionProvisionReport>,
    /// The permission profile the publication ran as, when one is bound or
    /// selected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<crate::publication::PublicationAudienceSummary>,
    /// The publication gate's verdict, when a profile is bound or selected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<crate::publication::PublicationGateReport>,
    /// What the run did with the profile's shared bindings, when enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_bindings: Option<super::OutlineSharedBindingsReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePublishProjection {
    pub source_path: String,
    pub content_hash: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutlinePublishOptions {
    pub adopt_pull_bindings: Vec<OutlinePulledBinding>,
    /// Take over unmanaged remote documents that match unmapped notes by
    /// title and parent, instead of reporting them as duplicate conflicts.
    pub adopt_unmanaged: bool,
    /// Load the profile's committable bindings file before planning and
    /// rewrite it after a successful live run (`shared_bindings = true`).
    pub shared_bindings: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlinePublishPhase {
    Planning,
    ReconcilingDocuments,
    UploadingAttachments,
    UpdatingDocuments,
    ArchivingDocuments,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePublishProgress {
    pub phase: OutlinePublishPhase,
    pub processed: usize,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_path: Option<String>,
}

#[allow(clippy::too_many_lines)]
pub fn publish_outline(
    paths: &VaultPaths,
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    publication: &OutlinePublicationPlan,
    dry_run: bool,
    overwrite_conflicts: bool,
) -> Result<OutlinePublishReport, AppError> {
    let conflict_policy = if overwrite_conflicts {
        OutlineConflictPolicy::overwrite_all()
    } else {
        OutlineConflictPolicy::abort()
    };
    publish_outline_with_progress(
        paths,
        api,
        profile,
        collection_id,
        publication,
        dry_run,
        &conflict_policy,
        |_| {},
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn publish_outline_with_progress<F>(
    paths: &VaultPaths,
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    publication: &OutlinePublicationPlan,
    dry_run: bool,
    conflict_policy: &OutlineConflictPolicy,
    on_progress: F,
) -> Result<OutlinePublishReport, AppError>
where
    F: FnMut(&OutlinePublishProgress),
{
    publish_outline_with_options_and_progress(
        paths,
        api,
        profile,
        collection_id,
        publication,
        dry_run,
        conflict_policy,
        &OutlinePublishOptions::default(),
        on_progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn publish_outline_with_options_and_progress<F>(
    paths: &VaultPaths,
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    publication: &OutlinePublicationPlan,
    dry_run: bool,
    conflict_policy: &OutlineConflictPolicy,
    options: &OutlinePublishOptions,
    on_progress: F,
) -> Result<OutlinePublishReport, AppError>
where
    F: FnMut(&OutlinePublishProgress),
{
    publish_outline_with_cancellation(
        paths,
        api,
        profile,
        collection_id,
        publication,
        dry_run,
        conflict_policy,
        options,
        on_progress,
        &|| false,
    )
}

/// [`publish_outline_with_options_and_progress`] that stops before its next
/// remote change once `is_cancelled` returns true. Every finished change is
/// already recorded in the profile's state, so the next run continues where
/// this one stopped.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn publish_outline_with_cancellation<F>(
    paths: &VaultPaths,
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    publication: &OutlinePublicationPlan,
    dry_run: bool,
    conflict_policy: &OutlineConflictPolicy,
    options: &OutlinePublishOptions,
    mut on_progress: F,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<OutlinePublishReport, AppError>
where
    F: FnMut(&OutlinePublishProgress),
{
    emit_progress(
        &mut on_progress,
        OutlinePublishPhase::Planning,
        0,
        publication.documents.len(),
        None,
    );
    if dry_run {
        let mut state = load_outline_state(paths, profile, collection_id)?;
        let shared_bindings = options
            .shared_bindings
            .then(|| super::shared_bindings::load_shared_bindings(paths, &mut state))
            .transpose()?;
        let adopted_pull_bindings = apply_pull_adoptions(
            api,
            collection_id,
            publication,
            &mut state,
            &options.adopt_pull_bindings,
        )?;
        let adopted_unmanaged = apply_unmanaged_adoptions(
            api,
            collection_id,
            publication,
            &mut state,
            options.adopt_unmanaged,
        )?;
        let plan = plan_outline_reconciliation_with_policy(
            api,
            profile,
            collection_id,
            publication,
            &state,
            conflict_policy,
        )?;
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::Completed,
            plan.actions.len(),
            plan.actions.len(),
            None,
        );
        let mut dry_report = report(
            plan,
            publication,
            true,
            false,
            adopted_pull_bindings,
            adopted_unmanaged,
        );
        dry_report.shared_bindings = shared_bindings;
        return Ok(dry_report);
    }

    let mut lock = lock_outline_state(paths, profile)?;
    let mut state = load_outline_state(paths, profile, collection_id)?;
    let mut shared_bindings = options
        .shared_bindings
        .then(|| super::shared_bindings::load_shared_bindings(paths, &mut state))
        .transpose()?;
    let adopted_pull_bindings = apply_pull_adoptions(
        api,
        collection_id,
        publication,
        &mut state,
        &options.adopt_pull_bindings,
    )?;
    let adopted_unmanaged = apply_unmanaged_adoptions(
        api,
        collection_id,
        publication,
        &mut state,
        options.adopt_unmanaged,
    )?;
    let mut plan = plan_outline_reconciliation_with_policy(
        api,
        profile,
        collection_id,
        publication,
        &state,
        conflict_policy,
    )?;
    plan.dry_run = false;
    if plan.has_conflicts() {
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::Completed,
            0,
            plan.actions.len(),
            None,
        );
        let mut stopped = report(
            plan,
            publication,
            false,
            false,
            adopted_pull_bindings,
            adopted_unmanaged,
        );
        stopped.shared_bindings = shared_bindings;
        return Ok(stopped);
    }

    let document_actions = plan
        .actions
        .iter()
        .filter(|action| {
            !matches!(
                action.kind,
                OutlinePublishActionKind::UploadAttachment | OutlinePublishActionKind::Archive
            )
        })
        .filter_map(|action| Some((action.source_path.as_deref()?, action)))
        .collect::<BTreeMap<_, _>>();
    let mut identity_by_path = state
        .documents
        .iter()
        .map(|(identity, mapping)| (mapping.source_path.clone(), identity.clone()))
        .collect::<BTreeMap<_, _>>();

    if !publication.documents.is_empty() {
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::ReconcilingDocuments,
            0,
            publication.documents.len(),
            None,
        );
    }
    for (index, document) in publication.documents.iter().enumerate() {
        ensure_publish_not_cancelled(is_cancelled)?;
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::ReconcilingDocuments,
            index,
            publication.documents.len(),
            Some(&document.source_path),
        );
        let action = document_actions
            .get(document.source_path.as_str())
            .copied()
            .ok_or_else(|| AppError::operation("Outline plan omitted a local document"))?;
        let desired_parent = document
            .parent_source_path
            .as_deref()
            .and_then(|path| identity_by_path.get(path))
            .and_then(|identity| state.documents.get(identity))
            .map(|mapping| mapping.remote_document_id.clone());
        let source_identity = if action.kind == OutlinePublishActionKind::Create {
            let source_identity = action
                .source_identity
                .clone()
                .unwrap_or_else(|| Ulid::new().to_string());
            let requested_remote_id = action
                .requested_remote_document_id
                .clone()
                .or_else(|| action.remote_document_id.clone())
                .unwrap_or_else(|| {
                    deterministic_remote_uuid(profile, collection_id, &source_identity)
                });
            let mapping = state
                .documents
                .entry_or_insert_with(source_identity.clone(), || OutlineDocumentMapping {
                    source_path: document.source_path.clone(),
                    source_document_id: document.source_document_id.clone(),
                    remote_document_id: requested_remote_id.clone(),
                    last_published_content_hash: content_hash(&document.content),
                    last_published_title: document.title.clone(),
                    remote_parent_id: desired_parent.clone(),
                    last_observed_remote: None,
                    pending_create: true,
                    pending_archive: false,
                    attachments: BTreeMap::new(),
                });
            mapping.source_path.clone_from(&document.source_path);
            mapping
                .source_document_id
                .clone_from(&document.source_document_id);
            if mapping.remote_document_id != requested_remote_id {
                mapping.remote_document_id.clone_from(&requested_remote_id);
                mapping.last_observed_remote = None;
                mapping.attachments.clear();
            }
            mapping.pending_create = true;
            lock.save(&mut state)?;
            let remote = api
                .create_document(
                    &requested_remote_id,
                    collection_id,
                    desired_parent.as_deref(),
                    &document.title,
                    &document.content,
                )
                .map_err(|error| {
                    outline_mutation_error(
                        profile,
                        &document.source_path,
                        "create",
                        "documents.create",
                        &error,
                    )
                })?;
            validate_created_document(
                profile,
                &document.source_path,
                collection_id,
                desired_parent.as_deref(),
                &remote,
                "documents.create response",
            )?;
            let verified = api.document_info(&remote.id).map_err(|error| {
                outline_mutation_error(
                    profile,
                    &document.source_path,
                    "verify create",
                    "documents.info",
                    &error,
                )
            })?;
            validate_created_document(
                profile,
                &document.source_path,
                collection_id,
                desired_parent.as_deref(),
                &verified,
                "documents.info readback",
            )?;
            let mapping = state
                .documents
                .get_mut(&source_identity)
                .expect("provisional mapping should exist");
            mapping.remote_document_id.clone_from(&verified.id);
            mapping
                .remote_parent_id
                .clone_from(&verified.parent_document_id);
            mapping.last_observed_remote = Some(remote_snapshot(&verified));
            mapping.pending_create = false;
            lock.save(&mut state)?;
            source_identity
        } else {
            action.source_identity.clone().ok_or_else(|| {
                AppError::operation("managed Outline action has no source identity")
            })?
        };
        let mapping = state
            .documents
            .get_mut(&source_identity)
            .ok_or_else(|| AppError::operation("Outline mapping disappeared during publication"))?;
        let previous_path = mapping.source_path.clone();
        if matches!(
            action.kind,
            OutlinePublishActionKind::Move | OutlinePublishActionKind::UpdateAndMove
        ) {
            let remote = api
                .move_document(
                    &mapping.remote_document_id,
                    collection_id,
                    desired_parent.as_deref(),
                )
                .or_else(|error| {
                    // The move may have been applied although its reply could
                    // not be read; then record it instead of leaving our own
                    // move to be reported as remote drift next time.
                    api.document_info(&mapping.remote_document_id)
                        .ok()
                        .filter(|remote| {
                            remote.collection_id == collection_id
                                && remote.archived_at.is_none()
                                && remote.parent_document_id == desired_parent
                        })
                        .ok_or(error)
                })
                .map_err(|error| {
                    outline_mutation_error(
                        profile,
                        &document.source_path,
                        "move",
                        "documents.move",
                        &error,
                    )
                })?;
            mapping.last_observed_remote = Some(remote_snapshot(&remote));
        }
        mapping.source_path.clone_from(&document.source_path);
        mapping
            .source_document_id
            .clone_from(&document.source_document_id);
        mapping.remote_parent_id = desired_parent;
        if previous_path != document.source_path {
            identity_by_path.remove(&previous_path);
        }
        identity_by_path.insert(document.source_path.clone(), source_identity);
        lock.save(&mut state)?;
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::ReconcilingDocuments,
            index + 1,
            publication.documents.len(),
            None,
        );
    }

    if !publication.attachments.is_empty() {
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::UploadingAttachments,
            0,
            publication.attachments.len(),
            None,
        );
    }
    for (index, attachment) in publication.attachments.iter().enumerate() {
        ensure_publish_not_cancelled(is_cancelled)?;
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::UploadingAttachments,
            index,
            publication.attachments.len(),
            Some(&attachment.source_path),
        );
        let existing = state.documents.values().find_map(|mapping| {
            mapping
                .attachments
                .get(&attachment.source_path)
                .filter(|mapped| mapped.content_hash == attachment.content_hash)
                .cloned()
        });
        if existing.is_some() {
            emit_progress(
                &mut on_progress,
                OutlinePublishPhase::UploadingAttachments,
                index + 1,
                publication.attachments.len(),
                None,
            );
            continue;
        }
        let owner = publication
            .documents
            .iter()
            .find(|document| planned_document_references_attachment(document, attachment))
            .ok_or_else(|| AppError::operation("planned attachment has no owning document"))?;
        let owner_identity = identity_by_path
            .get(&owner.source_path)
            .cloned()
            .ok_or_else(|| AppError::operation("attachment owner has no remote mapping"))?;
        let owner_mapping = state
            .documents
            .get(&owner_identity)
            .ok_or_else(|| AppError::operation("attachment owner mapping disappeared"))?;
        let owner_remote_id = owner_mapping.remote_document_id.clone();
        let bytes = fs::read(paths.vault_root().join(&attachment.source_path))
            .map_err(AppError::operation)?;
        let remote = api
            .upload_attachment(
                &owner_remote_id,
                attachment
                    .source_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&attachment.source_path),
                attachment_content_type(&attachment.source_path),
                &bytes,
            )
            .map_err(|error| {
                outline_mutation_error(
                    profile,
                    &attachment.source_path,
                    "upload attachment",
                    "attachments.create/upload target",
                    &error,
                )
            })?;
        // Touch only mappings that hold the path, so a save rewrites those rows.
        let holders = state
            .documents
            .iter()
            .filter(|(_, mapping)| mapping.attachments.contains_key(&attachment.source_path))
            .map(|(identity, _)| identity.clone())
            .collect::<Vec<_>>();
        for identity in holders {
            if let Some(mapping) = state.documents.get_mut(&identity) {
                mapping.attachments.remove(&attachment.source_path);
            }
        }
        state
            .documents
            .get_mut(&owner_identity)
            .expect("attachment owner mapping should exist")
            .attachments
            .insert(
                attachment.source_path.clone(),
                OutlineAttachmentMapping {
                    remote_attachment_id: remote.id,
                    remote_url: remote.url,
                    content_hash: attachment.content_hash.clone(),
                    owner_remote_document_id: owner_remote_id,
                },
            );
        lock.save(&mut state)?;
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::UploadingAttachments,
            index + 1,
            publication.attachments.len(),
            None,
        );
    }

    let selected_attachments = publication
        .attachments
        .iter()
        .map(|attachment| attachment.source_path.as_str())
        .collect::<BTreeSet<_>>();
    let pruned = state
        .documents
        .iter()
        .filter(|(_, mapping)| {
            mapping
                .attachments
                .keys()
                .any(|path| !selected_attachments.contains(path.as_str()))
        })
        .map(|(identity, _)| identity.clone())
        .collect::<Vec<_>>();
    for identity in pruned {
        if let Some(mapping) = state.documents.get_mut(&identity) {
            mapping
                .attachments
                .retain(|path, _| selected_attachments.contains(path.as_str()));
        }
    }
    let remote_urls = state
        .documents
        .values()
        .flat_map(|mapping| &mapping.attachments)
        .map(|(path, attachment)| (path.clone(), attachment.remote_url.clone()))
        .collect::<BTreeMap<_, _>>();
    let remote_document_ids = state
        .documents
        .values()
        .map(|mapping| {
            (
                mapping.source_path.clone(),
                mapping.remote_document_id.clone(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let render_index = OutlineRemoteRenderIndex::new(
        &publication.documents,
        &remote_document_ids,
        &publication.attachments,
        &remote_urls,
    );

    if !publication.documents.is_empty() {
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::UpdatingDocuments,
            0,
            publication.documents.len(),
            None,
        );
    }
    for (index, document) in publication.documents.iter().enumerate() {
        ensure_publish_not_cancelled(is_cancelled)?;
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::UpdatingDocuments,
            index,
            publication.documents.len(),
            Some(&document.source_path),
        );
        let source_identity = identity_by_path
            .get(&document.source_path)
            .cloned()
            .ok_or_else(|| AppError::operation("local document has no remote mapping"))?;
        let mapping = state
            .documents
            .get(&source_identity)
            .ok_or_else(|| AppError::operation("local document mapping disappeared"))?;
        let remote_id = mapping.remote_document_id.clone();
        let desired = render_index.render(document);
        let action_kind = document_actions
            .get(document.source_path.as_str())
            .map(|action| action.kind)
            .ok_or_else(|| AppError::operation("Outline plan omitted a local document"))?;
        let desired_hash = content_hash(&desired);
        let needs_update = matches!(
            action_kind,
            OutlinePublishActionKind::Update | OutlinePublishActionKind::UpdateAndMove
        ) || (action_kind != OutlinePublishActionKind::AdoptRemoteResult
            && (desired_hash != mapping.last_published_content_hash
                || document.title != mapping.last_published_title));
        let updated_remote = needs_update
            .then(|| {
                api.update_document(&remote_id, &document.title, &desired)
                    .map_err(|error| {
                        outline_mutation_error(
                            profile,
                            &document.source_path,
                            "update",
                            "documents.update",
                            &error,
                        )
                    })
            })
            .transpose()?;
        // An adopted result becomes the new remote baseline; without it the
        // next run would compare against the state before the adoption.
        let observed_remote = match updated_remote {
            Some(remote) => Some(remote),
            None if action_kind == OutlinePublishActionKind::AdoptRemoteResult => {
                Some(api.document_info(&remote_id)?)
            }
            None => None,
        };
        let mapping = state
            .documents
            .get_mut(&source_identity)
            .expect("document mapping should exist");
        mapping.last_published_content_hash = desired_hash;
        mapping.last_published_title.clone_from(&document.title);
        if let Some(remote) = observed_remote {
            mapping.last_observed_remote = Some(remote_snapshot(&remote));
        }
        mapping.pending_create = false;
        mapping.pending_archive = false;
        lock.save(&mut state)?;
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::UpdatingDocuments,
            index + 1,
            publication.documents.len(),
            None,
        );
    }

    let mut archives = plan
        .actions
        .iter()
        .filter(|action| action.kind == OutlinePublishActionKind::Archive)
        .filter_map(|action| {
            Some((
                action.source_identity.clone()?,
                action.remote_document_id.clone()?,
                action.source_path.clone()?,
            ))
        })
        .collect::<Vec<_>>();
    archives.sort_by(|left, right| {
        right
            .2
            .matches('/')
            .count()
            .cmp(&left.2.matches('/').count())
            .then(right.2.cmp(&left.2))
    });
    let archive_count = archives.len();
    if archive_count > 0 {
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::ArchivingDocuments,
            0,
            archive_count,
            None,
        );
    }
    for (index, (source_identity, remote_id, source_path)) in archives.into_iter().enumerate() {
        ensure_publish_not_cancelled(is_cancelled)?;
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::ArchivingDocuments,
            index,
            archive_count,
            Some(&source_path),
        );
        state
            .documents
            .get_mut(&source_identity)
            .expect("archive mapping should exist")
            .pending_archive = true;
        lock.save(&mut state)?;
        if let Err(archive_error) = api.archive_document(&remote_id) {
            let already_archived = api
                .document_info(&remote_id)
                .is_ok_and(|document| document.archived_at.is_some());
            if !already_archived {
                return Err(outline_mutation_error(
                    profile,
                    &source_path,
                    "archive",
                    "documents.archive",
                    &archive_error,
                ));
            }
        }
        state.documents.remove(&source_identity);
        lock.save(&mut state)?;
        emit_progress(
            &mut on_progress,
            OutlinePublishPhase::ArchivingDocuments,
            index + 1,
            archive_count,
            None,
        );
    }

    let selected_paths = publication
        .documents
        .iter()
        .map(|document| document.source_path.as_str())
        .collect::<BTreeSet<_>>();
    let adopted_removals = plan
        .actions
        .iter()
        .filter(|action| action.kind == OutlinePublishActionKind::AdoptRemoteResult)
        .filter(|action| {
            action
                .source_path
                .as_deref()
                .is_some_and(|path| !selected_paths.contains(path))
        })
        .filter_map(|action| action.source_identity.as_deref())
        .collect::<Vec<_>>();
    for source_identity in adopted_removals {
        state.documents.remove(source_identity);
        lock.save(&mut state)?;
    }

    emit_progress(
        &mut on_progress,
        OutlinePublishPhase::Completed,
        plan.actions.len(),
        plan.actions.len(),
        None,
    );
    if let Some(shared) = shared_bindings.as_mut() {
        // Mappings loaded from the file are kept locally even when the run
        // had nothing to do.
        lock.save(&mut state)?;
        super::shared_bindings::write_shared_bindings(paths, &state, shared)?;
    }
    let mut applied = report(
        plan,
        publication,
        false,
        true,
        adopted_pull_bindings,
        adopted_unmanaged,
    );
    applied.shared_bindings = shared_bindings;
    Ok(applied)
}

fn apply_unmanaged_adoptions(
    api: &dyn OutlineApi,
    collection_id: &str,
    publication: &OutlinePublicationPlan,
    state: &mut super::OutlinePublishState,
    enabled: bool,
) -> Result<Vec<OutlineAdoptedDocument>, AppError> {
    if !enabled {
        return Ok(Vec::new());
    }
    let listed = api.list_collection_documents(collection_id)?;
    let remote_by_id = listed
        .iter()
        .map(|document| (document.id.as_str(), document))
        .collect::<BTreeMap<_, _>>();
    super::planner::adopt_unmanaged_documents(publication, state, &listed)
        .into_iter()
        .map(|(source_path, remote_document_id)| {
            let attachments = match remote_by_id.get(remote_document_id.as_str()) {
                Some(remote) => {
                    adopt_referenced_attachments(api, publication, state, &source_path, remote)?
                }
                None => Vec::new(),
            };
            Ok(OutlineAdoptedDocument {
                source_path,
                remote_document_id,
                attachments,
            })
        })
        .collect()
}

/// Map the vault attachments an adopted note references to the attachments
/// its remote document already references, by downloading each of those and
/// comparing content hashes. Which Outline attachment holds which vault file
/// is recorded nowhere else, and uploading again would duplicate every one.
/// An attachment that cannot be downloaded or matches nothing is uploaded as
/// before.
fn adopt_referenced_attachments(
    api: &dyn OutlineApi,
    publication: &OutlinePublicationPlan,
    state: &mut super::OutlinePublishState,
    source_path: &str,
    remote: &super::OutlineRemoteDocument,
) -> Result<Vec<String>, AppError> {
    let Some(document) = publication
        .documents
        .iter()
        .find(|document| document.source_path == source_path)
    else {
        return Ok(Vec::new());
    };
    let already_mapped = |attachment: &OutlinePlannedAttachment| {
        state.documents.values().any(|mapping| {
            mapping
                .attachments
                .get(&attachment.source_path)
                .is_some_and(|mapped| mapped.content_hash == attachment.content_hash)
        })
    };
    let mut wanted = BTreeMap::<&str, Vec<&OutlinePlannedAttachment>>::new();
    for attachment in &publication.attachments {
        if planned_document_references_attachment(document, attachment)
            && !already_mapped(attachment)
        {
            wanted
                .entry(attachment.content_hash.as_str())
                .or_default()
                .push(attachment);
        }
    }
    let Some(max_bytes) = wanted
        .values()
        .flatten()
        .map(|attachment| usize::try_from(attachment.size).unwrap_or(usize::MAX))
        .max()
    else {
        return Ok(Vec::new());
    };
    let mut adopted = Vec::new();
    for remote_url in crate::pull::outline::outline_attachment_links(&remote.text).into_keys() {
        if wanted.is_empty() {
            break;
        }
        // Larger than any wanted file, gone, or unreadable: it matches none.
        let Ok(downloaded) = api.download_attachment(&remote_url, max_bytes) else {
            continue;
        };
        let hash = blake3::hash(&downloaded.bytes).to_hex().to_string();
        let Some(matched) = wanted.remove(hash.as_str()) else {
            continue;
        };
        let remote_attachment_id = remote_attachment_id(&remote_url);
        let identity = format!("outline-adopt:{}", remote.id);
        let mapping = state
            .documents
            .get_mut(&identity)
            .ok_or_else(|| AppError::operation("adopted document mapping disappeared"))?;
        for attachment in matched {
            mapping.attachments.insert(
                attachment.source_path.clone(),
                OutlineAttachmentMapping {
                    remote_attachment_id: remote_attachment_id.clone(),
                    remote_url: remote_url.clone(),
                    content_hash: attachment.content_hash.clone(),
                    owner_remote_document_id: remote.id.clone(),
                },
            );
            adopted.push(attachment.source_path.clone());
        }
    }
    adopted.sort();
    Ok(adopted)
}

/// The `id` query parameter of an `attachments.redirect` URL, or the whole
/// URL when it has none.
fn remote_attachment_id(remote_url: &str) -> String {
    remote_url
        .split_once('?')
        .and_then(|(_, query)| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix("id="))
                .map(|id| id.split('#').next().unwrap_or(id).to_string())
        })
        .unwrap_or_else(|| remote_url.to_string())
}

#[allow(clippy::too_many_lines)]
fn apply_pull_adoptions(
    api: &dyn OutlineApi,
    collection_id: &str,
    publication: &OutlinePublicationPlan,
    state: &mut super::OutlinePublishState,
    candidates: &[OutlinePulledBinding],
) -> Result<usize, AppError> {
    if candidates.is_empty() {
        return Ok(0);
    }
    let selected = publication
        .documents
        .iter()
        .map(|document| (document.source_path.as_str(), document))
        .collect::<BTreeMap<_, _>>();
    let remote = api
        .list_collection_documents(collection_id)?
        .into_iter()
        .map(|document| (document.id.clone(), document))
        .collect::<BTreeMap<_, _>>();
    let planned_attachment_paths = publication
        .attachments
        .iter()
        .map(|attachment| attachment.source_path.as_str())
        .collect::<BTreeSet<_>>();
    let mut adopted = 0;
    for candidate in candidates {
        let Some(document) = selected.get(candidate.local_path.as_str()) else {
            continue;
        };
        if let Some((identity, mapping)) = state
            .documents
            .iter()
            .find(|(_, mapping)| mapping.source_path == candidate.local_path)
        {
            if mapping.remote_document_id != candidate.remote_document_id {
                return Err(AppError::operation(format!(
                    "cannot adopt `{}`: existing publication mapping `{identity}` owns a different remote document",
                    candidate.local_path
                )));
            }
            continue;
        }
        if let Some((identity, mapping)) = state
            .documents
            .iter()
            .find(|(_, mapping)| mapping.remote_document_id == candidate.remote_document_id)
        {
            return Err(AppError::operation(format!(
                "cannot adopt `{}`: remote document `{}` is already owned by publication mapping `{identity}` at `{}`",
                candidate.local_path, candidate.remote_document_id, mapping.source_path
            )));
        }
        let current = resolve_adoption_remote(api, collection_id, &remote, candidate)?;
        if current.archived_at.is_some()
            || current.deleted_at.is_some()
            || current.collection_id != collection_id
            || content_hash(&current.text) != candidate.last_remote_source_hash
            || current.title != candidate.last_remote_title
            || current.parent_document_id != candidate.last_remote_parent_id
        {
            return Err(AppError::operation(format!(
                "cannot adopt `{}`: remote content, title, parent, or collection changed since the last successful pull",
                candidate.local_path
            )));
        }
        let source_identity = format!("outline-pull:{}", candidate.remote_document_id);
        let attachments = candidate
            .attachments
            .iter()
            .flat_map(|attachment| {
                // A pulled attachment moved since the pull is found by its
                // content among the attachments this document references.
                let paths = if planned_attachment_paths.contains(attachment.local_path.as_str()) {
                    vec![attachment.local_path.clone()]
                } else {
                    let moved = publication
                        .attachments
                        .iter()
                        .filter(|planned| {
                            planned.content_hash == attachment.content_hash
                                && planned_document_references_attachment(document, planned)
                        })
                        .map(|planned| planned.source_path.clone())
                        .collect::<Vec<_>>();
                    if moved.is_empty() {
                        vec![attachment.local_path.clone()]
                    } else {
                        moved
                    }
                };
                paths.into_iter().map(|path| {
                    (
                        path,
                        OutlineAttachmentMapping {
                            remote_attachment_id: attachment.remote_url.clone(),
                            remote_url: attachment.remote_url.clone(),
                            content_hash: attachment.content_hash.clone(),
                            owner_remote_document_id: candidate.remote_document_id.clone(),
                        },
                    )
                })
            })
            .collect();
        state.documents.insert(
            source_identity,
            OutlineDocumentMapping {
                source_path: candidate.local_path.clone(),
                source_document_id: document.source_document_id.clone(),
                remote_document_id: candidate.remote_document_id.clone(),
                last_published_content_hash: content_hash(&current.text),
                last_published_title: current.title.clone(),
                remote_parent_id: current.parent_document_id.clone(),
                last_observed_remote: Some(remote_snapshot(&current)),
                pending_create: false,
                pending_archive: false,
                attachments,
            },
        );
        adopted += 1;
    }
    Ok(adopted)
}

fn resolve_adoption_remote(
    api: &dyn OutlineApi,
    collection_id: &str,
    listed: &BTreeMap<String, OutlineRemoteDocument>,
    candidate: &OutlinePulledBinding,
) -> Result<OutlineRemoteDocument, AppError> {
    if let Some(current) = listed.get(&candidate.remote_document_id) {
        return Ok(current.clone());
    }
    match api.document_info_optional(&candidate.remote_document_id)? {
        Some(document)
            if document.collection_id != collection_id
                || document.archived_at.is_some()
                || document.deleted_at.is_some() =>
        {
            Err(AppError::operation(format!(
                "cannot adopt `{}`: remote document `{}` does not belong to active target collection `{collection_id}`",
                candidate.local_path, candidate.remote_document_id
            )))
        }
        Some(_) => Err(AppError::operation(format!(
            "cannot adopt `{}`: remote document `{}` was omitted from the target collection listing; retry after Outline returns a consistent snapshot",
            candidate.local_path, candidate.remote_document_id
        ))),
        None => Err(AppError::operation(format!(
            "cannot adopt `{}`: pulled remote document `{}` is missing",
            candidate.local_path, candidate.remote_document_id
        ))),
    }
}

fn ensure_publish_not_cancelled(is_cancelled: &dyn Fn() -> bool) -> Result<(), AppError> {
    if is_cancelled() {
        return Err(AppError::operation_with_code(
            "cancelled",
            "Outline publication was cancelled; the changes it finished are recorded, and the next run continues from there",
        ));
    }
    Ok(())
}

fn emit_progress(
    on_progress: &mut impl FnMut(&OutlinePublishProgress),
    phase: OutlinePublishPhase,
    processed: usize,
    total: usize,
    current_path: Option<&str>,
) {
    on_progress(&OutlinePublishProgress {
        phase,
        processed,
        total,
        current_path: current_path.map(str::to_string),
    });
}

fn report(
    plan: OutlinePublishPlan,
    publication: &OutlinePublicationPlan,
    dry_run: bool,
    applied: bool,
    adopted_pull_bindings: usize,
    adopted_unmanaged: Vec<OutlineAdoptedDocument>,
) -> OutlinePublishReport {
    let conflicts = plan
        .actions
        .iter()
        .filter(|action| action.kind == OutlinePublishActionKind::Conflict)
        .count();
    OutlinePublishReport {
        dry_run,
        applied,
        conflicts,
        adopted_pull_bindings,
        adopted_unmanaged_documents: adopted_unmanaged,
        diagnostics: publication.diagnostics.clone(),
        link_transform: publication.link_transform.clone(),
        projections: publication
            .documents
            .iter()
            .map(|document| OutlinePublishProjection {
                source_path: document.source_path.clone(),
                content_hash: document.content_hash.clone(),
            })
            .collect(),
        plan,
        collection_provision: None,
        permissions: None,
        gate: None,
        shared_bindings: None,
    }
}

fn content_hash(content: &str) -> String {
    blake3::hash(content.as_bytes()).to_hex().to_string()
}

fn outline_mutation_error(
    profile: &str,
    source_path: &str,
    action: &str,
    endpoint: &str,
    error: &AppError,
) -> AppError {
    AppError::operation(format!(
        "Outline profile `{profile}` failed to {action} `{source_path}` via `{endpoint}`: {error}"
    ))
}

fn validate_created_document(
    profile: &str,
    source_path: &str,
    collection_id: &str,
    parent_document_id: Option<&str>,
    remote: &OutlineRemoteDocument,
    verification: &str,
) -> Result<(), AppError> {
    if remote.collection_id != collection_id
        || remote.parent_document_id.as_deref() != parent_document_id
        || remote.archived_at.is_some()
        || remote.deleted_at.is_some()
    {
        return Err(AppError::operation(format!(
            "Outline profile `{profile}` could not verify create for `{source_path}`: {verification} returned document `{}` outside active target collection `{collection_id}` or under the wrong parent",
            remote.id
        )));
    }
    Ok(())
}

fn remote_snapshot(document: &OutlineRemoteDocument) -> OutlineRemoteSnapshot {
    OutlineRemoteSnapshot {
        content_hash: content_hash(&document.text),
        title: document.title.clone(),
        parent_document_id: document.parent_document_id.clone(),
    }
}

fn attachment_content_type(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" | "md" => "text/plain",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::outline::{
        OutlineDiagnosticKind, OutlinePlannedAttachment, OutlinePlannedDocument,
        SUPPORTED_OUTLINE_VERSION,
    };
    use crate::publish::outline::{OutlineRemoteAttachment, OutlineRemoteDocument};
    use std::cell::RefCell;
    use tempfile::tempdir;

    #[derive(Default)]
    struct MockApi {
        documents: RefCell<BTreeMap<String, OutlineRemoteDocument>>,
        mutations: RefCell<Vec<String>>,
        info_calls: RefCell<Vec<String>>,
        fail_next_create: RefCell<bool>,
        /// Apply the next move but fail its reply, as an unreadable answer.
        fail_next_move_reply: RefCell<bool>,
        next_create_collection_override: RefCell<Option<String>>,
        next_create_id_override: RefCell<Option<String>>,
        normalize_markdown: bool,
        /// Attachment bodies by URL, for downloads.
        attachment_bodies: RefCell<BTreeMap<String, Vec<u8>>>,
        downloads: RefCell<Vec<String>>,
    }

    impl MockApi {
        fn stored_text(&self, text: &str) -> String {
            if self.normalize_markdown {
                format!("{}\n", text.trim_end())
            } else {
                text.to_string()
            }
        }
    }

    impl OutlineApi for MockApi {
        fn list_collection_documents(
            &self,
            collection_id: &str,
        ) -> Result<Vec<OutlineRemoteDocument>, AppError> {
            Ok(self
                .documents
                .borrow()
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
                .borrow()
                .get(id)
                .cloned()
                .ok_or_else(|| AppError::operation("missing mock document"))
        }

        fn document_info_optional(
            &self,
            id: &str,
        ) -> Result<Option<OutlineRemoteDocument>, AppError> {
            self.info_calls.borrow_mut().push(id.to_string());
            Ok(self.documents.borrow().get(id).cloned())
        }

        fn create_document(
            &self,
            id: &str,
            collection_id: &str,
            parent_document_id: Option<&str>,
            title: &str,
            text: &str,
        ) -> Result<OutlineRemoteDocument, AppError> {
            self.mutations.borrow_mut().push(format!("create:{title}"));
            if self.fail_next_create.replace(false) {
                return Err(AppError::operation("interrupted create"));
            }
            let document = OutlineRemoteDocument {
                id: self
                    .next_create_id_override
                    .borrow_mut()
                    .take()
                    .unwrap_or_else(|| id.to_string()),
                title: title.to_string(),
                text: self.stored_text(text),
                collection_id: self
                    .next_create_collection_override
                    .borrow_mut()
                    .take()
                    .unwrap_or_else(|| collection_id.to_string()),
                parent_document_id: parent_document_id.map(str::to_string),
                archived_at: None,
                deleted_at: None,
                revision: None,
                updated_at: None,
            };
            self.documents
                .borrow_mut()
                .insert(document.id.clone(), document.clone());
            Ok(document)
        }

        fn update_document(
            &self,
            id: &str,
            title: &str,
            text: &str,
        ) -> Result<OutlineRemoteDocument, AppError> {
            self.mutations.borrow_mut().push(format!("update:{title}"));
            let mut documents = self.documents.borrow_mut();
            let document = documents
                .get_mut(id)
                .ok_or_else(|| AppError::operation("missing mock document"))?;
            document.title = title.to_string();
            document.text = self.stored_text(text);
            Ok(document.clone())
        }

        fn move_document(
            &self,
            id: &str,
            _collection_id: &str,
            parent_document_id: Option<&str>,
        ) -> Result<OutlineRemoteDocument, AppError> {
            self.mutations.borrow_mut().push(format!("move:{id}"));
            let mut documents = self.documents.borrow_mut();
            let document = documents
                .get_mut(id)
                .ok_or_else(|| AppError::operation("missing mock document"))?;
            document.parent_document_id = parent_document_id.map(str::to_string);
            if self.fail_next_move_reply.replace(false) {
                return Err(AppError::operation("Outline returned malformed JSON"));
            }
            Ok(document.clone())
        }

        fn archive_document(&self, id: &str) -> Result<OutlineRemoteDocument, AppError> {
            self.mutations.borrow_mut().push(format!("archive:{id}"));
            let mut documents = self.documents.borrow_mut();
            let document = documents
                .get_mut(id)
                .ok_or_else(|| AppError::operation("missing mock document"))?;
            document.archived_at = Some("now".to_string());
            Ok(document.clone())
        }

        fn upload_attachment(
            &self,
            document_id: &str,
            name: &str,
            _content_type: &str,
            _bytes: &[u8],
        ) -> Result<OutlineRemoteAttachment, AppError> {
            self.mutations.borrow_mut().push(format!("upload:{name}"));
            Ok(OutlineRemoteAttachment {
                id: format!("attachment-{name}"),
                url: format!(
                    "https://outline.test/api/attachments.redirect?id={document_id}-{name}"
                ),
            })
        }

        fn download_attachment(
            &self,
            url: &str,
            max_bytes: usize,
        ) -> Result<super::super::OutlineDownloadedAttachment, AppError> {
            self.downloads.borrow_mut().push(url.to_string());
            let bytes = self
                .attachment_bodies
                .borrow()
                .get(url)
                .cloned()
                .ok_or_else(|| AppError::operation("missing mock attachment"))?;
            if bytes.len() > max_bytes {
                return Err(AppError::operation("attachment exceeds the download limit"));
            }
            Ok(super::super::OutlineDownloadedAttachment {
                bytes,
                content_type: None,
            })
        }
    }

    fn document(
        path: &str,
        title: &str,
        content: &str,
        parent: Option<&str>,
    ) -> OutlinePlannedDocument {
        OutlinePlannedDocument {
            source_path: path.to_string(),
            source_document_id: format!("cache-{path}"),
            title: title.to_string(),
            archive_path: format!("Wiki/{title}.md"),
            parent_source_path: parent.map(str::to_string),
            content_hash: content_hash(content),
            content: content.to_string(),
        }
    }

    fn plan(documents: Vec<OutlinePlannedDocument>) -> OutlinePublicationPlan {
        OutlinePublicationPlan {
            collection_title: "Wiki".to_string(),
            collection_directory: "Wiki".to_string(),
            outline_version: SUPPORTED_OUTLINE_VERSION.to_string(),
            documents,
            attachments: Vec::new(),
            diagnostics: Vec::new(),
            link_transform: None,
        }
    }

    #[test]
    fn publication_is_idempotent_updates_moves_and_archives() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let initial = plan(vec![
            document("Projects.md", "Projects", "parent", None),
            document(
                "Projects/Child.md",
                "Projects/Child",
                "child",
                Some("Projects.md"),
            ),
        ]);
        let first = publish_outline(&paths, &api, "wiki", "collection", &initial, false, false)
            .expect("initial publication");
        assert!(first.applied);
        assert_eq!(
            api.mutations.borrow().as_slice(),
            ["create:Projects", "create:Projects/Child"]
        );
        assert_eq!(api.info_calls.borrow().len(), 2);

        api.mutations.borrow_mut().clear();
        api.info_calls.borrow_mut().clear();
        publish_outline(&paths, &api, "wiki", "collection", &initial, false, false)
            .expect("idempotent publication");
        assert!(api.mutations.borrow().is_empty());
        assert!(api.info_calls.borrow().is_empty());

        let mut moved = document("Moved.md", "Moved", "child changed", None);
        moved.source_document_id = "cache-Projects/Child.md".to_string();
        let changed = plan(vec![moved]);
        api.mutations.borrow_mut().clear();
        publish_outline(&paths, &api, "wiki", "collection", &changed, false, false)
            .expect("changed publication");
        let mutations = api.mutations.borrow();
        assert!(mutations.iter().any(|entry| entry.starts_with("move:")));
        assert!(mutations.iter().any(|entry| entry == "update:Moved"));
        assert!(mutations.iter().any(|entry| entry.starts_with("archive:")));
    }

    #[test]
    fn profiles_and_collections_scope_remote_ids_and_parent_hierarchy() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let publication = plan(vec![
            document("Root.md", "Root", "root", None),
            document("Root/Child.md", "Child", "child", Some("Root.md")),
        ]);

        publish_outline(
            &paths,
            &api,
            "players",
            "collection-a",
            &publication,
            false,
            false,
        )
        .expect("first profile publication");
        publish_outline(
            &paths,
            &api,
            "chronicles",
            "collection-b",
            &publication,
            false,
            false,
        )
        .expect("second profile publication");

        let first = load_outline_state(&paths, "players", "collection-a").expect("first state");
        let second =
            load_outline_state(&paths, "chronicles", "collection-b").expect("second state");
        let first_ids = first
            .documents
            .values()
            .map(|mapping| mapping.remote_document_id.as_str())
            .collect::<BTreeSet<_>>();
        let second_ids = second
            .documents
            .values()
            .map(|mapping| mapping.remote_document_id.as_str())
            .collect::<BTreeSet<_>>();
        assert!(first_ids.is_disjoint(&second_ids));

        let second_root = second
            .documents
            .values()
            .find(|mapping| mapping.source_path == "Root.md")
            .expect("second root");
        let second_child = second
            .documents
            .values()
            .find(|mapping| mapping.source_path == "Root/Child.md")
            .expect("second child");
        assert_eq!(
            second_child.remote_parent_id.as_deref(),
            Some(second_root.remote_document_id.as_str())
        );
        let documents = api.documents.borrow();
        assert!(documents.values().all(|document| {
            document.parent_document_id.is_none()
                || documents.contains_key(
                    document
                        .parent_document_id
                        .as_deref()
                        .expect("checked parent"),
                )
        }));
    }

    #[test]
    fn corrupted_cross_collection_mapping_recovers_without_manual_state_edits() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let publication = plan(vec![document("Home.md", "Home", "home", None)]);
        publish_outline(
            &paths,
            &api,
            "old-profile",
            "old-collection",
            &publication,
            false,
            false,
        )
        .expect("old publication");
        let old_state =
            load_outline_state(&paths, "old-profile", "old-collection").expect("old state");
        let old_id = old_state
            .documents
            .values()
            .next()
            .expect("old mapping")
            .remote_document_id
            .clone();
        api.documents
            .borrow_mut()
            .get_mut(&old_id)
            .expect("old remote")
            .deleted_at = Some("2026-08-25T22:44:45Z".to_string());

        let mut lock = lock_outline_state(&paths, "chronicles").expect("new state lock");
        let mut corrupted =
            super::super::OutlinePublishState::empty("chronicles", "new-collection");
        corrupted.documents = old_state
            .documents
            .iter()
            .map(|(identity, mapping)| (identity.clone(), mapping.clone()))
            .collect();
        lock.save(&mut corrupted).expect("corrupted state fixture");
        drop(lock);

        let dry_run = publish_outline(
            &paths,
            &api,
            "chronicles",
            "new-collection",
            &publication,
            true,
            false,
        )
        .expect("recoverable dry run");
        assert_eq!(dry_run.conflicts, 0);
        let recovery = dry_run
            .plan
            .actions
            .iter()
            .find(|action| action.source_path.as_deref() == Some("Home.md"))
            .expect("recovery action");
        assert_eq!(recovery.kind, OutlinePublishActionKind::Create);
        assert_ne!(
            recovery.remote_document_id.as_deref(),
            Some(old_id.as_str())
        );

        publish_outline(
            &paths,
            &api,
            "chronicles",
            "new-collection",
            &publication,
            false,
            false,
        )
        .expect("automatic recovery");
        let recovered =
            load_outline_state(&paths, "chronicles", "new-collection").expect("recovered state");
        let mapping = recovered.documents.values().next().expect("new mapping");
        assert_ne!(mapping.remote_document_id, old_id);
        assert!(!mapping.pending_create);
        assert_eq!(
            api.documents.borrow()[&mapping.remote_document_id].collection_id,
            "new-collection"
        );
        assert_eq!(
            load_outline_state(&paths, "old-profile", "old-collection")
                .expect("old state remains")
                .documents,
            old_state.documents
        );
    }

    #[test]
    fn explicit_adoption_rejects_cross_collection_or_deleted_ownership() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        api.documents.borrow_mut().insert(
            "foreign".to_string(),
            OutlineRemoteDocument {
                id: "foreign".to_string(),
                title: "Home".to_string(),
                text: "home".to_string(),
                collection_id: "old-collection".to_string(),
                parent_document_id: None,
                archived_at: None,
                deleted_at: Some("now".to_string()),
                revision: None,
                updated_at: None,
            },
        );
        let options = OutlinePublishOptions {
            shared_bindings: false,
            adopt_unmanaged: false,
            adopt_pull_bindings: vec![OutlinePulledBinding {
                local_path: "Home.md".to_string(),
                remote_document_id: "foreign".to_string(),
                last_remote_source_hash: content_hash("home"),
                last_remote_title: "Home".to_string(),
                last_remote_parent_id: None,
                attachments: Vec::new(),
            }],
        };

        let error = publish_outline_with_options_and_progress(
            &paths,
            &api,
            "chronicles",
            "new-collection",
            &plan(vec![document("Home.md", "Home", "home", None)]),
            true,
            &OutlineConflictPolicy::abort(),
            &options,
            |_| {},
        )
        .expect_err("foreign adoption must fail");
        assert!(error
            .message()
            .contains("does not belong to active target collection"));
    }

    #[test]
    fn established_missing_remote_document_remains_a_fail_closed_conflict() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let publication = plan(vec![document("Home.md", "Home", "home", None)]);
        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("initial publication");
        api.documents.borrow_mut().clear();

        let report = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("conflict report");
        assert_eq!(report.conflicts, 1);
        assert_eq!(
            report.plan.actions[0]
                .conflict
                .as_ref()
                .expect("conflict detail")
                .kind,
            super::super::OutlineConflictKind::MissingRemoteDocument
        );
        assert!(!report.applied);
    }

    #[test]
    fn uncommitted_foreign_create_result_stays_pending_and_rotates_safely() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        api.next_create_collection_override
            .replace(Some("foreign-collection".to_string()));
        let publication = plan(vec![document("Home.md", "Home", "home", None)]);

        let error = publish_outline(
            &paths,
            &api,
            "chronicles",
            "target-collection",
            &publication,
            false,
            false,
        )
        .expect_err("foreign create response must not finalize state");
        assert!(error.message().contains("could not verify create"));
        let pending =
            load_outline_state(&paths, "chronicles", "target-collection").expect("pending state");
        let colliding_id = pending
            .documents
            .values()
            .next()
            .expect("pending mapping")
            .remote_document_id
            .clone();
        assert!(pending
            .documents
            .values()
            .all(|mapping| mapping.pending_create));

        publish_outline(
            &paths,
            &api,
            "chronicles",
            "target-collection",
            &publication,
            false,
            false,
        )
        .expect("retry rotates the uncommitted foreign ID");
        let completed =
            load_outline_state(&paths, "chronicles", "target-collection").expect("completed state");
        let mapping = completed.documents.values().next().expect("mapping");
        assert_ne!(mapping.remote_document_id, colliding_id);
        assert!(!mapping.pending_create);
        assert_eq!(
            api.documents.borrow()[&mapping.remote_document_id].collection_id,
            "target-collection"
        );
    }

    #[test]
    fn successful_create_uses_the_verified_server_returned_id() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        api.next_create_id_override
            .replace(Some("server-authoritative-id".to_string()));

        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &plan(vec![document("Home.md", "Home", "home", None)]),
            false,
            false,
        )
        .expect("publication");

        let state = load_outline_state(&paths, "wiki", "collection").expect("state");
        assert_eq!(
            state
                .documents
                .values()
                .next()
                .expect("mapping")
                .remote_document_id,
            "server-authoritative-id"
        );
    }

    #[test]
    fn explicit_pull_adoption_updates_the_existing_remote_document_without_duplication() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let remote = OutlineRemoteDocument {
            id: "remote-home".to_string(),
            title: "Home".to_string(),
            text: "pulled baseline".to_string(),
            collection_id: "collection".to_string(),
            parent_document_id: None,
            archived_at: None,
            deleted_at: None,
            revision: None,
            updated_at: None,
        };
        let api = MockApi::default();
        api.documents
            .borrow_mut()
            .insert(remote.id.clone(), remote.clone());
        let publication = plan(vec![document(
            "Imported/Home.md",
            "Home",
            "local edit",
            None,
        )]);
        let options = OutlinePublishOptions {
            shared_bindings: false,
            adopt_unmanaged: false,
            adopt_pull_bindings: vec![OutlinePulledBinding {
                local_path: "Imported/Home.md".to_string(),
                remote_document_id: remote.id.clone(),
                last_remote_source_hash: content_hash(&remote.text),
                last_remote_title: remote.title.clone(),
                last_remote_parent_id: None,
                attachments: Vec::new(),
            }],
        };

        let dry_run = publish_outline_with_options_and_progress(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            true,
            &OutlineConflictPolicy::abort(),
            &options,
            |_| {},
        )
        .expect("adoption dry run");
        assert_eq!(dry_run.adopted_pull_bindings, 1);
        assert!(!paths.vulcan_dir().join("publish").exists());

        let applied = publish_outline_with_options_and_progress(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            &OutlineConflictPolicy::abort(),
            &options,
            |_| {},
        )
        .expect("adopt and publish local edit");
        assert!(applied.applied);
        assert_eq!(applied.adopted_pull_bindings, 1);
        assert_eq!(api.mutations.borrow().as_slice(), ["update:Home"]);
        assert_eq!(api.documents.borrow().len(), 1);
        assert_eq!(api.documents.borrow()["remote-home"].text, "local edit");
        let state = load_outline_state(&paths, "wiki", "collection").expect("publish state");
        assert_eq!(state.documents.len(), 1);
        assert_eq!(
            state.documents.values().next().unwrap().remote_document_id,
            "remote-home"
        );
    }

    #[test]
    fn an_adoption_map_follows_notes_moved_after_the_pull() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let remote = OutlineRemoteDocument {
            id: "remote-home".to_string(),
            title: "Home".to_string(),
            text: "pulled baseline".to_string(),
            collection_id: "collection".to_string(),
            parent_document_id: None,
            archived_at: None,
            deleted_at: None,
            revision: None,
            updated_at: None,
        };
        let api = MockApi::default();
        api.documents
            .borrow_mut()
            .insert(remote.id.clone(), remote.clone());
        // Pulled into the inbox, then moved into the world folder.
        let pulled = vec![OutlinePulledBinding {
            local_path: "_inbox/outline/Home.md".to_string(),
            remote_document_id: remote.id.clone(),
            last_remote_source_hash: content_hash(&remote.text),
            last_remote_title: remote.title.clone(),
            last_remote_parent_id: None,
            // Its image was moved out of the pull's attachment folder too.
            attachments: vec![crate::pull::outline::OutlinePulledAttachmentBinding {
                local_path: "_inbox/outline/_attachments/logo.png".to_string(),
                remote_url: "/api/attachments.redirect?id=logo".to_string(),
                content_hash: blake3::hash(b"png").to_hex().to_string(),
            }],
        }];
        let mut publication = plan(vec![document(
            "Worlds/Home.md",
            "Home",
            "moved ![logo](uploads/hash/logo.png)",
            None,
        )]);
        publication.attachments.push(OutlinePlannedAttachment {
            source_path: "assets/logo.png".to_string(),
            archive_path: "Wiki/uploads/hash/logo.png".to_string(),
            content_hash: blake3::hash(b"png").to_hex().to_string(),
            size: 3,
        });

        // Without the map the moved note is not adopted and would be created.
        let unmapped = publish_outline_with_options_and_progress(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            true,
            &OutlineConflictPolicy::abort(),
            &OutlinePublishOptions {
                shared_bindings: false,
                adopt_unmanaged: false,
                adopt_pull_bindings: pulled.clone(),
            },
            |_| {},
        )
        .expect("unmapped dry run");
        assert_eq!(unmapped.adopted_pull_bindings, 0);

        let map = crate::pull::outline::parse_outline_adoption_map("remote-home Worlds/Home.md")
            .expect("map");
        let options = OutlinePublishOptions {
            shared_bindings: false,
            adopt_unmanaged: false,
            adopt_pull_bindings: crate::pull::outline::remap_outline_pulled_bindings(pulled, &map)
                .expect("remap"),
        };
        let applied = publish_outline_with_options_and_progress(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            &OutlineConflictPolicy::abort(),
            &options,
            |_| {},
        )
        .expect("adopt moved note");
        assert_eq!(applied.adopted_pull_bindings, 1);
        // Updated in place, and the moved image reuses the pulled upload.
        assert_eq!(api.mutations.borrow().as_slice(), ["update:Home"]);
        assert_eq!(api.documents.borrow().len(), 1);
        assert_eq!(
            api.documents.borrow()["remote-home"].text,
            "moved ![logo](/api/attachments.redirect?id=logo)"
        );
    }

    #[test]
    fn a_remote_edit_after_adoption_is_a_conflict_never_overwritten() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let remote = OutlineRemoteDocument {
            id: "remote-guide".to_string(),
            title: "Guide".to_string(),
            text: "pulled".to_string(),
            collection_id: "collection".to_string(),
            parent_document_id: None,
            archived_at: None,
            deleted_at: None,
            revision: None,
            updated_at: None,
        };
        let api = MockApi::default();
        api.documents
            .borrow_mut()
            .insert(remote.id.clone(), remote.clone());
        let options = OutlinePublishOptions {
            shared_bindings: false,
            adopt_unmanaged: false,
            adopt_pull_bindings: vec![OutlinePulledBinding {
                local_path: "Guide.md".to_string(),
                remote_document_id: remote.id.clone(),
                last_remote_source_hash: content_hash(&remote.text),
                last_remote_title: remote.title.clone(),
                last_remote_parent_id: None,
                attachments: Vec::new(),
            }],
        };
        publish_outline_with_options_and_progress(
            &paths,
            &api,
            "wiki",
            "collection",
            &plan(vec![document("Guide.md", "Guide", "eric's version", None)]),
            false,
            &OutlineConflictPolicy::abort(),
            &options,
            |_| {},
        )
        .expect("adopt and publish");

        // A player edits the page in Outline; Eric edits the note too.
        api.documents
            .borrow_mut()
            .get_mut("remote-guide")
            .expect("remote")
            .text = "a player's edit".to_string();
        api.mutations.borrow_mut().clear();
        let next = plan(vec![document(
            "Guide.md",
            "Guide",
            "eric's next version",
            None,
        )]);
        for dry_run in [true, false] {
            let report = publish_outline(&paths, &api, "wiki", "collection", &next, dry_run, false)
                .expect("conflict report");
            assert_eq!(report.conflicts, 1);
            assert!(!report.applied);
        }
        assert!(api.mutations.borrow().is_empty());
        assert_eq!(
            api.documents.borrow()["remote-guide"].text,
            "a player's edit"
        );
    }

    #[test]
    fn creates_report_requested_ids_not_known_ones() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let nested = plan(vec![
            document("Parent.md", "Parent", "parent", None),
            document("Child.md", "Child", "child", Some("Parent.md")),
        ]);
        let preview = publish_outline(&paths, &api, "wiki", "collection", &nested, true, false)
            .expect("dry run");
        for action in &preview.plan.actions {
            assert_eq!(action.kind, OutlinePublishActionKind::Create);
            assert_eq!(action.remote_document_id, None, "{action:?}");
            assert!(action.requested_remote_document_id.is_some(), "{action:?}");
            assert_eq!(action.desired_parent_remote_id, None, "{action:?}");
        }
        publish_outline(&paths, &api, "wiki", "collection", &nested, false, false)
            .expect("publication");
        let documents = api.documents.borrow();
        let parent = documents
            .values()
            .find(|remote| remote.title == "Parent")
            .expect("parent");
        let child = documents
            .values()
            .find(|remote| remote.title == "Child")
            .expect("child");
        assert_eq!(
            child.parent_document_id.as_deref(),
            Some(parent.id.as_str())
        );
    }

    #[test]
    fn an_adopted_remote_result_becomes_the_new_baseline() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let nested = plan(vec![
            document("Parent.md", "Parent", "parent", None),
            document("Child.md", "Child", "child", Some("Parent.md")),
        ]);
        publish_outline(&paths, &api, "wiki", "collection", &nested, false, false)
            .expect("first publication");
        let child_id = api
            .documents
            .borrow()
            .values()
            .find(|remote| remote.title == "Child")
            .map(|remote| remote.id.clone())
            .expect("child");
        // An interrupted run moved the child without recording it.
        api.documents
            .borrow_mut()
            .get_mut(&child_id)
            .expect("child")
            .parent_document_id = None;
        let flat = plan(vec![
            document("Parent.md", "Parent", "parent", None),
            document("Child.md", "Child", "child", None),
        ]);
        let adopted = publish_outline(&paths, &api, "wiki", "collection", &flat, false, false)
            .expect("adopt");
        assert!(adopted
            .plan
            .actions
            .iter()
            .any(|action| { action.kind == OutlinePublishActionKind::AdoptRemoteResult }));
        let kind_of_child = |report: &OutlinePublishReport| {
            report
                .plan
                .actions
                .iter()
                .find(|action| action.source_path.as_deref() == Some("Child.md"))
                .map(|action| action.kind)
        };
        let after = publish_outline(&paths, &api, "wiki", "collection", &flat, true, false)
            .expect("dry run");
        assert_eq!(
            kind_of_child(&after),
            Some(OutlinePublishActionKind::Unchanged)
        );
        let back = publish_outline(&paths, &api, "wiki", "collection", &nested, true, false)
            .expect("dry run");
        assert_eq!(kind_of_child(&back), Some(OutlinePublishActionKind::Move));
    }

    #[test]
    fn a_remote_move_that_matches_the_local_one_is_not_a_conflict() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &plan(vec![
                document("Parent.md", "Parent", "parent", None),
                document("Child.md", "Child", "child", Some("Parent.md")),
            ]),
            false,
            false,
        )
        .expect("first publication");
        // An earlier run moved the child to the top but never recorded it.
        let child_id = api
            .documents
            .borrow()
            .values()
            .find(|remote| remote.title == "Child")
            .map(|remote| remote.id.clone())
            .expect("child");
        api.documents
            .borrow_mut()
            .get_mut(&child_id)
            .expect("child")
            .parent_document_id = None;

        let flat_and_edited = plan(vec![
            document("Parent.md", "Parent", "parent", None),
            document("Child.md", "Child", "child edited", None),
        ]);
        let report = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &flat_and_edited,
            true,
            false,
        )
        .expect("dry run");
        let child = report
            .plan
            .actions
            .iter()
            .find(|action| action.source_path.as_deref() == Some("Child.md"))
            .expect("child action");
        assert_eq!(child.kind, OutlinePublishActionKind::Update, "{child:?}");

        // A remote move somewhere else is still protected.
        api.documents
            .borrow_mut()
            .get_mut(&child_id)
            .expect("child")
            .parent_document_id = Some("elsewhere".to_string());
        let report = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &flat_and_edited,
            true,
            false,
        )
        .expect("dry run");
        assert!(report.plan.actions.iter().any(|action| {
            action.source_path.as_deref() == Some("Child.md")
                && action.kind == OutlinePublishActionKind::Conflict
        }));
    }

    #[test]
    fn a_move_whose_reply_is_unreadable_is_recorded_when_it_was_applied() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let nested = plan(vec![
            document("Parent.md", "Parent", "parent", None),
            document("Child.md", "Child", "child", Some("Parent.md")),
        ]);
        publish_outline(&paths, &api, "wiki", "collection", &nested, false, false)
            .expect("first publication");
        let flat = plan(vec![
            document("Parent.md", "Parent", "parent", None),
            document("Child.md", "Child", "child", None),
        ]);
        *api.fail_next_move_reply.borrow_mut() = true;
        publish_outline(&paths, &api, "wiki", "collection", &flat, false, false)
            .expect("the applied move is read back and recorded");
        let next = publish_outline(&paths, &api, "wiki", "collection", &flat, true, false)
            .expect("dry run");
        assert!(
            next.plan
                .actions
                .iter()
                .all(|action| action.kind == OutlinePublishActionKind::Unchanged),
            "{:?}",
            next.plan.actions
        );
    }

    #[test]
    fn actions_report_the_planned_title_and_a_differing_remote_title() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &plan(vec![
                document("Campaigns.md", "Campaigns", "index", None),
                document("Other.md", "Other", "other", None),
            ]),
            false,
            false,
        )
        .expect("first publication");
        let report = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &plan(vec![
                document("Campaigns.md", "Kampagnen", "index", None),
                document("Other.md", "Other", "other edited", None),
            ]),
            true,
            false,
        )
        .expect("dry run");
        let action = |path: &str| {
            report
                .plan
                .actions
                .iter()
                .find(|action| action.source_path.as_deref() == Some(path))
                .unwrap_or_else(|| panic!("{path} action"))
        };
        assert_eq!(action("Campaigns.md").title.as_deref(), Some("Kampagnen"));
        assert_eq!(
            action("Campaigns.md").remote_title.as_deref(),
            Some("Campaigns")
        );
        assert_eq!(action("Other.md").title.as_deref(), Some("Other"));
        assert_eq!(action("Other.md").remote_title, None);
    }

    #[test]
    fn a_refused_publication_lists_its_blocking_diagnostics() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let mut publication = plan(vec![document("Home.md", "Home", "home", None)]);
        publication.diagnostics.push(OutlineDiagnostic {
            kind: crate::export::outline::OutlineDiagnosticKind::Collision,
            source_path: Some("Places/Places.md".to_string()),
            target: Some("Wiki/Places.md".to_string()),
            line: None,
            column: None,
            byte_offset: None,
            policy: None,
            excluded_target_policy: None,
            action: None,
            message: "two notes publish to the same document".to_string(),
        });
        let error = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            true,
            false,
        )
        .expect_err("refused");
        let message = error.to_string();
        assert!(
            message.contains("1 blocking export diagnostic"),
            "{message}"
        );
        assert!(
            message.contains("collision Places/Places.md -> Wiki/Places.md: two notes"),
            "{message}"
        );
        assert!(message.contains("config.local.toml"), "{message}");
        assert!(api.mutations.borrow().is_empty());
    }

    #[test]
    fn a_create_next_to_an_unmanaged_document_with_its_title_is_a_conflict() {
        // A device without this profile's state would otherwise duplicate
        // every document it published before.
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let existing = OutlineRemoteDocument {
            id: "published-elsewhere".to_string(),
            title: "Home".to_string(),
            text: "published from another device".to_string(),
            collection_id: "collection".to_string(),
            parent_document_id: None,
            archived_at: None,
            deleted_at: None,
            revision: None,
            updated_at: None,
        };
        api.documents
            .borrow_mut()
            .insert(existing.id.clone(), existing.clone());
        let publication = plan(vec![
            document("Home.md", "Home", "local", None),
            document("Other.md", "Other", "other", None),
        ]);

        let dry = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            true,
            false,
        )
        .expect("dry run");
        assert_eq!(dry.conflicts, 1);
        let conflict = dry
            .plan
            .actions
            .iter()
            .find(|action| action.kind == OutlinePublishActionKind::Conflict)
            .expect("conflict action");
        assert_eq!(conflict.source_path.as_deref(), Some("Home.md"));
        assert!(
            conflict.reason.contains("published-elsewhere"),
            "{}",
            conflict.reason
        );
        assert_eq!(
            conflict.conflict.as_ref().map(|detail| detail.kind),
            Some(super::super::OutlineConflictKind::UnmanagedRemoteDuplicate)
        );

        let live = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("live run reports the conflict");
        assert!(!live.applied);
        assert_eq!(api.documents.borrow().len(), 1, "nothing was created");

        // Overwriting the conflict creates the second document deliberately.
        let forced = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            true,
        )
        .expect("forced run");
        assert!(forced.applied);
        assert_eq!(forced.plan.overwritten_conflicts, 1);
        assert_eq!(
            api.documents
                .borrow()
                .values()
                .filter(|document| document.title == "Home")
                .count(),
            2
        );
    }

    #[test]
    fn children_of_a_duplicate_are_matched_under_the_existing_document() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        for (id, title, parent) in [
            ("remote-campaigns", "Campaigns", None),
            ("remote-main", "Main", Some("remote-campaigns")),
        ] {
            api.documents.borrow_mut().insert(
                id.to_string(),
                OutlineRemoteDocument {
                    id: id.to_string(),
                    title: title.to_string(),
                    text: "x".to_string(),
                    collection_id: "collection".to_string(),
                    parent_document_id: parent.map(str::to_string),
                    archived_at: None,
                    deleted_at: None,
                    revision: None,
                    updated_at: None,
                },
            );
        }
        let publication = plan(vec![
            document("Campaigns.md", "Campaigns", "c", None),
            document("Campaigns/Main.md", "Main", "m", Some("Campaigns.md")),
            document("Campaigns/New.md", "New", "n", Some("Campaigns.md")),
        ]);
        let report = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            true,
            false,
        )
        .expect("dry run");
        let kinds = report
            .plan
            .actions
            .iter()
            .map(|action| (action.source_path.clone().unwrap_or_default(), action.kind))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(kinds["Campaigns.md"], OutlinePublishActionKind::Conflict);
        assert_eq!(
            kinds["Campaigns/Main.md"],
            OutlinePublishActionKind::Conflict
        );
        assert_eq!(kinds["Campaigns/New.md"], OutlinePublishActionKind::Create);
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

    #[test]
    fn adopt_unmanaged_takes_over_matching_documents_and_updates_only_what_differs() {
        // The state a device without mappings sees: everything it would
        // publish is already there, unmanaged.
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        for document in [
            remote("remote-campaigns", "Campaigns", "same", None),
            remote("remote-main", "Main", "old text", Some("remote-campaigns")),
        ] {
            api.documents
                .borrow_mut()
                .insert(document.id.clone(), document);
        }
        let publication = plan(vec![
            document("Campaigns.md", "Campaigns", "same", None),
            document(
                "Campaigns/Main.md",
                "Main",
                "new text",
                Some("Campaigns.md"),
            ),
            document("Campaigns/New.md", "New", "brand new", Some("Campaigns.md")),
        ]);
        let options = OutlinePublishOptions {
            shared_bindings: false,
            adopt_unmanaged: true,
            ..OutlinePublishOptions::default()
        };
        let run = |dry_run| {
            publish_outline_with_options_and_progress(
                &paths,
                &api,
                "wiki",
                "collection",
                &publication,
                dry_run,
                &OutlineConflictPolicy::abort(),
                &options,
                |_| {},
            )
            .expect("publication")
        };

        let dry = run(true);
        assert_eq!(dry.conflicts, 0);
        assert_eq!(
            dry.adopted_unmanaged_documents
                .iter()
                .map(|adopted| (
                    adopted.source_path.as_str(),
                    adopted.remote_document_id.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                ("Campaigns.md", "remote-campaigns"),
                ("Campaigns/Main.md", "remote-main")
            ]
        );
        let kinds = dry
            .plan
            .actions
            .iter()
            .map(|action| (action.source_path.clone().unwrap_or_default(), action.kind))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(kinds["Campaigns.md"], OutlinePublishActionKind::Unchanged);
        assert_eq!(kinds["Campaigns/Main.md"], OutlinePublishActionKind::Update);
        assert_eq!(kinds["Campaigns/New.md"], OutlinePublishActionKind::Create);
        assert!(
            api.mutations.borrow().is_empty(),
            "a dry run changes nothing"
        );

        let live = run(false);
        assert!(live.applied);
        let documents = api.documents.borrow();
        assert_eq!(documents.len(), 3, "only the new note was created");
        assert_eq!(documents["remote-main"].text, "new text");
        drop(documents);
        // The adoption is durable: a plain run afterwards has nothing to do.
        let again = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            true,
            false,
        )
        .expect("rerun");
        assert!(again
            .plan
            .actions
            .iter()
            .all(|action| action.kind == OutlinePublishActionKind::Unchanged));
    }

    #[test]
    fn shared_bindings_let_a_second_device_publish_the_same_documents() {
        let api = MockApi::default();
        let publication = plan(vec![
            document("Home.md", "Home", "home", None),
            document("Home/Child.md", "Child", "child", Some("Home.md")),
        ]);
        let options = OutlinePublishOptions {
            shared_bindings: true,
            ..OutlinePublishOptions::default()
        };
        let run = |paths: &VaultPaths, publication: &OutlinePublicationPlan, dry_run| {
            publish_outline_with_options_and_progress(
                paths,
                &api,
                "wiki",
                "collection",
                publication,
                dry_run,
                &OutlineConflictPolicy::abort(),
                &options,
                |_| {},
            )
            .expect("publication")
        };

        let first_device = tempdir().expect("temp dir");
        let first = VaultPaths::new(first_device.path());
        let published = run(&first, &publication, false);
        let shared = published.shared_bindings.expect("shared bindings report");
        assert!(shared.written);
        assert_eq!(shared.path, ".vulcan/bindings/outline/wiki.json");
        // A run with nothing to do leaves the file as it is.
        assert!(
            !run(&first, &publication, false)
                .shared_bindings
                .expect("report")
                .written
        );

        // The second device has the vault (with the committed file) but none
        // of the first device's state.
        let second_device = tempdir().expect("temp dir");
        let second = VaultPaths::new(second_device.path());
        let relative = super::super::outline_shared_bindings_relative_path("wiki");
        fs::create_dir_all(second.vault_root().join(relative.parent().expect("parent")))
            .expect("bindings dir");
        fs::copy(
            first.vault_root().join(&relative),
            second.vault_root().join(&relative),
        )
        .expect("copy bindings");
        let planned = run(&second, &publication, true);
        assert!(planned.shared_bindings.expect("report").loaded);
        assert!(planned
            .plan
            .actions
            .iter()
            .all(|action| action.kind == OutlinePublishActionKind::Unchanged));

        // The baselines travel too: an edit made in Outline is still drift.
        let home_id = planned
            .plan
            .actions
            .iter()
            .find(|action| action.source_path.as_deref() == Some("Home.md"))
            .and_then(|action| action.remote_document_id.clone())
            .expect("home id");
        api.documents
            .borrow_mut()
            .get_mut(&home_id)
            .expect("home document")
            .text = "edited in Outline".to_string();
        let edited = plan(vec![
            document("Home.md", "Home", "home, edited locally", None),
            document("Home/Child.md", "Child", "child", Some("Home.md")),
        ]);
        assert_eq!(run(&second, &edited, true).conflicts, 1);
        assert_eq!(api.documents.borrow().len(), 2, "nothing was duplicated");
    }

    #[test]
    fn adopt_unmanaged_reuses_the_attachments_a_document_already_references() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        fs::create_dir_all(temp.path().join("assets")).expect("assets");
        fs::write(temp.path().join("assets/logo.png"), b"png").expect("logo");
        fs::write(temp.path().join("assets/map.png"), b"new map").expect("map");
        let api = MockApi::default();
        let logo_url = "/api/attachments.redirect?id=logo";
        let old_map_url = "/api/attachments.redirect?id=old-map";
        api.documents.borrow_mut().insert(
            "remote-home".to_string(),
            remote(
                "remote-home",
                "Home",
                &format!("![logo]({logo_url}) ![map]({old_map_url})"),
                None,
            ),
        );
        api.attachment_bodies
            .borrow_mut()
            .insert(logo_url.to_string(), b"png".to_vec());
        api.attachment_bodies
            .borrow_mut()
            .insert(old_map_url.to_string(), b"old map".to_vec());
        let mut publication = plan(vec![document(
            "Home.md",
            "Home",
            "![logo](uploads/a/logo.png) ![map](uploads/b/map.png)",
            None,
        )]);
        for (path, archive, bytes) in [
            ("assets/logo.png", "Wiki/uploads/a/logo.png", &b"png"[..]),
            ("assets/map.png", "Wiki/uploads/b/map.png", &b"new map"[..]),
        ] {
            publication.attachments.push(OutlinePlannedAttachment {
                source_path: path.to_string(),
                archive_path: archive.to_string(),
                content_hash: blake3::hash(bytes).to_hex().to_string(),
                size: bytes.len() as u64,
            });
        }
        let options = OutlinePublishOptions {
            adopt_unmanaged: true,
            ..OutlinePublishOptions::default()
        };
        let run = |dry_run| {
            publish_outline_with_options_and_progress(
                &paths,
                &api,
                "wiki",
                "collection",
                &publication,
                dry_run,
                &OutlineConflictPolicy::abort(),
                &options,
                |_| {},
            )
            .expect("publication")
        };

        let dry = run(true);
        assert_eq!(dry.adopted_unmanaged_documents.len(), 1);
        assert_eq!(
            dry.adopted_unmanaged_documents[0].attachments,
            ["assets/logo.png"]
        );
        assert!(api.mutations.borrow().is_empty());

        let live = run(false);
        assert_eq!(live.conflicts, 0);
        // The logo is the remote's own attachment; only the changed map uploads.
        assert_eq!(*api.mutations.borrow(), ["upload:map.png", "update:Home"]);
        let text = api.documents.borrow()["remote-home"].text.clone();
        assert!(text.contains(&format!("![logo]({logo_url})")), "{text}");
        assert!(!text.contains(old_map_url), "{text}");
    }

    #[test]
    fn adopt_unmanaged_leaves_ambiguous_matches_as_conflicts() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        for document in [
            remote("first", "Home", "a", None),
            remote("second", "Home", "b", None),
        ] {
            api.documents
                .borrow_mut()
                .insert(document.id.clone(), document);
        }
        let publication = plan(vec![document("Home.md", "Home", "local", None)]);
        let report = publish_outline_with_options_and_progress(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            true,
            &OutlineConflictPolicy::abort(),
            &OutlinePublishOptions {
                shared_bindings: false,
                adopt_unmanaged: true,
                ..OutlinePublishOptions::default()
            },
            |_| {},
        )
        .expect("dry run");
        assert!(report.adopted_unmanaged_documents.is_empty());
        assert_eq!(report.conflicts, 1);
    }

    #[test]
    fn an_unmanaged_document_with_the_title_under_another_parent_is_no_conflict() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let elsewhere = OutlineRemoteDocument {
            id: "elsewhere".to_string(),
            title: "Home".to_string(),
            text: "x".to_string(),
            collection_id: "collection".to_string(),
            parent_document_id: Some("some-parent".to_string()),
            archived_at: None,
            deleted_at: None,
            revision: None,
            updated_at: None,
        };
        api.documents
            .borrow_mut()
            .insert(elsewhere.id.clone(), elsewhere);
        let publication = plan(vec![document("Home.md", "Home", "local", None)]);
        let report = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            true,
            false,
        )
        .expect("dry run");
        assert_eq!(report.conflicts, 0);
        assert_eq!(
            report.plan.actions[0].kind,
            OutlinePublishActionKind::Create
        );
    }

    #[test]
    fn push_never_touches_unmanaged_documents_in_the_same_collection() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        // A document another route pulls (remote-authoritative) lives in the
        // same collection as the pushed notes.
        let foreign = OutlineRemoteDocument {
            id: "remote-gm".to_string(),
            title: "GM Home".to_string(),
            text: "remote authored".to_string(),
            collection_id: "collection".to_string(),
            parent_document_id: None,
            archived_at: None,
            deleted_at: None,
            revision: None,
            updated_at: None,
        };
        api.documents
            .borrow_mut()
            .insert(foreign.id.clone(), foreign.clone());
        let first = plan(vec![
            document("Home.md", "Home", "local", None),
            document("Other.md", "Other", "other", None),
        ]);
        publish_outline(&paths, &api, "wiki", "collection", &first, false, false)
            .expect("first publication");
        // Drop a note: its own document is archived, the foreign one is not.
        let second = plan(vec![document("Home.md", "Home", "local edit", None)]);
        publish_outline(&paths, &api, "wiki", "collection", &second, false, false)
            .expect("second publication");

        let documents = api.documents.borrow();
        assert_eq!(documents["remote-gm"], foreign);
        assert!(api
            .mutations
            .borrow()
            .iter()
            .all(|mutation| !mutation.contains("remote-gm")));
        assert_eq!(
            documents
                .values()
                .filter(|document| document.id != "remote-gm" && document.archived_at.is_none())
                .count(),
            1
        );
    }

    #[test]
    fn explicit_pull_adoption_rejects_remote_drift() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        api.documents.borrow_mut().insert(
            "remote-home".to_string(),
            OutlineRemoteDocument {
                id: "remote-home".to_string(),
                title: "Home".to_string(),
                text: "remote edit".to_string(),
                collection_id: "collection".to_string(),
                parent_document_id: None,
                archived_at: None,
                deleted_at: None,
                revision: None,
                updated_at: None,
            },
        );
        let options = OutlinePublishOptions {
            shared_bindings: false,
            adopt_unmanaged: false,
            adopt_pull_bindings: vec![OutlinePulledBinding {
                local_path: "Imported/Home.md".to_string(),
                remote_document_id: "remote-home".to_string(),
                last_remote_source_hash: content_hash("old baseline"),
                last_remote_title: "Home".to_string(),
                last_remote_parent_id: None,
                attachments: Vec::new(),
            }],
        };
        let error = publish_outline_with_options_and_progress(
            &paths,
            &api,
            "wiki",
            "collection",
            &plan(vec![document("Imported/Home.md", "Home", "local", None)]),
            true,
            &OutlineConflictPolicy::abort(),
            &options,
            |_| {},
        )
        .expect_err("remote drift must prevent adoption");
        assert!(error
            .message()
            .contains("changed since the last successful pull"));
    }

    #[test]
    fn outline_markdown_normalization_does_not_cause_conflicts_or_repeated_updates() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi {
            normalize_markdown: true,
            ..MockApi::default()
        };
        let publication = plan(vec![document("Home.md", "Home", "home", None)]);

        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("initial normalized publication");
        let state = load_outline_state(&paths, "wiki", "collection").expect("publish state");
        let mapping = state.documents.values().next().expect("mapping");
        let observed = mapping
            .last_observed_remote
            .as_ref()
            .expect("observed remote snapshot");
        assert_ne!(
            mapping.last_published_content_hash, observed.content_hash,
            "the regression requires Outline to normalize the submitted Markdown"
        );

        api.mutations.borrow_mut().clear();
        let second = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("idempotent normalized publication");

        assert!(second.applied);
        assert_eq!(second.conflicts, 0);
        assert_eq!(
            second.plan.actions[0].kind,
            OutlinePublishActionKind::Unchanged
        );
        assert!(api.mutations.borrow().is_empty());

        let changed_publication = plan(vec![document("Home.md", "Home", "changed", None)]);
        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &changed_publication,
            false,
            false,
        )
        .expect("normalized update");
        api.mutations.borrow_mut().clear();
        let after_update = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &changed_publication,
            false,
            false,
        )
        .expect("idempotent publication after normalized update");
        assert_eq!(after_update.conflicts, 0);
        assert_eq!(
            after_update.plan.actions[0].kind,
            OutlinePublishActionKind::Unchanged
        );
        assert!(api.mutations.borrow().is_empty());

        api.documents
            .borrow_mut()
            .values_mut()
            .next()
            .expect("remote document")
            .text = "genuine remote edit\n".to_string();
        let drift = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &changed_publication,
            false,
            false,
        )
        .expect("remote drift plan");
        assert!(!drift.applied);
        assert_eq!(drift.conflicts, 1);
        assert_eq!(
            drift.plan.actions[0].kind,
            OutlinePublishActionKind::Conflict
        );
    }

    #[test]
    fn publish_report_carries_publication_diagnostics() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let mut publication = plan(vec![document(
            "Pantheons/Pantheons.md",
            "Pantheons",
            "# Pantheons\n",
            None,
        )]);
        publication.diagnostics.push(OutlineDiagnostic {
            kind: OutlineDiagnosticKind::MissingFolderNote,
            source_path: Some("Pantheons/Pantheons.md".to_string()),
            target: Some("Pantheons".to_string()),
            line: None,
            column: None,
            byte_offset: None,
            policy: None,
            excluded_target_policy: None,
            action: None,
            message: "generated an export-only placeholder".to_string(),
        });

        let report = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            true,
            false,
        )
        .expect("dry-run publication");

        assert_eq!(report.diagnostics, publication.diagnostics);
        assert!(report.diagnostics[0].is_warning());
        assert_eq!(report.projections.len(), 1);
        assert_eq!(report.projections[0].source_path, "Pantheons/Pantheons.md");
        assert_eq!(
            report.projections[0].content_hash,
            publication.documents[0].content_hash
        );
    }

    #[test]
    fn direct_publication_rewrites_document_links_to_remote_ids() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let publication = plan(vec![
            document("Home.md", "Home", "See [Child](Child.md#details)", None),
            document("Child.md", "Child", "# Details", None),
        ]);

        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("linked publication");

        let documents = api.documents.borrow();
        let home = documents
            .values()
            .find(|document| document.title == "Home")
            .expect("remote home");
        let child = documents
            .values()
            .find(|document| document.title == "Child")
            .expect("remote child");
        assert_eq!(home.text, format!("See [Child](/doc/{}#details)", child.id));
    }

    #[test]
    fn attachments_are_uploaded_rewritten_and_not_reuploaded_unchanged() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        fs::create_dir_all(temp.path().join("assets")).expect("asset dir");
        fs::write(temp.path().join("assets/logo.png"), b"png").expect("asset");
        let api = MockApi::default();
        let mut publication = plan(vec![document(
            "Home.md",
            "Home",
            "![logo](uploads/hash/logo.png)",
            None,
        )]);
        publication.attachments.push(OutlinePlannedAttachment {
            source_path: "assets/logo.png".to_string(),
            archive_path: "Wiki/uploads/hash/logo.png".to_string(),
            content_hash: blake3::hash(b"png").to_hex().to_string(),
            size: 3,
        });
        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("attachment publication");
        assert!(api
            .mutations
            .borrow()
            .iter()
            .any(|entry| entry == "upload:logo.png"));
        let remote = api
            .documents
            .borrow()
            .values()
            .next()
            .cloned()
            .expect("remote");
        assert!(remote
            .text
            .contains("https://outline.test/api/attachments.redirect"));

        api.mutations.borrow_mut().clear();
        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("idempotent attachment publication");
        assert!(api.mutations.borrow().is_empty());
    }

    #[test]
    fn dry_run_and_conflicts_never_mutate_remote_or_mapping_state() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let publication = plan(vec![document("Home.md", "Home", "home", None)]);
        let dry_run = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            true,
            false,
        )
        .expect("dry run");
        assert!(dry_run.dry_run);
        assert!(api.mutations.borrow().is_empty());
        assert!(!paths.vulcan_dir().join("publish").exists());

        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("initial publication");
        let remote_id = api
            .documents
            .borrow()
            .keys()
            .next()
            .cloned()
            .expect("remote id");
        api.documents
            .borrow_mut()
            .get_mut(&remote_id)
            .expect("remote")
            .text = "remote edit".to_string();
        api.mutations.borrow_mut().clear();
        let conflict = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("conflict report");
        assert_eq!(conflict.conflicts, 1);
        assert!(!conflict.applied);
        assert!(api.mutations.borrow().is_empty());
    }

    #[test]
    fn overwrite_conflicts_replaces_remote_drift_and_refreshes_state() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let initial = plan(vec![document("Home.md", "Home", "local", None)]);
        publish_outline(&paths, &api, "wiki", "collection", &initial, false, false)
            .expect("initial publication");
        let remote_id = api
            .documents
            .borrow()
            .keys()
            .next()
            .cloned()
            .expect("remote id");
        api.documents
            .borrow_mut()
            .get_mut(&remote_id)
            .expect("remote")
            .text = "remote drift".to_string();
        api.mutations.borrow_mut().clear();

        let report = publish_outline(&paths, &api, "wiki", "collection", &initial, false, true)
            .expect("overwrite publication");

        assert!(report.applied);
        assert_eq!(report.conflicts, 0);
        assert_eq!(report.plan.overwritten_conflicts, 1);
        assert_eq!(api.mutations.borrow().as_slice(), ["update:Home"]);
        assert_eq!(
            api.documents.borrow().get(&remote_id).expect("remote").text,
            "local"
        );
    }

    #[test]
    fn publication_reports_phase_and_item_progress() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        let publication = plan(vec![document("Home.md", "Home", "home", None)]);
        let mut progress = Vec::new();

        let report = publish_outline_with_progress(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            &OutlineConflictPolicy::abort(),
            |event| progress.push(event.clone()),
        )
        .expect("publication with progress");

        assert!(report.applied);
        assert_eq!(
            progress.first().expect("first event").phase,
            OutlinePublishPhase::Planning
        );
        assert_eq!(
            progress.last().expect("last event").phase,
            OutlinePublishPhase::Completed
        );
        assert!(progress.iter().any(|event| {
            event.phase == OutlinePublishPhase::ReconcilingDocuments
                && event.processed == 0
                && event.total == 1
                && event.current_path.as_deref() == Some("Home.md")
        }));
        assert!(progress.iter().any(|event| {
            event.phase == OutlinePublishPhase::UpdatingDocuments
                && event.processed == 1
                && event.total == 1
        }));
    }

    #[test]
    fn interrupted_create_reuses_the_provisionally_persisted_remote_id() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let api = MockApi::default();
        api.fail_next_create.replace(true);
        let publication = plan(vec![
            document("Home.md", "Home", "home", None),
            document("Home/Child.md", "Child", "child", Some("Home.md")),
        ]);
        let error = publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect_err("interrupted create");
        assert!(error.message().contains("profile `wiki`"));
        assert!(error.message().contains("create `Home.md`"));
        assert!(error.message().contains("documents.create"));
        assert!(error.message().contains("interrupted create"));
        let pending = load_outline_state(&paths, "wiki", "collection").expect("pending state");
        let requested_id = pending
            .documents
            .values()
            .next()
            .expect("provisional mapping")
            .remote_document_id
            .clone();
        assert_eq!(pending.documents.len(), 1);
        assert!(pending
            .documents
            .values()
            .all(|mapping| mapping.pending_create));

        publish_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            &publication,
            false,
            false,
        )
        .expect("resumed create");
        assert!(api.documents.borrow().contains_key(&requested_id));
        let completed = load_outline_state(&paths, "wiki", "collection").expect("completed state");
        assert_eq!(completed.documents.len(), 2);
        assert!(completed
            .documents
            .values()
            .all(|mapping| !mapping.pending_create));
        let child = completed
            .documents
            .values()
            .find(|mapping| mapping.source_path == "Home/Child.md")
            .expect("child mapping");
        assert_eq!(
            child.remote_parent_id.as_deref(),
            Some(requested_id.as_str())
        );
    }
}
