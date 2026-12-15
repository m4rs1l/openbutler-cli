//! `openbutler rules [list|add|remove]` — per-account
//! command-prefix rules for the approval gate, relayed to
//! `rules.manage`.
//!
//! The daemon owns everything that decides: token matching, the
//! most-restrictive-wins precedence, storage bounds and the
//! own-account rule. This client carries the token list after
//! `--` (each token one pattern position holding that literal),
//! the decision and the optional justification, and prints the
//! daemon's answer verbatim — its composed lines, else its
//! sentence, else (a record-shaped list answer) the stored rows
//! as the daemon sent them.

use std::path::Path;

use serde_json::{Value, json};

use crate::CliError;
use crate::args::RulesCommand;
use crate::commands::session::EnsureDaemon;

/// The `rules.manage` payload one invocation relays. Pure, so the
/// wire shapes pin in unit tests without a daemon.
fn payload_for(command: &RulesCommand) -> Value {
    match command {
        RulesCommand::List { account } => {
            let mut payload = json!({ "command": "list" });
            if let Some(account) = account {
                payload["account"] = json!(account);
            }
            payload
        }
        RulesCommand::Add {
            decision,
            justification,
            account,
            tokens,
        } => {
            // One pattern entry per token on the command line, each
            // holding that token as its single literal alternative.
            let pattern: Vec<Value> = tokens.iter().map(|token| json!([token])).collect();
            let mut payload = json!({
                "command": "add",
                "pattern": pattern,
                "decision": decision,
            });
            if let Some(justification) = justification {
                payload["justification"] = json!(justification);
            }
            if let Some(account) = account {
                payload["account"] = json!(account);
            }
            payload
        }
        RulesCommand::Remove { rule_id, account } => {
            let mut payload = json!({ "command": "remove", "ruleId": rule_id });
            if let Some(account) = account {
                payload["account"] = json!(account);
            }
            payload
        }
    }
}

/// One stored rule as the list fallback prints it: id, decision,
/// the pattern with alternatives joined by `|` and positions by
/// spaces, then the justification the daemon stored. Only the
/// fallback reads records; the daemon's lines/sentence win first.
fn render_record(record: &Value) -> String {
    let id = record.get("id").and_then(Value::as_str).unwrap_or_default();
    let decision = record
        .get("decision")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let pattern = record
        .get("pattern")
        .and_then(Value::as_array)
        .map(|positions| {
            positions
                .iter()
                .map(|position| {
                    position
                        .as_array()
                        .map(|alternatives| {
                            alternatives
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("|")
                        })
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let mut line = format!("{id}  {decision}  {pattern}");
    if let Some(justification) = record
        .get("justification")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        line.push_str("  ");
        line.push_str(justification);
    }
    line
}

/// The daemon's answer, printed verbatim in the order the daemon
/// itself composes it: finished lines, else its sentence, else
/// the stored rule records of a list answer. An answer with none
/// of the three is not this contract and is said plainly.
fn render_answer(result: &Value) -> Result<String, CliError> {
    let has_lines = result
        .get("lines")
        .and_then(Value::as_array)
        .is_some_and(|lines| !lines.is_empty());
    if has_lines {
        let lines = crate::commands::rpc::screen_lines("rules.manage", result)?;
        return Ok(crate::ui::screen(&lines));
    }
    if let Some(sentence) = result
        .get("sentence")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        return Ok(sentence.to_owned());
    }
    if let Some(rules) = result.get("rules").and_then(Value::as_array) {
        if rules.is_empty() {
            return Ok(crate::ui::info("No command rules configured."));
        }
        return Ok(rules
            .iter()
            .map(render_record)
            .collect::<Vec<_>>()
            .join("\n"));
    }
    Err(CliError::Answer(
        "the daemon answered rules.manage without lines, a sentence, or rules".to_owned(),
    ))
}

/// Routes one `rules` invocation (bare `rules` lists, like bare
/// `mcp` lists this machine's servers).
pub async fn run(
    data_dir: &Path,
    command: Option<RulesCommand>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let command = command.unwrap_or(RulesCommand::List { account: None });
    let payload = payload_for(&command);
    let mut client =
        crate::commands::session::connect_for(data_dir, "rules.manage", ensure).await?;
    let result = crate::commands::rpc::call_request(
        &mut client,
        crate::commands::rpc::shaped_object("rules.manage", &payload),
    )
    .await?;
    render_answer(&result)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn payloads_are_the_managements_three_shapes() {
        assert_eq!(
            payload_for(&RulesCommand::List { account: None }),
            json!({ "command": "list" })
        );
        assert_eq!(
            payload_for(&RulesCommand::List {
                account: Some("alice".to_owned())
            }),
            json!({ "command": "list", "account": "alice" })
        );
        // Each token after `--` is one pattern position holding
        // that literal, hyphens and all.
        assert_eq!(
            payload_for(&RulesCommand::Add {
                decision: "forbidden".to_owned(),
                justification: Some("never force-push".to_owned()),
                account: None,
                tokens: vec!["git".to_owned(), "push".to_owned(), "-f".to_owned()],
            }),
            json!({
                "command": "add",
                "pattern": [["git"], ["push"], ["-f"]],
                "decision": "forbidden",
                "justification": "never force-push"
            })
        );
        assert_eq!(
            payload_for(&RulesCommand::Remove {
                rule_id: "rule-1".to_owned(),
                account: Some("alice".to_owned()),
            }),
            json!({ "command": "remove", "ruleId": "rule-1", "account": "alice" })
        );
    }

    #[test]
    fn the_answer_prefers_lines_then_sentence_then_records() {
        let lines = json!({
            "lines": [{ "tone": "plain", "text": "rule-1  prompt  git status" }]
        });
        assert_eq!(render_answer(&lines).unwrap(), "rule-1  prompt  git status");

        let sentence = json!({ "sentence": "Rule rule-1 added." });
        assert_eq!(render_answer(&sentence).unwrap(), "Rule rule-1 added.");

        // A record-shaped list answer (no lines, no sentence):
        // alternatives join with `|`, positions with spaces, and
        // an empty justification adds no tail.
        let records = json!({
            "rules": [
                { "id": "rule-1", "pattern": [["git"], ["status", "log"]], "decision": "prompt" },
                { "id": "rule-2", "pattern": [["rm"], ["-rf"]], "decision": "forbidden", "justification": "never recursive delete" }
            ]
        });
        assert_eq!(
            render_answer(&records).unwrap(),
            "rule-1  prompt  git status|log\nrule-2  forbidden  rm -rf  never recursive delete"
        );

        assert_eq!(
            render_answer(&json!({ "rules": [] })).unwrap(),
            "\u{b7} No command rules configured."
        );
        let error = render_answer(&json!({ "ok": true })).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("without lines, a sentence, or rules"),
            "{error}"
        );
    }
}
