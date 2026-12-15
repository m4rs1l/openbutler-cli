//! Visibility: the client-side half of the agreed Discord rule -
//! an option whose capability the account does not hold is never shown.
//!
//! The decision is not made here: the host publishes the acting account's
//! keys in `status.capabilities`, and `about.report` publishes the
//! action-to-capability contract. This module only persists what the host
//! answered and renders the help tree without the branches the keys do not
//! cover. No cache means the full tree: help never depends on a daemon
//! being reachable.
//!
//! The table below maps every CLI subcommand to the capability its actions
//! need (drift-pinned by `every_subcommand_is_classified`: a new
//! subcommand fails the gate until its row is decided).

use std::path::Path;

use serde_json::Value;

/// A subcommand that reaches the machine: no capability row of its own
/// (local pairing or credential work, or a parent whose children carry
/// the rows). Always shown.
const LOCAL: &[&str] = &[
    "connect", "help", "sessions", "daemon", "executor", "login", "logout", "mcp",
];

/// The capability every action behind a root subcommand needs.
/// Unknown names default to visible (a new command never vanishes
/// silently), but the drift test forces a decision before release.
pub fn required_capability(command: &str) -> Option<&'static str> {
    match command {
        // The account surface and the host maintenance surface.
        "admin" | "user" => Some("users.manage"),
        // The caller's own device sessions: every account holds `self`.
        "device" => Some("self"),
        // The caller's own surfaces: sandbox egress, the identity
        // line, the policy axes and the command rules. Every
        // account holds `self`; host-seed writes ride the
        // daemon-side settings exposure, not this row.
        "sandbox" | "whoami" | "policy" | "rules" => Some("self"),
        "keys" => Some("keys.manage"),
        "backup" | "stop" | "restart" | "uninstall" => Some("host.manage"),
        // The operational log, the ledgers and the audit chain.
        "log" | "audit" | "events" | "actions" => Some("logs.read"),
        // Host configuration and integrations (the providers add/remove
        // and models rows are gated per child below; this root row is
        // the models surface, which has no read half).
        "agent-computer" | "models" => Some("settings.manage"),
        // Reads and sessions: member-visible by their own keys. The
        // providers root is its bare list screen, like config's.
        "info" | "about" | "config" | "usage" | "providers" => Some("status.read"),
        "run" | "approve" => Some("sessions.write"),
        "notifications" => Some("notifications"),
        "skills" | "list-models" => Some("catalog.read"),
        _ => None,
    }
}

/// The capability a `daemon <sub>` row needs.
pub fn daemon_capability(sub: &str) -> Option<&'static str> {
    match sub {
        // Per-account MCP management rides the daemon surface: its
        // own grantable key, held by admins and granted members.
        "mcp" => Some("mcp.manage"),
        "status" => Some("status.read"),
        "stop" | "restart" | "run" | "start" | "enable" | "uninstall" | "update" => {
            Some("host.manage")
        }
        _ => None,
    }
}

/// The capability an `executor <sub>` row needs - the same local
/// process-management class as `daemon`: status is a read, start/stop
/// manage this machine's background serve.
pub fn executor_capability(sub: &str) -> Option<&'static str> {
    match sub {
        "status" => Some("status.read"),
        "start" | "stop" | "enable" | "disable" | "update" => Some("host.manage"),
        _ => None,
    }
}

/// The capability a `config <sub>` row needs (the bare `config` screen is
/// `status.read` at the root; the switch inside it is a settings write).
pub fn config_capability(sub: &str) -> Option<&'static str> {
    match sub {
        "update" => Some("settings.manage"),
        _ => None,
    }
}

/// The capability a `providers <sub>` row needs (the bare `providers`
/// screen is the list, `status.read` at the root; the writes inside it
/// are settings writes).
pub fn providers_capability(sub: &str) -> Option<&'static str> {
    match sub {
        "list" => Some("status.read"),
        "add" | "remove" => Some("settings.manage"),
        _ => None,
    }
}

