#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::types::Reject;
use super::*;
use crate::session::ToolState;
use crate::session::entry::{Entry, Tone};
use openbutler_protocol::DAEMON_PROTOCOL_VERSION;
use openbutler_protocol::DaemonEvent;

/// The wire shape these tests pin. Hard-coded on purpose: if the protocol
/// bumps its version or renames a field, these tests must fail and force a
/// review, not silently follow along.
const RUNTIME: &str = r#"{"workspaceRoot":"/tmp/workspace","modelName":"test-model",
    "providerId":"mock","modelId":"test-model","contextWindowTokens":null,
    "supportsVision":false,"reasoningVariants":[],"reasoningMetadataSource":null,
    "reasoningSupport":"available","reasoningDefault":"","reasoningPreference":"",
    "showReasoningDefault":false}"#;

const META: &str = r#""version":2,"id":"ses-1","title":"cpu check",
    "createdAt":"2026-11-29T00:00:00.000Z","updatedAt":"2026-11-29T00:00:00.000Z",
    "providerId":"mock","modelId":"test-model""#;

/// Every run field is required, nullable ones include their `null`.
const RUN: &str = r#""busy":false,"runningTurnId":null,"pendingApproval":null,
    "pendingApprovalId":null,"pendingQuestion":null,"queuedMessageCount":0,
    "firstQueuedMessage":null,"queuedMessages":[],"sessionSaveError":null,
    "streamingAssistantIndex":null"#;

fn frame(json: &str) -> DaemonEvent {
    serde_json::from_str(json).expect("the frame is valid JSON for the protocol")
}

fn snapshot(entries: &str, extra: &str) -> DaemonEvent {
    frame(&format!(
        r#"{{"event":"snapshot","version":2,"snapshot":{{"session":{{{META},"entries":[{entries}]}},{RUN}{extra}}},"runtime":{RUNTIME}}}"#
    ))
}

fn patch(entries_patch: &str, run: &str) -> DaemonEvent {
    frame(&format!(
        r#"{{"event":"patch","version":2,"patch":{{"session":{{{META}}},"entriesPatch":{entries_patch},"runtime":{RUNTIME},{run}}}}}"#
    ))
}

fn delta(append: &str, replace: &str, append_text: &str) -> String {
    format!(
        r#"{{"kind":"delta","append":[{append}],"replace":[{replace}],"appendText":[{append_text}]}}"#
    )
}

fn collect(surface: &mut Surface, event: &DaemonEvent) -> Vec<Change> {
    surface.apply(event).expect("the frame applies")
}

/// A snapshot lands in three steps - identity, transcript, run - and the
/// order matters: the bar needs its name before the transcript replaces
/// what is on screen.
#[test]
fn a_snapshot_lands_as_head_then_transcript_then_run() {
    let mut surface = Surface::default();
    let changes = collect(
        &mut surface,
        &snapshot(
            r#"{"kind":"user","text":"cpu disk ram"},{"kind":"assistant","text":"checking"}"#,
            "",
        ),
    );
    assert_eq!(changes.len(), 3, "{changes:#?}");
    match &changes[0] {
        Change::Head(head) => {
            assert_eq!(head.id, "ses-1");
            assert_eq!(head.title, "cpu check");
            assert_eq!(head.model, "test-model");
        }
        other => panic!("the first change names the session, got {other:?}"),
    }
    match &changes[1] {
        Change::Reset(list) => {
            assert_eq!(list.len(), 2, "{list:#?}");
            assert_eq!(list[0].index, 0);
            assert_eq!(
                list[0].entry,
                Entry::User {
                    text: "cpu disk ram".into()
                }
            );
            assert_eq!(list[1].index, 1);
            assert_eq!(
                list[1].entry,
                Entry::Assistant {
                    text: "checking".into()
                }
            );
        }
        other => panic!("the second change is the transcript, got {other:?}"),
    }
    assert!(
        matches!(&changes[2], Change::Run(run) if !run.busy),
        "{changes:#?}"
    );
}

