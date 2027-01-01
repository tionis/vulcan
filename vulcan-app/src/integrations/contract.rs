//! Connector-neutral contracts: the normalized remote object, revision,
//! attachment, link, and error types, and the plan vocabulary every
//! connector's actions map onto.
//!
//! Connectors keep their own action kinds and reports, whose JSON is a
//! stable interface; these types are the shared lens over them. A connector
//! describes what it sees remotely as [`ExternalObject`]s, reports failures
//! as [`ConnectorError`]s, and implements [`PlanAction`] for its actions so
//! route runs, the daemon, and agents can read any connector's plan the
//! same way. Everything here is synchronous and transport-neutral.

use crate::remote_error::RemoteErrorKind;
use crate::AppError;
use serde::Serialize;
use std::collections::BTreeMap;

/// How a connector knows a remote object's revision. Revisions of different
/// kinds never compare equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RevisionKind {
    /// A hash of the object's bytes, computed by Vulcan or the server
    /// (SilverBullet, Git wikis, rpg-engine files).
    ContentHash,
    /// An opaque server revision such as an HTTP `ETag`.
    Etag,
    /// A server-assigned version or revision number (rpg-engine pages).
    Version,
    /// A modification time, the weakest kind (Outline's `updatedAt`).
    Timestamp,
}

/// One revision of a remote object.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ExternalRevision {
    pub kind: RevisionKind,
    pub value: String,
}

impl ExternalRevision {
    #[must_use]
    pub fn new(kind: RevisionKind, value: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
        }
    }

    #[must_use]
    pub fn content_hash(value: impl Into<String>) -> Self {
        Self::new(RevisionKind::ContentHash, value)
    }
}

/// A file attached to a remote object, or stored beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExternalAttachment {
    /// The connector's stable ID or path for the attachment.
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<ExternalRevision>,
}

/// A remote document as a connector sees it: its stable ID, where it sits,
/// and which revision it is at. Connectors without hierarchy leave `parent`
/// empty; path-addressed systems use the path as the ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExternalObject {
    /// The connector's stable ID (a path, for path-addressed systems).
    pub id: String,
    /// The remote path, when the system addresses objects by path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The parent object's ID, for hierarchical systems.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<ExternalRevision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ExternalAttachment>,
}

impl ExternalObject {
    /// An object known only by its ID.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            path: None,
            title: None,
            parent: None,
            revision: None,
            content_type: None,
            attachments: Vec::new(),
        }
    }

    /// An object addressed by `path`, which is also its ID.
    #[must_use]
    pub fn at_path(path: impl Into<String>) -> Self {
        let path = path.into();
        Self {
            path: Some(path.clone()),
            ..Self::new(path)
        }
    }

    #[must_use]
    pub fn with_revision(mut self, revision: ExternalRevision) -> Self {
        self.revision = Some(revision);
        self
    }
}

/// Where a link in a published or pulled document points.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RemoteLinkTarget {
    /// A note in the same route, translated to its remote counterpart.
    Route {
        local_path: String,
        remote_id: String,
    },
    /// A remote object bound by another binding or connector.
    Bound {
        connector: String,
        remote_id: String,
    },
    /// A local note outside the route, kept, redacted, or dropped by policy.
    Excluded { local_path: String },
    /// A target the index could not resolve.
    Unresolved,
}

/// One link a connector translated, redacted, or left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteLink {
    /// The vault path of the note the link is in.
    pub source_path: String,
    /// The link as written in the note.
    pub raw: String,
    pub target: RemoteLinkTarget,
}

/// A failed remote request: its connector-neutral kind and a message that
/// never contains tokens or response bodies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorError {
    pub kind: RemoteErrorKind,
    pub message: String,
}

impl ConnectorError {
    #[must_use]
    pub fn new(kind: RemoteErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// The connector error an [`AppError`] carries, if its code is a
    /// remote kind.
    #[must_use]
    pub fn of(error: &AppError) -> Option<Self> {
        RemoteErrorKind::of(error).map(|kind| Self::new(kind, error.to_string()))
    }
}

impl std::fmt::Display for ConnectorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConnectorError {}

impl From<ConnectorError> for AppError {
    fn from(error: ConnectorError) -> Self {
        error.kind.error(error.message)
    }
}

/// The shared verbs of a plan. Every connector action kind maps onto one,
/// so plans of different connectors can be counted and compared; the
/// connector's own kind stays the finer record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlanVerb {
    /// Both sides already agree; nothing is written.
    Unchanged,
    /// A new object is created on the side being written.
    Create,
    /// An existing object's content or metadata is replaced.
    Update,
    /// An object moves or is renamed.
    Move,
    /// The object already holds the wanted result; only the mapping is
    /// recorded.
    Adopt,
    /// A changed object is replaced, as reviewed.
    Overwrite,
    /// Changes from both sides are merged.
    Merge,
    /// The object leaves the route into an archive.
    Archive,
    /// The object is deleted or trashed.
    Delete,
    /// The object leaves the route and stays where it is, forgotten.
    Retain,
    /// Both sides changed, or something unmanaged is in the way; nothing is
    /// written.
    Conflict,
    /// The remote system refused the write.
    Refused,
    /// The object is not handled this run.
    Skip,
}

