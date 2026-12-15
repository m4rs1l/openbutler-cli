//! `openbutler run "<request>"` — the one-shot agent run (the legacy
//! `--ask` flow, redesigned as a subcommand): attach a fresh chat, send
//! the request, stream the answer to stdout, prompt on a terminal for
//! approvals and questions, and leave on completion or the source's two
//! deadlines.
//!
//! The two deadlines keep their source meaning: the start window never
//! resets (the host must begin reporting progress within it), while the
//! idle window resets on every state change while busy — "progress", not
//! a wall-clock cap on the run itself.

use std::collections::{BTreeMap, HashSet};
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

use openbutler_protocol::entry::SessionEntry;
use openbutler_protocol::session::TextDeltaKind;
use openbutler_protocol::session::run::{PendingQuestion, RunState, ToolCallRequest};
use openbutler_protocol::{AttachResult, DaemonEvent, DaemonResponse, SessionEntriesPatch};
use serde_json::{Value, json};

use crate::CliError;

/// Knobs of the one-shot flow (testable deadlines, legacy defaults).
pub struct RunOptions {
    /// The request text the agent runs.
    pub request: String,
    /// Workspace folder on this machine to bind the fresh chat to
    /// (`--workspace`); `None` keeps the unbound default.
    pub workspace_root: Option<std::path::PathBuf>,
    /// Existing session to continue (`--session`) instead of opening
    /// a fresh chat.
    pub session_id: Option<String>,
    /// Provider id to stamp on the fresh chat (`--provider`); the
    /// daemon stamps the pair or refuses it whole.
    pub provider_id: Option<String>,
    /// Model id to stamp on the fresh chat (`--model`), with
    /// `provider_id` as one pair or not at all.
    pub model_id: Option<String>,
    /// Sandbox boundary wire spelling (`--sandbox`):
    /// `read-only`, `workspace-write`, or `danger-full-access`.
    /// Carried, never decided here.
    pub sandbox_mode: Option<String>,
    /// Approval policy wire value (`--approval` plus any
    /// `--approval-granular` entries, built by [`approval_policy_value`]):
    /// a string (`on-request` / `never`) or the granular object.
    pub approval_policy: Option<Value>,
    /// Approvals reviewer wire spelling (`--reviewer`):
    /// `user` or `auto-review`.
    pub approvals_reviewer: Option<String>,
    /// First progress must arrive within this window (legacy 5 seconds).
    pub start_timeout: Duration,
    /// No state change while busy for this long stops the run
    /// (legacy 10 minutes).
    pub idle_timeout: Duration,
}

impl RunOptions {
    /// One run with the source's deadline defaults.
    pub fn new(request: impl Into<String>) -> Self {
        Self {
            request: request.into(),
            workspace_root: None,
            session_id: None,
            provider_id: None,
            model_id: None,
            sandbox_mode: None,
            approval_policy: None,
            approvals_reviewer: None,
            start_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(600),
        }
    }
}

/// The granular approval categories: the flag spelling each
/// `--approval-granular` entry names, and the wire key it lands
/// on. One table serves the flag parser, the value builder and
/// their tests, so the spellings cannot drift apart.
const GRANULAR_CATEGORIES: [(&str, &str); 5] = [
    ("sandbox-approval", "sandboxApproval"),
    ("rules", "rules"),
    ("mcp", "mcp"),
    ("request-permissions", "requestPermissions"),
    ("skill-scripts", "skillScripts"),
];

/// One `--approval-granular` entry, shape-checked: `<category>=<true|false>`
/// with a category from [`GRANULAR_CATEGORIES`]. Shape only - what a
/// switch means at the gate is the daemon's, never this client's.
pub fn parse_granular_entry(entry: &str) -> Result<String, String> {
    parse_granular(entry).map(|_| entry.to_owned())
}

