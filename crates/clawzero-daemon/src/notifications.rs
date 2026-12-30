use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use clawzero_common::error::ClawZeroError;
use clawzero_common::ipc::{
    MessageDirection, NotificationDelivery, NotificationEntry, NotificationPriority,
};
use serde::{Deserialize, Serialize};

static NOTIF_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Derive the persisted `notifications.json` path alongside `config_path`.
pub fn notifications_path_for_config(config_path: &Path) -> PathBuf {
    let parent = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    parent.join("notifications.json")
}

/// Maximum number of notifications retained in memory (newest first) to keep daemon RSS low.
pub const MAX_NOTIFICATIONS: usize = 25;

/// Maximum sanitized notification title length in Unicode scalar values.
pub const MAX_TITLE_CHARS: usize = 120;

/// Maximum sanitized notification body length in Unicode scalar values.
pub const MAX_BODY_CHARS: usize = 1024;

/// Maximum sanitized prompt / chat reply length in Unicode scalar values.
pub const MAX_PROMPT_CHARS: usize = 2000;

/// Sanitize and clamp multi-line prompt or chat reply text to `max_chars`.
pub fn sanitize_chat_text(input: &str, max_chars: usize) -> String {
    sanitize_multiline(input, max_chars)
}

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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedNotifications {
    #[serde(default = "default_schema_version")]
    version: u32,
    #[serde(default = "default_next_id")]
    next_id: u64,
    #[serde(default)]
    entries: Vec<NotificationEntry>,
}

fn default_schema_version() -> u32 {
    1
}

fn default_next_id() -> u64 {
    1
}

/// Bounded in-memory ring buffer storing up to [`MAX_NOTIFICATIONS`] entries (newest first),
/// with atomic `0600` persistence to `notifications.json`.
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

    /// Load persisted notifications from `path`, gracefully falling back to an empty store
    /// if the file is missing or corrupt while preserving monotonic IDs.
    pub fn load_or_default(path: &Path) -> Self {
        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Self::new(),
            Err(err) => {
                eprintln!(
                    "clawzero-daemon: failed to read {}: {err}; starting with empty notification buffer",
                    path.display()
                );
                return Self::new();
            }
        };

        match serde_json::from_str::<PersistedNotifications>(&raw) {
            Ok(mut persisted) => {
                if persisted.entries.len() > MAX_NOTIFICATIONS {
                    persisted.entries.truncate(MAX_NOTIFICATIONS);
                }
                let max_seen = persisted.entries.iter().map(|e| e.id).max().unwrap_or(0);
                let next_id = persisted.next_id.max(max_seen.saturating_add(1)).max(1);
                Self {
                    next_id,
                    entries: persisted.entries.into(),
                }
            }
            Err(err) => {
                eprintln!(
                    "clawzero-daemon: corrupt {}: {err}; starting with empty notification buffer",
                    path.display()
                );
                Self::new()
            }
        }
    }

    /// Atomically persist the notification ring buffer to `path` with `0600` permissions on Unix.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ClawZeroError> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        if !parent.exists() {
            fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            }
        }

        let seq = NOTIF_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("notifications.json");
        let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

        let snapshot = PersistedNotifications {
            version: 1,
            next_id: self.next_id,
            entries: self.entries.iter().cloned().collect(),
        };
        let serialized = serde_json::to_string_pretty(&snapshot).map_err(|e| {
            ClawZeroError::Config(format!("failed to serialize notifications: {e}"))
        })?;

        let write_result = (|| -> Result<(), ClawZeroError> {
            let mut file = open_private_file(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }

    /// Push an outgoing prompt message to the front (`read: true`, `direction: Outgoing`).
    pub fn push_outgoing(
        &mut self,
        title: String,
        body: String,
        timestamp_secs: u64,
    ) -> NotificationEntry {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);

        let entry = NotificationEntry {
            id,
            title,
            body,
            priority: NotificationPriority::Active,
            delivery: NotificationDelivery::Auto,
            timestamp_secs,
            read: true,
            direction: MessageDirection::Outgoing,
        };

        if self.entries.len() >= MAX_NOTIFICATIONS {
            self.entries.pop_back();
        }
        self.entries.push_front(entry.clone());
        entry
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
            direction: MessageDirection::Incoming,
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

#[cfg(unix)]
fn open_private_file(path: &Path) -> Result<File, std::io::Error> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_file(path: &Path) -> Result<File, std::io::Error> {
    use std::fs::OpenOptions;

    OpenOptions::new().write(true).create_new(true).open(path)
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

    #[test]
    fn persists_and_reloads_ring_buffer_preserving_monotonic_ids() {
        let dir = std::env::temp_dir().join(format!(
            "clawzero-notif-persist-{}-{}",
            std::process::id(),
            NOTIF_TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let path = dir.join("notifications.json");

        let mut store = NotificationStore::new();
        let e1 = store.push(
            SanitizedNotification {
                title: "First".to_string(),
                body: "Body 1".to_string(),
                priority: NotificationPriority::Active,
                delivery: NotificationDelivery::Auto,
            },
            1_700_000_001,
        );
        let e2 = store.push(
            SanitizedNotification {
                title: "Second".to_string(),
                body: "Body 2".to_string(),
                priority: NotificationPriority::TimeSensitive,
                delivery: NotificationDelivery::Overlay,
            },
            1_700_000_002,
        );
        store.mark_read(e1.id);
        store.save_atomic(&path).expect("save notifications");

        let mut reloaded = NotificationStore::load_or_default(&path);
        let list = reloaded.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, e2.id);
        assert_eq!(list[0].direction, MessageDirection::Incoming);
        assert!(!list[0].read);
        assert_eq!(list[1].id, e1.id);
        assert!(list[1].read);

        // Next pushed ID stays strictly monotonic after reload
        let e3 = reloaded.push(
            SanitizedNotification {
                title: "Third".to_string(),
                body: String::new(),
                priority: NotificationPriority::Passive,
                delivery: NotificationDelivery::System,
            },
            1_700_000_003,
        );
        assert_eq!(e3.id, e2.id + 1);

        // Corrupt JSON gracefully falls back to empty buffer
        fs::write(&path, "{not-valid-json").expect("write corrupt");
        let fallback = NotificationStore::load_or_default(&path);
        assert!(fallback.list().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
