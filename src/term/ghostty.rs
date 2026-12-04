//! Ghostty tabs via its AppleScript dictionary (macOS, Ghostty 1.3+).

use super::{osascript, Term};
use anyhow::Result;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Is Ghostty installed? Checked once: scripting a missing app fails on every
/// poll, and `osascript` may ask the user where it is.
pub fn available() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| cfg!(target_os = "macos") && installed())
}

fn installed() -> bool {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let dirs = [
        Some(PathBuf::from("/Applications")),
        home.map(|h| h.join("Applications")),
    ];
    if dirs
        .iter()
        .flatten()
        .any(|d| d.join("Ghostty.app").is_dir())
    {
        return true;
    }
    // Elsewhere, e.g. nix-darwin's "Nix Apps": ask Spotlight by bundle id.
    Command::new("mdfind")
        .arg("kMDItemCFBundleIdentifier == 'com.mitchellh.ghostty'")
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success() && !o.stdout.trim_ascii().is_empty())
}

/// Every Ghostty terminal surface: id, title and working directory. A bell
/// shows only on the tab's name, so a terminal in a belled tab gets the 🔔.
pub fn terminals() -> Vec<Term> {
    if !available() {
        return Vec::new();
    }
    // `tab` is a Ghostty class inside the tell block, so spell out the character.
    const SCRIPT: &str = r#"
set sep to character id 9
if application "Ghostty" is not running then return ""
tell application "Ghostty"
  set out to ""
  repeat with t in terminals
    set out to out & (id of t) & sep & (name of t) & sep & (working directory of t) & linefeed
  end repeat
  set bell to character id 128276
  repeat with w in windows
    repeat with t in tabs of w
      if name of t starts with bell then
        repeat with s in terminals of t
          set out to out & bell & sep & (id of s) & linefeed
        end repeat
      end if
    end repeat
  end repeat
  return out
end tell"#;
    parse_terminals(&osascript(SCRIPT, &[]).unwrap_or_default())
}

/// Parse the script's output: one `id<TAB>title<TAB>cwd` line per terminal,
/// then a `🔔<TAB>id` line per terminal in a belled tab.
fn parse_terminals(out: &str) -> Vec<Term> {
    let belled: Vec<&str> = out.lines().filter_map(|l| l.strip_prefix("🔔\t")).collect();
    out.lines()
        .filter(|l| !l.starts_with("🔔\t"))
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            Some(Term {
                id: f.next()?.to_string(),
                title: f.next()?.to_string(),
                cwd: f.next().unwrap_or("").to_string(),
                ..Default::default()
            })
        })
        .filter(|t| !t.id.is_empty())
        .map(|mut t| {
            if belled.contains(&t.id.as_str()) && !t.title.starts_with('🔔') {
                t.title = format!("🔔 {}", t.title);
            }
            t
        })
        .collect()
}

pub fn focus(id: &str) -> Result<()> {
    const SCRIPT: &str = r#"
on run argv
  tell application "Ghostty"
    focus (first terminal whose id is (item 1 of argv))
    activate
  end tell
end run"#;
    osascript(SCRIPT, &[id]).map(|_| ())
}

/// Close a terminal surface: its split, or its tab when it is the only one.
pub fn close(id: &str) -> Result<()> {
    const SCRIPT: &str = r#"
on run argv
  tell application "Ghostty"
    close (first terminal whose id is (item 1 of argv))
  end tell
end run"#;
    osascript(SCRIPT, &[id]).map(|_| ())
}

/// Open a new tab in the front window (or a new window) running `cmd` in `cwd`.
pub fn new_tab(cwd: &str, cmd: &str) -> Result<()> {
    const SCRIPT: &str = r#"
on run argv
  set {d, c} to argv
  tell application "Ghostty"
    set cfg to {initial working directory:d, initial input:c & linefeed}
    if (count of windows) is 0 then
      new window with configuration cfg
    else
      new tab in front window with configuration cfg
    end if
    activate
  end tell
end run"#;
    osascript(SCRIPT, &[cwd, cmd]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{parse_title, Glyph};

    #[test]
    fn terminal_listing() {
        let out = "id1\tFix bug\t/w/a\nid2\tno cwd\n\tno id\t/w\nbare\nid3\ttab\tin\tcwd\n";
        assert_eq!(
            parse_terminals(out),
            [
                Term {
                    id: "id1".into(),
                    title: "Fix bug".into(),
                    cwd: "/w/a".into(),
                    ..Default::default()
                },
                Term {
                    id: "id2".into(),
                    title: "no cwd".into(),
                    cwd: String::new(),
                    ..Default::default()
                },
                Term {
                    id: "id3".into(),
                    title: "tab".into(),
                    cwd: "in\tcwd".into(),
                    ..Default::default()
                },
            ]
        );
        assert!(parse_terminals("").is_empty());
    }

    #[test]
    fn belled_tabs_ring_their_terminals() {
        let out = "a\t◐ Busy one\t/w\nb\tQuiet\t/w\nc\t🔔 Rung\t/w\n🔔\ta\n🔔\tc\n🔔\tgone\n";
        let titles: Vec<String> = parse_terminals(out).into_iter().map(|t| t.title).collect();
        assert_eq!(titles, ["🔔 ◐ Busy one", "Quiet", "🔔 Rung"]);
        assert_eq!(parse_title(&titles[0]).1, Glyph::Bell);
    }
}
