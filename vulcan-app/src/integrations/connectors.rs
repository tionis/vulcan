//! What each integration connector can do, declared once.
//!
//! A [`ConnectorDescriptor`] states a connector's family, the direction and
//! authority pairs its routes take, which optional route fields apply to it,
//! and the capabilities its implementation advertises. Route validation reads
//! the descriptor instead of matching on connectors, so a field a connector
//! would ignore is refused rather than accepted silently, and the
//! compatibility matrix (`vulcan integration connectors`, and
//! `docs/reference/connectors.md`) is generated from the same data.

use serde::Serialize;
use std::fmt::Write as _;
use vulcan_core::config::{
    IntegrationConnectorConfig as Connector, IntegrationMissingPolicyConfig,
    IntegrationRouteAuthorityConfig as Authority, IntegrationRouteConfig,
    IntegrationRouteDirectionConfig as Direction,
};

/// How a connector's routes move content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectorFamily {
    /// Remote documents with stable IDs, bound to notes one by one.
    Documents,
    /// A remote folder of files mirrored onto a vault folder by path.
    Folder,
    /// A read-only remote collection queried from a device-local replica,
    /// never written into the vault (design document §4.2).
    ReferenceSource,
}

impl ConnectorFamily {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Documents => "documents",
            Self::Folder => "folder",
            Self::ReferenceSource => "reference-source",
        }
    }
}

/// How a connector notices that a remote object changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RevisionFidelity {
    /// The server issues a revision or `ETag` that conditions writes or
    /// fetches.
    Server,
    /// Drift is found by comparing content with what the route last agreed.
    Content,
}

impl RevisionFidelity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Content => "content",
        }
    }
}

/// What a connector's implementation does, not what the remote system could
/// do in principle. Unsupported capabilities fail explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct ConnectorCapabilities {
    /// Lists the remote scope.
    pub enumerate: bool,
    /// Fetches single objects by identity.
    pub get: bool,
    pub create: bool,
    pub update: bool,
    /// Moves or renames remote objects in place, keeping their identity.
    #[serde(rename = "move")]
    pub move_objects: bool,
    /// Moves removed objects to a recoverable remote archive.
    pub archive: bool,
    /// Deletes remote objects permanently.
    pub delete: bool,
    /// Nested remote objects or folders.
    pub hierarchy: bool,
    /// Carries attachments or binary files.
    pub attachments: bool,
    /// Remote identity survives renames and moves.
    pub stable_ids: bool,
    pub revisions: RevisionFidelity,
    /// Fetches only what changed since a cursor or sync token.
    pub incremental: bool,
    /// Rewrites links between transferred notes into the remote form.
    pub link_translation: bool,
    /// Narrows enumeration with the remote system's own search.
    pub server_search: bool,
    /// Receives the remote system's own signed change webhooks. Any route can
    /// also be started by a `Vulcan-Signature` webhook.
    pub native_webhooks: bool,
    /// Reads the binding from a frontmatter property the remote system's own
    /// tools write (HedgeSync's `hedgedoc`), beside the generic
    /// `vulcan.bindings[]`.
    pub native_bindings: bool,
}

/// One optional route field and whether a route sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteField {
    LocalRoot,
    RemoteRoots,
    MaxDepth,
    ExcludedDocuments,
    DocumentBindings,
    ApplyRemoteMoves,
    MissingPolicy,
    MissingArchive,
    StaleAttachmentPolicy,
    StaleAttachmentArchive,
    MaxDocuments,
    MaxContentBytes,
    MaxAgeSeconds,
    PollMinSeconds,
    PollMaxSeconds,
    Push,
    Reminders,
    TaskInbox,
    MaxAttachments,
    MaxAttachmentBytes,
    MaxTotalAttachmentBytes,
    PullProperties,
    SharedBindings,
    Permissions,
    MaxRemovals,
}

