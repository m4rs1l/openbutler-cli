//! Shared terminal prompting: the `Term` seam the interactive verbs
//! drive (`keys`, `mcp`). Production uses `StdTerm`; tests script
//! answers.

use std::io::Write;

/// Collects the complete key list for one provider: the prompts name
/// the provider, an empty first answer refuses, and the stored line
/// shows only the last four characters.
pub fn ask_keys<T: Term + ?Sized>(term: &mut T, owner: &str) -> Option<Vec<String>> {
    let mut keys: Vec<String> = Vec::new();
    loop {
        let prompt = if keys.is_empty() {
            format!("Paste the API key for {owner}")
        } else {
            format!("Paste another key for {owner} (empty to finish)")
        };
        let key = term.read_password(&format!("{prompt}: "))?;
        let key = key.trim();
        if key.is_empty() {
            if !keys.is_empty() {
                return Some(keys);
            }
            term.write(&format!("! {owner} needs at least one API key."));
            continue;
        }
        keys.push(key.to_owned());
        term.write(&format!(
            "\u{2714} {owner}: key {} stored (shown later as \u{2026}{}).",
            keys.len(),
            last_four(key)
        ));
        if !confirm(term, &format!("{owner}: add another key?"))? {
            return Some(keys);
        }
    }
}

/// A yes/no line; the source's `confirm` default is false. An
/// empty or unrecognized answer asks again instead of silently
/// denying; EOF (no line) keeps the default through `None`.
pub fn confirm<T: Term + ?Sized>(term: &mut T, message: &str) -> Option<bool> {
    loop {
        let answer = term.read_line(&format!("{message} [y/N]: "))?;
        match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Some(true),
            "n" | "no" => return Some(false),
            _ => term.write("Please answer y or n."),
        }
    }
}

/// The last four characters (the source's `slice(-4)`; API keys are
/// ASCII in practice, so character and UTF-16 slices agree).
fn last_four(key: &str) -> String {
    key.chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

/// The real terminal: writes go straight to stdout, prompts are
/// flushed before the read.
pub struct StdTerm;

impl Term for StdTerm {
    fn write(&mut self, text: &str) {
        println!("{text}");
    }

    fn read_line(&mut self, prompt: &str) -> Option<String> {
        print!("{prompt}");
        let _ = std::io::stdout().flush();
        let mut buffer = String::new();
        match std::io::stdin().read_line(&mut buffer) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(buffer.trim_end_matches(['\r', '\n']).to_owned()),
        }
    }

    fn read_password(&mut self, prompt: &str) -> Option<String> {
        rpassword::prompt_password(prompt).ok()
    }
}

/// What an interactive verb needs from a terminal. The real one is
/// `StdTerm`; tests script the answers and capture the transcript.
pub trait Term {
    fn write(&mut self, text: &str);
    fn read_line(&mut self, prompt: &str) -> Option<String>;
    fn read_password(&mut self, prompt: &str) -> Option<String>;
}