/// The capability a `policy <sub>` row needs: the bare screen and an
/// own-account/own-session write are the caller's own surface (`self`);
/// a host-seed write names an action whose daemon-side exposure is
/// `settings.manage`, and that refusal stays the daemon's sentence -
/// the row itself stays visible so the caller learns it there.
pub fn policy_capability(sub: &str) -> Option<&'static str> {
    match sub {
        "show" | "set" => Some("self"),
        _ => None,
    }
}

/// The capability a `rules <sub>` row needs: the caller's own rules,
/// every account holds `self` (the daemon's identity gate).
pub fn rules_capability(sub: &str) -> Option<&'static str> {
    match sub {
        "list" | "add" | "remove" => Some("self"),
        _ => None,
    }
}

/// The capability a `sessions <sub>` row needs.
pub fn sessions_capability(sub: &str) -> Option<&'static str> {
    match sub {
        "prune" => Some("host.manage"),
        "search" => Some("sessions.read"),
        _ => None,
    }
}

/// Persist the host's own answer when a response carries it (`status`).
/// Best effort: a cache that cannot be written simply means the next
/// help renders the full tree - never a wrong one.
pub fn persist(data_dir: &Path, result: &Value) {
    let Some(keys) = result.get("capabilities").and_then(Value::as_array) else {
        return;
    };
    let capabilities: Vec<&str> = keys.iter().filter_map(Value::as_str).collect();
    if capabilities.is_empty() {
        return;
    }
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let payload = serde_json::json!({ "capabilities": capabilities, "at": at });
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(data_dir.join("visibility.json"), payload.to_string());
}