impl RouteField {
    pub const ALL: &'static [Self] = &[
        Self::LocalRoot,
        Self::RemoteRoots,
        Self::MaxDepth,
        Self::ExcludedDocuments,
        Self::DocumentBindings,
        Self::ApplyRemoteMoves,
        Self::MissingPolicy,
        Self::MissingArchive,
        Self::StaleAttachmentPolicy,
        Self::StaleAttachmentArchive,
        Self::MaxDocuments,
        Self::MaxContentBytes,
        Self::MaxAgeSeconds,
        Self::PollMinSeconds,
        Self::PollMaxSeconds,
        Self::Push,
        Self::Reminders,
        Self::TaskInbox,
        Self::MaxAttachments,
        Self::MaxAttachmentBytes,
        Self::MaxTotalAttachmentBytes,
        Self::PullProperties,
        Self::SharedBindings,
        Self::Permissions,
        Self::MaxRemovals,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalRoot => "local_root",
            Self::RemoteRoots => "remote_roots",
            Self::MaxDepth => "max_depth",
            Self::ExcludedDocuments => "excluded_documents",
            Self::DocumentBindings => "document_bindings",
            Self::ApplyRemoteMoves => "apply_remote_moves",
            Self::MissingPolicy => "missing_policy",
            Self::MissingArchive => "missing_archive",
            Self::StaleAttachmentPolicy => "stale_attachment_policy",
            Self::StaleAttachmentArchive => "stale_attachment_archive",
            Self::MaxDocuments => "max_documents",
            Self::MaxContentBytes => "max_content_bytes",
            Self::MaxAgeSeconds => "max_age_seconds",
            Self::PollMinSeconds => "poll_min_seconds",
            Self::PollMaxSeconds => "poll_max_seconds",
            Self::Push => "push",
            Self::Reminders => "reminders",
            Self::TaskInbox => "task_inbox",
            Self::MaxAttachments => "max_attachments",
            Self::MaxAttachmentBytes => "max_attachment_bytes",
            Self::MaxTotalAttachmentBytes => "max_total_attachment_bytes",
            Self::PullProperties => "pull_properties",
            Self::SharedBindings => "shared_bindings",
            Self::Permissions => "permissions",
            Self::MaxRemovals => "max_removals",
        }
    }

    /// Whether `route` sets this field to something other than its default.
    #[must_use]
    pub fn is_set(self, route: &IntegrationRouteConfig) -> bool {
        match self {
            Self::LocalRoot => route.local_root.is_some(),
            Self::RemoteRoots => !route.remote_roots.is_empty(),
            Self::MaxDepth => route.max_depth.is_some(),
            Self::ExcludedDocuments => !route.excluded_documents.is_empty(),
            Self::DocumentBindings => !route.document_bindings.is_empty(),
            Self::ApplyRemoteMoves => route.apply_remote_moves,
            Self::MissingPolicy => route.missing_policy != IntegrationMissingPolicyConfig::Retain,
            Self::MissingArchive => route.missing_archive.is_some(),
            Self::StaleAttachmentPolicy => {
                route.stale_attachment_policy != IntegrationMissingPolicyConfig::Retain
            }
            Self::StaleAttachmentArchive => route.stale_attachment_archive.is_some(),
            Self::MaxDocuments => route.max_documents.is_some(),
            Self::MaxContentBytes => route.max_content_bytes.is_some(),
            Self::MaxAgeSeconds => route.max_age_seconds.is_some(),
            Self::PollMinSeconds => route.poll_min_seconds.is_some(),
            Self::PollMaxSeconds => route.poll_max_seconds.is_some(),
            Self::Push => route.push.is_some(),
            Self::Reminders => route.reminders.is_some(),
            Self::TaskInbox => route.task_inbox.is_some(),
            Self::MaxAttachments => route.max_attachments.is_some(),
            Self::MaxAttachmentBytes => route.max_attachment_bytes.is_some(),
            Self::MaxTotalAttachmentBytes => route.max_total_attachment_bytes.is_some(),
            Self::PullProperties => !route.pull_properties.is_empty(),
            Self::SharedBindings => route.shared_bindings,
            Self::Permissions => route.permissions.is_some(),
            Self::MaxRemovals => route.max_removals.is_some(),
        }
    }
}

