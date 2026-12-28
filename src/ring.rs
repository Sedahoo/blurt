//! Lock-free single-producer / single-consumer ring of i16 samples.
//!
//! `w` and `r` are monotonic frame counters (never wrap in practice: 2^64 frames
//! at 48 kHz is millions of years), so `w - r` is always the fill level and `r`
//! doubles as "frames played so far", which the release logic uses.
//!
//! Producer: the network task (one active phone at a time).
//! Consumer: the PipeWire real-time callback.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU64, Ordering::*};

pub struct Ring {
    buf: Box<[UnsafeCell<i16>]>,
    mask: u64,
    w: AtomicU64,
    r: AtomicU64,
}

// Safety: only the producer writes slots in [w, w+n) before publishing `w`, and
// only the consumer reads slots in [r, w) before publishing `r`. The ranges never
// overlap because the producer refuses to write past `r + capacity`.
unsafe impl Sync for Ring {}

impl Ring {
    pub fn new(capacity_pow2: usize) -> Self {
        assert!(capacity_pow2.is_power_of_two());
        let buf = (0..capacity_pow2).map(|_| UnsafeCell::new(0)).collect();
        Ring { buf, mask: capacity_pow2 as u64 - 1, w: AtomicU64::new(0), r: AtomicU64::new(0) }
    }

    pub fn capacity(&self) -> u64 {
        self.mask + 1
    }

    /// Producer. Appends all of `s` or nothing, keeping the fill level <= `limit`
    /// frames (limit <= capacity). This is the hard upper bound on buffering delay.
    pub fn push(&self, s: &[i16], limit: u64) -> bool {
        let limit = limit.min(self.capacity());
        let w = self.w.load(Relaxed);
        let r = self.r.load(Acquire);
        if w - r + s.len() as u64 > limit {
            return false;
        }
        for (i, &x) in s.iter().enumerate() {
            unsafe { *self.buf[((w + i as u64) & self.mask) as usize].get() = x }
        }
        self.w.store(w + s.len() as u64, Release);
        true
    }

    pub fn written(&self) -> u64 {
        self.w.load(Acquire)
    }

    /// Frames consumed so far (played or deliberately dropped).
    pub fn read_pos(&self) -> u64 {
        self.r.load(Acquire)
    }

    /// Consumer: frames available.
    pub fn avail(&self) -> u64 {
        self.w.load(Acquire) - self.r.load(Relaxed)
    }

    /// Consumer: sample at absolute position `pos` (must be in [r, w)).
    #[inline]
    pub fn at(&self, pos: u64) -> i16 {
        unsafe { *self.buf[(pos & self.mask) as usize].get() }
    }

    /// Consumer: mark `n` frames consumed (n <= avail).
    pub fn advance(&self, n: u64) {
        let r = self.r.load(Relaxed);
        self.r.store(r + n, Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fill_never_exceeds_limit() {
        let r = Ring::new(1024);
        let chunk = [1i16; 100];
        let mut ok = 0;
        for _ in 0..50 {
            if r.push(&chunk, 500) {
                ok += 1;
            }
            assert!(r.avail() <= 500);
        }
        assert_eq!(ok, 5);
        r.advance(250);
        assert!(r.push(&chunk, 500));
        assert!(r.push(&chunk, 500));
        assert!(!r.push(&chunk, 500));
        assert_eq!(r.read_pos(), 250);
    }
}