/// The wire key and switch of one validated granular entry.
fn parse_granular(entry: &str) -> Result<(&'static str, bool), String> {
    let expected = || {
        format!(
            "expected <category>=<true|false> with category one of {}",
            GRANULAR_CATEGORIES
                .iter()
                .map(|(flag, _)| *flag)
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let (category, value) = entry.split_once('=').ok_or_else(expected)?;
    let wire_key = GRANULAR_CATEGORIES
        .iter()
        .find(|(flag, _)| *flag == category)
        .map(|(_, wire)| *wire)
        .ok_or_else(expected)?;
    let switch = match value {
        "true" => true,
        "false" => false,
        _ => return Err(expected()),
    };
    Ok((wire_key, switch))
}

/// The `approvalPolicy` wire value from the `--approval` flag and
/// the repeatable `--approval-granular` entries: the plain string
/// for `on-request` / `never`, or the granular object. Categories
/// no entry names default to `true` (surface every prompt, the
/// `on-request` behavior split per category); a repeated category
/// takes its last entry. Naming entries makes the policy granular,
/// so entries beside `--approval on-request|never` are refused -
/// one policy cannot be two shapes at once.
pub(crate) fn approval_policy_value(
    approval: Option<&str>,
    granular: &[String],
) -> Result<Option<Value>, String> {
    if granular.is_empty() && approval != Some("granular") {
        return Ok(approval.map(|policy| json!(policy)));
    }
    if let Some(policy @ ("on-request" | "never")) = approval {
        return Err(format!(
            "--approval-granular entries make the policy granular and cannot ride beside --approval {policy}; drop one of them."
        ));
    }
    let mut categories = json!({
        "sandboxApproval": true,
        "rules": true,
        "mcp": true,
        "requestPermissions": true,
        "skillScripts": true,
    });
    for entry in granular {
        let (wire_key, switch) = parse_granular(entry)?;
        categories[wire_key] = json!(switch);
    }
    Ok(Some(json!({ "granular": categories })))
}

/// The run flags' policy axes as attach fields, each absent when
/// its flag was absent. Both `RunOptions` construction sites
/// (the streaming binary path and the buffered dispatch path)
/// resolve flags through [`run_policy_axes`], so the two paths
/// can never stamp different shapes for the same command line.
pub(crate) struct PolicyAxes {
    /// `sandboxMode` wire spelling.
    pub sandbox_mode: Option<String>,
    /// `approvalPolicy` wire value.
    pub approval_policy: Option<Value>,
    /// `approvalsReviewer` wire spelling.
    pub approvals_reviewer: Option<String>,
}

/// `--yolo` presets danger-full-access + never (clap already
/// refuses it beside the explicit axes); otherwise the flags
/// carry through as given.
pub(crate) fn run_policy_axes(
    sandbox: Option<&str>,
    approval: Option<&str>,
    granular: &[String],
    reviewer: Option<&str>,
    yolo: bool,
) -> Result<PolicyAxes, String> {
    if yolo {
        return Ok(PolicyAxes {
            sandbox_mode: Some("danger-full-access".to_owned()),
            approval_policy: Some(json!("never")),
            approvals_reviewer: reviewer.map(str::to_owned),
        });
    }
    Ok(PolicyAxes {
        sandbox_mode: sandbox.map(str::to_owned),
        approval_policy: approval_policy_value(approval, granular)?,
        approvals_reviewer: reviewer.map(str::to_owned),
    })
}

/// The wire spelling of a `--workspace` path: absolute, as the
/// attach contract requires. Resolution is lexical only (join
/// against the current directory) — whether the folder exists is
/// the executor's call where the files live, never the client's.
pub(crate) fn absolute_string(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    absolute.display().to_string()
}

/// Runs one request to completion, writing the answer to `out` and
/// notices/prompts/failures to `err`.
pub async fn run(
    data_dir: &Path,
    options: RunOptions,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), CliError> {
    let mut client = crate::commands::session::open(data_dir).await?;

    // A fresh chat — or the named existing one: the daemon opens the
    // draft (binding a declared workspaceRoot to this machine's
    // origin when one is named) and hands out the binding. The
    // client only carries the path and its own origin id; the
    // record stamp is the daemon's and the folder check is the
    // executor's, where the files live.
    let mut attach_fields: Vec<(&str, Value)> = vec![
        ("clientKind", json!("terminal")),
        ("originId", json!(crate::machine_id::machine_id(data_dir))),
    ];
    if let Some(session_id) = &options.session_id {
        attach_fields.push(("chatSessionId", json!(session_id)));
    } else {
        attach_fields.push(("newChatSession", json!(true)));
        // `none` is the reserved no-bind spelling (the container
        // default); a folder literally named none stays reachable
        // as ./none or by absolute path.
        if let Some(root) = options
            .workspace_root
            .as_ref()
            .filter(|root| root.as_os_str() != "none")
        {
            attach_fields.push(("workspaceRoot", json!(absolute_string(root))));
        }
        // The explicit pair rides a fresh chat only; each half is
        // carried as given and the daemon's pair rule refuses a
        // half-pair in its own sentence — never recomposed here.
        if let Some(provider) = &options.provider_id {
            attach_fields.push(("providerId", json!(provider)));
        }
        if let Some(model) = &options.model_id {
            attach_fields.push(("modelId", json!(model)));
        }
    }
    // The policy axes ride either branch: on a fresh chat they
    // stamp the new session, on a continued one they update its
    // stamp. Absent axes stamp nothing - the daemon keeps the
    // stored values. The client carries spellings only; whether
    // a value is allowed anywhere is the daemon's sentence.
    if let Some(sandbox) = &options.sandbox_mode {
        attach_fields.push(("sandboxMode", json!(sandbox)));
    }
    if let Some(policy) = &options.approval_policy {
        attach_fields.push(("approvalPolicy", policy.clone()));
    }
    if let Some(reviewer) = &options.approvals_reviewer {
        attach_fields.push(("approvalsReviewer", json!(reviewer)));
    }
    let attach = crate::commands::rpc::shaped("attach", attach_fields);
    let attach_value = crate::commands::rpc::call_request(&mut client, attach).await?;
    let attach: AttachResult =
        serde_json::from_value(attach_value).map_err(|source| CliError::Decode {
            action: "attach",
            source,
        })?;

    let binding_key = attach.binding_key.unwrap_or_default();
    let mut render = Render::default();

    // The start window opens before the send (the source starts it at
    // subscribe time) and never resets.
    let start_deadline = tokio::time::Instant::now() + options.start_timeout;
    let mut idle_deadline: Option<tokio::time::Instant> = None;

    // The daemon reads one message object (text and images together), the
    // same shape its parseQueuedMessage expects.
    let send = crate::commands::rpc::shaped(
        "session.send",
        vec![
            ("message", json!({ "text": options.request, "images": [] })),
            ("bindingKey", json!(binding_key)),
        ],
    );
    let response = tokio::time::timeout_at(
        start_deadline,
        client.call_with_events(&send, |event| {
            render.apply(&event, out, err);
        }),
    )
    .await
    .map_err(|_| start_failure())?
    .map_err(CliError::Client)?;
    // A refusal is the daemon sentence, not a silent start failure.
    if let DaemonResponse::Failure { error, .. } = response {
        return Err(CliError::Answer(error));
    }

    loop {
        let deadline = if !render.run_started {
            start_deadline
        } else {
            idle_deadline.unwrap_or_else(|| tokio::time::Instant::now() + options.idle_timeout)
        };
        let next = tokio::time::timeout_at(deadline, async {
            tokio::select! {
                interrupted = tokio::signal::ctrl_c() => {
                    let _ = interrupted;
                    Ok::<Option<DaemonEvent>, openbutler_client::ClientError>(None)
                }
                event = client.next_event() => event.map(Some),
            }
        })
        .await;
        match next {
            // Ctrl-C: stop the run and leave cleanly (the source's
            // interrupt handler sets no exit code).
            Ok(Ok(None)) => {
                let stop = crate::commands::rpc::shaped("session.stop", Vec::new());
                let _ = crate::commands::rpc::call_request(&mut client, stop).await;
                return Ok(());
            }
            Ok(Ok(Some(event))) => {
                render.apply(&event, out, err);
                if render.run_started && render.busy {
                    idle_deadline = Some(tokio::time::Instant::now() + options.idle_timeout);
                }
            }
            Ok(Err(error)) => return Err(CliError::Client(error)),
            // The window elapsed: start failure or the idle stop.
            Err(_) => {
                let stop = crate::commands::rpc::shaped("session.stop", Vec::new());
                let _ = crate::commands::rpc::call_request(&mut client, stop).await;
                return Err(if render.run_started {
                    CliError::Run(
                        "One-shot run stopped: no session progress was reported for 10 minutes."
                            .to_owned(),
                    )
                } else {
                    start_failure()
                });
            }
        }
        if render.finished {
            if render.printed_text {
                let _ = writeln!(out);
            }
            return Ok(());
        }
        // Pending prompts: asked once each, answered over the same
        // socket while further events keep rendering.
        if let Some((request, approval_id)) = render.approval.take()
            && render.prompted_approvals.insert(approval_id.clone())
        {
            // Neither yes nor no without a terminal: the answer is the
            // human's to give, and the host's own timeout settles it.
            match prompt_approval(&request, err) {
                None => {}
                Some(allowed) => {
                    let reply = crate::commands::rpc::shaped(
                        "session.approve",
                        vec![
                            ("approvalId", json!(approval_id)),
                            ("decision", json!(if allowed { "allow" } else { "deny" })),
                            ("bindingKey", json!(binding_key)),
                        ],
                    );
                    let response = client
                        .call_with_events(&reply, |event| render.apply(&event, out, err))
                        .await?;
                    if let DaemonResponse::Failure { error, .. } = response {
                        return Err(CliError::Answer(error));
                    }
                }
            }
        } else if let Some(question) = render.question.take()
            && render.prompted_questions.insert(question.id.clone())
        {
            let answer = prompt_question(&question, err);
            let reply = crate::commands::rpc::shaped(
                "session.answer",
                vec![
                    ("questionId", json!(question.id)),
                    (
                        "answer",
                        match answer {
                            Some(text) => Value::String(text),
                            None => Value::Null,
                        },
                    ),
                    ("bindingKey", json!(binding_key)),
                ],
            );
            let response = client
                .call_with_events(&reply, |event| render.apply(&event, out, err))
                .await?;
            if let DaemonResponse::Failure { error, .. } = response {
                return Err(CliError::Answer(error));
            }
        }
    }
}

fn start_failure() -> CliError {
    CliError::Run("The background host did not start the one-shot run.".to_owned())
}

/// Asks for an approval on a terminal. Without one there is no answer:
/// `None` means this client sends nothing and the host's timeout decides
/// (a background run never blocks on a human - and never guesses).
fn prompt_approval(request: &ToolCallRequest, err: &mut dyn Write) -> Option<bool> {
    if !std::io::stdin().is_terminal() {
        let _ = writeln!(
            err,
            "warning: {} needs approval but no terminal is attached; not answering",
            request.name
        );
        return None;
    }
    // Only an explicit y/yes or n/no decides; an empty or
    // unrecognized line asks again instead of silently denying.
    // EOF (read_line Ok(0)) still denies, as does a terminal error.
    loop {
        let _ = writeln!(err, "The tool call needs approval: {}", request.name);
        let _ = write!(err, "Allow? [y/N] ");
        let _ = err.flush();
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => return Some(false),
            Ok(_) => {}
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Some(true),
            "n" | "no" => return Some(false),
            _ => {
                let _ = writeln!(err, "Please answer y or n.");
            }
        }
    }
}

/// Asks a question on a terminal; an empty line dismisses it (the
/// source's `answer: null`), and no terminal dismisses it too.
fn prompt_question(question: &PendingQuestion, err: &mut dyn Write) -> Option<String> {
    if !std::io::stdin().is_terminal() {
        let _ = writeln!(
            err,
            "warning: the agent asks a question but no terminal is attached; dismissing"
        );
        return None;
    }
    let _ = writeln!(err, "The agent asks: {}", question.question);
    if let Some(options) = &question.options {
        for (index, option) in options.iter().enumerate() {
            let _ = writeln!(err, "  {}. {option}", index + 1);
        }
    }
    let _ = write!(err, "> ");
    let _ = err.flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return None;
    }
    let answer = line.trim().to_owned();
    if answer.is_empty() {
        None
    } else {
        Some(answer)
    }
}