/// A direction and the authorities a route in that direction may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RouteMode {
    pub direction: Direction,
    pub authorities: &'static [Authority],
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ConnectorDescriptor {
    pub connector: Connector,
    /// Display name, as in "a SilverBullet push route".
    pub label: &'static str,
    pub family: ConnectorFamily,
    /// Where the connector's profiles live.
    pub profile_table: &'static str,
    /// Directions the connector supports, each with the authorities it takes.
    pub modes: &'static [RouteMode],
    /// Optional route fields that apply; any other set field is refused.
    pub fields: &'static [RouteField],
    pub capabilities: ConnectorCapabilities,
    /// Content formats carried.
    pub formats: &'static [&'static str],
    /// Supported server versions, or `None` when any version is accepted.
    pub versions: Option<&'static str>,
}

impl ConnectorDescriptor {
    /// The authorities a route in `direction` may take; empty when the
    /// connector does not support the direction.
    #[must_use]
    pub fn authorities(&self, direction: Direction) -> &'static [Authority] {
        self.modes
            .iter()
            .find(|mode| mode.direction == direction)
            .map_or(&[], |mode| mode.authorities)
    }

    #[must_use]
    pub fn accepts(&self, field: RouteField) -> bool {
        self.fields.contains(&field)
    }
}

const ALL_AUTHORITIES: &[Authority] = &[Authority::Local, Authority::Remote, Authority::Review];

/// Every field except those only reference sources take.
const OUTLINE_FIELDS: &[RouteField] = &[
    RouteField::LocalRoot,
    RouteField::RemoteRoots,
    RouteField::MaxDepth,
    RouteField::ExcludedDocuments,
    RouteField::DocumentBindings,
    RouteField::ApplyRemoteMoves,
    RouteField::MissingPolicy,
    RouteField::MissingArchive,
    RouteField::StaleAttachmentPolicy,
    RouteField::StaleAttachmentArchive,
    RouteField::MaxDocuments,
    RouteField::MaxContentBytes,
    RouteField::MaxAttachments,
    RouteField::MaxAttachmentBytes,
    RouteField::MaxTotalAttachmentBytes,
    RouteField::PullProperties,
    RouteField::SharedBindings,
    RouteField::Permissions,
    RouteField::MaxRemovals,
];

const FOLDER_FIELDS: &[RouteField] = &[
    RouteField::LocalRoot,
    RouteField::ExcludedDocuments,
    RouteField::ApplyRemoteMoves,
    RouteField::MissingPolicy,
    RouteField::MissingArchive,
    RouteField::MaxDocuments,
    RouteField::MaxContentBytes,
    RouteField::Permissions,
    RouteField::MaxRemovals,
];

const REFERENCE_FIELDS: &[RouteField] = &[
    RouteField::MaxDocuments,
    RouteField::MaxContentBytes,
    RouteField::MaxAgeSeconds,
    RouteField::PollMinSeconds,
    RouteField::PollMaxSeconds,
    RouteField::Push,
    RouteField::Reminders,
];

/// `CalDAV` sources also take the task inbox.
const CALDAV_FIELDS: &[RouteField] = &[
    RouteField::MaxDocuments,
    RouteField::MaxContentBytes,
    RouteField::MaxAgeSeconds,
    RouteField::PollMinSeconds,
    RouteField::PollMaxSeconds,
    RouteField::Push,
    RouteField::Reminders,
    RouteField::TaskInbox,
];

const FOLDER_MODES: &[RouteMode] = &[
    RouteMode {
        direction: Direction::Pull,
        authorities: &[Authority::Remote, Authority::Review],
    },
    RouteMode {
        direction: Direction::Push,
        authorities: &[Authority::Local, Authority::Review],
    },
    RouteMode {
        direction: Direction::Mirror,
        authorities: &[Authority::Review],
    },
];

const REFERENCE_MODES: &[RouteMode] = &[RouteMode {
    direction: Direction::Pull,
    authorities: &[Authority::Remote],
}];

const REFERENCE_CAPABILITIES: ConnectorCapabilities = ConnectorCapabilities {
    enumerate: true,
    get: false,
    create: false,
    update: false,
    move_objects: false,
    archive: false,
    delete: false,
    hierarchy: false,
    attachments: false,
    stable_ids: true,
    revisions: RevisionFidelity::Server,
    incremental: false,
    link_translation: false,
    server_search: false,
    native_webhooks: false,
    native_bindings: false,
};

