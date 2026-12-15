//! `openbutler policy [show|set ...]` — the sandbox and approval
//! policy axes, replacing the old `permissions` command.
//!
//! Bare `policy` shows the composed state: one bare
//! `settings.set-policy` call, whose finished lines this module
//! prints through its glyph palette (the old `permissions.manage`
//! bare pattern). `policy set` writes by flag shape:
//!
//! - `--session <id>` stamps that session (`session.set-policy`,
//!   axes only);
//! - `--host`, or any of `--review-timeout` / `--approval-timeout` /
//!   `--review-model`, writes the host seed (`settings.set-policy`);
//! - otherwise the axes write the caller's account seed
//!   (`runtime.save-policy`).
//!
//! Which caller may write which seed is the daemon's decision in
//! its own sentence (the catalog exposure is daemon-side); this
//! client only relays the action the flags name and prints the
//! daemon's lines or sentence verbatim.

use std::path::Path;

use serde_json::{Value, json};

use crate::CliError;
use crate::args::PolicyCommand;
use crate::commands::run::approval_policy_value;
use crate::commands::session::EnsureDaemon;

/// One `policy set` invocation's values (the args tree's `Set`
/// variant, carried whole so the routing stays in one place).
pub struct SetArgs {
    /// Sandbox boundary spelling (`--sandbox`).
    pub sandbox: Option<String>,
    /// Approval flag spelling (`--approval`).
    pub approval: Option<String>,
    /// Repeatable granular entries (`--approval-granular`).
    pub approval_granular: Vec<String>,
    /// Reviewer spelling (`--reviewer`).
    pub reviewer: Option<String>,
    /// Host-seed auto-review timeout (`--review-timeout`).
    pub review_timeout: Option<u64>,
    /// Host-seed tool-approval timeout (`--approval-timeout`).
    pub approval_timeout: Option<u64>,
    /// Host-seed reviewer model (`--review-model`).
    pub review_model: Option<String>,
    /// Session stamp target (`--session`).
    pub session: Option<String>,
    /// Explicit host-seed routing (`--host`).
    pub host: bool,
}

/// The daemon's finished screen out of an answer: the composed
/// `lines` through this client's glyph palette, else the daemon's
/// `sentence` verbatim. Neither means the answer is not this
/// contract, and that is said plainly instead of recomposed here.
pub(crate) fn render_answer(action: &'static str, result: &Value) -> Result<String, CliError> {
    let has_lines = result
        .get("lines")
        .and_then(Value::as_array)
        .is_some_and(|lines| !lines.is_empty());
    if has_lines {
        let lines = crate::commands::rpc::screen_lines(action, result)?;
        return Ok(crate::ui::screen(&lines));
    }
    result
        .get("sentence")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            CliError::Answer(format!(
                "the daemon answered {action} without lines or a sentence"
            ))
        })
}

/// One policy round trip on an opened connection's behalf: dial
/// through the session gate (naming the action, so the gate stamps
/// it), send the shaped payload, render the daemon's answer.
async fn call(
    data_dir: &Path,
    action: &'static str,
    payload: Value,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut client = crate::commands::session::connect_for(data_dir, action, ensure).await?;
    let result = crate::commands::rpc::call_request(
        &mut client,
        crate::commands::rpc::shaped_object(action, &payload),
    )
    .await?;
    render_answer(action, &result)
}

/// Bare `policy`: the composed effective state from one bare
/// `settings.set-policy` call (no fields - the daemon answers the
/// screen, exactly like the old bare `permissions`).
pub async fn show(data_dir: &Path, ensure: &dyn EnsureDaemon) -> Result<String, CliError> {
    call(data_dir, "settings.set-policy", json!({}), ensure).await
}

/// The action and payload one `policy set` relays, decided by flag
/// shape alone (see the module docs). The shape refusals the args
/// tree cannot see (a session stamp carrying host-seed fields, an
/// empty set built programmatically) are pinned here so both entry
/// points refuse identically.
fn set_request(args: &SetArgs) -> Result<(&'static str, Value), CliError> {
    let host_shape = args.host
        || args.review_timeout.is_some()
        || args.approval_timeout.is_some()
        || args.review_model.is_some();
    if args.session.is_some() && host_shape {
        return Err(CliError::Answer(
            "policy set --session stamps axes only and cannot carry --host, \
             --review-timeout, --approval-timeout, or --review-model."
                .to_owned(),
        ));
    }
    let has_axis = args.sandbox.is_some()
        || args.approval.is_some()
        || !args.approval_granular.is_empty()
        || args.reviewer.is_some();
    if !has_axis && !host_shape {
        return Err(CliError::Answer(
            "policy set needs at least one value: --sandbox, --approval, \
             --approval-granular, --reviewer, --review-timeout, \
             --approval-timeout, or --review-model."
                .to_owned(),
        ));
    }
    let approval_policy = approval_policy_value(args.approval.as_deref(), &args.approval_granular)
        .map_err(CliError::Answer)?;
    let mut payload = json!({});
    if let Some(sandbox) = &args.sandbox {
        payload["sandboxMode"] = json!(sandbox);
    }
    if let Some(policy) = approval_policy {
        payload["approvalPolicy"] = policy;
    }
    if let Some(reviewer) = &args.reviewer {
        payload["approvalsReviewer"] = json!(reviewer);
    }
    if let Some(session) = &args.session {
        payload["sessionId"] = json!(session);
        return Ok(("session.set-policy", payload));
    }
    if host_shape {
        if let Some(seconds) = args.review_timeout {
            payload["reviewTimeoutSeconds"] = json!(seconds);
        }
        if let Some(seconds) = args.approval_timeout {
            payload["approvalTimeoutSeconds"] = json!(seconds);
        }
        if let Some(model) = &args.review_model {
            payload["reviewModel"] = json!(model);
        }
        return Ok(("settings.set-policy", payload));
    }
    Ok(("runtime.save-policy", payload))
}

