//! Rex panes via its `rex` command-line tool (Rex 1.0+).
#![cfg_attr(not(test), allow(dead_code))]

use super::Glyph;
use serde_json::Value;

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
    use crate::term::Glyph;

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
}
