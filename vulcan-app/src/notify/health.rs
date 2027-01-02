//! The outbox report on the daemon's `/health` and `/metrics` (design §3.6,
//! §9): how many deliveries wait or failed, how old the oldest waiting one
//! is, and each channel's last success and failure, so a scraper on the
//! sending host can alert on a stale outbox. A collector adds its
//! forwarding devices (central sync notifications §9): how many are stale
//! and how long ago each was last heard.

use super::outbox::Outbox;
use crate::AppError;
use serde::Serialize;
use std::fmt::Write as _;
use std::path::Path;

/// The outbox as `/health` reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct OutboxHealth {
    /// Whether this device has an outbox at all.
    pub present: bool,
    /// Deliveries waiting to be sent, retries included.
    pub pending: usize,
    /// Deliveries given up on (configuration errors).
    pub failed: usize,
    /// When the record of the oldest waiting delivery was made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_pending_ms: Option<i64>,
    /// Its age; 0 when nothing waits.
    pub oldest_pending_age_seconds: u64,
    pub channels: Vec<ChannelReport>,
    /// Forwarding devices reported stale and not heard since.
    pub devices_stale: usize,
    /// Each forwarding device heard from, by name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<DeviceReport>,
}

/// One forwarding device's health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceReport {
    pub device: String,
    /// Seconds since its last heartbeat, on this device's clock.
    pub last_heard_seconds: u64,
    pub stale: bool,
}

/// One channel's health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelReport {
    pub channel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_ms: Option<i64>,
    /// Its last attempt failed.
    pub failing: bool,
    /// The last failure's message; only the device's own credential sees it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// The health of the outbox under `state_root` at `now_ms`. A device
/// without an outbox reports an empty one, `present: false`.
pub fn outbox_health(state_root: &Path, now_ms: i64) -> Result<OutboxHealth, AppError> {
    let Some(outbox) = Outbox::open_existing(state_root)? else {
        return Ok(OutboxHealth::default());
    };
    let status = outbox.status(0)?;
    let mut devices = Vec::new();
    for (device, state) in super::devices::load_devices(&outbox)? {
        let stale = super::devices::load_stale(&outbox, &device)?.is_some();
        devices.push(DeviceReport {
            last_heard_seconds: u64::try_from((now_ms - state.last_heard_ms).max(0) / 1_000)
                .unwrap_or_default(),
            device,
            stale,
        });
    }
    Ok(OutboxHealth {
        devices_stale: devices.iter().filter(|device| device.stale).count(),
        devices,
        present: true,
        pending: status.pending,
        failed: status.failed,
        oldest_pending_ms: status.oldest_pending_ms,
        oldest_pending_age_seconds: status.oldest_pending_ms.map_or(0, |oldest| {
            u64::try_from((now_ms - oldest).max(0) / 1_000).unwrap_or_default()
        }),
        channels: status
            .channels
            .into_iter()
            .map(|channel| ChannelReport {
                failing: channel
                    .last_error_ms
                    .is_some_and(|error| channel.last_success_ms.is_none_or(|ok| error > ok)),
                channel: channel.channel,
                last_success_ms: channel.last_success_ms,
                last_error_ms: channel.last_error_ms,
                last_error: channel.last_error,
            })
            .collect(),
    })
}

impl OutboxHealth {
    /// The report without failure messages, for credentials other than the
    /// device's own.
    #[must_use]
    pub fn without_messages(mut self) -> Self {
        for channel in &mut self.channels {
            channel.last_error = None;
        }
        self
    }

    /// Appends the report as Prometheus text-format gauges.
    pub fn write_metrics(&self, out: &mut String) {
        gauge(
            out,
            "vulcan_notify_outbox_present",
            "Whether this device has a notification outbox.",
            &[(String::new(), u64::from(self.present).to_string())],
        );
        gauge(
            out,
            "vulcan_notify_outbox_pending",
            "Notification deliveries waiting to be sent, retries included.",
            &[(String::new(), self.pending.to_string())],
        );
        gauge(
            out,
            "vulcan_notify_outbox_failed",
            "Notification deliveries given up on.",
            &[(String::new(), self.failed.to_string())],
        );
        gauge(
            out,
            "vulcan_notify_outbox_oldest_pending_age_seconds",
            "Age of the oldest waiting notification delivery; 0 when none waits.",
            &[(String::new(), self.oldest_pending_age_seconds.to_string())],
        );
        let per_channel = |value: fn(&ChannelReport) -> Option<String>| {
            self.channels
                .iter()
                .filter_map(|channel| {
                    value(channel).map(|value| {
                        (
                            format!("{{channel=\"{}\"}}", label_value(&channel.channel)),
                            value,
                        )
                    })
                })
                .collect::<Vec<_>>()
        };
        gauge(
            out,
            "vulcan_notify_channel_last_success_timestamp_seconds",
            "When the channel last delivered, as a Unix time.",
            &per_channel(|channel| channel.last_success_ms.map(seconds)),
        );
        gauge(
            out,
            "vulcan_notify_channel_last_error_timestamp_seconds",
            "When the channel last failed, as a Unix time.",
            &per_channel(|channel| channel.last_error_ms.map(seconds)),
        );
        gauge(
            out,
            "vulcan_notify_channel_failing",
            "Whether the channel's last attempt failed.",
            &per_channel(|channel| Some(u64::from(channel.failing).to_string())),
        );
        if self.present {
            gauge(
                out,
                "vulcan_notify_devices_stale",
                "Forwarding devices reported stale and not heard from since.",
                &[(String::new(), self.devices_stale.to_string())],
            );
        }
        gauge(
            out,
            "vulcan_notify_devices_last_heard_seconds",
            "Seconds since each forwarding device's last heartbeat.",
            &self
                .devices
                .iter()
                .map(|device| {
                    (
                        format!("{{device=\"{}\"}}", label_value(&device.device)),
                        device.last_heard_seconds.to_string(),
                    )
                })
                .collect::<Vec<_>>(),
        );
    }
}

