//! blurt: hold your phone and talk to your terminal.
//!
//! Run it, open the printed https address on your phone, hold the button.
//! See README.md for how it works.

mod audio;
mod keyctl;
mod keys;
mod mirror;
mod ring;

use audio::{MAX_FILL, NODE_NAME, Shared, now_ns};
use futures_util::{SinkExt, StreamExt};
use keyctl::{Act, Config, Ctl, Ev};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{self, pki_types::pem::PemObject};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, frame::coding::CloseCode};

const MS: u64 = 1_000_000;

struct Opts {
    port: u16,
    dry_run: bool,
    stats: bool,
    tail_ms: u64,
    quantum: u32,
}

struct App {
    sh: Arc<Shared>,
    keys: Mutex<keys::Keys>,
    /// (owning session id, key state). Only the newest phone session drives keys.
    ctl: Mutex<(u64, Ctl)>,
    cfg: Config,
    active: watch::Sender<u64>,
    next_id: AtomicU64,
    mirror: Arc<mirror::MirrorCtl>,
    mirror_rx: watch::Receiver<String>,
    t0: u64,
    dry_run: bool,
}

impl App {
    fn log(&self, msg: impl AsRef<str>) {
        let t = (now_ns() - self.t0) as f64 / 1e9;
        println!("[{t:8.3}] {}", msg.as_ref());
    }

    fn apply(&self, act: Act) {
        match act {
            Act::Press => {
                self.sh.holding.store(true, Release);
                self.keys.lock().unwrap().space(true);
                self.log(if self.dry_run { format!("space down (dry run) mono_ns={}", now_ns()) } else { "space down".into() });
            }
            Act::Release => {
                self.sh.holding.store(false, Release);
                self.keys.lock().unwrap().space(false);
                self.log(if self.dry_run { format!("space up (dry run) mono_ns={}", now_ns()) } else { "space up".into() });
            }
            Act::Nothing => {}
        }
    }

    /// Feed an event to the key state machine if `id` owns it. Returns the action.
    fn event(&self, id: u64, ev: Ev) -> Act {
        let mut g = self.ctl.lock().unwrap();
        if g.0 != id {
            return Act::Nothing;
        }
        let (next, act) = g.1.step(&self.cfg, ev);
        g.1 = next;
        self.apply(act);
        act
    }
}

// ------------------------------------------------------------------ static files

fn asset(path: &str) -> Option<(&'static str, &'static [u8], bool)> {
    Some(match path {
        "/" | "/index.html" => ("text/html; charset=utf-8", include_bytes!("../index.html"), false),
        "/assets/logo.svg" => ("image/svg+xml", include_bytes!("../assets/logo.svg"), true),
        "/assets/logo-dark.svg" => ("image/svg+xml", include_bytes!("../assets/logo-dark.svg"), true),
        "/assets/icon.svg" => ("image/svg+xml", include_bytes!("../assets/icon.svg"), true),
        "/assets/icon-180.png" => ("image/png", include_bytes!("../assets/icon-180.png"), true),
        _ => return None,
    })
}

// ------------------------------------------------------------------ http

struct Request {
    path: String,
    host: String,
    ws_key: Option<String>,
}

async fn read_request<R: AsyncRead + Unpin>(rd: &mut BufReader<R>) -> Option<Request> {
    let mut line = String::new();
    if rd.read_line(&mut line).await.ok()? == 0 {
        return None;
    }
    let path = line.split_whitespace().nth(1)?.split('?').next()?.to_string();
    let (mut host, mut upgrade, mut key) = (String::new(), false, None);
    loop {
        line.clear();
        if rd.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            let v = v.trim();
            match k.trim().to_ascii_lowercase().as_str() {
                "host" => host = v.to_string(),
                "upgrade" => upgrade = v.eq_ignore_ascii_case("websocket"),
                "sec-websocket-key" => key = Some(v.to_string()),
                _ => {}
            }
        }
    }
    Some(Request { path, host, ws_key: if upgrade { key } else { None } })
}

fn ws_accept(key: &str) -> String {
    use base64::Engine;
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(key.as_bytes());
    h.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(h.finalize())
}

