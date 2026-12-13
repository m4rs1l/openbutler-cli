//! `openbutler config` — the manager screen: what is set up and what
//! still stands between this machine and a run.
//!
//! Source: `cli-main.ts` `runConfig` (L169-213). Every decision — labels,
//! counts, the default pair, readiness sentences, the table layout, the
//! line order — is made by the host (`config.report`), which answers the
//! finished screen lines. This module prints them and applies its own glyph
//! palette. Divergences are recorded here:
//! - the source awaited the catalog download inside the command and printed
//!   real tool counts on the first run; our host starts the download and
//!   answers at once, so a first run shows `unknown` and the extra line
//!   says why;
//! - there is no default provider or model anywhere in the host's
//!   report: readiness counts configured providers only, and the hint
//!   names `providers add`;
//! - provider rows follow the stored `providerOrder`; when no order was ever
//!   recorded they list id-sorted, because our settings maps are sorted and
//!   the source's YAML insertion order is not recoverable from them.

use std::path::Path;

use serde::Deserialize;

use crate::CliError;

/// The host's answer: the finished screen lines.
#[derive(Deserialize)]
struct ConfigReport {
    lines: Vec<crate::ui::ScreenLine>,
}

/// Fetches and prints the host's screen.
pub async fn run(data_dir: &Path) -> Result<String, CliError> {
    let result = super::ask(data_dir, "config.report").await?;
    let report: ConfigReport =
        serde_json::from_value(result).map_err(|source| CliError::Decode {
            action: "config.report",
            source,
        })?;
    Ok(crate::ui::screen(&report.lines))
}

/// `openbutler config update on|off` - the patch retrieval switch over
/// the wire. The host saves it and reloads its live copy; this prints
/// the state the host confirmed.
pub async fn set_update(data_dir: &Path, enabled: bool) -> Result<String, CliError> {
    let answer = super::ask_with(
        data_dir,
        "settings.set-update",
        ("enabled", serde_json::json!(enabled)),
    )
    .await?;
    let stored = answer["enabled"].as_bool().unwrap_or(enabled);
    Ok(format!(
        "Update retrieval is {}.",
        if stored { "on" } else { "off" }
    ))
}