const FOLDER_CAPABILITIES: ConnectorCapabilities = ConnectorCapabilities {
    enumerate: true,
    get: true,
    create: true,
    update: true,
    move_objects: false,
    archive: true,
    delete: false,
    hierarchy: true,
    attachments: true,
    stable_ids: false,
    revisions: RevisionFidelity::Server,
    incremental: false,
    link_translation: false,
    server_search: false,
    native_webhooks: false,
    native_bindings: false,
};

/// Every connector, in the order the matrix lists them.
pub const CONNECTORS: &[ConnectorDescriptor] = &[
    ConnectorDescriptor {
        connector: Connector::Outline,
        label: "Outline",
        family: ConnectorFamily::Documents,
        profile_table: "publish.outline.profiles",
        modes: &[
            RouteMode {
                direction: Direction::Pull,
                authorities: ALL_AUTHORITIES,
            },
            RouteMode {
                direction: Direction::Push,
                authorities: ALL_AUTHORITIES,
            },
            RouteMode {
                direction: Direction::Mirror,
                authorities: ALL_AUTHORITIES,
            },
        ],
        fields: OUTLINE_FIELDS,
        capabilities: ConnectorCapabilities {
            enumerate: true,
            get: true,
            create: true,
            update: true,
            move_objects: true,
            archive: true,
            delete: false,
            hierarchy: true,
            attachments: true,
            stable_ids: true,
            revisions: RevisionFidelity::Content,
            incremental: false,
            link_translation: true,
            server_search: false,
            native_webhooks: true,
            native_bindings: false,
        },
        formats: &["Markdown (Outline)"],
        versions: None,
    },
    ConnectorDescriptor {
        connector: Connector::SilverBullet,
        label: "SilverBullet",
        family: ConnectorFamily::Folder,
        profile_table: "integrations.silverbullet.profiles",
        modes: FOLDER_MODES,
        fields: FOLDER_FIELDS,
        capabilities: ConnectorCapabilities {
            link_translation: true,
            ..FOLDER_CAPABILITIES
        },
        formats: &["Markdown (SilverBullet)", "any file, byte for byte"],
        versions: Some("3.0"),
    },
    ConnectorDescriptor {
        connector: Connector::GitWiki,
        label: "Git wiki",
        family: ConnectorFamily::Folder,
        profile_table: "integrations.gitwiki.profiles",
        modes: FOLDER_MODES,
        fields: FOLDER_FIELDS,
        capabilities: ConnectorCapabilities {
            revisions: RevisionFidelity::Content,
            ..FOLDER_CAPABILITIES
        },
        formats: &["Markdown", "any file, byte for byte"],
        versions: None,
    },
    ConnectorDescriptor {
        connector: Connector::HedgeDoc,
        label: "HedgeDoc",
        family: ConnectorFamily::Documents,
        profile_table: "integrations.hedgedoc.profiles",
        modes: FOLDER_MODES,
        fields: &[
            RouteField::LocalRoot,
            RouteField::MaxDocuments,
            RouteField::MaxContentBytes,
            RouteField::Permissions,
        ],
        capabilities: ConnectorCapabilities {
            enumerate: false,
            get: true,
            create: false,
            update: true,
            move_objects: false,
            archive: false,
            delete: false,
            hierarchy: false,
            attachments: false,
            stable_ids: true,
            revisions: RevisionFidelity::Content,
            incremental: false,
            link_translation: false,
            server_search: false,
            native_webhooks: false,
            native_bindings: true,
        },
        formats: &["Markdown (HedgeDoc), the note body below the frontmatter"],
        versions: Some("1.10.4+"),
    },
    ConnectorDescriptor {
        connector: Connector::RpgEngine,
        label: "rpg-engine",
        family: ConnectorFamily::Documents,
        profile_table: "integrations.rpgengine.profiles",
        // Pushes never overwrite a page edited in the app: a stale write is
        // a conflict GMs settle in rpg-engine, so push takes `review` only.
        // A two-way mirror is not built yet.
        modes: &[
            RouteMode {
                direction: Direction::Pull,
                authorities: &[Authority::Remote, Authority::Review],
            },
            RouteMode {
                direction: Direction::Push,
                authorities: &[Authority::Review],
            },
        ],
        fields: &[
            RouteField::LocalRoot,
            RouteField::RemoteRoots,
            RouteField::ExcludedDocuments,
            RouteField::MissingPolicy,
            RouteField::MissingArchive,
            RouteField::MaxDocuments,
            RouteField::MaxContentBytes,
            RouteField::Permissions,
            RouteField::MaxRemovals,
        ],
        capabilities: ConnectorCapabilities {
            enumerate: true,
            get: true,
            create: true,
            update: true,
            move_objects: true,
            archive: true,
            delete: false,
            hierarchy: true,
            attachments: true,
            stable_ids: true,
            revisions: RevisionFidelity::Server,
            incremental: true,
            link_translation: true,
            server_search: false,
            native_webhooks: false,
            native_bindings: false,
        },
        formats: &["Markdown (rpg-engine canonical, links by page id)"],
        versions: Some("wiki-sync API v1, v2"),
    },
    ConnectorDescriptor {
        connector: Connector::Webcal,
        label: "webcal",
        family: ConnectorFamily::ReferenceSource,
        profile_table: "integrations.profiles",
        modes: REFERENCE_MODES,
        fields: REFERENCE_FIELDS,
        capabilities: REFERENCE_CAPABILITIES,
        formats: &["iCalendar"],
        versions: None,
    },
    ConnectorDescriptor {
        connector: Connector::Caldav,
        label: "CalDAV",
        family: ConnectorFamily::ReferenceSource,
        profile_table: "integrations.profiles",
        modes: REFERENCE_MODES,
        fields: CALDAV_FIELDS,
        capabilities: ConnectorCapabilities {
            get: true,
            incremental: true,
            ..REFERENCE_CAPABILITIES
        },
        formats: &["iCalendar"],
        versions: None,
    },
    ConnectorDescriptor {
        connector: Connector::Carddav,
        label: "CardDAV",
        family: ConnectorFamily::ReferenceSource,
        profile_table: "integrations.profiles",
        modes: REFERENCE_MODES,
        fields: REFERENCE_FIELDS,
        capabilities: ConnectorCapabilities {
            get: true,
            incremental: true,
            ..REFERENCE_CAPABILITIES
        },
        formats: &["vCard"],
        versions: None,
    },
];

