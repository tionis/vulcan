//! Posts waiting on the caller's reply, read or not: open `expects_reply`
//! posts that carry no ask (to a grant, a session, in a topic, or in a
//! thread type that makes no asks), beside the caller's Needs me asks,
//! which cover the `expects_reply` posts to people and roles.

use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlValue;
use serde::{Deserialize, Serialize};

use super::asks::AskView;
use super::index::sql;
use super::{AskFilter, Hub, HubCaller, HubError, InboxItem, MAX_PAGE};

/// What waits on the caller's reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AwaitingReply {
    /// Open `expects_reply` posts without an ask, oldest first: in an open
    /// thread in the caller's inbox (addressed to it, its session or a
    /// role it holds, or one it posted in), not its own, and with no later
    /// post by anyone but their sender.
    pub items: Vec<InboxItem>,
    /// Pending asks the caller may answer (its Needs me).
    #[serde(default)]
    pub asks: Vec<AskView>,
    pub has_more: bool,
}

impl Hub {
    /// Posts and asks waiting on `caller`'s reply, at most `limit` posts.
    /// Marks nothing read.
    pub fn awaiting_reply(
        &self,
        caller: &HubCaller,
        limit: usize,
        now: jiff::Timestamp,
    ) -> Result<AwaitingReply, HubError> {
        Self::require_read(caller)?;
        let asks = self.asks(caller, AskFilter::NeedsMe, now)?.asks;
        let connection = self.connection(now)?;
        let limit = limit.clamp(1, MAX_PAGE);
        let mut values = Vec::new();
        let own = if let Some(human) = &caller.human {
            values.push(SqlValue::Text(human.clone()));
            "IFNULL(p.sender_human, '') <> ?"
        } else {
            values.push(SqlValue::Text(caller.grant_key.clone()));
            "NOT (p.sender_human IS NULL AND p.sender_key = ?)"
        };
        let addresses = self.inbox_addresses(caller);
        let marks = vec!["?"; addresses.len()].join(", ");
        values.extend(addresses.into_iter().map(SqlValue::Text));
        let principal = if caller.human.is_none() {
            Self::principal_condition(caller, &mut values)
        } else {
            String::new()
        };
        let topics = Self::topic_condition(caller, &mut values);
        values.push(SqlValue::Integer(
            i64::try_from(limit + 1).unwrap_or(i64::MAX),
        ));
        let mut statement = connection
            .prepare(&format!(
                "SELECT p.*, t.title AS thread_title, t.topic AS thread_topic, t.state AS thread_state,
                        t.project AS thread_project, t.type AS thread_type,
                        t.started_for AS thread_for, t.starter_json AS thread_starter,
                        t.task AS thread_task, t.task_set_at AS thread_task_at
                 FROM posts p JOIN threads t ON t.id = p.thread
                 WHERE p.expects_reply = 1 AND t.state = 'open' AND p.answer_retracted = 0
                   AND NOT EXISTS (SELECT 1 FROM asks a WHERE a.seq = p.seq)
                   AND NOT EXISTS (SELECT 1 FROM posts q WHERE q.thread = p.thread
                       AND q.seq > p.seq
                       AND (q.sender_key <> p.sender_key
                            OR IFNULL(q.sender_human, '') <> IFNULL(p.sender_human, '')))
                   AND {own}
                   AND EXISTS (SELECT 1 FROM participants x WHERE x.thread = p.thread
                       AND p.seq >= x.since AND (x.address IN ({marks}){principal}))
                   AND (t.topic IS NULL OR {topics})
                 ORDER BY p.seq LIMIT ?"
            ))
            .map_err(sql)?;
        let mut items = statement
            .query_map(params_from_iter(values.iter()), super::inbox_item_from_row)
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        drop(statement);
        let has_more = items.len() > limit;
        items.truncate(limit);
        self.present_items(&connection, caller, &mut items, now)?;
        self.show_item_tasks(caller, &mut items, now);
        Ok(AwaitingReply {
            items,
            asks,
            has_more,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Map, Value};
    use vulcan_core::{PermissionProfile, VaultPaths};

    use crate::mcp_authority::McpClientAttribution;
    use crate::mcp_hub::call_hub_tool;

    const HUB: &str = r#"
[hub]
enabled = true

[hub.topics.coordination]
description = "Coordination."

[hub.roles.dispatcher]
holders = ["grant:hub-sprite"]
"#;

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temporary.path().join(".vulcan")).unwrap();
        std::fs::write(temporary.path().join(".vulcan/config.toml"), HUB).unwrap();
        let paths = VaultPaths::new(temporary.path());
        (temporary, paths)
    }

