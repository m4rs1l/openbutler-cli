//! The host's live action catalog, cached beside the visibility
//! snapshot.
//!
//! Compatibility is decided here from facts, never from version numbers:
//! `status` refreshes the host's declared action list (`about.report`),
//! and two readers consume it - `require_declared`, so a stale pin never
//! refuses an action the host actually declares, and the status screen,
//! which names the actions this build does not know. A cache miss falls
//! back to the pinned catalog: offline help keeps working.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// The cache lives a day: a refresh on the next day's first status.
const TTL: Duration = Duration::from_secs(24 * 60 * 60);
const FILE: &str = "catalog.json";

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// The cached host actions while fresh; `None` on a miss, a stale entry
/// or a malformed file (the caller falls back to the pin).
fn cached(data_dir: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(path(data_dir)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    if value.get("v")?.as_u64()? != 1 {
        return None;
    }
    let fetched = value.get("fetchedAt")?.as_u64()?;
    let age = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    if age.saturating_sub(fetched) > TTL.as_secs() {
        return None;
    }
    value
        .get("actions")?
        .as_array()?
        .iter()
        .filter_map(|entry| entry.as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .into()
}

/// Caches the host's declared actions from an `about.report` answer the
/// caller already holds (the status path fetches it on the same
/// connection - a second dial would race the first one's close).
pub fn store(data_dir: &Path, about: &Value) {
    let Some(actions) = about.get("actions").and_then(Value::as_array) else {
        return;
    };
    let names = actions
        .iter()
        .filter_map(|entry| entry.get("action").and_then(Value::as_str))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if names.is_empty() {
        return;
    }
    let payload = serde_json::json!({
        "v": 1,
        "fetchedAt": SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|age| age.as_secs())
            .unwrap_or(0),
        "actions": names,
    });
    let _ = std::fs::write(
        path(data_dir),
        serde_json::to_vec(&payload).unwrap_or_default(),
    );
}

/// Whether the host declares `action`, from the fresh cache only. A miss
/// means "no evidence" - the pinned catalog decides after this.
pub fn host_declares(data_dir: &Path, action: &str) -> bool {
    cached(data_dir).is_some_and(|actions| actions.iter().any(|known| known == action))
}

/// The actions the host declares that this build does not know: the one
/// direction version skew can actually produce (the pin may trail the
/// host, never lead it - pinsync keeps that). Empty on a cache miss.
pub fn host_lacks(data_dir: &Path) -> Vec<String> {
    cached(data_dir)
        .map(|actions| {
            actions
                .into_iter()
                .filter(|action| !openbutler_protocol::is_known(action))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}