/// The descriptor of `connector`.
#[must_use]
pub fn descriptor(connector: Connector) -> &'static ConnectorDescriptor {
    CONNECTORS
        .iter()
        .find(|descriptor| descriptor.connector == connector)
        .expect("every connector has a descriptor")
}

#[must_use]
pub const fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Pull => "pull",
        Direction::Push => "push",
        Direction::Mirror => "mirror",
    }
}

#[must_use]
pub const fn authority_name(authority: Authority) -> &'static str {
    match authority {
        Authority::Local => "local",
        Authority::Remote => "remote",
        Authority::Review => "review",
    }
}

fn mark(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "-"
    }
}

/// The compatibility matrix as Markdown, the body of
/// `docs/reference/connectors.md`.
#[must_use]
pub fn render_matrix_markdown() -> String {
    let mut out = String::from(
        "# Connector compatibility\n\n\
         Generated from the connector descriptors in `vulcan-app/src/integrations/connectors.rs` \
         by `vulcan integration connectors --output markdown`; do not edit by hand. A capability \
         marked `-` is not implemented, and a route that needs it fails during validation or \
         planning instead of being approximated.\n\n",
    );
    render_route_modes(&mut out);
    render_capabilities(&mut out);
    render_route_fields(&mut out);
    out.push_str("\n## Formats\n\n| Connector | Formats |\n|---|---|\n");
    for descriptor in CONNECTORS {
        let _ = writeln!(
            out,
            "| `{}` | {} |",
            descriptor.connector.as_str(),
            descriptor.formats.join("; ")
        );
    }
    out
}