/// `policy set ...`: relay the routed write and print the daemon's
/// answer (its lines or sentence, verbatim).
pub async fn set(
    data_dir: &Path,
    args: SetArgs,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let (action, payload) = set_request(&args)?;
    call(data_dir, action, payload, ensure).await
}

/// Routes one `policy` invocation (bare `policy` shows, like the
/// old bare `permissions`).
pub async fn run(
    data_dir: &Path,
    command: Option<PolicyCommand>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    match command {
        None | Some(PolicyCommand::Show) => show(data_dir, ensure).await,
        Some(PolicyCommand::Set {
            sandbox,
            approval,
            approval_granular,
            reviewer,
            review_timeout,
            approval_timeout,
            review_model,
            session,
            host,
        }) => {
            set(
                data_dir,
                SetArgs {
                    sandbox,
                    approval,
                    approval_granular,
                    reviewer,
                    review_timeout,
                    approval_timeout,
                    review_model,
                    session,
                    host,
                },
                ensure,
            )
            .await
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn set_args() -> SetArgs {
        SetArgs {
            sandbox: None,
            approval: None,
            approval_granular: Vec::new(),
            reviewer: None,
            review_timeout: None,
            approval_timeout: None,
            review_model: None,
            session: None,
            host: false,
        }
    }

    #[test]
    fn routing_by_flag_shape() {
        // Axes alone: the account seed.
        let mut args = set_args();
        args.sandbox = Some("read-only".to_owned());
        args.approval_granular = vec!["rules=false".to_owned()];
        let (action, payload) = set_request(&args).unwrap();
        assert_eq!(action, "runtime.save-policy");
        assert_eq!(
            payload,
            json!({
                "sandboxMode": "read-only",
                "approvalPolicy": { "granular": {
                    "sandboxApproval": true, "rules": false, "mcp": true,
                    "requestPermissions": true, "skillScripts": true
                } }
            })
        );

        // --session: the stamp, sessionId beside the axes.
        let mut args = set_args();
        args.session = Some("ses-1".to_owned());
        args.reviewer = Some("auto-review".to_owned());
        let (action, payload) = set_request(&args).unwrap();
        assert_eq!(action, "session.set-policy");
        assert_eq!(
            payload,
            json!({ "sessionId": "ses-1", "approvalsReviewer": "auto-review" })
        );

        // A timeout flag alone routes to the host seed, lenient
        // value and all (the daemon's ladder owns the range).
        let mut args = set_args();
        args.review_timeout = Some(45);
        let (action, payload) = set_request(&args).unwrap();
        assert_eq!(action, "settings.set-policy");
        assert_eq!(payload, json!({ "reviewTimeoutSeconds": 45 }));

        // --host names the host seed for axes too.
        let mut args = set_args();
        args.host = true;
        args.sandbox = Some("danger-full-access".to_owned());
        args.approval = Some("never".to_owned());
        args.review_model = Some("mock/model-x".to_owned());
        let (action, payload) = set_request(&args).unwrap();
        assert_eq!(action, "settings.set-policy");
        assert_eq!(
            payload,
            json!({
                "sandboxMode": "danger-full-access",
                "approvalPolicy": "never",
                "reviewModel": "mock/model-x"
            })
        );
    }

    #[test]
    fn routing_refuses_the_shapes_no_payload_can_carry() {
        // An empty set (built past the args tree's required group).
        let error = set_request(&set_args()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("policy set needs at least one value"),
            "{error}"
        );

        // A stamp target beside host-seed fields.
        let mut args = set_args();
        args.session = Some("ses-1".to_owned());
        args.review_timeout = Some(45);
        let error = set_request(&args).unwrap_err();
        assert!(error.to_string().contains("--session"), "{error}");

        let mut args = set_args();
        args.session = Some("ses-1".to_owned());
        args.host = true;
        args.sandbox = Some("read-only".to_owned());
        let error = set_request(&args).unwrap_err();
        assert!(error.to_string().contains("--session"), "{error}");

        // Granular entries beside a plain approval: one policy, two shapes.
        let mut args = set_args();
        args.approval = Some("never".to_owned());
        args.approval_granular = vec!["rules=false".to_owned()];
        let error = set_request(&args).unwrap_err();
        assert!(error.to_string().contains("--approval-granular"), "{error}");
    }

    #[test]
    fn the_answer_is_lines_else_the_sentence_else_a_plain_refusal() {
        let lines = json!({
            "lines": [
                { "tone": "plain", "text": "  Sandbox mode           Read-only" },
                { "tone": "success", "text": "Saved." }
            ]
        });
        assert_eq!(
            render_answer("settings.set-policy", &lines).unwrap(),
            "  Sandbox mode           Read-only\n\u{2714} Saved."
        );
        // Empty lines fall through to the sentence.
        let sentence = json!({ "lines": [], "sentence": "Saved the account seed." });
        assert_eq!(
            render_answer("runtime.save-policy", &sentence).unwrap(),
            "Saved the account seed."
        );
        let error =
            render_answer("session.set-policy", &json!({ "sessionId": "ses-1" })).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("the daemon answered session.set-policy without lines or a sentence"),
            "{error}"
        );
    }
}
