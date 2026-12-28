//! The virtual microphone: a PipeWire node of class Audio/Source named
//! `blurt_mic`. PipeWire's real-time thread pulls exactly the frames the graph
//! needs each cycle from the jitter buffer (`Ring`). The laptop's audio clock is
//! the master, so the phone/laptop clock drift is absorbed here too.
//!
//! Playout control (the "jitter buffer"):
//! * Delay is hard-capped by `Ring::push`'s limit (MAX_FILL).
//! * Over each 1 s window we track the minimum slack: frames left in the buffer
//!   after a cycle was served. That minimum is delay that, in hindsight, was never
//!   needed to avoid running dry. Anything above SAFETY is shed. The delay
//!   therefore converges to the network jitter actually seen plus SAFETY, the
//!   least delay that would have played every sample on time.
//! * How it is shed: when Space isn't held nobody is listening, so at once.
//!   While dictating, pauses between words are cut first (silent runs cost no
//!   speech), and otherwise single samples are skipped at most 2% of the time,
//!   a speed-up speech recognition doesn't notice. Speech is never cut.
//! * When recording (re)starts after a pause, stale audio is discarded, so the
//!   first frame Claude Code hears is the newest one.
//! * When the node is created the process exits if it can't be, rather than
//!   running without a mic; the node vanishes with the process, so a crash never
//!   leaves a dead default mic behind.

use crate::ring::Ring;
use pipewire as pw;
use pw::{properties::properties, spa};
use spa::pod::Pod;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};

pub const RATE: u32 = 48_000;
pub const NODE_NAME: &str = "blurt_mic";
/// Hard cap on buffered audio: 250 ms.
pub const MAX_FILL: u64 = RATE as u64 / 4;
/// Spare frames kept beyond what the last second of jitter needed: 3 ms.
const SAFETY: i64 = 144;
/// Samples below this (about -35 dBFS) count as silence.
const QUIET: u16 = 600;
/// Silence is cut in runs of 1 ms.
const QUIET_RUN: u64 = 48;
/// A gap this long between cycles means recording restarted: 60 ms.
const RESTART_NS: u64 = 60_000_000;

pub struct Shared {
    pub ring: Ring,
    /// Monotonic ns of the last PipeWire cycle (0 = never ran).
    pub last_cycle: AtomicU64,
    /// Ask the consumer to drop everything buffered (new phone session).
    pub flush: AtomicBool,
    /// Ask the consumer to trim the buffer down to the minimum now (Space pressed).
    pub trim: AtomicBool,
    /// Space is held: someone is dictating, so never cut speech.
    pub holding: AtomicBool,
    pub underruns: AtomicU64,
    pub dropped: AtomicU64,
    /// Fill level in frames seen at the last cycle.
    pub level: AtomicU64,
}

impl Shared {
    pub fn new() -> Self {
        Shared {
            ring: Ring::new(1 << 16),
            last_cycle: AtomicU64::new(0),
            flush: AtomicBool::new(false),
            trim: AtomicBool::new(false),
            holding: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            level: AtomicU64::new(0),
        }
    }

    /// Is something recording from the virtual mic right now?
    pub fn recorder_alive(&self, now: u64) -> bool {
        let last = self.last_cycle.load(Acquire);
        last != 0 && now.saturating_sub(last) < 100_000_000
    }
}

pub fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// Per-callback state owned by the real-time thread.
struct Playout {
    sh: Arc<Shared>,
    win_min: i64,
    win_frames: u64,
    budget: u64,
    had_data: bool,
}