fn render_route_modes(out: &mut String) {
    out.push_str("## Routes\n\n");
    out.push_str("| Connector | Family | Pull | Push | Mirror | Profiles | Versions |\n");
    out.push_str("|---|---|---|---|---|---|---|\n");
    for descriptor in CONNECTORS {
        let authorities = |direction| {
            let list = descriptor.authorities(direction);
            if list.is_empty() {
                "-".to_string()
            } else {
                list.iter()
                    .map(|authority| authority_name(*authority))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        };
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | {} | `{}` | {} |",
            descriptor.connector.as_str(),
            descriptor.family.as_str(),
            authorities(Direction::Pull),
            authorities(Direction::Push),
            authorities(Direction::Mirror),
            descriptor.profile_table,
            descriptor.versions.unwrap_or("any"),
        );
    }
    out.push_str(
        "\nThe Pull, Push, and Mirror columns list the `authority` values a route in that \
         direction may take.\n\n",
    );
}

fn render_capabilities(out: &mut String) {
    out.push_str("## Capabilities\n\n");
    out.push_str(
        "| Connector | Enumerate | Get | Create | Update | Move | Archive | Delete | Hierarchy \
         | Attachments | Stable IDs | Revisions | Incremental | Link translation | Server search \
         | Native webhooks | Native bindings |\n",
    );
    out.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for descriptor in CONNECTORS {
        let c = descriptor.capabilities;
        let _ = write!(out, "| `{}` |", descriptor.connector.as_str());
        for value in [
            mark(c.enumerate),
            mark(c.get),
            mark(c.create),
            mark(c.update),
            mark(c.move_objects),
            mark(c.archive),
            mark(c.delete),
            mark(c.hierarchy),
            mark(c.attachments),
            mark(c.stable_ids),
            c.revisions.as_str(),
            mark(c.incremental),
            mark(c.link_translation),
            mark(c.server_search),
            mark(c.native_webhooks),
            mark(c.native_bindings),
        ] {
            let _ = write!(out, " {value} |");
        }
        out.push('\n');
    }
    out.push_str(
        "\nRevisions: `server` means a server-issued revision or `ETag` conditions writes or \
         fetches; `content` means drift is found by comparing content with what the route last \
         agreed. Native bindings: the connector also reads a note's binding from the frontmatter \
         property the remote system's own tools write (HedgeSync's `hedgedoc`); every route can \
         be named by the generic `vulcan.bindings[]`.\n\n",
    );
}