/// A windowed snapshot hands out a tail. The next append continues at
/// `totalEntries`, not after the window's last entry - the window is a
/// view, the index is the transcript's.
#[test]
fn an_append_takes_the_next_host_index_not_the_list_position() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(
            r#"{"kind":"assistant","text":"old"}"#,
            r#","entriesFrom":100,"totalEntries":200"#,
        ),
    );
    let changes = collect(
        &mut surface,
        &patch(&delta(r#"{"kind":"user","text":"new"}"#, "", ""), RUN),
    );
    let appended = changes
        .iter()
        .find_map(|change| match change {
            Change::Append { index, .. } => Some(*index),
            _ => None,
        })
        .expect("the append is in the changes");
    assert_eq!(appended, 200, "{changes:#?}");
}

/// A rewrite lands on the entry it names, leaving the neighbours alone.
#[test]
fn a_rewrite_replaces_the_entry_in_place() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(
            r#"{"kind":"tool","tool":"execute_command","result":"running","running":true}"#,
            "",
        ),
    );
    let changes = collect(
        &mut surface,
        &patch(
            &delta(
                "",
                r#"{"index":0,"entry":{"kind":"tool","tool":"execute_command","result":"ok","running":false,"durationMs":40}}"#,
                "",
            ),
            RUN,
        ),
    );
    let replaced = changes
        .iter()
        .find_map(|change| match change {
            Change::Replace { index, entry } => Some((*index, entry.clone())),
            _ => None,
        })
        .expect("the rewrite is in the changes");
    assert_eq!(replaced.0, 0);
    match replaced.1 {
        Entry::Tool(tool) => {
            assert_eq!(tool.output, "ok");
            assert_eq!(tool.state, ToolState::Done);
            assert_eq!(tool.duration_ms, Some(40));
        }
        other => panic!("the rewrite keeps the entry's kind, got {other:?}"),
    }
}

