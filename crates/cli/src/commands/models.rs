//! The models surface: `--list-models` (the models a tool-using turn
//! can run on) and `models add|remove` (one id on a provider's saved
//! list). The host composes the list screen (`catalog.listToolModels`):
//! the rows, the count in the header, the slice and the narrowing
//! sentence. This module carries the flags and prints what came back,
//! so a client can never disagree with the host about which model can
//! call a tool — or about what a saved list now holds.

use std::path::Path;

use serde::Deserialize;

use crate::CliError;
use crate::commands::rpc::call_fields;
use crate::commands::session::EnsureDaemon;

/// The host's answer: the finished screen plus the counts it printed.
#[derive(Deserialize)]
struct ModelList {
    lines: Vec<crate::ui::ScreenLine>,
}

/// Asks the host and prints its lines.
pub async fn list(
    data_dir: &Path,
    provider: Option<String>,
    filter: Option<String>,
    limit: Option<u32>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut fields: Vec<(&str, serde_json::Value)> = Vec::new();
    if let Some(provider) = provider {
        fields.push(("provider", serde_json::Value::String(provider)));
    }
    if let Some(filter) = filter {
        fields.push(("filter", serde_json::Value::String(filter)));
    }
    if let Some(limit) = limit {
        fields.push(("limit", serde_json::Value::from(limit)));
    }
    let mut client =
        crate::commands::session::connect_for(data_dir, "catalog.listToolModels", ensure).await?;
    let result = call_fields(&mut client, "catalog.listToolModels", fields).await?;
    let list: ModelList = serde_json::from_value(result).map_err(|source| CliError::Decode {
        action: "catalog.listToolModels",
        source,
    })?;
    Ok(crate::ui::screen(&list.lines))
}

/// Add one model id to a provider's saved list (`settings.models`):
/// the host validates, saves and composes the sentence printed here.
pub async fn add(
    data_dir: &Path,
    provider: String,
    model: String,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    change(data_dir, "add", provider, model, ensure).await
}

/// Remove one model id from a provider's saved list; an absent id is
/// the host's own no-op sentence, not a client guess.
pub async fn remove(
    data_dir: &Path,
    provider: String,
    model: String,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    change(data_dir, "remove", provider, model, ensure).await
}

/// One `settings.models` round trip, answered with the host's sentence.
async fn change(
    data_dir: &Path,
    command: &str,
    provider: String,
    model: String,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut client =
        crate::commands::session::connect_for(data_dir, "settings.models", ensure).await?;
    let result = call_fields(
        &mut client,
        "settings.models",
        vec![
            ("command", serde_json::json!(command)),
            ("provider", serde_json::json!(provider)),
            ("model", serde_json::json!(model)),
        ],
    )
    .await?;
    result
        .get("sentence")
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            CliError::Answer("the daemon answered settings.models without a sentence".to_owned())
        })
}