impl Playout {
    /// Fill `out` (mono s16) from the ring. Returns frames written (= out.len()).
    fn fill(&mut self, out: &mut [i16]) {
        let sh_arc = self.sh.clone();
        let sh = &*sh_arc;
        let ring = &sh.ring;
        let n = out.len() as u64;
        let now = now_ns();
        let last = sh.last_cycle.swap(now, AcqRel);
        let restarted = last == 0 || now.saturating_sub(last) > RESTART_NS;

        if restarted || sh.flush.swap(false, AcqRel) {
            let a = ring.avail();
            ring.advance(a);
            sh.dropped.fetch_add(a, Relaxed);
            self.reset_window();
        } else if sh.trim.swap(false, AcqRel) {
            let keep = n + SAFETY as u64;
            let a = ring.avail();
            if a > keep {
                ring.advance(a - keep);
                sh.dropped.fetch_add(a - keep, Relaxed);
            }
            self.reset_window();
        }

        let a = ring.avail();
        sh.level.store(a, Relaxed);

        // Windowed minimum slack -> excess delay to shed.
        self.win_min = self.win_min.min(a as i64 - n as i64);
        self.win_frames += n;
        if self.win_frames >= RATE as u64 {
            let excess = self.win_min - SAFETY;
            if excess > 0 {
                if sh.holding.load(Acquire) {
                    self.budget = excess as u64; // shed gently, below
                } else {
                    // Nobody is dictating: drop the excess at once.
                    ring.advance(excess as u64);
                    sh.dropped.fetch_add(excess as u64, Relaxed);
                    self.budget = 0;
                }
            }
            self.reset_window();
        }

        // While dictating, shed excess delay first by cutting pauses: runs of
        // 1 ms where every sample is below QUIET carry no speech.
        while self.budget >= QUIET_RUN && ring.avail() >= n + QUIET_RUN + SAFETY as u64 {
            let r = ring.read_pos();
            if (0..QUIET_RUN).any(|k| ring.at(r + k).unsigned_abs() >= QUIET) {
                break;
            }
            ring.advance(QUIET_RUN);
            sh.dropped.fetch_add(QUIET_RUN, Relaxed);
            self.budget -= QUIET_RUN;
        }

        let a = ring.avail();
        let mut d = self.budget.min(n / 50);
        if a < n + d {
            d = 0;
        }
        let take = a.min(n + d);
        let r = ring.read_pos();
        if d == 0 {
            for (i, o) in out.iter_mut().enumerate() {
                *o = if (i as u64) < take { ring.at(r + i as u64) } else { 0 };
            }
        } else {
            // Output n frames from n + d input frames: skip d evenly spread samples.
            for (i, o) in out.iter_mut().enumerate() {
                let src = i as u64 * (n + d) / n;
                *o = ring.at(r + src);
            }
            self.budget -= d;
            sh.dropped.fetch_add(d, Relaxed);
        }
        // Count running dry mid-stream, not cycles where no phone is sending at all.
        if take < n && (take > 0 || self.had_data) {
            sh.underruns.fetch_add(1, Relaxed);
        }
        self.had_data = take == n;
        ring.advance(take);
    }

    fn reset_window(&mut self) {
        self.win_min = i64::MAX;
        self.win_frames = 0;
    }
}

/// Runs the PipeWire main loop forever on the calling thread.
pub fn run(sh: Arc<Shared>, quantum: u32) -> Result<(), pw::Error> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let latency = format!("{quantum}/{RATE}");

    let stream = pw::stream::StreamBox::new(
        &core,
        "blurt",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CLASS => "Audio/Source",
            *pw::keys::MEDIA_ROLE => "Communication",
            *pw::keys::NODE_NAME => NODE_NAME,
            *pw::keys::NODE_DESCRIPTION => "Phone-Microphone",
            *pw::keys::NODE_LATENCY => latency.as_str(),
            *pw::keys::AUDIO_CHANNELS => "1",
        },
    )?;

    let playout = Playout { sh, win_min: i64::MAX, win_frames: 0, budget: 0, had_data: false };
    let _listener = stream
        .add_local_listener_with_user_data(playout)
        .process(|stream, po| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let requested = buffer.requested() as usize;
            let data = &mut buffer.datas_mut()[0];
            let frames = if let Some(bytes) = data.data() {
                let max = bytes.len() / 2;
                let n = if requested > 0 { requested.min(max) } else { max.min(1024) };
                let (pre, samples, _) = unsafe { bytes[..n * 2].align_to_mut::<i16>() };
                if pre.is_empty() && samples.len() == n {
                    po.fill(samples);
                } else {
                    let mut tmp = vec![0i16; n];
                    po.fill(&mut tmp);
                    for (i, s) in tmp.iter().enumerate() {
                        bytes[i * 2..i * 2 + 2].copy_from_slice(&s.to_le_bytes());
                    }
                }
                n
            } else {
                0
            };
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = 2;
            *chunk.size_mut() = (frames * 2) as _;
        })
        .register()?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::S16LE);
    info.set_rate(RATE);
    info.set_channels(1);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    let values: Vec<u8> = pw::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pw::spa::pod::Value::Object(pw::spa::pod::Object {
            type_: spa::sys::SPA_TYPE_OBJECT_Format,
            id: spa::sys::SPA_PARAM_EnumFormat,
            properties: info.into(),
        }),
    )
    .unwrap()
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&values).unwrap()];

    // No AUTOCONNECT: this is a source for apps to record from, not something
    // to be played on the speakers.
    stream.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    mainloop.run();
    Ok(())
}