async fn handle_tcp(tcp: TcpStream, peer: SocketAddr, tls: TlsAcceptor, app: Arc<App>, port: u16) {
    let _ = tcp.set_nodelay(true);
    let mut first = [0u8; 1];
    let Ok(Ok(1)) = tokio::time::timeout(Duration::from_secs(10), tcp.peek(&mut first)).await else { return };
    if first[0] != 0x16 {
        // Plain http:// typed into the phone: send it to https.
        let mut rd = BufReader::new(tcp);
        if let Some(req) = read_request(&mut rd).await {
            let host = req.host.split(':').next().unwrap_or("").to_string();
            let resp = format!(
                "HTTP/1.1 301 Moved Permanently\r\nLocation: https://{host}:{port}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = rd.get_mut().write_all(resp.as_bytes()).await;
        }
        return;
    }
    let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(10), tls.accept(tcp)).await else { return };
    let mut rd = BufReader::new(stream);
    loop {
        let Ok(Some(req)) = tokio::time::timeout(Duration::from_secs(60), read_request(&mut rd)).await else { return };
        if let (Some(key), "/ws") = (&req.ws_key, req.path.as_str()) {
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                ws_accept(key)
            );
            if rd.get_mut().write_all(resp.as_bytes()).await.is_err() || !rd.buffer().is_empty() {
                return;
            }
            let ws = WebSocketStream::from_raw_socket(rd.into_inner(), Role::Server, None).await;
            session(ws, app, peer).await;
            return;
        }
        let resp = match asset(&req.path) {
            Some((ctype, body, immutable)) => {
                let cache = if immutable { "public, max-age=86400" } else { "no-cache" };
                let mut r = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                r.extend_from_slice(body);
                r
            }
            None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\nnot found".to_vec(),
        };
        if rd.get_mut().write_all(&resp).await.is_err() {
            return;
        }
    }
}

// ------------------------------------------------------------------ phone session

