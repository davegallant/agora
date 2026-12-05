//! Rex panes via its `rex` command-line tool (Rex 1.0+).

use super::{osascript, wait_output, App, Glyph, Term};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How long one poll may spend listing Rex panes.
const BUDGET: Duration = Duration::from_secs(5);

/// The `rex` binary: on `PATH`, else inside the app. Looked up once.
fn binary() -> Option<&'static Path> {
    static BIN: OnceLock<Option<PathBuf>> = OnceLock::new();
    BIN.get_or_init(|| cfg!(target_os = "macos").then(find).flatten())
        .as_deref()
}

fn find() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join("rex"))
        .find(|b| b.is_file());
    on_path.or_else(|| {
        let out = Command::new("mdfind")
            .arg("kMDItemCFBundleIdentifier == 'com.superlogical.rex'")
            .stderr(Stdio::null())
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|app| Path::new(app).join("Contents/Helpers/Rex Server.rex/Contents/MacOS/rex"))
            .find(|b| b.is_file())
    })
}

/// The live Rex pane agora runs in, if any.
pub fn own_pane() -> Option<String> {
    let block = std::env::var("REX_BLOCK").ok()?;
    live_pane(binary()?, block)
}

/// `REX_BLOCK` outlives its pane, e.g. in a tmux server started in Rex, so
/// ask Rex whether the pane still exists.
fn live_pane(bin: &Path, block: String) -> Option<String> {
    let args = ["block", "inspect", &block, "--json"];
    run(bin, &args, Duration::from_secs(2)).ok()?;
    Some(block)
}

/// Run `rex`, never letting it start a server.
fn run(bin: &Path, args: &[&str], timeout: Duration) -> Result<Vec<u8>> {
    let child = Command::new(bin)
        .arg("--autostart=false")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running rex")?;
    let out = wait_output(child, timeout)?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

fn rex(args: &[&str]) -> Result<()> {
    let bin = binary().context("rex not found")?;
    run(bin, args, Duration::from_secs(5)).map(|_| ())
}

/// Every terminal pane in every session on the local Rex server.
pub fn terminals() -> Vec<Term> {
    binary().map(terminals_with).unwrap_or_default()
}

/// List panes through `bin`, returning what was read once `BUDGET` runs out.
fn terminals_with(bin: &Path) -> Vec<Term> {
    let start = Instant::now();
    let call = |args: &[&str]| -> Option<Vec<u8>> {
        let left = BUDGET.checked_sub(start.elapsed())?;
        run(bin, args, left).ok()
    };
    let mut terms = Vec::new();
    let Some(sessions) = call(&["ls", "--json"]) else {
        return terms;
    };
    for session in parse_sessions(&sessions) {
        let Some(blocks) = call(&["block", "ls", "-s", &session, "--json"]) else {
            continue;
        };
        for block in parse_blocks(&blocks) {
            let pane = |method| call(&["block", "call", "-b", &block, method]);
            let Some(title) = pane("title") else { continue };
            let (title, owner) = parse_title(&title);
            let cwd = pane("pwd").map(|b| parse_pwd(&b)).unwrap_or_default();
            let status = pane("program_status").and_then(|b| parse_status(&b, owner.as_ref()));
            terms.push(Term {
                id: block.clone(),
                title,
                cwd,
                app: App::Rex,
                pid: owner.map(|o| o.pid),
                session: Some(session.clone()),
                status,
            });
        }
    }
    terms
}

/// Bring Rex forward showing the pane.
pub fn focus(session: &str, block: &str) -> Result<()> {
    const SCRIPT: &str = r#"
on run argv
  tell application "Rex" to show (item 1 of argv)
end run"#;
    osascript(SCRIPT, &[session])?;
    rex(&["focus", "-s", session, block])
}

/// Close a pane and end the program in it.
pub fn close(session: &str, block: &str) -> Result<()> {
    rex(&["block", "close", "-s", session, block])
}

/// Open a tab in the session holding `pane`, running `argv` in `cwd`. A
/// pane id also names its session.
pub fn new_tab(pane: &str, cwd: &str, argv: &[String]) -> Result<()> {
    let bin = binary().context("rex not found")?;
    let mut args = vec!["run", "--json", "-s", pane, "-c", cwd, "--"];
    args.extend(argv.iter().map(String::as_str));
    let out = run(bin, &args, Duration::from_secs(5))?;
    // `run` focuses the new pane but leaves the current tab showing.
    let window = parse_window(&out).context("rex run gave no tab")?;
    rex(&["window", "focus", "-s", pane, &window])
}

/// The process that set a pane's title. Pids are reused, so compare the
/// name too.
#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    pub pid: u32,
    pub name: String,
}