/// A text delta grows the entry the host names; the index is absolute, so
/// it must not be read as a list position.
#[test]
fn a_text_delta_grows_the_entry_the_host_names() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(r#"{"kind":"assistant","text":"a"}"#, ""),
    );
    let changes = collect(
        &mut surface,
        &patch(&delta("", "", r#"{"index":0,"delta":"bc"}"#), RUN),
    );
    assert_eq!(
        changes
            .iter()
            .find(|change| matches!(change, Change::AppendText { .. })),
        Some(&Change::AppendText {
            index: 0,
            delta: "bc".into(),
            stream: Stream::Text
        }),
        "{changes:#?}"
    );
}

/// A reasoning delta is not the answer: a surface that appends it to the
/// reply shows the model's thinking as its answer.
#[test]
fn a_reasoning_delta_stays_out_of_the_answer() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(r#"{"kind":"reasoning","text":"hmm"}"#, ""),
    );
    let changes = collect(
        &mut surface,
        &patch(
            &delta("", "", r#"{"index":0,"delta":"more","kind":"reasoning"}"#),
            RUN,
        ),
    );
    assert_eq!(
        changes
            .iter()
            .find(|change| matches!(change, Change::AppendText { .. })),
        Some(&Change::AppendText {
            index: 0,
            delta: "more".into(),
            stream: Stream::Reasoning
        }),
        "{changes:#?}"
    );
}

/// A delta below the window belongs to an entry this client asked not to
/// receive. Skipping is the contract; refusing would kill a healthy
/// connection over a frame that is doing exactly what it promised.
#[test]
fn a_delta_below_the_window_is_skipped_not_refused() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(
            r#"{"kind":"assistant","text":"tail"}"#,
            r#","entriesFrom":100,"totalEntries":101"#,
        ),
    );
    let changes = collect(
        &mut surface,
        &patch(&delta("", "", r#"{"index":3,"delta":"old text"}"#), RUN),
    );
    assert!(
        !changes
            .iter()
            .any(|change| matches!(change, Change::AppendText { .. })),
        "{changes:#?}"
    );
}

/// A delta for an index inside the snapshot window's gap (past the
/// entries actually received, before the next append's index) names
/// an entry this client never held. It is refused like any other
/// unreceived delta, not emitted into a row that does not exist.
#[test]
fn a_delta_in_the_window_gap_is_refused_not_dropped() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(
            r#"{"kind":"assistant","text":"a"},{"kind":"assistant","text":"b"}"#,
            r#","entriesFrom":100,"totalEntries":200"#,
        ),
    );
    // Index 101 was received (the window holds 100 and 101).
    let changes = collect(
        &mut surface,
        &patch(&delta("", "", r#"{"index":101,"delta":"more"}"#), RUN),
    );
    assert!(
        changes
            .iter()
            .any(|change| matches!(change, Change::AppendText { index: 101, .. })),
        "{changes:#?}"
    );
    // Index 150 sits in the gap: never received, yet below the next
    // append index (200) the old guard accepted it.
    let refused = surface
        .apply(&patch(
            &delta("", "", r#"{"index":150,"delta":"lost"}"#),
            RUN,
        ))
        .expect_err("a delta in the unreceived gap is refused");
    assert_eq!(
        refused,
        Reject::Index {
            index: 150,
            next: 200
        }
    );
    // An append lands at 200, and a delta for it is received again.
    let changes = collect(
        &mut surface,
        &patch(
            &delta(
                r#"{"kind":"user","text":"new"}"#,
                "",
                r#"{"index":200,"delta":"fresh"}"#,
            ),
            RUN,
        ),
    );
    assert!(
        changes
            .iter()
            .any(|change| matches!(change, Change::AppendText { index: 200, .. })),
        "{changes:#?}"
    );
}

/// A refused patch is atomic: its appends must not consume indices
/// the board never received, or the next real append would skip one.
#[test]
fn a_refused_patch_leaves_the_surface_unchanged() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(
            r#"{"kind":"assistant","text":"a"},{"kind":"assistant","text":"b"}"#,
            r#","entriesFrom":100,"totalEntries":200"#,
        ),
    );
    // One patch carrying both an append (which would land at 200)
    // and a gap delta (150, never received): refused whole.
    let refused = surface
        .apply(&patch(
            &delta(
                r#"{"kind":"user","text":"new"}"#,
                "",
                r#"{"index":150,"delta":"lost"}"#,
            ),
            RUN,
        ))
        .expect_err("the gap delta refuses the whole patch");
    assert_eq!(
        refused,
        Reject::Index {
            index: 150,
            next: 201
        }
    );
    // The next append still takes 200 - the refused patch consumed
    // nothing.
    let changes = collect(
        &mut surface,
        &patch(&delta(r#"{"kind":"user","text":"again"}"#, "", ""), RUN),
    );
    assert!(
        changes
            .iter()
            .any(|change| matches!(change, Change::Append { index: 200, .. })),
        "{changes:#?}"
    );
}

/// A delta above the newest index names an entry that does not exist.
/// Appending it anywhere would put a sentence in a line of its own.
#[test]
fn a_delta_for_an_entry_that_never_arrived_is_refused() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(r#"{"kind":"assistant","text":"a"}"#, ""),
    );
    let refused = surface
        .apply(&patch(&delta("", "", r#"{"index":9,"delta":"lost"}"#), RUN))
        .expect_err("a delta past the end is refused");
    assert_eq!(refused, Reject::Index { index: 9, next: 1 });
}

/// A compaction sends the whole transcript again: the surface starts over
/// and the index space restarts with it.
#[test]
fn replace_all_clears_the_transcript_and_restarts_the_index() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(
            r#"{"kind":"user","text":"one"}"#,
            r#","entriesFrom":50,"totalEntries":51"#,
        ),
    );
    let changes = collect(
        &mut surface,
        &patch(
            r#"{"kind":"replace-all","entries":[{"kind":"user","text":"kept"}]}"#,
            RUN,
        ),
    );
    match changes
        .iter()
        .find(|change| matches!(change, Change::Reset(_)))
    {
        Some(Change::Reset(list)) => {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].index, 0, "the index space restarts at zero");
        }
        other => panic!("replace-all resets the transcript, got {other:?}"),
    }
    // The next append continues from the new transcript's length.
    let next = collect(
        &mut surface,
        &patch(&delta(r#"{"kind":"user","text":"two"}"#, "", ""), RUN),
    );
    assert_eq!(
        next.iter().find_map(|change| match change {
            Change::Append { index, .. } => Some(*index),
            _ => None,
        }),
        Some(1),
        "{next:#?}"
    );
}

/// A host that speaks another session protocol is refused rather than
/// half-understood: a misread frame is worse than a closed connection.
#[test]
fn a_frame_from_another_protocol_version_is_refused() {
    let mut surface = Surface::default();
    let mut event = snapshot(r#"{"kind":"user","text":"x"}"#, "");
    if let DaemonEvent::Snapshot { version, .. } = &mut event {
        *version = 99;
    }
    let refused = surface.apply(&event).expect_err("the version is refused");
    assert_eq!(
        refused,
        Reject::Version {
            expected: DAEMON_PROTOCOL_VERSION,
            got: 99
        }
    );
    assert!(refused.to_string().contains("v99"), "{refused}");
}

/// An owner notification is promoted into the conversation, but it is not
/// a host entry: giving it one of the host's indices would collide with
/// the next real append.
#[test]
fn an_owner_notification_joins_without_taking_a_host_index() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(r#"{"kind":"assistant","text":"a"}"#, ""),
    );
    let changes = collect(
        &mut surface,
        &frame(r#"{"event":"notification","version":2,"title":"","message":"build is green"}"#),
    );
    assert_eq!(
        changes,
        vec![Change::Local(Entry::Notice {
            text: "build is green".into(),
            tone: Some(Tone::Info)
        })]
    );
    let next = collect(
        &mut surface,
        &patch(&delta(r#"{"kind":"user","text":"b"}"#, "", ""), RUN),
    );
    assert_eq!(
        next.iter().find_map(|change| match change {
            Change::Append { index, .. } => Some(*index),
            _ => None,
        }),
        Some(1),
        "the notification took no index: {next:#?}"
    );
}

/// The decision goes back with the id the host wrote, not the request's
/// own id: the host keys its pending approvals by the former.
#[test]
fn an_approval_carries_the_id_the_host_expects() {
    let mut surface = Surface::default();
    let event = frame(&format!(
        r#"{{"event":"patch","version":2,"patch":{{"session":{{{META}}},"runtime":{RUNTIME},
        "busy":true,"runningTurnId":"t-1",
        "pendingApproval":{{"requestId":"req-1","providerId":"p","name":"execute_command",
          "input":{{"command":"rm -rf build/"}},"effect":{{"change":"delete","data":"local",
          "network":"none","reversible":"none","outbound":"none"}},"gateReason":"destructive command"}},
        "pendingApprovalId":"approval-7","pendingQuestion":null,"queuedMessageCount":2,
        "firstQueuedMessage":null,"queuedMessages":[],"sessionSaveError":null,
        "streamingAssistantIndex":null}}}}"#
    ));
    let changes = collect(&mut surface, &event);
    let run = changes
        .iter()
        .find_map(|change| match change {
            Change::Run(run) => Some(run),
            _ => None,
        })
        .expect("the run state is in the changes");
    assert!(run.busy);
    assert_eq!(run.queued, 2);
    let approval = run.approval.as_ref().expect("the approval is surfaced");
    assert_eq!(
        approval.id, "approval-7",
        "the host's id, not the request's"
    );
    assert_eq!(approval.tool, "execute_command");
    assert_eq!(approval.command.as_deref(), Some("rm -rf build/"));
    assert_eq!(approval.reason.as_deref(), Some("destructive command"));
}

/// A question keeps its options in order; the surface renders one key per
/// option and the answer goes back as the option's text.
#[test]
fn a_question_carries_its_options() {
    let mut surface = Surface::default();
    let event = frame(&format!(
        r#"{{"event":"patch","version":2,"patch":{{"session":{{{META}}},"runtime":{RUNTIME},
        "busy":true,"runningTurnId":null,"pendingApproval":null,"pendingApprovalId":null,
        "pendingQuestion":{{"id":"q-1","question":"Which version?","options":["0.0.8","0.1.0"]}},
        "queuedMessageCount":0,"firstQueuedMessage":null,"queuedMessages":[],
        "sessionSaveError":null,"streamingAssistantIndex":null}}}}"#
    ));
    let changes = collect(&mut surface, &event);
    let run = changes
        .iter()
        .find_map(|change| match change {
            Change::Run(run) => Some(run),
            _ => None,
        })
        .expect("the run state is in the changes");
    let question = run.question.as_ref().expect("the question is surfaced");
    assert_eq!(question.id, "q-1");
    assert_eq!(
        question.options,
        vec!["0.0.8".to_owned(), "0.1.0".to_owned()]
    );
}