/// `ms` as seconds with three decimals.
fn seconds(ms: i64) -> String {
    let sign = if ms < 0 { "-" } else { "" };
    let ms = ms.unsigned_abs();
    format!("{sign}{}.{:03}", ms / 1_000, ms % 1_000)
}

/// Writes one gauge with its samples, each `(labels, value)`. A gauge
/// without samples is left out.
pub fn gauge(out: &mut String, name: &str, help: &str, samples: &[(String, String)]) {
    if samples.is_empty() {
        return;
    }
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} gauge");
    for (labels, value) in samples {
        let _ = writeln!(out, "{name}{labels} {value}");
    }
}

/// `value` escaped for a Prometheus label value.
#[must_use]
pub fn label_value(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::{
        DeliveryError, Notification, NotificationDetail, NotificationKind, NotificationLevel,
        PlannedDelivery,
    };

    #[test]
    fn a_device_without_an_outbox_reports_an_empty_one() {
        let temp = tempfile::tempdir().unwrap();
        let health = outbox_health(temp.path(), 0).unwrap();
        assert!(!health.present);
        let mut text = String::new();
        health.write_metrics(&mut text);
        assert!(text.contains("vulcan_notify_outbox_present 0\n"));
        assert!(text.contains("vulcan_notify_outbox_oldest_pending_age_seconds 0\n"));
        assert!(!text.contains("vulcan_notify_channel_failing"));
        assert!(!text.contains("vulcan_notify_devices"));
    }

    #[test]
    fn forwarding_devices_are_reported_with_their_age_and_staleness() {
        use crate::notify::devices::{record_heartbeat, Heartbeat};
        use crate::notify::forward::ForwardSource;
        let temp = tempfile::tempdir().unwrap();
        let mut outbox = Outbox::open(temp.path()).unwrap();
        let person = crate::notify::NotificationPersonConfig::default();
        record_heartbeat(
            &mut outbox,
            Some(&person),
            "grimoire",
            &ForwardSource {
                device: "mako".to_string(),
                person: "eric".to_string(),
                may_alert: false,
            },
            &Heartbeat::new("0.7.2", 15, Vec::new()),
            1_000,
        )
        .unwrap();
        let health = outbox_health(temp.path(), 121_000).unwrap();
        assert_eq!(health.devices_stale, 0);
        assert_eq!(health.devices[0].last_heard_seconds, 120);
        let mut text = String::new();
        health.write_metrics(&mut text);
        assert!(text.contains("vulcan_notify_devices_stale 0\n"), "{text}");
        assert!(text.contains("vulcan_notify_devices_last_heard_seconds{device=\"mako\"} 120\n"));
    }

    #[test]
    fn pending_deliveries_age_and_failing_channels_are_reported() {
        let temp = tempfile::tempdir().unwrap();
        let mut outbox = Outbox::open(temp.path()).unwrap();
        let mut record = Notification::new(
            NotificationKind::Sync,
            NotificationLevel::Notify,
            "eric",
            "notes",
            "sync:1",
            "Sync failed",
            "Body",
        );
        record.created_ms = 1_000_000;
        outbox
            .enqueue(
                &record,
                &[PlannedDelivery {
                    channel: "email".to_string(),
                    detail: NotificationDetail::Full,
                    quiet: false,
                }],
                1_000_000,
            )
            .unwrap();
        outbox.record_channel_success("email", 900_000).unwrap();
        outbox
            .record_channel_failure(
                "email",
                &DeliveryError::Retryable("connection refused".to_string()),
                950_000,
            )
            .unwrap();
        outbox
            .record_channel_success("home_assistant", 990_000)
            .unwrap();
        let health = outbox_health(temp.path(), 1_600_000).unwrap();
        assert!(health.present);
        assert_eq!(health.pending, 1);
        assert_eq!(health.oldest_pending_age_seconds, 600);
        let email = &health.channels[0];
        assert_eq!(email.channel, "email");
        assert!(email.failing);
        assert_eq!(
            email.last_error.as_deref(),
            Some("connection refused (will retry)")
        );
        assert!(!health.channels[1].failing);

        let quiet = health.clone().without_messages();
        assert!(quiet.channels[0].last_error.is_none());
        let mut text = String::new();
        health.write_metrics(&mut text);
        for line in [
            "# TYPE vulcan_notify_outbox_pending gauge",
            "vulcan_notify_outbox_pending 1",
            "vulcan_notify_outbox_failed 0",
            "vulcan_notify_outbox_oldest_pending_age_seconds 600",
            "vulcan_notify_channel_last_success_timestamp_seconds{channel=\"email\"} 900.000",
            "vulcan_notify_channel_last_error_timestamp_seconds{channel=\"email\"} 950.000",
            "vulcan_notify_channel_failing{channel=\"email\"} 1",
            "vulcan_notify_channel_failing{channel=\"home_assistant\"} 0",
        ] {
            assert!(
                text.lines().any(|candidate| candidate == line),
                "{line}\n{text}"
            );
        }
        assert!(!text.contains("connection refused"));
        assert_eq!(label_value("a\"b\\c"), "a\\\"b\\\\c");
    }
}
