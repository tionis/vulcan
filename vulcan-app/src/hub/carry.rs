//! What a rebind carries from a grant to the grant taking over its
//! principal (`docs/specs/hub-attention.md` §3.1): read positions, thread
//! read marks, subscriptions and webhook doorbells. Threads and asks need
//! nothing carried: they are keyed by the principal the rebind shares.

use rusqlite::Connection;
use ulid::Ulid;

use super::index::sql;
use super::record::{
    HubRecord, PositionData, SubscriptionData, ThreadReadData, WebhookData, WebhookRemovedData,
    TYPE_POSITION_SET, TYPE_SUBSCRIPTION_SET, TYPE_THREAD_READ, TYPE_WEBHOOK_REMOVED,
    TYPE_WEBHOOK_SET,
};
use super::HubError;

/// The records that move grant `from`'s reading state to grant `to`:
/// thread read marks first (a carried `position.set` would drop marks at
/// or below it), then positions, then subscriptions and webhooks. When
/// `from` is revoked here already, which dropped its positions, a `to`
/// with no position of its own starts at `tail` instead of re-reading the
/// whole stream.
pub(super) fn carry_over(
    connection: &Connection,
    from: &str,
    to: &str,
    tail: u64,
    now: jiff::Timestamp,
) -> Result<Vec<HubRecord>, HubError> {
    let mut records = Vec::new();
    let marks: Vec<(String, String, u64, String)> = rows(
        connection,
        "SELECT reader, thread, position, updated_at FROM thread_positions
         WHERE reader = ?1 OR reader LIKE ?2",
        (from, now),
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get::<_, String>(3)?,
            ))
        },
    )?;
    for (reader, thread, position, time) in marks {
        let Some(reader) = rename(&reader, from, to) else {
            continue;
        };
        // Timed as the original mark and marked carried: the hourly mark
        // budget sums every grant of the principal, so the old grant's own
        // mark is what counts, and this copy does not count again.
        let time = time.parse().unwrap_or(now);
        records.push(HubRecord::new(
            TYPE_THREAD_READ,
            None,
            &ThreadReadData {
                reader,
                thread,
                position,
                carried: true,
            },
            time,
        )?);
    }
    let positions: Vec<(String, u64)> = rows(
        connection,
        "SELECT reader, position FROM positions WHERE reader = ?1 OR reader LIKE ?2",
        (from, now),
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let revoked: bool = connection
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM grant_names WHERE grant_key = ?1 AND revoked = 1)",
            [from],
            |row| row.get(0),
        )
        .map_err(sql)?;
    // Only a fresh grant starts at the tail: one that has read already
    // keeps its own position, and with it its unread posts.
    let has_own: bool = connection
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM positions WHERE reader = ?1)",
            [format!("grant:{to}")],
            |row| row.get(0),
        )
        .map_err(sql)?;
    if positions.is_empty() && revoked && !has_own {
        records.push(HubRecord::new(
            TYPE_POSITION_SET,
            None,
            &PositionData {
                reader: format!("grant:{to}"),
                position: tail,
            },
            now,
        )?);
    }
    for (reader, position) in positions {
        if let Some(reader) = rename(&reader, from, to) {
            records.push(HubRecord::new(
                TYPE_POSITION_SET,
                None,
                &PositionData { reader, position },
                now,
            )?);
        }
    }
    records.extend(carry_subscriptions(connection, from, to, now)?);
    Ok(records)
}

/// Subscriptions (under new ids) and live webhooks of grant `from` and its
/// sessions, owned by `to`; each old webhook is removed so it no longer
/// rings for a grant that is gone.
fn carry_subscriptions(
    connection: &Connection,
    from: &str,
    to: &str,
    now: jiff::Timestamp,
) -> Result<Vec<HubRecord>, HubError> {
    let mut records = Vec::new();
    for data in rows(
        connection,
        "SELECT data FROM subscriptions WHERE owner = ?1 OR owner LIKE ?2",
        (from, now),
        |row| row.get::<_, String>(0),
    )? {
        let Ok(mut subscription) = serde_json::from_str::<SubscriptionData>(&data) else {
            continue;
        };
        let Some(owner) = rename(&subscription.owner, from, to) else {
            continue;
        };
        subscription.id = Ulid::new().to_string();
        subscription.owner = owner;
        records.push(HubRecord::new(
            TYPE_SUBSCRIPTION_SET,
            None,
            &subscription,
            now,
        )?);
    }
    for data in rows(
        connection,
        "SELECT data FROM webhooks WHERE (owner = ?1 OR owner LIKE ?2) AND expires_at > ?3",
        (from, now),
        |row| row.get::<_, String>(0),
    )? {
        let Ok(old) = serde_json::from_str::<WebhookData>(&data) else {
            continue;
        };
        let Some(owner) = rename(&old.owner, from, to) else {
            continue;
        };
        if old
            .expires_at
            .parse::<jiff::Timestamp>()
            .is_ok_and(|end| end <= now)
        {
            continue;
        }
        let mut webhook = old.clone();
        webhook.id = super::webhooks::webhook_id(&owner, &webhook.url);
        webhook.owner = owner;
        webhook.caller.grant_key = to.to_string();
        records.push(HubRecord::new(TYPE_WEBHOOK_SET, None, &webhook, now)?);
        // The old one would ring too, for a grant that is gone.
        records.push(HubRecord::new(
            TYPE_WEBHOOK_REMOVED,
            None,
            &WebhookRemovedData {
                id: old.id,
                owner: old.owner,
            },
            now,
        )?);
    }
    Ok(records)
}

/// Rows of `query`, whose `?1` is `grant:<from>` and `?2` matches its
/// sessions' keys (`?3`, when used, is now).
fn rows<T>(
    connection: &Connection,
    query: &str,
    (from, now): (&str, jiff::Timestamp),
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, HubError> {
    let mut statement = connection.prepare(query).map_err(sql)?;
    let values = [
        format!("grant:{from}"),
        format!("session:%/{from}"),
        super::record::format_time(now),
    ];
    let count = statement.parameter_count();
    let rows = statement
        .query_map(rusqlite::params_from_iter(values.iter().take(count)), map)
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    Ok(rows)
}

/// `grant:<from>` or `session:<label>/<from>` as the same reader of `to`.
fn rename(reader: &str, from: &str, to: &str) -> Option<String> {
    if reader == format!("grant:{from}") {
        return Some(format!("grant:{to}"));
    }
    let label = reader
        .strip_prefix("session:")?
        .strip_suffix(&format!("/{from}"))?;
    Some(format!("session:{label}/{to}"))
}

#[cfg(test)]
mod tests {
    use super::rename;

    #[test]
    fn readers_are_renamed_with_their_sessions_and_nothing_else() {
        assert_eq!(
            rename("grant:01A", "01A", "01B").as_deref(),
            Some("grant:01B")
        );
        assert_eq!(
            rename("session:ec/01A", "01A", "01B").as_deref(),
            Some("session:ec/01B")
        );
        assert_eq!(rename("session:ec/x01A", "01A", "01B"), None);
        assert_eq!(rename("grant:01AB", "01A", "01B"), None);
        assert_eq!(rename("human:eric", "01A", "01B"), None);
    }
}