/// Every entry kind the protocol can send reaches the screen as a row. A
/// new variant in the protocol must break this test, not vanish.
#[test]
fn every_entry_kind_reaches_the_screen() {
    let mut surface = Surface::default();
    let changes = collect(
        &mut surface,
        &snapshot(
            r#"{"kind":"user","text":"q"},
               {"kind":"assistant","text":"a"},
               {"kind":"notice","text":"careful","tone":"warn"},
               {"kind":"divider","text":"turn 2"},
               {"kind":"reasoning","text":"thinking","durationMs":1200},
               {"kind":"compaction","status":"done","beforeTokens":90000,"afterTokens":12000},
               {"kind":"tool","tool":"execute_command","command":"ls","result":"a b","running":false,"preparing":false,"durationMs":40}"#,
            "",
        ),
    );
    let list = match &changes[1] {
        Change::Reset(list) => list,
        other => panic!("the transcript is the second change, got {other:?}"),
    };
    let kinds: Vec<&str> = list
        .iter()
        .map(|one| match &one.entry {
            Entry::User { .. } => "user",
            Entry::Assistant { .. } => "assistant",
            Entry::Notice { .. } => "notice",
            Entry::Divider { .. } => "divider",
            Entry::Reasoning { .. } => "reasoning",
            Entry::Compaction { .. } => "compaction",
            Entry::Tool(_) => "tool",
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "user",
            "assistant",
            "notice",
            "divider",
            "reasoning",
            "compaction",
            "tool"
        ]
    );
    assert_eq!(
        list[2].entry,
        Entry::Notice {
            text: "careful".into(),
            tone: Some(Tone::Warn)
        }
    );
    match &list[6].entry {
        Entry::Tool(tool) => {
            assert_eq!(tool.name, "execute_command");
            assert_eq!(tool.command.as_deref(), Some("ls"));
            assert_eq!(tool.output, "a b");
        }
        other => panic!("the tool row keeps its parts, got {other:?}"),
    }
}

