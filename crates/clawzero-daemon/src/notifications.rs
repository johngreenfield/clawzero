use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use clawzero_common::ipc::{NotificationDelivery, NotificationEntry, NotificationPriority};
use serde::{Deserialize, Serialize};

/// Maximum number of notifications retained in memory (newest first) to keep daemon RSS low.
pub const MAX_NOTIFICATIONS: usize = 25;

/// Maximum sanitized notification title length in Unicode scalar values.
pub const MAX_TITLE_CHARS: usize = 120;

/// Maximum sanitized notification body length in Unicode scalar values.
pub const MAX_BODY_CHARS: usize = 1024;

/// Raw JSON parameters accepted by OpenClaw's `system.notify` node command.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemNotifyParams {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub priority: NotificationPriority,
    #[serde(default)]
    pub delivery: NotificationDelivery,
}

/// Sanitized notification ready to be inserted into [`NotificationStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedNotification {
    pub title: String,
    pub body: String,
    pub priority: NotificationPriority,
    pub delivery: NotificationDelivery,
}

/// Result payload returned in `node.invoke.result` for `system.notify`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemNotifyResult {
    pub ok: bool,
    pub id: u64,
    pub delivered: bool,
    pub priority: NotificationPriority,
    pub delivery: NotificationDelivery,
}

/// Internal broadcast event emitted when a new notification arrives (hook for CZ-12 audio chime).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationEvent {
    pub id: u64,
    pub title: String,
    pub priority: NotificationPriority,
    pub delivery: NotificationDelivery,
    pub timestamp_secs: u64,
}

/// Parse, validate, sanitize, and clamp `system.notify` parameters.
pub fn parse_and_sanitize_notify_params(
    params_json: Option<&str>,
) -> Result<SanitizedNotification, String> {
    let raw = params_json
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "system.notify requires a JSON params object".to_string())?;

    let parsed: SystemNotifyParams =
        serde_json::from_str(raw).map_err(|e| format!("invalid system.notify params: {e}"))?;

    let clean_title = sanitize_single_line(&parsed.title, MAX_TITLE_CHARS);
    let clean_body = sanitize_multiline(&parsed.body, MAX_BODY_CHARS);

    if clean_title.is_empty() && clean_body.is_empty() {
        return Err("system.notify requires a non-empty title or body".to_string());
    }

    let title = if clean_title.is_empty() {
        "Notification".to_string()
    } else {
        clean_title
    };

    Ok(SanitizedNotification {
        title,
        body: clean_body,
        priority: parsed.priority,
        delivery: parsed.delivery,
    })
}

fn sanitize_single_line(input: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut last_was_space = false;
    for ch in input.chars() {
        let mapped = if ch == '\r' || ch == '\n' || ch == '\t' {
            ' '
        } else if ch.is_control() {
            continue;
        } else {
            ch
        };
        if mapped == ' ' {
            if out.is_empty() || last_was_space {
                continue;
            }
            last_was_space = true;
        } else {
            last_was_space = false;
        }
        out.push(mapped);
    }
    let trimmed = out.trim();
    clamp_chars(trimmed, max_chars)
}