/// Everything one run renders and remembers (the source's one-shot
/// snapshot handler, split per event kind).
#[derive(Debug, Default)]
struct Render {
    /// Entry index → the assistant text already printed (prefix diffs).
    assistant: BTreeMap<i64, String>,
    /// The assistant row printed last: a new row starts on its own line.
    last_assistant: Option<i64>,
    /// Notice ordinals printed so far (the source's visibleNoticeCount).
    notice_printed: usize,
    printed_text: bool,
    /// Entries known (absolute count for append ordering).
    count: i64,
    busy: bool,
    run_started: bool,
    finished: bool,
    approval: Option<(ToolCallRequest, String)>,
    question: Option<PendingQuestion>,
    prompted_approvals: HashSet<String>,
    prompted_questions: HashSet<String>,
}

impl Render {
    fn apply(&mut self, event: &DaemonEvent, out: &mut dyn Write, err: &mut dyn Write) {
        match event {
            DaemonEvent::Snapshot { snapshot, .. } => {
                self.apply_run(&snapshot.run);
                self.render_full(&snapshot.session.entries, out, err);
            }
            DaemonEvent::Patch { patch, .. } => {
                self.apply_run(&patch.run);
                if let Some(entries) = &patch.entries_patch {
                    self.apply_entries_patch(entries, out, err);
                }
            }
            DaemonEvent::Notification { title, message, .. } => {
                let _ = writeln!(err, "notice: {title}: {message}");
            }
        }
    }