/// A tool that is still preparing says so: the row must not claim a
/// finished call while the host is still getting ready.
#[test]
fn a_preparing_tool_is_not_a_finished_one() {
    let mut surface = Surface::default();
    let changes = collect(
        &mut surface,
        &snapshot(
            r#"{"kind":"tool","tool":"execute_command","result":"","preparing":true}"#,
            "",
        ),
    );
    match &changes[1] {
        Change::Reset(list) => match &list[0].entry {
            Entry::Tool(tool) => assert_eq!(tool.state, ToolState::Preparing),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

/// Every patch carries the session's metadata. Saying it again when nothing
/// about it changed repaints the bar once per token; the reducer remembers
/// what the bar already says.
#[test]
fn a_patch_that_says_nothing_new_about_the_head_does_not_repaint_it() {
    let mut surface = Surface::default();
    collect(&mut surface, &snapshot(r#"{"kind":"user","text":"a"}"#, ""));
    let changes = collect(
        &mut surface,
        &patch(&delta(r#"{"kind":"user","text":"b"}"#, "", ""), RUN),
    );
    assert!(
        !changes
            .iter()
            .any(|change| matches!(change, Change::Head(_))),
        "an unchanged head stays quiet: {changes:#?}"
    );
}

/// A rename still reaches the bar.
#[test]
fn a_renamed_session_reaches_the_bar() {
    let mut surface = Surface::default();
    collect(&mut surface, &snapshot(r#"{"kind":"user","text":"a"}"#, ""));
    let meta = META.replace("cpu check", "renamed");
    let event = frame(&format!(
        r#"{{"event":"patch","version":2,"patch":{{"session":{{{meta}}},"entriesPatch":{},"runtime":{RUNTIME},{RUN}}}}}"#,
        delta("", "", "")
    ));
    let changes = collect(&mut surface, &event);
    assert!(
        matches!(changes.first(), Some(Change::Head(head)) if head.title == "renamed"),
        "{changes:#?}"
    );
}
/// The host repeats the run state in every patch: one live long turn
/// arrived as 2645 run changes next to 2639 text deltas. A patch that
/// says nothing new about the run draws nothing new about it, and one
/// that turns the run on still does.
#[test]
fn a_patch_that_leaves_the_run_alone_says_nothing_about_it() {
    let mut surface = Surface::default();
    collect(
        &mut surface,
        &snapshot(r#"{"kind":"user","text":"go"}"#, ""),
    );
    let quiet = collect(
        &mut surface,
        &patch(&delta("", "", r#"{"index":0,"delta":"partial"}"#), RUN),
    );
    assert!(
        !quiet.iter().any(|change| matches!(change, Change::Run(_))),
        "an unchanged run must not be redrawn: {quiet:#?}"
    );
    let busy = RUN.replace("\"busy\":false", "\"busy\":true");
    let loud = collect(
        &mut surface,
        &patch(&delta("", "", r#"{"index":0,"delta":" more"}"#), &busy),
    );
    assert!(
        loud.iter()
            .any(|change| matches!(change, Change::Run(run) if run.busy)),
        "a run that turns busy must be redrawn: {loud:#?}"
    );
}