    fn client(name: &str) -> McpClientAttribution {
        McpClientAttribution {
            grant_key: Some(format!("key-{name}")),
            grant_name: Some(name.to_string()),
            ..McpClientAttribution::default()
        }
    }

    fn call(
        paths: &VaultPaths,
        client: &McpClientAttribution,
        name: &str,
        arguments: &Value,
    ) -> Result<Value, crate::mcp_protocol::McpMethodError> {
        let arguments: Map<String, Value> = arguments.as_object().unwrap().clone();
        call_hub_tool(
            paths,
            &PermissionProfile::writer(),
            "writer",
            client,
            name,
            &arguments,
        )
        .expect("a hub tool")
        .map(|result| result["structuredContent"].clone())
    }

    fn ok(
        paths: &VaultPaths,
        client: &McpClientAttribution,
        name: &str,
        arguments: &Value,
    ) -> Value {
        call(paths, client, name, arguments).unwrap_or_else(|error| panic!("{name}: {error:?}"))
    }

    fn bodies(awaiting: &Value) -> Vec<String> {
        awaiting["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["body"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn open_expects_reply_posts_wait_on_their_addressee_until_answered() {
        let (_temporary, paths) = vault();
        let (asker, worker, sprite) = (client("asker"), client("worker"), client("hub-sprite"));
        let awaiting = json!({ "expects_reply": true });
        // The worker must be known by name to be addressed.
        ok(&paths, &worker, "inbox", &json!({}));

        // To a grant: no ask is made, so Needs me would not show it.
        let direct = ok(
            &paths,
            &asker,
            "post",
            &json!({ "to": "grant:worker", "body": "Which branch?", "expects_reply": true }),
        );
        let thread = direct["thread"]["id"].as_str().unwrap().to_string();
        // In a topic thread the worker never joined: not waiting on it.
        ok(
            &paths,
            &asker,
            "post",
            &json!({ "to": "topic:coordination", "body": "Anyone?", "expects_reply": true }),
        );
        // To a role: an ask, listed under `asks` for its holder.
        ok(
            &paths,
            &asker,
            "post",
            &json!({ "to": "@dispatcher", "body": "Deploy?", "expects_reply": true }),
        );

        // Read or not, the question waits on the worker.
        let inbox = ok(&paths, &worker, "inbox", &json!({}));
        ok(
            &paths,
            &worker,
            "inbox",
            &json!({ "mark_read_through": inbox["next_position"] }),
        );
        let open = ok(&paths, &worker, "inbox", &awaiting);
        assert_eq!(bodies(&open), ["Which branch?"]);
        assert_eq!(open["asks"], json!([]));
        // Not on the asker: its own posts.
        assert!(bodies(&ok(&paths, &asker, "inbox", &awaiting)).is_empty());
        // The role's ask waits on its holder.
        let holder = ok(&paths, &sprite, "inbox", &awaiting);
        assert!(bodies(&holder).is_empty());
        assert_eq!(holder["asks"].as_array().unwrap().len(), 1);

        // A follow-up by the asker keeps it open; the worker's reply closes it.
        ok(
            &paths,
            &asker,
            "post",
            &json!({ "thread": thread, "body": "Any idea?", "expects_reply": true }),
        );
        assert_eq!(
            bodies(&ok(&paths, &worker, "inbox", &awaiting)),
            ["Which branch?", "Any idea?"]
        );
        ok(
            &paths,
            &worker,
            "post",
            &json!({ "thread": thread, "body": "main" }),
        );
        assert!(bodies(&ok(&paths, &worker, "inbox", &awaiting)).is_empty());

        // It lists, it never marks read.
        let refused = call(
            &paths,
            &worker,
            "inbox",
            &json!({ "expects_reply": true, "mark_read_through": 1 }),
        )
        .unwrap_err();
        assert!(format!("{refused:?}").contains("marks nothing read"));
    }
}