    fn apply_run(&mut self, run: &RunState) {
        self.busy = run.busy;
        if run.busy {
            self.run_started = true;
        }
        self.approval = match (&run.pending_approval, &run.pending_approval_id) {
            (Some(request), Some(id)) => Some((request.clone(), id.clone())),
            _ => None,
        };
        self.question = run.pending_question.clone();
        if self.run_started && !run.busy {
            self.finished = true;
        }
    }

    /// Full-transcript rendering (snapshot / replace-all): the source's
    /// prefix diffs, notice tail, and tool announce-once rules.
    fn render_full(&mut self, entries: &[SessionEntry], out: &mut dyn Write, err: &mut dyn Write) {
        let mut notice_ordinal = 0usize;
        for (index, entry) in entries.iter().enumerate() {
            let index = index as i64;
            if let SessionEntry::Notice { text, .. } = entry {
                if notice_ordinal >= self.notice_printed {
                    let _ = writeln!(err, "notice: {text}");
                }
                notice_ordinal += 1;
                continue;
            }
            self.render_entry(index, entry, out, err);
        }
        self.notice_printed = notice_ordinal;
        self.count = entries.len() as i64;
    }

    fn apply_entries_patch(
        &mut self,
        patch: &SessionEntriesPatch,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) {
        match patch {
            SessionEntriesPatch::ReplaceAll { entries } => self.render_full(entries, out, err),
            SessionEntriesPatch::Delta {
                append,
                replace,
                append_text,
            } => {
                for (offset, entry) in append.iter().enumerate() {
                    let index = self.count + offset as i64;
                    if let SessionEntry::Notice { text, .. } = entry {
                        let _ = writeln!(err, "notice: {text}");
                        self.notice_printed += 1;
                        continue;
                    }
                    self.render_entry(index, entry, out, err);
                }
                self.count += append.len() as i64;
                for replaced in replace {
                    if let SessionEntry::Notice { .. } = replaced.entry {
                        // The source never reprints notices on rewrite.
                        continue;
                    }
                    self.render_entry(replaced.index, &replaced.entry, out, err);
                }
                for delta in append_text {
                    // A reasoning continuation is labelled as such by the host;
                    // this lane prints the answer, not the thinking.
                    if delta.kind != TextDeltaKind::Text || delta.delta.is_empty() {
                        continue;
                    }
                    let _ = write!(out, "{}", delta.delta);
                    self.printed_text = true;
                    self.assistant
                        .entry(delta.index)
                        .or_default()
                        .push_str(&delta.delta);
                }
            }
        }
    }

