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

fn is_rule(l: &str) -> bool {
    let t = l.trim();
    let n = t.chars().count();
    n > 10 && t.chars().filter(|c| "─━—-╭╮╰╯".contains(*c)).count() * 10 >= n * 9
}

/// Text between the last two horizontal rules (Claude Code's input box), and
/// the last 30 non-empty lines of the screen.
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
    let nonempty: Vec<&str> = lines.iter().copied().filter(|l| !l.trim().is_empty()).collect();
    let tail = nonempty[nonempty.len().saturating_sub(30)..].join("\n");
    (prompt, tail)
}

pub fn run(ctl: Arc<MirrorCtl>, tx: watch::Sender<String>) {
    let mut target: Option<Target> = None;
    let mut checked = Instant::now() - Duration::from_secs(10);
    loop {
        std::thread::sleep(Duration::from_millis(100));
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
                let p = json!({"match": format!("id:{}", t.win), "extent": "screen", "ansi": false});
                match kitty(&t.sock, "get-text", Some(p)) {
                    Some(Value::String(text)) => {
                        let (prompt, tail) = extract(&text);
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
}
