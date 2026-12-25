//! Warnings from workflows whose reports have nowhere to carry them, such as
//! the generated-navigation `warn` export policy applied while loading notes
//! for an export, site build, or publication.
//!
//! The application decides where they go: the CLI binary, which also hosts
//! the daemon and the stdio MCP and LSP servers, sends them to stderr. Without
//! a sink, as in library use, they are dropped.

use std::sync::OnceLock;

static SINK: OnceLock<fn(&str)> = OnceLock::new();

/// Send every later warning to `sink`. Only the first call takes effect;
/// returns whether this one did.
pub fn set_warning_sink(sink: fn(&str)) -> bool {
    SINK.set(sink).is_ok()
}

/// Report a warning to the installed sink, if any.
pub fn warn(message: &str) {
    if let Some(sink) = SINK.get() {
        sink(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

    #[test]
    fn warnings_reach_the_first_sink_installed() {
        assert!(set_warning_sink(|message| {
            SEEN.lock().expect("lock").push(message.to_string());
        }));
        assert!(!set_warning_sink(|_| {}));
        warn("navigation is stale");
        assert!(SEEN
            .lock()
            .expect("lock")
            .iter()
            .any(|message| message == "navigation is stale"));
    }
}