async fn session<S: AsyncRead + AsyncWrite + Unpin>(ws: WebSocketStream<S>, app: Arc<App>, peer: SocketAddr) {
    let id = app.next_id.fetch_add(1, SeqCst) + 1;
    {
        // A new connection takes over from any older one (often the same phone
        // whose previous socket died silently). Release whatever it held.
        let mut g = app.ctl.lock().unwrap();
        let (_, act) = g.1.step(&app.cfg, Ev::Disconnect);
        app.apply(act);
        *g = (id, Ctl::default());
    }
    app.active.send_replace(id);
    app.sh.flush.store(true, Release);
    app.mirror.clients.fetch_add(1, Relaxed);
    app.log(format!("phone connected ({})", peer.ip()));

    let mut active_rx = app.active.subscribe();
    let mut mirror_rx = app.mirror_rx.clone();
    mirror_rx.mark_changed();
    let (mut tx, mut rx) = ws.split();
    let mut segs: VecDeque<(u64, u64)> = VecDeque::new(); // (ring position, phone frame)
    let mut last_audio = now_ns();
    let mut enter_queued = false;
    let mut ping = tokio::time::interval(Duration::from_secs(1));
    let mut started = false;
    let (edit_tx, mut edit_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let reason: String = loop {
        let waiting = {
            let g = app.ctl.lock().unwrap();
            g.0 == id && g.1.waiting()
        };
        let tick = Duration::from_millis(if waiting { 1 } else { 50 });
        tokio::select! {
            m = rx.next() => match m {
                None => break "connection closed".into(),
                Some(Err(e)) => break format!("connection error: {e}"),
                Some(Ok(Message::Close(_))) => break "phone closed the page".into(),
                Some(Ok(Message::Binary(b))) => {
                    last_audio = now_ns();
                    if b.len() < 6 || *app.active.borrow() != id { continue }
                    let frame = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64;
                    let samples: Vec<i16> = b[4..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
                    let w = app.sh.ring.written();
                    if app.sh.ring.push(&samples, MAX_FILL) {
                        segs.push_back((w, frame));
                        if segs.len() > 512 { segs.pop_front(); }
                    }
                    if !started { started = true; app.log("mic streaming"); }
                }
                Some(Ok(Message::Text(t))) => {
                    let Ok(m) = serde_json::from_str::<serde_json::Value>(t.as_str()) else { continue };
                    match m["t"].as_str() {
                        Some("hello") => {
                            let rate = m["rate"].as_u64().unwrap_or(0);
                            if rate != audio::RATE as u64 {
                                app.log(format!("warning: phone sends {rate} Hz, expected {}", audio::RATE));
                            }
                        }
                        Some("down") => {
                            enter_queued = false;
                            app.sh.trim.store(true, Release);
                            app.mirror.refocus.store(true, Relaxed);
                            app.event(id, Ev::Down);
                        }
                        Some("up") => {
                            let f = m["f"].as_u64().unwrap_or(u64::MAX);
                            // Map the phone's capture frame to a ring position.
                            let target = segs.iter().rev().find(|(_, c)| *c <= f)
                                .map(|(w, c)| w + (f - c))
                                .unwrap_or_else(|| app.sh.ring.written());
                            app.event(id, Ev::Up { target, now: now_ns() });
                        }
                        Some("enter") => {
                            let held = { let g = app.ctl.lock().unwrap(); g.0 == id && g.1.held };
                            if held { enter_queued = true; } else { app.keys.lock().unwrap().enter(); app.log("enter"); }
                        }
                        Some("view") => {
                            app.mirror.full.store(m["screen"].as_bool() == Some(true), Relaxed);
                        }
                        Some("edit") => {
                            // Type the phone's edited text into Claude Code's prompt.
                            // Runs off this loop: typing it out takes a moment.
                            let text = m["text"].as_str().unwrap_or("").to_string();
                            let enter = m["enter"].as_bool() == Some(true);
                            if app.mirror.editing.swap(true, AcqRel) {
                                let _ = edit_tx.send(serde_json::json!({"t": "edited", "ok": false, "msg": "still typing the last edit"}).to_string());
                                continue;
                            }
                            let (app2, done) = (app.clone(), edit_tx.clone());
                            tokio::spawn(async move {
                                let r = tokio::task::spawn_blocking(move || mirror::replace_prompt(&text, enter)).await
                                    .unwrap_or(Err("edit failed"));
                                app2.mirror.editing.store(false, Release);
                                app2.mirror.refocus.store(true, Relaxed);
                                let (ok, msg) = match r { Ok(m) => (true, m), Err(m) => (false, m) };
                                app2.log(format!("edit: {msg}"));
                                let _ = done.send(serde_json::json!({"t": "edited", "ok": ok, "msg": msg}).to_string());
                            });
                        }
                        _ => {}
                    }
                }
                Some(Ok(_)) => {}
            },
            _ = ping.tick() => {
                if now_ns() - last_audio > 4_000 * MS { break "no audio from the phone for 4 s".into() }
                if tx.send(Message::text(r#"{"t":"p"}"#)).await.is_err() { break "send failed".into() }
            }
            Some(s) = edit_rx.recv() => {
                if tx.send(Message::text(s)).await.is_err() { break "send failed".into() }
            }
            Ok(()) = mirror_rx.changed() => {
                let s = mirror_rx.borrow_and_update().clone();
                if !s.is_empty() && tx.send(Message::text(s)).await.is_err() { break "send failed".into() }
            }
            Ok(()) = active_rx.changed() => {
                if *active_rx.borrow_and_update() != id {
                    let _ = tx.send(Message::Close(Some(CloseFrame { code: CloseCode::Library(4001), reason: "taken over".into() }))).await;
                    break "a newer connection took over".into();
                }
            }
            _ = tokio::time::sleep(tick) => {
                let now = now_ns();
                let ev = Ev::Tick {
                    now,
                    played: app.sh.ring.read_pos(),
                    recorder_alive: app.sh.recorder_alive(now),
                    audio_age: now - last_audio,
                };
                if app.event(id, ev) == Act::Release && enter_queued {
                    enter_queued = false;
                    app.keys.lock().unwrap().enter();
                    app.log("enter");
                }
            }
        }
    };

    app.event(id, Ev::Disconnect);
    if app.mirror.clients.fetch_sub(1, Relaxed) == 1 { app.mirror.full.store(false, Relaxed); }
    app.log(format!("phone disconnected: {reason}"));
}

// ------------------------------------------------------------------ setup

#[allow(deprecated)] // ring's provider: fine for a LAN self-signed cert
fn tls_config() -> Result<TlsAcceptor, Box<dyn std::error::Error>> {
    let dir = if PathBuf::from("certs/cert.pem").exists() {
        PathBuf::from("certs")
    } else {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
        base.join("blurt")
    };
    let (crt, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    if !crt.exists() {
        std::fs::create_dir_all(&dir)?;
        let ck = rcgen::generate_simple_self_signed(vec!["blurt".to_string()])?;
        std::fs::write(&crt, ck.cert.pem())?;
        std::fs::write(&key, ck.signing_key.serialize_pem())?;
    }
    let certs = rustls::pki_types::CertificateDer::pem_file_iter(&crt)?.collect::<Result<Vec<_>, _>>()?;
    let key = rustls::pki_types::PrivateKeyDer::from_pem_file(&key)?;
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth().with_single_cert(certs, key)?;
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

fn pactl(args: &[&str]) -> Option<String> {
    let out = Command::new("pactl").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn lan_ip() -> String {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok();
    s.and_then(|s| s.connect("10.255.255.255:1").ok().and(s.local_addr().ok()))
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".into())
}

fn wifi_power_save() -> Vec<String> {
    let Ok(out) = Command::new("iw").arg("dev").output() else { return vec![] };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Interface ").map(str::to_string))
        .filter(|ifc| {
            Command::new("iw").args(["dev", ifc, "get", "power_save"]).output()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains(": on"))
                .unwrap_or(false)
        })
        .collect()
}

fn parse_opts() -> Opts {
    let mut o = Opts {
        port: std::env::var("BLURT_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8443),
        dry_run: false,
        stats: false,
        tail_ms: 80,
        quantum: 256,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let val = |i: usize| args.get(i + 1).and_then(|v| v.parse::<u64>().ok());
        match args[i].as_str() {
            "--port" => { o.port = val(i).unwrap_or(8443) as u16; i += 1 }
            "--tail-ms" => { o.tail_ms = val(i).unwrap_or(80); i += 1 }
            "--quantum" => { o.quantum = val(i).unwrap_or(256) as u32; i += 1 }
            "--no-keys" => o.dry_run = true,
            "--stats" => o.stats = true,
            "-h" | "--help" => {
                println!("usage: blurt [--port N] [--tail-ms N] [--quantum FRAMES] [--no-keys] [--stats]");
                std::process::exit(0);
            }
            a => { eprintln!("unknown option {a} (try --help)"); std::process::exit(2) }
        }
        i += 1;
    }
    o
}

fn main() {
    let o = parse_opts();
    let t0 = now_ns();
    let sh = Arc::new(Shared::new());

    let prev_default = pactl(&["get-default-source"]).filter(|s| s != NODE_NAME);
    {
        let sh = sh.clone();
        let q = o.quantum;
        std::thread::Builder::new().name("pipewire".into()).spawn(move || {
            if let Err(e) = audio::run(sh, q) {
                eprintln!("blurt: can't create the virtual mic: {e}");
                std::process::exit(1);
            }
        }).unwrap();
    }
    // Wait for the node, then make it the default input.
    let mut ok = false;
    for _ in 0..100 {
        if pactl(&["list", "short", "sources"]).is_some_and(|s| s.contains(&format!("\t{NODE_NAME}\t"))) {
            ok = pactl(&["set-default-source", NODE_NAME]).is_some();
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    if !ok {
        eprintln!("blurt: warning: couldn't make Phone-Microphone the default input; pick it in your app");
    }

    let keys = keys::Keys::new(o.dry_run);
    let backend = keys.backend();
    let mctl = Arc::new(mirror::MirrorCtl { clients: Default::default(), refocus: Default::default(), editing: Default::default(), full: Default::default() });
    let (mtx, mrx) = watch::channel(String::new());
    {
        let mctl = mctl.clone();
        std::thread::Builder::new().name("mirror".into()).spawn(move || mirror::run(mctl, mtx)).unwrap();
    }
    let (active, _) = watch::channel(0u64);
    let app = Arc::new(App {
        sh: sh.clone(),
        keys: Mutex::new(keys),
        ctl: Mutex::new((0, Ctl::default())),
        cfg: Config { cap: 400 * MS, tail: o.tail_ms * MS, deadman: 1000 * MS },
        active,
        next_id: AtomicU64::new(0),
        mirror: mctl,
        mirror_rx: mrx,
        t0,
        dry_run: o.dry_run,
    });

    let tls = match tls_config() {
        Ok(t) => t,
        Err(e) => { eprintln!("blurt: certificate problem: {e}"); std::process::exit(1) }
    };

    println!("\n  Open on your phone:  https://{}:{}", lan_ip(), o.port);
    println!("  (accept the certificate warning once)   keys: {backend}");
    for ifc in wifi_power_save() {
        println!("  tip: Wi-Fi power saving is on for {ifc}; it adds latency spikes.");
        println!("       turn it off with:  sudo iw dev {ifc} set power_save off");
    }
    println!();

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async move {
        let listener = match TcpListener::bind(("0.0.0.0", o.port)).await {
            Ok(l) => l,
            Err(e) => { eprintln!("blurt: can't listen on port {}: {e}", o.port); restore(&prev_default); std::process::exit(1) }
        };
        if o.stats {
            let sh = sh.clone();
            let app = app.clone();
            tokio::spawn(async move {
                let mut iv = tokio::time::interval(Duration::from_secs(1));
                loop {
                    iv.tick().await;
                    let now = now_ns();
                    app.log(format!(
                        "buffer {:5.1} ms  underruns {}  dropped {:.0} ms  recording {}",
                        sh.level.load(Relaxed) as f64 / 48.0,
                        sh.underruns.load(Relaxed),
                        sh.dropped.load(Relaxed) as f64 / 48.0,
                        sh.recorder_alive(now)
                    ));
                }
            });
        }
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
        loop {
            tokio::select! {
                Ok((tcp, peer)) = listener.accept() => {
                    tokio::spawn(handle_tcp(tcp, peer, tls.clone(), app.clone(), o.port));
                }
                _ = tokio::signal::ctrl_c() => break,
                _ = term.recv() => break,
            }
        }
        // Shutdown: never leave Space held or the default mic pointing nowhere.
        {
            let mut g = app.ctl.lock().unwrap();
            let (n, act) = g.1.step(&app.cfg, Ev::Disconnect);
            g.1 = n;
            app.apply(act);
        }
        restore(&prev_default);
        println!("bye");
        std::process::exit(0);
    });
}

fn restore(prev: &Option<String>) {
    if let Some(p) = prev {
        pactl(&["set-default-source", p]);
    }
}
