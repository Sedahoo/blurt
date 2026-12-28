//! When to press and release Space. A pure state machine, no I/O, so it can be
//! unit-tested here and is mirrored one-to-one by the Lean model in
//! `proofs/Blurt/KeyCtl.lean`, where its safety properties are proved.
//!
//! The problem it solves: the phone's audio reaches the virtual mic a few
//! milliseconds after it was spoken. Releasing Space the instant the thumb lifts
//! would make Claude Code stop listening before the last word has arrived. So the
//! phone sends the capture frame at which the thumb lifted, and Space is released
//! only once that frame has been played into the mic, plus a short tail.
//!
//! Safety nets, all proved in Lean:
//! * a disconnect releases immediately;
//! * a release never waits longer than CAP + TAIL after the thumb lifted;
//! * if the phone stops sending audio while Space is held, Space is released.

/// Times are nanoseconds on a monotonic clock; positions are frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// Longest wait for the audio to catch up before releasing anyway.
    pub cap: u64,
    /// Extra hold after the last frame has been played (recorder buffering).
    pub tail: u64,
    /// Release a held key if no audio arrived for this long.
    pub deadman: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pending {
    pub target: u64,
    pub deadline: u64,
    /// Set once the target frame was played (or waiting became pointless).
    pub tail_until: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Ctl {
    pub held: bool,
    pub pending: Option<Pending>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ev {
    Down,
    Up { target: u64, now: u64 },
    Tick { now: u64, played: u64, recorder_alive: bool, audio_age: u64 },
    Disconnect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Press,
    Release,
    Nothing,
}

const RELEASED: Ctl = Ctl { held: false, pending: None };

impl Ctl {
    pub fn step(self, c: &Config, ev: Ev) -> (Ctl, Act) {
        match ev {
            Ev::Down => {
                if self.held {
                    // Re-pressed while a release was pending: keep holding.
                    (Ctl { held: true, pending: None }, Act::Nothing)
                } else {
                    (Ctl { held: true, pending: None }, Act::Press)
                }
            }
            Ev::Up { target, now } => {
                if self.held && self.pending.is_none() {
                    let p = Pending { target, deadline: now + c.cap, tail_until: None };
                    (Ctl { held: true, pending: Some(p) }, Act::Nothing)
                } else {
                    (self, Act::Nothing)
                }
            }
            Ev::Disconnect => {
                if self.held { (RELEASED, Act::Release) } else { (RELEASED, Act::Nothing) }
            }
            Ev::Tick { now, played, recorder_alive, audio_age } => {
                if !self.held {
                    return (self, Act::Nothing);
                }
                match self.pending {
                    None => {
                        if audio_age > c.deadman {
                            (RELEASED, Act::Release)
                        } else {
                            (self, Act::Nothing)
                        }
                    }
                    Some(p) => {
                        // Hard bound: never later than deadline + tail.
                        if now >= p.deadline + c.tail || !recorder_alive {
                            return (RELEASED, Act::Release);
                        }
                        let tail_until = match p.tail_until {
                            Some(t) => Some(t),
                            None if played >= p.target || now >= p.deadline => Some(now + c.tail),
                            None => None,
                        };
                        match tail_until {
                            Some(t) if now >= t => (RELEASED, Act::Release),
                            _ => (Ctl { held: true, pending: Some(Pending { tail_until, ..p }) }, Act::Nothing),
                        }
                    }
                }
            }
        }
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const C: Config = Config { cap: 400, tail: 80, deadman: 1000 };

    fn tick(now: u64, played: u64) -> Ev {
        Ev::Tick { now, played, recorder_alive: true, audio_age: 0 }
    }

    #[test]
    fn waits_for_audio_then_tail() {
        let (s, a) = Ctl::default().step(&C, Ev::Down);
        assert_eq!(a, Act::Press);
        let (s, _) = s.step(&C, Ev::Up { target: 1000, now: 100 });
        let (s, a) = s.step(&C, tick(110, 900)); // audio not yet played
        assert_eq!((s.held, a), (true, Act::Nothing));
        let (s, a) = s.step(&C, tick(120, 1000)); // played: tail starts at 120
        assert_eq!((s.held, a), (true, Act::Nothing));
        let (s, a) = s.step(&C, tick(199, 1100));
        assert_eq!((s.held, a), (true, Act::Nothing));
        let (s, a) = s.step(&C, tick(200, 1200));
        assert_eq!((s.held, a), (false, Act::Release));
    }

    #[test]
    fn hard_cap_when_audio_never_arrives() {
        let (s, _) = Ctl::default().step(&C, Ev::Down);
        let (s, _) = s.step(&C, Ev::Up { target: 10_000, now: 0 });
        let (s, a) = s.step(&C, tick(479, 0));
        assert_eq!(a, Act::Nothing);
        let (_, a) = s.step(&C, tick(480, 0));
        assert_eq!(a, Act::Release);
    }

    #[test]
    fn deadman_and_disconnect() {
        let (s, _) = Ctl::default().step(&C, Ev::Down);
        let (_, a) = s.step(&C, Ev::Tick { now: 5, played: 0, recorder_alive: true, audio_age: 1001 });
        assert_eq!(a, Act::Release);
        let (s, a) = s.step(&C, Ev::Disconnect);
        assert_eq!((s, a), (Ctl::default(), Act::Release));
    }

    #[test]
    fn repress_cancels_pending_release() {
        let (s, _) = Ctl::default().step(&C, Ev::Down);
        let (s, _) = s.step(&C, Ev::Up { target: 50, now: 0 });
        let (s, a) = s.step(&C, Ev::Down);
        assert_eq!((s.held, s.pending, a), (true, None, Act::Nothing));
    }
}
