//! Terminal tabs agora can read, jump to, open and close.

pub mod ghostty;
pub mod rex;

use anyhow::{bail, Context, Result};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Which app a terminal lives in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum App {
    #[default]
    Ghostty,
    Rex,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Term {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub app: App,
    /// The process that set the title (Rex only).
    pub pid: Option<u32>,
    /// The Rex session holding this pane.
    pub session: Option<String>,
    /// The program's own reported status; wins over glyphs in the title.
    pub status: Option<Glyph>,
}

/// Every terminal in every app agora knows.
pub fn terminals() -> Vec<Term> {
    let mut terms = ghostty::terminals();
    terms.extend(rex::terminals());
    terms
}

/// Wait for `child` and collect its output, killing it after `timeout`.
pub fn wait_output(
    mut child: std::process::Child,
    timeout: Duration,
) -> Result<std::process::Output> {
    // Read while it runs: a full pipe would stall it until the timeout.
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!("gave up after {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(std::process::Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    })
}

pub fn osascript(script: &str, args: &[&str]) -> Result<String> {
    let mut child = Command::new("osascript")
        .arg("-")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running osascript")?;
    child
        .stdin
        .take()
        .context("osascript stdin")?
        .write_all(script.as_bytes())?;
    // A first-use Automation prompt or a hung Ghostty must not freeze agora.
    let out = wait_output(child, Duration::from_secs(5))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Status glyphs agents put in front of their title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Bell,
    Busy,
    None,
}

/// Split a tab title into its leading status glyphs and the bare title.
/// Ghostty prefixes 🔔 on a bell; Claude shows a spinner while working and
/// ✳ when idle.
pub fn parse_title(raw: &str) -> (String, Glyph) {
    const SPINNER: &[char] = &[
        '◐', '◓', '◑', '◒', '⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏', '·', '✢', '✶', '✻',
        '✽',
    ];
    // Claude marks idle tabs with ✳; emoji may carry a variation selector.
    const MARKS: &[char] = &['🔔', '✳', '\u{fe0f}'];
    let mut glyph = Glyph::None;
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        if !(c.is_whitespace() || MARKS.contains(&c) || SPINNER.contains(&c)) {
            break;
        }
        if c == '🔔' {
            glyph = Glyph::Bell;
        } else if SPINNER.contains(&c) && glyph == Glyph::None {
            glyph = Glyph::Busy;
        }
        rest = &rest[c.len_utf8()..];
    }
    (rest.trim().to_string(), glyph)
}

/// Quote an argument for the shell the new tab runs (fish or POSIX).
pub fn shell_quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_-./:@%+=,".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn parse_titles() {
        assert_eq!(
            parse_title("🔔 ✳ Fix the bug"),
            ("Fix the bug".into(), Glyph::Bell)
        );
        assert_eq!(
            parse_title("◐ Ghostty setup"),
            ("Ghostty setup".into(), Glyph::Busy)
        );
        assert_eq!(parse_title("✳ Idle one"), ("Idle one".into(), Glyph::None));
        assert_eq!(
            parse_title("~/s/g/d/nix-config"),
            ("~/s/g/d/nix-config".into(), Glyph::None)
        );
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("abc-1.2"), "abc-1.2");
        assert_eq!(shell_quote("/a b/c"), "'/a b/c'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn more_titles() {
        assert_eq!(parse_title(""), (String::new(), Glyph::None));
        assert_eq!(parse_title("🔔"), (String::new(), Glyph::Bell));
        assert_eq!(parse_title("⠋ Working"), ("Working".into(), Glyph::Busy));
        assert_eq!(parse_title("· dots"), ("dots".into(), Glyph::Busy));
        // A bell wins over a spinner, whichever comes first.
        assert_eq!(parse_title("⠋ 🔔 x"), ("x".into(), Glyph::Bell));
        assert_eq!(parse_title("🔔 ⠋ x"), ("x".into(), Glyph::Bell));
        assert_eq!(parse_title("  padded  "), ("padded".into(), Glyph::None));
        assert_eq!(parse_title("/tmp"), ("/tmp".into(), Glyph::None));
        assert_eq!(parse_title("1 thing"), ("1 thing".into(), Glyph::None));
        // Glyphs inside the title are part of it.
        assert_eq!(parse_title("a ◐ b"), ("a ◐ b".into(), Glyph::None));
        assert_eq!(parse_title("Été"), ("Été".into(), Glyph::None));
    }

    #[test]
    fn titles_starting_with_punctuation_keep_it() {
        for t in [
            "[WIP] fix",
            "(draft) plan",
            "\"quoted\"",
            "#123 bug",
            "`cargo` fails",
            "¿Qué?",
        ] {
            assert_eq!(parse_title(t).0, t);
            assert_eq!(parse_title(&format!("✳ {t}")).0, t);
            assert_eq!(
                parse_title(&format!("🔔 {t}")),
                (t.to_string(), Glyph::Bell)
            );
        }
    }

    #[test]
    fn a_hung_script_is_given_up_on() {
        let start = std::time::Instant::now();
        let child = Command::new("sh")
            .args(["-c", "sleep 5"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        assert!(wait_output(child, Duration::from_millis(200)).is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
        let child = Command::new("sh")
            .args(["-c", "echo hi"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let out = wait_output(child, Duration::from_secs(5)).unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n");
        // More than a pipe holds, as `rex block inspect` prints.
        let child = Command::new("sh")
            .args([
                "-c",
                "head -c 200000 /dev/zero; head -c 100000 /dev/zero >&2",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let out = wait_output(child, Duration::from_secs(5)).unwrap();
        assert_eq!((out.stdout.len(), out.stderr.len()), (200000, 100000));
    }

    #[test]
    fn more_quoting() {
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("_-./:@%+=,"), "_-./:@%+=,");
        for s in ["$HOME", "a;b", "a*", "日本", "a\nb", "`x`", "~"] {
            assert_eq!(shell_quote(s), format!("'{s}'"), "{s:?}");
        }
        assert_eq!(shell_quote("''"), r"''\'''\'''");
    }
}