fn sanitize_multiline(input: &str, max_chars: usize) -> String {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::new();
    for ch in normalized.chars() {
        if ch == '\n' {
            out.push('\n');
        } else if ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    let trimmed = out.trim();
    clamp_chars(trimmed, max_chars)
}

fn clamp_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

/// Return current UTC Unix timestamp in seconds.
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Bounded in-memory ring buffer storing up to [`MAX_NOTIFICATIONS`] entries (newest first).
#[derive(Debug)]
pub struct NotificationStore {
    next_id: u64,
    entries: VecDeque<NotificationEntry>,
}

impl Default for NotificationStore {
    fn default() -> Self {
        Self::new()
    }
}

impl NotificationStore {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            entries: VecDeque::with_capacity(MAX_NOTIFICATIONS),
        }
    }

    /// Push a sanitized notification to the front, evicting the oldest entry if full.
    pub fn push(&mut self, notif: SanitizedNotification, timestamp_secs: u64) -> NotificationEntry {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);

        let entry = NotificationEntry {
            id,
            title: notif.title,
            body: notif.body,
            priority: notif.priority,
            delivery: notif.delivery,
            timestamp_secs,
            read: false,
        };

        if self.entries.len() >= MAX_NOTIFICATIONS {
            self.entries.pop_back();
        }
        self.entries.push_front(entry.clone());
        entry
    }

    /// Return all stored notifications, newest first.
    pub fn list(&self) -> Vec<NotificationEntry> {
        self.entries.iter().cloned().collect()
    }

    /// Count unread notifications currently in the buffer.
    pub fn unread_count(&self) -> usize {
        self.entries.iter().filter(|e| !e.read).count()
    }

    /// Mark a notification as read by `id`. Returns `true` if found.
    pub fn mark_read(&mut self, id: u64) -> bool {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.read = true;
            true
        } else {
            false
        }
    }

    /// Clear all stored notifications (monotonic ID counter is preserved).
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_defaults_and_sanitizes_notify_params() {
        let parsed = parse_and_sanitize_notify_params(Some(
            r#"{"title":"  Build\nReady\u0007  ","body":"Line 1\r\nLine 2\u0000"}"#,
        ))
        .expect("parse valid notify params");

        assert_eq!(parsed.title, "Build Ready");
        assert_eq!(parsed.body, "Line 1\nLine 2");
        assert_eq!(parsed.priority, NotificationPriority::Active);
        assert_eq!(parsed.delivery, NotificationDelivery::Auto);
    }

    #[test]
    fn clamps_title_and_body_lengths_safely() {
        let long_title = "T".repeat(200);
        let long_body = "B".repeat(2000);
        let json = serde_json::json!({
            "title": long_title,
            "body": long_body,
            "priority": "timeSensitive",
            "delivery": "overlay"
        })
        .to_string();

        let parsed = parse_and_sanitize_notify_params(Some(&json)).expect("clamp long params");
        assert_eq!(parsed.title.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(parsed.body.chars().count(), MAX_BODY_CHARS);
        assert_eq!(parsed.priority, NotificationPriority::TimeSensitive);
        assert_eq!(parsed.delivery, NotificationDelivery::Overlay);
    }

    #[test]
    fn rejects_empty_or_invalid_priority_notify_params() {
        assert!(parse_and_sanitize_notify_params(None).is_err());
        assert!(parse_and_sanitize_notify_params(Some(r#"{"title":"   ","body":""}"#)).is_err());
        assert!(parse_and_sanitize_notify_params(Some(
            r#"{"title":"Hi","body":"There","priority":"urgent"}"#
        ))
        .is_err());
    }

    #[test]
    fn ring_buffer_evicts_oldest_and_tracks_unread() {
        let mut store = NotificationStore::new();
        for i in 1..=(MAX_NOTIFICATIONS + 5) {
            let entry = store.push(
                SanitizedNotification {
                    title: format!("Msg {i}"),
                    body: format!("Body {i}"),
                    priority: NotificationPriority::Active,
                    delivery: NotificationDelivery::Auto,
                },
                1_700_000_000 + i as u64,
            );
            assert_eq!(entry.id, i as u64);
        }

        let list = store.list();
        assert_eq!(list.len(), MAX_NOTIFICATIONS);
        // Newest first
        assert_eq!(list[0].id, (MAX_NOTIFICATIONS + 5) as u64);
        assert_eq!(list[MAX_NOTIFICATIONS - 1].id, 6);
        assert_eq!(store.unread_count(), MAX_NOTIFICATIONS);

        assert!(store.mark_read(30));
        assert!(!store.mark_read(999));
        assert_eq!(store.unread_count(), MAX_NOTIFICATIONS - 1);

        store.clear();
        assert!(store.list().is_empty());
        assert_eq!(store.unread_count(), 0);

        // Monotonic ID continues after clear
        let next = store.push(
            SanitizedNotification {
                title: "After clear".to_string(),
                body: String::new(),
                priority: NotificationPriority::Passive,
                delivery: NotificationDelivery::System,
            },
            1_700_000_100,
        );
        assert_eq!(next.id, (MAX_NOTIFICATIONS + 6) as u64);
    }
}