fn render_route_fields(out: &mut String) {
    out.push_str("## Route fields\n\n| Field |");
    for descriptor in CONNECTORS {
        let _ = write!(out, " `{}` |", descriptor.connector.as_str());
    }
    out.push_str("\n|---|");
    for _ in CONNECTORS {
        out.push_str("---|");
    }
    out.push('\n');
    for field in RouteField::ALL {
        let _ = write!(out, "| `{}` |", field.as_str());
        for descriptor in CONNECTORS {
            let _ = write!(out, " {} |", mark(descriptor.accepts(*field)));
        }
        out.push('\n');
    }
    out.push_str(
        "\nA route that sets a field its connector does not take is invalid. `connector`, \
         `profile`, `direction`, `authority`, `enabled`, `schedule`, `depends_on`, \
         `on_dependency_failure`, `owner_device`, `max_changes`, \
         `max_runtime_seconds`, and the webhook fields apply to every connector.\n",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_connector_has_exactly_one_descriptor() {
        let every = [
            Connector::Outline,
            Connector::Webcal,
            Connector::Caldav,
            Connector::Carddav,
            Connector::SilverBullet,
            Connector::GitWiki,
            Connector::HedgeDoc,
            Connector::RpgEngine,
        ];
        // An exhaustive match keeps `every` complete when a connector is added.
        for connector in every {
            match connector {
                Connector::Outline
                | Connector::Webcal
                | Connector::Caldav
                | Connector::Carddav
                | Connector::SilverBullet
                | Connector::GitWiki
                | Connector::HedgeDoc
                | Connector::RpgEngine => {}
            }
            let count = CONNECTORS
                .iter()
                .filter(|descriptor| descriptor.connector == connector)
                .count();
            assert_eq!(count, 1, "{}", connector.as_str());
        }
        assert_eq!(CONNECTORS.len(), every.len());
    }

    #[test]
    fn families_agree_with_the_config_predicates() {
        for descriptor in CONNECTORS {
            assert_eq!(
                descriptor.connector.is_reference_source(),
                descriptor.family == ConnectorFamily::ReferenceSource,
                "{}",
                descriptor.label
            );
            assert_eq!(
                crate::integrations::space_kind(descriptor.connector).is_some(),
                descriptor.family == ConnectorFamily::Folder,
                "{}",
                descriptor.label
            );
        }
    }

    #[test]
    fn reference_sources_only_pull_with_remote_authority_and_never_write() {
        for descriptor in CONNECTORS
            .iter()
            .filter(|descriptor| descriptor.family == ConnectorFamily::ReferenceSource)
        {
            assert_eq!(
                descriptor.authorities(Direction::Pull),
                &[Authority::Remote]
            );
            assert!(descriptor.authorities(Direction::Push).is_empty());
            assert!(descriptor.authorities(Direction::Mirror).is_empty());
            let c = descriptor.capabilities;
            assert!(!(c.create || c.update || c.move_objects || c.archive || c.delete));
            assert!(!descriptor.accepts(RouteField::LocalRoot));
        }
    }

    #[test]
    fn every_route_field_is_detected_when_set() {
        let defaults = IntegrationRouteConfig::default();
        for field in RouteField::ALL {
            assert!(!field.is_set(&defaults), "{}", field.as_str());
        }
        let toml = r#"
            profile = "p"
            local_root = "A"
            remote_roots = ["r"]
            max_depth = 1
            excluded_documents = ["x"]
            apply_remote_moves = true
            missing_policy = "archive"
            missing_archive = "B"
            stale_attachment_policy = "archive"
            stale_attachment_archive = "C"
            max_documents = 1
            max_content_bytes = 1
            max_age_seconds = 1
            poll_min_seconds = 1
            poll_max_seconds = 1
            push = "auto"
            max_attachments = 1
            max_attachment_bytes = 1
            max_total_attachment_bytes = 1
            shared_bindings = true
            permissions = "players"
            max_removals = 3
            task_inbox = { after = "delete" }
            [document_bindings]
            id = "Note.md"
            [pull_properties]
            kind = "page"
            [reminders]
            mode = "rules"
            rules = [
              { before = "15m", kinds = ["timed"] },
              { at = "08:00", kinds = ["all_day", "birthday"] },
            ]
            recipients = ["eric"]
        "#;
        let route: IntegrationRouteConfig = toml::from_str(toml).expect("route should parse");
        for field in RouteField::ALL {
            assert!(field.is_set(&route), "{}", field.as_str());
        }
    }

    #[test]
    fn silverbullet_versions_follow_the_reviewed_series() {
        let silverbullet = descriptor(Connector::SilverBullet);
        assert_eq!(
            silverbullet.versions,
            Some(crate::silverbullet::SUPPORTED_SERIES.join(", ").as_str())
        );
        for compatibility in crate::silverbullet::COMPATIBILITY {
            for mode in silverbullet.modes {
                assert!(compatibility
                    .routes
                    .contains(&direction_name(mode.direction)));
            }
        }
    }

    #[test]
    fn only_hedgedoc_reads_native_frontmatter_bindings() {
        let native = CONNECTORS
            .iter()
            .filter(|descriptor| descriptor.capabilities.native_bindings)
            .map(|descriptor| descriptor.connector)
            .collect::<Vec<_>>();
        assert_eq!(native, vec![Connector::HedgeDoc]);
        assert!(render_matrix_markdown().contains("| Native bindings |"));
    }

    #[test]
    fn the_matrix_lists_every_connector_and_field() {
        let matrix = render_matrix_markdown();
        for descriptor in CONNECTORS {
            assert!(matrix.contains(&format!("| `{}` |", descriptor.connector.as_str())));
        }
        for field in RouteField::ALL {
            assert!(matrix.contains(&format!("| `{}` |", field.as_str())));
        }
    }
}