impl PlanVerb {
    /// Whether the verb writes to the side the plan targets.
    #[must_use]
    pub const fn is_change(self) -> bool {
        matches!(
            self,
            Self::Create
                | Self::Update
                | Self::Move
                | Self::Overwrite
                | Self::Merge
                | Self::Archive
                | Self::Delete
        )
    }
}

/// A connector's planned or applied action, seen through the shared
/// vocabulary.
pub trait PlanAction {
    /// The shared verb of the action.
    fn verb(&self) -> PlanVerb;
    /// The vault path the action concerns, if any.
    fn local_path(&self) -> Option<&str>;
}

/// How many actions of each verb a plan holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PlanSummary {
    pub counts: BTreeMap<PlanVerb, usize>,
}

impl PlanSummary {
    #[must_use]
    pub fn of<'a, A: PlanAction + 'a>(actions: impl IntoIterator<Item = &'a A>) -> Self {
        let mut counts = BTreeMap::new();
        for action in actions {
            *counts.entry(action.verb()).or_insert(0) += 1;
        }
        Self { counts }
    }

    #[must_use]
    pub fn count(&self, verb: PlanVerb) -> usize {
        self.counts.get(&verb).copied().unwrap_or(0)
    }

    /// How many actions write to the target side.
    #[must_use]
    pub fn changes(&self) -> usize {
        self.counts
            .iter()
            .filter(|(verb, _)| verb.is_change())
            .map(|(_, count)| count)
            .sum()
    }

    #[must_use]
    pub fn conflicts(&self) -> usize {
        self.count(PlanVerb::Conflict)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Action(PlanVerb);

    impl PlanAction for Action {
        fn verb(&self) -> PlanVerb {
            self.0
        }
        fn local_path(&self) -> Option<&str> {
            None
        }
    }

    #[test]
    fn summaries_count_verbs_and_changes() {
        let actions = [
            Action(PlanVerb::Create),
            Action(PlanVerb::Create),
            Action(PlanVerb::Adopt),
            Action(PlanVerb::Conflict),
            Action(PlanVerb::Archive),
            Action(PlanVerb::Retain),
        ];
        let summary = PlanSummary::of(&actions);
        assert_eq!(summary.count(PlanVerb::Create), 2);
        assert_eq!(summary.count(PlanVerb::Update), 0);
        assert_eq!(summary.changes(), 3);
        assert_eq!(summary.conflicts(), 1);
        assert_eq!(
            serde_json::to_value(&summary).unwrap(),
            serde_json::json!({"counts": {"create": 2, "adopt": 1, "archive": 1, "retain": 1, "conflict": 1}})
        );
    }

    #[test]
    fn connector_actions_share_the_plan_vocabulary() {
        use crate::hedgedoc::{HedgeDocAction, HedgeDocActionKind};
        use crate::publish::outline::{OutlinePublishAction, OutlinePublishActionKind};
        use crate::rpgengine::{RpgPushAction, RpgPushActionKind};
        use crate::silverbullet::{SpacePullAction, SpacePullActionKind};

        let pull = SpacePullAction {
            kind: SpacePullActionKind::ConflictMarkers,
            remote_path: "Garden/A.md".into(),
            local_path: "A.md".into(),
            from_local_path: None,
            reason: None,
        };
        assert_eq!(
            (pull.verb(), pull.local_path()),
            (PlanVerb::Conflict, Some("A.md"))
        );
        let push = RpgPushAction {
            kind: RpgPushActionKind::Replace,
            local_path: "B.md".into(),
            page: "p1".into(),
            replaced: Some("p0".into()),
            reason: None,
            diagnostics: Vec::new(),
        };
        assert_eq!(push.verb(), PlanVerb::Update);
        let publish = OutlinePublishAction {
            kind: OutlinePublishActionKind::AdoptRemoteResult,
            source_identity: None,
            source_path: None,
            remote_document_id: None,
            parent_source_path: None,
            desired_parent_remote_id: None,
            reason: String::new(),
            conflict: None,
            title: None,
            remote_title: None,
            requested_remote_document_id: None,
        };
        assert_eq!(
            (publish.verb(), publish.local_path()),
            (PlanVerb::Adopt, None)
        );
        let hedgedoc = HedgeDocAction {
            path: "C.md".into(),
            note_url: None,
            kind: HedgeDocActionKind::Forget,
            message: None,
            warnings: Vec::new(),
        };
        assert_eq!(hedgedoc.verb(), PlanVerb::Retain);
        let summary = PlanSummary::of(&[pull.clone(), pull]);
        assert_eq!((summary.conflicts(), summary.changes()), (2, 0));
    }

    #[test]
    fn connector_errors_round_trip_through_app_errors() {
        let error = ConnectorError::new(RemoteErrorKind::RateLimited, "slow down");
        let app: AppError = error.clone().into();
        assert_eq!(app.code(), Some("remote_rate_limited"));
        assert_eq!(ConnectorError::of(&app), Some(error));
        assert_eq!(ConnectorError::of(&AppError::operation("plain")), None);
    }

    #[test]
    fn path_objects_use_the_path_as_their_id() {
        let object = ExternalObject::at_path("Garden/Roses.md")
            .with_revision(ExternalRevision::content_hash("abc"));
        assert_eq!(object.id, "Garden/Roses.md");
        assert_eq!(object.path.as_deref(), Some("Garden/Roses.md"));
        assert_ne!(
            ExternalRevision::content_hash("1"),
            ExternalRevision::new(RevisionKind::Version, "1")
        );
    }
}
