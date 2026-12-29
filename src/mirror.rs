//! Mirrors Claude Code's prompt box to the phone by reading the focused kitty
//! window. Talks kitty's remote-control protocol on its socket directly (no
//! `kitty @` process per poll), so a poll costs well under a millisecond and can
//! run ten times a second.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub struct MirrorCtl {
    pub clients: AtomicUsize,
    pub refocus: AtomicBool,
    /// An edit from the phone is being typed into the prompt.
    pub editing: AtomicBool,
    /// The phone is showing the terminal view: send scrollback, not just the screen.
    pub full: AtomicBool,
}

fn sockets() -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(s) = std::env::var("KITTY_LISTEN_ON") {
        v.push(s.trim_start_matches("unix:").to_string());
    }
    if let Ok(t) = std::fs::read_to_string("/proc/net/unix") {
        for line in t.lines().skip(1) {
            if let Some(p) = line.split_whitespace().last() {
                if p.starts_with("@kitty-") {
                    v.push(p.to_string());
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    v.retain(|s| seen.insert(s.clone()));
    v
}

fn kitty(sock: &str, cmd: &str, payload: Option<Value>) -> Option<Value> {
    let s = if let Some(name) = sock.strip_prefix('@') {
        UnixStream::connect_addr(&SocketAddr::from_abstract_name(name.as_bytes()).ok()?).ok()?
    } else {
        UnixStream::connect(sock).ok()?
    };
    s.set_read_timeout(Some(Duration::from_millis(400))).ok()?;
    s.set_write_timeout(Some(Duration::from_millis(400))).ok()?;
    let mut req = json!({"cmd": cmd, "version": [0, 46, 0]});
    if let Some(p) = payload {
        req["payload"] = p;
    }
    let mut s = s;
    s.write_all(format!("\x1bP@kitty-cmd{req}\x1b\\").as_bytes()).ok()?;
    let mut buf = Vec::with_capacity(16384);
    let mut chunk = [0u8; 16384];
    while !buf.ends_with(b"\x1b\\") {
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 8 << 20 {
            return None;
        }
    }
    let body = buf.strip_prefix(b"\x1bP@kitty-cmd")?.strip_suffix(b"\x1b\\")?;
    let v: Value = serde_json::from_slice(body).ok()?;
    if v["ok"].as_bool() != Some(true) {
        return None;
    }
    Some(v["data"].clone())
}

struct Target {
    sock: String,
    win: u64,
    title: String,
}

fn focused() -> Option<Target> {
    for sock in sockets() {
        let Some(Value::String(data)) = kitty(&sock, "ls", None) else { continue };
        let Ok(Value::Array(oss)) = serde_json::from_str::<Value>(&data) else { continue };
        for os in oss.iter().filter(|o| o["is_focused"].as_bool() == Some(true)) {
            for tab in os["tabs"].as_array().into_iter().flatten() {
                for w in tab["windows"].as_array().into_iter().flatten() {
                    if w["is_focused"].as_bool() == Some(true) {
                        return Some(Target {
                            sock,
                            win: w["id"].as_u64()?,
                            title: w["title"].as_str().unwrap_or("").to_string(),
                        });
                    }
                }
            }
        }
    }
    None
}

/// Removes escape sequences (CSI and OSC) from kitty's `--ansi` text.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('[') => {
                for c in it.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = it.next() {
                    if c == '\x07' || (c == '\x1b' && it.peek() == Some(&'\\')) {
                        if c == '\x1b' {
                            it.next();
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether the first visible character after the prompt marker is drawn dim:
/// that is Claude Code's grey placeholder ("Try ..."), not typed text.
fn dim_after_marker(raw_line: &str) -> bool {
    let Some(pos) = raw_line.find(['❯', '>', '›']) else { return false };
    let rest = &raw_line[pos..];
    let rest = &rest[rest.chars().next().map_or(0, |c| c.len_utf8())..];
    let mut dim = false;
    let mut it = rest.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' && it.peek() == Some(&'[') {
            it.next();
            let mut params = String::new();
            let mut fin = ' ';
            for c in it.by_ref() {
                if ('@'..='~').contains(&c) {
                    fin = c;
                    break;
                }
                params.push(c);
            }
            if fin == 'm' {
                let ps: Vec<&str> = params.split([';', ':']).collect();
                let mut i = 0;
                while i < ps.len() {
                    match ps[i] {
                        "" | "0" | "22" => dim = false,
                        "2" => dim = true,
                        "38" | "48" | "58" => i += if ps.get(i + 1) == Some(&"5") { 2 } else { 4 },
                        _ => {}
                    }
                    i += 1;
                }
            }
        } else if c != ' ' && c != '\u{a0}' {
            return dim;
        }
    }
    false
}

fn is_rule(l: &str) -> bool {
    let t = l.trim();
    let n = t.chars().count();
    n > 10 && t.chars().filter(|c| "─━—-╭╮╰╯".contains(*c)).count() * 10 >= n * 9
}

/// Text between the last two horizontal rules (Claude Code's input box), and
/// the last TAIL lines of the text.
pub fn extract(screen: &str) -> (Option<String>, String) {
    let lines: Vec<&str> = screen.lines().map(|l| l.trim_end()).collect();
    let idx: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| is_rule(l)).map(|(i, _)| i).collect();
    let prompt = if idx.len() >= 2 {
        let body: Vec<String> = lines[idx[idx.len() - 2] + 1..idx[idx.len() - 1]]
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let mut s = l.trim_start();
                s = s.strip_prefix('│').or_else(|| s.strip_prefix('|')).unwrap_or(s);
                s = s.strip_prefix(' ').unwrap_or(s);
                let mut s = s.trim_end_matches([' ', '│', '|']);
                if i == 0 {
                    let t = s.trim_start();
                    if let Some(r) = t.strip_prefix(['>', '❯', '›']) {
                        s = r.strip_prefix(' ').unwrap_or(r);
                    }
                }
                s.to_string()
            })
            .collect();
        Some(body.join("\n").trim().to_string())
    } else {
        None
    };
    let end = lines.iter().rposition(|l| !l.trim().is_empty()).map_or(0, |i| i + 1);
    let tail = lines[end.saturating_sub(TAIL)..end].join("\n");
    (prompt, tail)
}

/// `extract` on kitty's `--ansi` text, reporting the placeholder as an empty prompt.
pub fn extract_ansi(raw: &str) -> (Option<String>, String) {
    let plain = strip_ansi(raw);
    let (prompt, tail) = extract(&plain);
    let prompt = prompt.map(|p| {
        let lines: Vec<&str> = plain.lines().collect();
        let raws: Vec<&str> = raw.lines().collect();
        let idx: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| is_rule(l)).map(|(i, _)| i).collect();
        let first = idx.get(idx.len().wrapping_sub(2)).map(|i| i + 1);
        match first.and_then(|i| raws.get(i)) {
            Some(r) if raws.len() == lines.len() && dim_after_marker(r) => String::new(),
            _ => p,
        }
    });
    (prompt, tail)
}

/// Lines of the terminal view sent to the phone (the screen plus scrollback).
const TAIL: usize = 500;

fn screen(t: &Target) -> Option<String> {
    read(t, "screen")
}

fn read(t: &Target, extent: &str) -> Option<String> {
    let p = json!({"match": format!("id:{}", t.win), "extent": extent, "ansi": true});
    match kitty(&t.sock, "get-text", Some(p)) {
        Some(Value::String(text)) => Some(text),
        _ => None,
    }
}

fn send(t: &Target, bytes: &[u8]) -> bool {
    use base64::Engine;
    let data = format!("base64:{}", base64::engine::general_purpose::STANDARD.encode(bytes));
    kitty(&t.sock, "send-text", Some(json!({"match": format!("id:{}", t.win), "data": data}))).is_some()
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Replaces the text in Claude Code's prompt box (in the focused kitty window)
/// with `text`, typing it like a keyboard would, then presses Enter if asked.
pub fn replace_prompt(text: &str, enter: bool) -> Result<&'static str, &'static str> {
    let t = focused().ok_or("no kitty window found (is remote control on?)")?;
    replace_in(&t, text, enter)
}

fn replace_in(t: &Target, text: &str, enter: bool) -> Result<&'static str, &'static str> {
    let pause = |ms| std::thread::sleep(Duration::from_millis(ms));
    let raw = screen(t).ok_or("can't read the kitty window")?;
    let current = extract_ansi(&raw).0.ok_or("no Claude Code prompt box in the focused window")?;
    // Wrapped lines lose a space at each break, so delete a little more than we see.
    let n = current.chars().count() + current.lines().count() + 8;
    // Move to the very end, then delete everything before it. Sent in small
    // pieces so Claude Code reads them as keys, not as a paste.
    for (key, step) in [(&b"\x1b[C"[..], 32), (&b"\x7f"[..], 64)] {
        let mut left = n;
        while left > 0 {
            let k = left.min(step);
            if !send(t, &key.repeat(k)) {
                return Err("can't type into the kitty window");
            }
            left -= k;
            pause(10);
        }
        pause(40);
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            send(t, b"\x1b\r"); // a new line in the prompt, not Enter
            pause(15);
        }
        let chars: Vec<char> = line.chars().collect();
        for piece in chars.chunks(32) {
            if !send(t, piece.iter().collect::<String>().as_bytes()) {
                return Err("can't type into the kitty window");
            }
            pause(15);
        }
    }
    if enter {
        pause(250);
        send(t, b"\r");
        return Ok("sent");
    }
    pause(250);
    let now = screen(t).and_then(|r| extract_ansi(&r).0);
    match now {
        Some(p) if norm(&p) == norm(&text) => Ok("prompt updated"),
        _ => Ok("prompt updated, but it looks different: check it"),
    }
}

pub fn run(ctl: Arc<MirrorCtl>, tx: watch::Sender<String>) {
    let mut target: Option<Target> = None;
    let mut checked = Instant::now() - Duration::from_secs(10);
    loop {
        let full = ctl.full.load(Relaxed);
        // Scrollback is bigger to read and send, so poll it less often.
        std::thread::sleep(Duration::from_millis(if full { 250 } else { 100 }));
        if ctl.clients.load(Relaxed) == 0 {
            continue;
        }
        if target.is_none() || checked.elapsed() > Duration::from_secs(1) || ctl.refocus.swap(false, Relaxed) {
            checked = Instant::now();
            if let Some(t) = focused() {
                target = Some(t);
            }
        }
        let state = match &target {
            None => json!({"t": "mirror", "ok": false, "msg": "no kitty window found (is remote control on?)"}),
            Some(t) => {
                match read(t, if full { "all" } else { "screen" }) {
                    Some(text) => {
                        let (prompt, tail) = extract_ansi(&text);
                        json!({"t": "mirror", "ok": true, "title": t.title, "prompt": prompt, "tail": tail})
                    }
                    _ => {
                        target = None;
                        json!({"t": "mirror", "ok": false, "msg": "can't read kitty window"})
                    }
                }
            }
        };
        let s = state.to_string();
        tx.send_if_modified(|cur| {
            if *cur != s {
                *cur = s;
                true
            } else {
                false
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_prompt_in_box() {
        let screen = "hello\n╭──────────────────────╮\n│ > fix the bug        │\n╰──────────────────────╯\n";
        assert_eq!(extract(screen).0.as_deref(), Some("fix the bug"));
        let screen = "x\n────────────────────\n❯ add tests\n  please\n────────────────────\n  ? for shortcuts";
        assert_eq!(extract(screen).0.as_deref(), Some("add tests\nplease"));
    }
    #[test]
    fn placeholder_is_empty() {
        let raw = "x\n\x1b[2m────────────────────\x1b[m\n\x1b[m❯\u{a0}\x1b[22;2mTry \"fix typecheck errors\"\x1b[m\n────────────────────\n";
        assert_eq!(extract_ansi(raw).0.as_deref(), Some(""));
        let raw = "x\n────────────────────\n❯ \x1b[38;5;2mfix\x1b[m it\n────────────────────\n";
        assert_eq!(extract_ansi(raw).0.as_deref(), Some("fix it"));
    }
    /// Types into a real kitty window running Claude Code:
    /// BLURT_TEST_KITTY=@kitty-PID BLURT_TEST_WIN=1 cargo test -- --ignored
    #[test]
    #[ignore]
    fn replaces_in_real_kitty() {
        let t = Target {
            sock: std::env::var("BLURT_TEST_KITTY").unwrap(),
            win: std::env::var("BLURT_TEST_WIN").unwrap().parse().unwrap(),
            title: String::new(),
        };
        for want in ["fix the login bug", "first line\nsecond line, which is a bit longer than the chunk size we type in", ""] {
            assert_eq!(replace_in(&t, want, false), Ok("prompt updated"), "{want:?}");
        }
    }
    #[test]
    fn strips_escapes() {
        assert_eq!(strip_ansi("a\x1b[1;2mb\x1b]8;;http://x\x1b\\c\x1b]0;t\x07d"), "abcd");
    }
}
