//! What ohm tells the user, in Cargo's style: a right-aligned verb, then
//! what it is about.

use std::io::IsTerminal as _;
use std::time::{Duration, Instant};

/// Prints `verb` and `message` to stderr.
pub(crate) fn status(verb: &str, message: &str) {
    if color() {
        eprintln!("\x1b[1;32m{verb:>12}\x1b[0m {message}");
    } else {
        eprintln!("{verb:>12} {message}");
    }
}

/// Prints an error, as `main` does when a command fails.
pub(crate) fn error(message: &str) {
    if color() {
        eprintln!("\x1b[1;31merror\x1b[0m: {message}");
    } else {
        eprintln!("error: {message}");
    }
}

/// Prints a row of a summary: `mark`, in ANSI color `color`, then `name`
/// and `note` in columns.
pub(crate) fn row(mark: &str, color: u8, name: &str, note: &str) {
    if self::color() {
        eprintln!("  \x1b[{color}m{mark:<7}\x1b[0m {name:<16} {note}");
    } else {
        eprintln!("  {mark:<7} {name:<16} {note}");
    }
}

/// How long since `start`, for a person: `340ms`, `1.2s`, `2m05s`.
pub(crate) fn since(start: Instant) -> String {
    duration(start.elapsed())
}

fn duration(d: Duration) -> String {
    let ms = d.as_millis();
    match ms {
        0..1_000 => format!("{ms}ms"),
        1_000..60_000 => format!("{:.1}s", d.as_secs_f32()),
        _ => format!("{}m{:02}s", ms / 60_000, ms / 1_000 % 60),
    }
}

/// `text` for stdout, in ANSI style `style` if that is a terminal.
pub(crate) fn paint(text: &str, style: u8) -> String {
    if std::env::var_os("NO_COLOR").is_none() && std::io::stdout().is_terminal() {
        format!("\x1b[{style}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

fn color() -> bool {
    std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::duration;
    use std::time::Duration;

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration(Duration::from_millis(340)), "340ms");
        assert_eq!(duration(Duration::from_millis(1_240)), "1.2s");
        assert_eq!(duration(Duration::from_secs(125)), "2m05s");
    }
}