    /// One entry: assistant text by prefix diff, and nothing else. The lane
    /// prints the answer; tool rows and their results stay in the transcript.
    fn render_entry(
        &mut self,
        index: i64,
        entry: &SessionEntry,
        out: &mut dyn Write,
        _err: &mut dyn Write,
    ) {
        let SessionEntry::Assistant { text, .. } = entry else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let previous = self.assistant.get(&index).map(String::as_str).unwrap_or("");
        // A distinct entry is a distinct block of the answer (a preamble
        // before a tool call, then the answer itself): it starts on its own
        // line instead of gluing onto the previous one.
        let new_block = self.printed_text && self.last_assistant != Some(index);
        match text.strip_prefix(previous) {
            Some(delta) if !delta.is_empty() => {
                if new_block {
                    let _ = writeln!(out);
                }
                let _ = write!(out, "{delta}");
                self.printed_text = true;
            }
            Some(_) => {}
            None => {
                if self.printed_text {
                    let _ = writeln!(out);
                }
                let _ = write!(out, "{text}");
                self.printed_text = true;
            }
        }
        self.last_assistant = Some(index);
        self.assistant.insert(index, text.clone());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn granular_entries_validate_shape_only() {
        for valid in [
            "sandbox-approval=false",
            "rules=true",
            "mcp=false",
            "request-permissions=true",
            "skill-scripts=false",
        ] {
            assert_eq!(parse_granular_entry(valid).unwrap(), valid);
        }
        for invalid in [
            "rules",
            "rules=",
            "rules=yes",
            "rules=TRUE",
            "other=true",
            "=true",
            "rules=true=false",
        ] {
            let error = parse_granular_entry(invalid).unwrap_err();
            assert!(
                error.contains("sandbox-approval")
                    && error.contains("request-permissions")
                    && error.contains("skill-scripts"),
                "the refusal names the categories: {error}"
            );
        }
    }

    #[test]
    fn approval_value_is_the_string_or_the_granular_object() {
        assert_eq!(approval_policy_value(None, &[]).unwrap(), None);
        assert_eq!(
            approval_policy_value(Some("on-request"), &[]).unwrap(),
            Some(json!("on-request"))
        );
        assert_eq!(
            approval_policy_value(Some("never"), &[]).unwrap(),
            Some(json!("never"))
        );
        // Granular with no entries: every category surfaces.
        assert_eq!(
            approval_policy_value(Some("granular"), &[]).unwrap(),
            Some(json!({ "granular": {
                "sandboxApproval": true, "rules": true, "mcp": true,
                "requestPermissions": true, "skillScripts": true
            } }))
        );
        // Entries alone (or beside `granular`) flip only the named
        // categories; a repeated category takes its last entry.
        let entries = vec![
            "rules=false".to_owned(),
            "mcp=false".to_owned(),
            "rules=true".to_owned(),
        ];
        assert_eq!(
            approval_policy_value(Some("granular"), &entries).unwrap(),
            Some(json!({ "granular": {
                "sandboxApproval": true, "rules": true, "mcp": false,
                "requestPermissions": true, "skillScripts": true
            } }))
        );
        assert_eq!(
            approval_policy_value(None, &entries).unwrap(),
            approval_policy_value(Some("granular"), &entries).unwrap()
        );
        // Entries beside a plain policy are two shapes at once.
        for plain in ["on-request", "never"] {
            let error = approval_policy_value(Some(plain), &entries).unwrap_err();
            assert!(error.contains("--approval-granular"), "{error}");
            assert!(error.contains(plain), "{error}");
        }
    }

    #[test]
    fn yolo_presets_danger_and_never_and_keeps_the_reviewer() {
        let axes = run_policy_axes(None, None, &[], Some("auto-review"), true).unwrap();
        assert_eq!(axes.sandbox_mode.as_deref(), Some("danger-full-access"));
        assert_eq!(axes.approval_policy, Some(json!("never")));
        assert_eq!(axes.approvals_reviewer.as_deref(), Some("auto-review"));
        // Without yolo the flags carry through untouched.
        let axes = run_policy_axes(
            Some("read-only"),
            Some("on-request"),
            &[],
            Some("user"),
            false,
        )
        .unwrap();
        assert_eq!(axes.sandbox_mode.as_deref(), Some("read-only"));
        assert_eq!(axes.approval_policy, Some(json!("on-request")));
        assert_eq!(axes.approvals_reviewer.as_deref(), Some("user"));
    }
}