fn json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

fn strings<'a>(items: impl Iterator<Item = &'a Value>, key: &str) -> Vec<String> {
    items
        .filter_map(|v| v[key].as_str().map(String::from))
        .collect()
}

/// `rex ls --json`: every session id.
fn parse_sessions(bytes: &[u8]) -> Vec<String> {
    let v = json(bytes);
    let items = v["sessions"].as_array().into_iter().flatten();
    strings(items, "session_id")
}

/// `rex block ls --json`: the ids of terminal panes, skipping other blocks.
fn parse_blocks(bytes: &[u8]) -> Vec<String> {
    let v = json(bytes);
    let items = v["blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["creator_name"] == "com.superlogical.terminal");
    strings(items, "block_id")
}

/// `rex run --json`: the new tab's window id.
fn parse_window(bytes: &[u8]) -> Option<String> {
    json(bytes)["window_id"].as_str().map(String::from)
}

fn owner(v: &Value) -> Option<Owner> {
    Some(Owner {
        pid: u32::try_from(v["pid"].as_u64()?).ok()?,
        name: v["name"].as_str()?.to_string(),
    })
}

/// A pane's `title` reply: the title and the process that set it.
fn parse_title(bytes: &[u8]) -> (String, Option<Owner>) {
    let v = json(bytes);
    let title = v["title"].as_str().unwrap_or("").to_string();
    (title, owner(&v["owner"]))
}

/// A pane's `pwd` reply as a plain path; a `file://` URL is decoded.
fn parse_pwd(bytes: &[u8]) -> String {
    let v = json(bytes);
    let pwd = v["pwd"].as_str().unwrap_or("");
    match pwd.strip_prefix("file://") {
        // Skip the host: the path starts at the next slash.
        Some(rest) => percent_decode(rest.find('/').map_or("", |i| &rest[i..])),
        None => pwd.to_string(),
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok());
        match hex
            .filter(|_| b[i] == b'%')
            .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A pane's `program_status` reply as a glyph. Only the newest record
/// counts, and only while its program still owns the title.
fn parse_status(bytes: &[u8], title_owner: Option<&Owner>) -> Option<Glyph> {
    let v = json(bytes);
    let newest = v["records"]
        .as_array()?
        .iter()
        .max_by_key(|r| r["updated_at"].as_str().unwrap_or(""))?;
    if owner(&newest["owner"]).as_ref() != title_owner || title_owner.is_none() {
        return None;
    }
    Some(match newest["state"].as_str() {
        Some("blocked") => Glyph::Bell,
        Some("working") => Glyph::Busy,
        _ => Glyph::None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{App, Glyph};
    use std::path::PathBuf;

    #[test]
    fn listings() {
        let s =
            br#"{"sessions":[{"session_id":"session:a","label":"A"},{"session_id":"session:b"}]}"#;
        assert_eq!(parse_sessions(s), ["session:a", "session:b"]);
        let b = br#"{"blocks":[
          {"block_id":"block:1","creator_name":"com.superlogical.terminal"},
          {"block_id":"block:2","creator_name":"com.superlogical.onboarding"}]}"#;
        assert_eq!(parse_blocks(b), ["block:1"]);
        assert!(parse_sessions(b"not json").is_empty());
        assert!(parse_blocks(b"{}").is_empty());
        let r = br#"{"window_id":"window:9","block_ids":["block:3"],"revision":54}"#;
        assert_eq!(parse_window(r).as_deref(), Some("window:9"));
        assert_eq!(parse_window(b"{}"), None);
    }

    #[test]
    fn title_pwd_and_status() {
        let t =
            r#"{"title":"✳ Fix it","owner":{"pid":76971,"name":".claude-unwrapped"}}"#.as_bytes();
        let (title, owner) = parse_title(t);
        assert_eq!(title, "✳ Fix it");
        let owner = owner.unwrap();
        assert_eq!(
            owner,
            Owner {
                pid: 76971,
                name: ".claude-unwrapped".into()
            }
        );
        assert_eq!(parse_title(b"{}"), (String::new(), None));

        assert_eq!(
            parse_pwd(br#"{"pwd":"file://mac.local/w/my%20proj"}"#),
            "/w/my proj"
        );
        assert_eq!(parse_pwd(br#"{"pwd":"file:///w/%C3%A9t%C3%A9"}"#), "/w/été");
        assert_eq!(parse_pwd(br#"{"pwd":"/w/a"}"#), "/w/a");
        assert_eq!(parse_pwd(b"{}"), "");

        let rec = |state: &str, at: &str, pid: u32| {
            format!(
                r#"{{"state":"{state}","updated_at":"{at}","owner":{{"pid":{pid},"name":".claude-unwrapped"}}}}"#
            )
        };
        let st = |recs: &[String]| format!(r#"{{"records":[{}]}}"#, recs.join(","));
        let old = rec("working", "2026-12-04T10:00:00-05:00", 76971);
        let new = rec("blocked", "2026-12-04T11:00:00-05:00", 76971);
        let status = |recs: &[String], o| parse_status(st(recs).as_bytes(), o);
        assert_eq!(
            status(&[new.clone(), old.clone()], Some(&owner)),
            Some(Glyph::Bell)
        );
        assert_eq!(status(&[old], Some(&owner)), Some(Glyph::Busy));
        let done = rec("done", "2026-12-04T11:00:00-05:00", 76971);
        assert_eq!(status(&[done], Some(&owner)), Some(Glyph::None));
        // Left by a program that no longer owns the pane.
        let stale = rec("working", "2026-12-04T11:00:00-05:00", 1);
        assert_eq!(status(std::slice::from_ref(&stale), Some(&owner)), None);
        assert_eq!(status(&[stale], None), None);
        assert_eq!(status(&[], Some(&owner)), None);
    }

    fn fake_rex(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join(name);
        let log = dir.join(format!("{name}.log"));
        let script = format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", log.display());
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    #[test]
    fn lists_panes_across_sessions_and_survives_a_dead_server() {
        let dir = std::env::temp_dir().join(format!("agora-rex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = fake_rex(
            &dir,
            "rex",
            r#"case "$*" in
  *" ls --json") echo '{"sessions":[{"session_id":"s1"},{"session_id":"s2"}]}';;
  *"block ls -s s1 --json") echo '{"blocks":[{"block_id":"a","creator_name":"com.superlogical.terminal"}]}';;
  *"block ls -s s2 --json") echo '{"blocks":[{"block_id":"b","creator_name":"com.superlogical.terminal"}]}';;
  *"-b a title") echo '{"title":"Alpha"}';;
  *"-b b title") echo '{"title":"Beta","owner":{"pid":7,"name":"claude"}}';;
  *"-b b pwd") echo '{"pwd":"/w/b"}';;
  *"-b b program_status") echo '{"records":[{"state":"blocked","updated_at":"t","owner":{"pid":7,"name":"claude"}}]}';;
  *) echo '{}';;
esac"#,
        );
        let terms = terminals_with(&bin);
        assert_eq!(terms.len(), 2);
        assert_eq!(
            (terms[0].id.as_str(), terms[0].session.as_deref()),
            ("a", Some("s1"))
        );
        assert_eq!(terms[0].title, "Alpha");
        assert_eq!(terms[0].status, None);
        assert_eq!(terms[1].pid, Some(7));
        assert_eq!(terms[1].cwd, "/w/b");
        assert_eq!(terms[1].status, Some(Glyph::Bell));
        assert!(terms.iter().all(|t| t.app == App::Rex));
        let log = std::fs::read_to_string(dir.join("rex.log")).unwrap();
        assert!(
            log.lines().all(|l| l.starts_with("--autostart=false ")),
            "{log}"
        );

        let dead = fake_rex(&dir, "dead", "echo 'no server' >&2; exit 1");
        assert!(terminals_with(&dead).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_live_pane_counts_as_inside_rex() {
        let dir = std::env::temp_dir().join(format!("agora-rex-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = fake_rex(
            &dir,
            "rex",
            r#"case "$*" in
  *"block inspect block:live --json") echo '{}';;
  *) echo 'no such block' >&2; exit 3;;
esac"#,
        );
        assert_eq!(
            live_pane(&bin, "block:live".into()).as_deref(),
            Some("block:live")
        );
        // Leaked into another terminal, e.g. by a tmux server started in Rex.
        assert_eq!(live_pane(&bin, "block:gone".into()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
