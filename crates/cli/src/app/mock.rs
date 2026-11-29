//! Placeholder data for the interactive shell. The look is settled
//! against these rows first; the daemon-backed source implements the same
//! shapes afterwards, so the layout never has to change twice.

use openbutler_protocol::screen::Tone;

use super::model::{App, Approval, Chat, Entry, Overlay, Question, SessionRow, Status, ToolState};

fn sessions() -> Vec<SessionRow> {
    vec![
        SessionRow {
            id: "ses-DEADBEEF1".to_owned(),
            title: "quantum subtitle check".to_owned(),
            age: "4 min ago".to_owned(),
            entries: 38,
        },
        SessionRow {
            id: "ses-JDC92B3VJ".to_owned(),
            title: "cpu disk ram check".to_owned(),
            age: "2 h ago".to_owned(),
            entries: 12,
        },
        SessionRow {
            id: "ses-CAFEBABE1".to_owned(),
            title: "docker install".to_owned(),
            age: "3 d ago".to_owned(),
            entries: 64,
        },
    ]
}

fn chat() -> Chat {
    Chat {
        id: "ses-DEADBEEF1".to_owned(),
        model: "gpt-4o".to_owned(),
        entries: vec![
            Entry::User("cpu disk ram stats now".to_owned()),
            Entry::Tool {
                name: "Bash".to_owned(),
                call: "uname -srm && uptime && df -h /".to_owned(),
                preview: "Linux 6.8.0-generic aarch64 · 16Gi total, 12Gi avail · / 200G 41%"
                    .to_owned(),
                state: ToolState::Done,
                duration: "0.4s".to_owned(),
            },
            Entry::Assistant(
                "The host has 4 vCPU; RAM 8 GiB; root disk 55% full."
                    .to_owned(),
            ),
            Entry::Done {
                summary: "3.2s · 1,240 tokens".to_owned(),
            },
        ],
    }
}

fn status() -> Status {
    Status {
        model: "gpt-4o".to_owned(),
        effort: "medium".to_owned(),
        clients: 1,
        queued: 0,
        busy: false,
        version: "0.0.9".to_owned(),
        hint: true,
    }
}

/// The starting state: a finished turn, an empty composer.
pub fn app() -> App {
    App::new(sessions(), chat(), status())
}

/// The same state plus an approval request, to judge the modal.
pub fn with_approval() -> App {
    let mut app = app();
    app.overlay = Some(Overlay::Approval(Approval {
        tool: "Bash".to_owned(),
        command: "rm -rf build/".to_owned(),
        scope: "outside the workspace".to_owned(),
        reason: "destructive command".to_owned(),
    }));
    app
}

/// The same state plus a question, to judge the modal.
pub fn with_question() -> App {
    let mut app = app();
    app.overlay = Some(Overlay::Question(Question {
        prompt: "Which version should I cut?".to_owned(),
        options: vec![
            "0.0.8 (patch)".to_owned(),
            "0.1.0 (minor)".to_owned(),
            "skip".to_owned(),
        ],
        selected: 0,
        free: String::new(),
    }));
    app
}

/// The session list.
pub fn sessions_screen() -> App {
    let mut app = app();
    app.screen = super::model::Screen::Sessions;
    app
}

/// One running turn, to judge the spinner row and a live tool line.
pub fn running() -> App {
    let mut app = app();
    app.welcome = false;
    app.status.busy = true;
    app.chat.entries = vec![
        Entry::User("cpu disk ram stats now".to_owned()),
        Entry::Tool {
            name: "Bash".to_owned(),
            call: "uname -srm && uptime && df -h /".to_owned(),
            preview: String::new(),
            state: ToolState::Running,
            duration: String::new(),
        },
    ];
    app
}

/// The scripted reply a submitted turn gets while the surface is a
/// mock: one assistant answer and the closing line.
pub fn answer(app: &mut App) {
    app.status.busy = false;
    app.chat.entries.push(Entry::Assistant(
        "The host has 4 vCPU; RAM 8 GiB; root disk 55% full.".to_owned(),
    ));
    app.chat.entries.push(Entry::Done {
        summary: "1.1s · 320 tokens".to_owned(),
    });
}

/// A notice line, to judge the warn tone.
pub fn with_notice() -> App {
    let mut app = app();
    app.chat.entries.push(Entry::Notice {
        tone: Tone::Warn,
        text: "the model process was restarted".to_owned(),
    });
    app
}
