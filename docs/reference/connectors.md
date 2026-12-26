# Connector compatibility

Generated from the connector descriptors in `vulcan-app/src/integrations/connectors.rs` by `vulcan integration connectors --output markdown`; do not edit by hand. A capability marked `-` is not implemented, and a route that needs it fails during validation or planning instead of being approximated.

## Routes

| Connector | Family | Pull | Push | Mirror | Profiles | Versions |
|---|---|---|---|---|---|---|
| `outline` | documents | local, remote, review | local, remote, review | local, remote, review | `publish.outline.profiles` | any |
| `silverbullet` | folder | remote, review | local, review | review | `integrations.silverbullet.profiles` | 3.0 |
| `gitwiki` | folder | remote, review | local, review | review | `integrations.gitwiki.profiles` | any |
| `hedgedoc` | documents | remote, review | local, review | review | `integrations.hedgedoc.profiles` | 1.10.4+ |
| `rpgengine` | documents | remote, review | review | - | `integrations.rpgengine.profiles` | wiki-sync API v1, v2 |
| `webcal` | reference-source | remote | - | - | `integrations.profiles` | any |
| `caldav` | reference-source | remote | - | - | `integrations.profiles` | any |
| `carddav` | reference-source | remote | - | - | `integrations.profiles` | any |

The Pull, Push, and Mirror columns list the `authority` values a route in that direction may take.

## Capabilities

| Connector | Enumerate | Get | Create | Update | Move | Archive | Delete | Hierarchy | Attachments | Stable IDs | Revisions | Incremental | Link translation | Server search | Native webhooks | Native bindings |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| `outline` | yes | yes | yes | yes | yes | yes | - | yes | yes | yes | content | - | yes | - | yes | - |
| `silverbullet` | yes | yes | yes | yes | - | yes | - | yes | yes | - | server | - | yes | - | - | - |
| `gitwiki` | yes | yes | yes | yes | - | yes | - | yes | yes | - | content | - | - | - | - | - |
| `hedgedoc` | - | yes | - | yes | - | - | - | - | - | yes | content | - | - | - | - | yes |
| `rpgengine` | yes | yes | yes | yes | yes | yes | - | yes | yes | yes | server | yes | yes | - | - | - |
| `webcal` | yes | - | - | - | - | - | - | - | - | yes | server | - | - | - | - | - |
| `caldav` | yes | yes | - | - | - | - | - | - | - | yes | server | yes | - | - | - | - |
| `carddav` | yes | yes | - | - | - | - | - | - | - | yes | server | yes | - | - | - | - |

Revisions: `server` means a server-issued revision or `ETag` conditions writes or fetches; `content` means drift is found by comparing content with what the route last agreed. Native bindings: the connector also reads a note's binding from the frontmatter property the remote system's own tools write (HedgeSync's `hedgedoc`); every route can be named by the generic `vulcan.bindings[]`.

## Route fields

| Field | `outline` | `silverbullet` | `gitwiki` | `hedgedoc` | `rpgengine` | `webcal` | `caldav` | `carddav` |
|---|---|---|---|---|---|---|---|---|
| `local_root` | yes | yes | yes | yes | yes | - | - | - |
| `remote_roots` | yes | - | - | - | yes | - | - | - |
| `max_depth` | yes | - | - | - | - | - | - | - |
| `excluded_documents` | yes | yes | yes | - | yes | - | - | - |
| `document_bindings` | yes | - | - | - | - | - | - | - |
| `apply_remote_moves` | yes | yes | yes | - | - | - | - | - |
| `missing_policy` | yes | yes | yes | - | yes | - | - | - |
| `missing_archive` | yes | yes | yes | - | yes | - | - | - |
| `stale_attachment_policy` | yes | - | - | - | - | - | - | - |
| `stale_attachment_archive` | yes | - | - | - | - | - | - | - |
| `max_documents` | yes | yes | yes | yes | yes | yes | yes | yes |
| `max_content_bytes` | yes | yes | yes | yes | yes | yes | yes | yes |
| `max_age_seconds` | - | - | - | - | - | yes | yes | yes |
| `poll_min_seconds` | - | - | - | - | - | yes | yes | yes |
| `poll_max_seconds` | - | - | - | - | - | yes | yes | yes |
| `push` | - | - | - | - | - | yes | yes | yes |
| `reminders` | - | - | - | - | - | yes | yes | yes |
| `task_inbox` | - | - | - | - | - | - | yes | - |
| `max_attachments` | yes | - | - | - | - | - | - | - |
| `max_attachment_bytes` | yes | - | - | - | - | - | - | - |
| `max_total_attachment_bytes` | yes | - | - | - | - | - | - | - |
| `pull_properties` | yes | - | - | - | - | - | - | - |
| `shared_bindings` | yes | - | - | - | - | - | - | - |
| `permissions` | yes | yes | yes | yes | yes | - | - | - |
| `max_removals` | yes | yes | yes | - | yes | - | - | - |

A route that sets a field its connector does not take is invalid. `connector`, `profile`, `direction`, `authority`, `enabled`, `schedule`, `depends_on`, `on_dependency_failure`, `owner_device`, `max_changes`, `max_runtime_seconds`, and the webhook fields apply to every connector.

## Formats

| Connector | Formats |
|---|---|
| `outline` | Markdown (Outline) |
| `silverbullet` | Markdown (SilverBullet); any file, byte for byte |
| `gitwiki` | Markdown; any file, byte for byte |
| `hedgedoc` | Markdown (HedgeDoc), the note body below the frontmatter |
| `rpgengine` | Markdown (rpg-engine canonical, links by page id) |
| `webcal` | iCalendar |
| `caldav` | iCalendar |
| `carddav` | vCard |