/// The cached keys, or `None` when nothing trustworthy is cached.
pub fn load(data_dir: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(data_dir.join("visibility.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let keys = value.get("capabilities")?.as_array()?;
    let capabilities: Vec<String> = keys
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if capabilities.is_empty() {
        None
    } else {
        Some(capabilities)
    }
}

/// Does this row stay visible for the cached keys?
fn visible(row: Option<&'static str>, keys: &[String]) -> bool {
    match row {
        None => true,
        Some(needed) => keys.iter().any(|key| key == needed),
    }
}

/// The parse tree: clap's own command tree with every branch the cached
/// keys do not cover hidden. One factory serves parsing and both help
/// paths, so what is hidden from help is hidden from `--help` rendering
/// too (clap renders help from the tree it parses).
pub fn tree(data_dir: &Path) -> clap::Command {
    let caps = load(data_dir);
    tree_for(caps.as_deref())
}

/// The same tree for an injected key set (tests and the cache-less path).
pub fn tree_for(keys: Option<&[String]>) -> clap::Command {
    let mut command = <crate::Cli as clap::CommandFactory>::command();
    let Some(keys) = keys else {
        return command;
    };
    hide_named(&mut command, keys, required_capability);
    // The parents: their children carry the rows, and a parent whose
    // every child is hidden goes with them - unless its bare action
    // (no subcommand) is itself visible for the held keys.
    hide_children(
        &mut command,
        "daemon",
        keys,
        daemon_capability,
        daemon_capability("status"),
    );
    hide_children(
        &mut command,
        "executor",
        keys,
        executor_capability,
        executor_capability("status"),
    );
    hide_children(
        &mut command,
        "sessions",
        keys,
        sessions_capability,
        Some("sessions.read"),
    );
    hide_children(
        &mut command,
        "config",
        keys,
        config_capability,
        required_capability("config"),
    );
    hide_children(
        &mut command,
        "providers",
        keys,
        providers_capability,
        providers_capability("list"),
    );
    hide_children(
        &mut command,
        "policy",
        keys,
        policy_capability,
        policy_capability("show"),
    );
    hide_children(
        &mut command,
        "rules",
        keys,
        rules_capability,
        rules_capability("list"),
    );
    command
}

/// Hide the rows whose capability the keys do not hold.
fn hide_named(
    command: &mut clap::Command,
    keys: &[String],
    table: fn(&str) -> Option<&'static str>,
) {
    let decision: Vec<(String, bool)> = command
        .get_subcommands()
        .map(|row| {
            let name = row.get_name();
            let hide = !LOCAL.contains(&name) && !visible(table(name), keys);
            (name.to_owned(), hide)
        })
        .collect();
    for (name, hide) in decision {
        if hide {
            hide_row(command, &name);
        }
    }
}

fn hide_children(
    command: &mut clap::Command,
    parent: &str,
    keys: &[String],
    table: fn(&str) -> Option<&'static str>,
    bare: Option<&'static str>,
) {
    let Some(decision) = command.find_subcommand_mut(parent).map(|child| {
        child
            .get_subcommands()
            .map(|row| {
                let name = row.get_name();
                let hide = name != "help" && !visible(table(name), keys);
                (name.to_owned(), hide)
            })
            .collect::<Vec<_>>()
    }) else {
        return;
    };
    // The bare action counts as a visible child when its capability
    // is held: `config` with only `status.read` shows no `update`
    // switch but keeps its bare screen.
    let mut visible_children = usize::from(bare.is_some_and(|cap| visible(Some(cap), keys)));
    if let Some(child) = command.find_subcommand_mut(parent) {
        for (name, hide) in &decision {
            if *hide {
                hide_row(child, name);
            } else if name != "help" {
                // Clap's automatic `help` row is not a capability child:
                // counting it would keep every parent visible forever,
                // since it is never hidden above.
                visible_children += 1;
            }
        }
    }
    // Every row hidden: the parent itself is not a surface anymore.
    if visible_children == 0 {
        hide_row(command, parent);
    }
}

/// `Command::hide` marks a row out of help; clap keeps parsing it, and
/// the dispatch gate still owns the refusal (the button is gone, the
/// lock behind it is the authority). The builder consumes the value, so
/// the row is swapped out and returned hidden.
fn hide_row(command: &mut clap::Command, name: &str) {
    let Some(index) = command
        .get_subcommands()
        .position(|row| row.get_name() == name)
    else {
        return;
    };
    let Some(slot) = command.get_subcommands_mut().nth(index) else {
        return;
    };
    let row = std::mem::replace(slot, clap::Command::new(""));
    let Some(hidden) = command.get_subcommands_mut().nth(index) else {
        return;
    };
    *hidden = row.hide(true);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// The Discord rule reaches nested rows too: `config update` needs
    /// `settings.manage`, and the parent's `status.read` must not mask it.
    fn config_update_hidden(keys: &[String]) -> bool {
        tree_for(Some(keys))
            .find_subcommand("config")
            .and_then(|config| config.find_subcommand("update"))
            .map(|row| row.is_hide_set())
            .expect("the config update row exists in the tree")
    }

    #[test]
    fn help_hides_config_update_without_settings_manage() {
        assert!(
            config_update_hidden(&member_keys()),
            "`config update` must be hidden: the member keys carry no settings.manage"
        );
        assert!(
            !config_update_hidden(&["settings.manage".to_owned()]),
            "`config update` must stay visible when settings.manage is held"
        );
    }

    /// The member's five keys (the approved seed).
    fn member_keys() -> Vec<String> {
        [
            "sessions.read",
            "sessions.write",
            "catalog.read",
            "status.read",
            "notifications",
            // The identity key every member holds (the seed carries it
            // since the account sign-out landed): without it this copy
            // hides the member's own device and identity rows.
            "self",
        ]
        .iter()
        .map(|key| (*key).to_owned())
        .collect()
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ob-visibility-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// The rendered help for an injected key set (what clap prints).
    fn help_of(keys: Option<&[String]>) -> String {
        let mut rendered = Vec::new();
        let _ = tree_for(keys).write_long_help(&mut rendered);
        String::from_utf8(rendered).unwrap_or_default()
    }

    #[test]
    fn help_hides_the_manage_surface_for_member() {
        let text = help_of(Some(&member_keys()));
        // The options the keys do not carry are simply not there - the
        // Discord rule: no refusal sentence, no row at all.
        for hidden in ["user", "admin", "keys", "backup", "log", "audit", "models"] {
            assert!(
                !text.contains(&format!("\n  {hidden} ")),
                "`{hidden}` must be hidden:\n{text}"
            );
        }
        // The member's own surface stays.
        for shown in [
            "info",
            "whoami",
            "device",
            "sessions",
            "run",
            "policy",
            "rules",
            "about",
            "connect",
            "notifications",
            "providers",
            "mcp",
        ] {
            assert!(
                text.contains(&format!("\n  {shown} ")),
                "`{shown}` must be visible:\n{text}"
            );
        }
    }

    #[test]
    fn help_shows_the_full_tree_without_cache() {
        let text = help_of(None);
        for shown in ["user", "keys", "backup", "stop", "about"] {
            assert!(
                text.contains(&format!("\n  {shown} ")),
                "`{shown}` must be visible without a cache:\n{text}"
            );
        }
        // The permissions command is gone by name, not just gated:
        // `policy` replaced it, so the full tree must not list it.
        assert!(
            !text.contains("\n  permissions "),
            "`permissions` must be absent from help:\n{text}"
        );
    }

    /// `policy` and `rules` are own-account surfaces: the `self` key
    /// every account holds shows them (and their children); without
    /// it both rows hide, children first.
    #[test]
    fn policy_and_rules_map_to_the_self_capability() {
        assert_eq!(required_capability("policy"), Some("self"));
        assert_eq!(required_capability("rules"), Some("self"));
        assert_eq!(policy_capability("show"), Some("self"));
        assert_eq!(policy_capability("set"), Some("self"));
        for sub in ["list", "add", "remove"] {
            assert_eq!(rules_capability(sub), Some("self"));
        }
        for parent in ["policy", "rules"] {
            assert!(
                parent_hidden(parent, &["notifications".to_owned()]),
                "`{parent}` must hide itself without `self`"
            );
            assert!(
                !parent_hidden(parent, &["self".to_owned()]),
                "`{parent}` must stay visible with `self`"
            );
        }
    }

    #[test]
    fn daemon_sub_help_hides_the_maintenance_rows() {
        let keys = member_keys();
        let mut rendered = Vec::new();
        let _ = tree_for(Some(&keys))
            .find_subcommand_mut("daemon")
            .expect("daemon row stays for a member")
            .write_long_help(&mut rendered);
        let text = String::from_utf8(rendered).unwrap_or_default();
        assert!(
            text.contains("\n  status "),
            "daemon status stays for a member:\n{text}"
        );
        for hidden in ["stop", "enable", "uninstall", "mcp"] {
            assert!(
                !text.contains(&format!("\n  {hidden} ")),
                "`daemon {hidden}` must be hidden:\n{text}"
            );
        }
    }

    /// Whether the parent row itself is hidden in the tree for `keys`.
    fn parent_hidden(parent: &str, keys: &[String]) -> bool {
        tree_for(Some(keys))
            .find_subcommand(parent)
            .map(|row| row.is_hide_set())
            .expect("the parent row exists in the tree")
    }

    /// A parent whose every capability child is hidden goes with them -
    /// clap's automatic `help` row must not count as a visible child,
    /// or no parent could ever hide.
    #[test]
    fn parent_without_any_visible_child_is_hidden() {
        let unrelated = ["notifications".to_owned()];
        for parent in ["daemon", "executor", "sessions"] {
            assert!(
                parent_hidden(parent, &unrelated),
                "`{parent}` must hide itself when none of its children are visible for the held keys"
            );
        }
        // `config` is root-gated on status.read, so it needs that key to
        // reach the children decision at all - but its bare screen is
        // exactly that key's surface, so it stays while only the
        // `update` switch (settings.manage) is hidden.
        assert!(
            !parent_hidden("config", &["status.read".to_owned()]),
            "`config` must stay visible for its bare screen while `update` is hidden"
        );
        assert!(
            parent_hidden("config", &unrelated),
            "`config` must hide itself when neither its bare screen nor its switch is visible"
        );
        // One visible child keeps the parent.
        assert!(
            !parent_hidden("daemon", &["status.read".to_owned()]),
            "`daemon` must stay visible while `status` is visible"
        );
        assert!(
            !parent_hidden(
                "config",
                &["status.read".to_owned(), "settings.manage".to_owned()]
            ),
            "`config` must stay visible while `update` is visible"
        );
    }

    /// The renamed verb keeps the row `status` had: same capability, so
    /// every account that could see the old screen sees the new one.
    #[test]
    fn info_maps_to_the_status_read_capability() {
        assert_eq!(required_capability("info"), Some("status.read"));
    }

    /// The identity line is the caller's own surface: same `self` key
    /// as the device list every account holds.
    #[test]
    fn whoami_maps_to_the_self_capability() {
        assert_eq!(required_capability("whoami"), Some("self"));
    }

    #[test]
    fn every_subcommand_is_classified() {
        // A new subcommand fails the gate until its row (or an explicit
        // local classification) is decided.
        let command = <crate::Cli as clap::CommandFactory>::command();
        for row in command.get_subcommands() {
            let name = row.get_name();
            assert!(
                LOCAL.contains(&name) || required_capability(name).is_some(),
                "subcommand `{name}` has no visibility classification"
            );
        }
        let daemon = command.find_subcommand("daemon").expect("daemon row");
        for row in daemon.get_subcommands() {
            let name = row.get_name();
            assert!(
                name == "help" || daemon_capability(name).is_some(),
                "daemon subcommand `{name}` has no visibility classification"
            );
        }
        let executor = command.find_subcommand("executor").expect("executor row");
        for row in executor.get_subcommands() {
            let name = row.get_name();
            assert!(
                name == "help" || executor_capability(name).is_some(),
                "executor subcommand `{name}` has no visibility classification"
            );
        }
        let sessions = command.find_subcommand("sessions").expect("sessions row");
        for row in sessions.get_subcommands() {
            let name = row.get_name();
            assert!(
                name == "help" || sessions_capability(name).is_some(),
                "sessions subcommand `{name}` has no visibility classification"
            );
        }
        let config = command.find_subcommand("config").expect("config row");
        for row in config.get_subcommands() {
            let name = row.get_name();
            assert!(
                name == "help" || config_capability(name).is_some(),
                "config subcommand `{name}` has no visibility classification"
            );
        }
        let providers = command.find_subcommand("providers").expect("providers row");
        for row in providers.get_subcommands() {
            let name = row.get_name();
            assert!(
                name == "help" || providers_capability(name).is_some(),
                "providers subcommand `{name}` has no visibility classification"
            );
        }
        let policy = command.find_subcommand("policy").expect("policy row");
        for row in policy.get_subcommands() {
            let name = row.get_name();
            assert!(
                name == "help" || policy_capability(name).is_some(),
                "policy subcommand `{name}` has no visibility classification"
            );
        }
        let rules = command.find_subcommand("rules").expect("rules row");
        for row in rules.get_subcommands() {
            let name = row.get_name();
            assert!(
                name == "help" || rules_capability(name).is_some(),
                "rules subcommand `{name}` has no visibility classification"
            );
        }
    }

    #[test]
    fn persist_then_load_roundtrips() {
        let dir = temp_dir("roundtrip");
        let result = serde_json::json!({ "capabilities": ["status.read", "sessions.read"] });
        persist(&dir, &result);
        let loaded = load(&dir).expect("cache survives");
        assert_eq!(loaded, ["status.read", "sessions.read"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_ignores_responses_without_keys() {
        // An old daemon (or a response that never carried keys) writes
        // nothing: the next help renders the full tree, never a wrong one.
        let dir = temp_dir("no-keys");
        persist(&dir, &serde_json::json!({ "pid": 7 }));
        assert!(load(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
