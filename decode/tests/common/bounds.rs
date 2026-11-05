// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! A loader's bounds: a block at its saver's timings with one quantity varied, the loader
//! (`common::rom`) run over it at every phase of its sampling loop. A bound is the last value,
//! walked a T-state at a time from the nominal, at which every phase loads the block; one past
//! it some phase does not.

#![allow(dead_code)]

use super::rom::{Loader, Loop};
use tapeti_decode::pulses::Pulse;

/// The pilot's half-waves: a data block's, enough for the loader's second of waiting and its
/// 256 pairs at the slowest speed asked.
pub const PILOT: usize = 3223;
/// The level before the pilot, so that the loader's first search sees it before the first edge.
const OPENING: f64 = 100.0;
/// The level behind the block: longer than any search, so the loader's return is the block's.
const TAIL: f64 = 1_000_000.0;

/// A saver's half-waves, in whole T-states.
#[derive(Clone, Copy, Debug)]
pub struct Nominal {
    pub pilot: f64,
    pub sync1: f64,
    pub sync2: f64,
    pub zero: f64,
    pub one: f64,
}

/// The ROM's saver.
pub const ROM: Nominal = Nominal { pilot: 2168.0, sync1: 667.0, sync2: 735.0, zero: 855.0, one: 1710.0 };

/// What a quantity varies, every other half-wave at its nominal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Quantity {
    /// Every half-wave, scaled by the value in thousandths and rounded.
    Speed,
    /// Every pilot half-wave.
    Pilot,
    /// How many half-waves the pilot holds.
    PilotCount,
    Sync1,
    Sync2,
    /// Every 0 bit's pair, split as evenly as it goes.
    ZeroPair,
    /// Every 1 bit's pair, split as evenly as it goes.
    OnePair,
    /// One half of every bit of value `one`, the first or the second, the other making up the
    /// nominal pair.
    ShortHalf {
        one: bool,
        first: bool,
    },
}

/// A block as a loader reads it: the bits on tape, and what the loader returns from them.
#[derive(Clone, Debug)]
pub struct Frame {
    /// The flag the loader is called with.
    pub flag: u8,
    /// How many bytes it is asked for behind the flag, checksum aside.
    pub len: usize,
    /// The bits, in the order they play.
    pub bits: Vec<bool>,
    /// The bytes the loader returns, flag and checksum included.
    pub bytes: Vec<u8>,
}

/// A deterministic payload: xorshift64*.
pub fn payload(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed;
    (0..len)
        .map(|_| {
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            (s.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
        })
        .collect()
}

fn bits_of(b: u8) -> impl Iterator<Item = bool> {
    (0..8).map(move |k| b >> (7 - k) & 1 == 1)
}

impl Frame {
    /// A ROM block: flag `0xFF`, 64 bytes, the checksum, every bit position carrying both values.
    pub fn rom() -> Frame {
        let mut bytes = vec![0xFF];
        bytes.extend(payload(1, 64));
        bytes.push(bytes.iter().fold(0, |x, &b| x ^ b));
        Frame { flag: 0xFF, len: 64, bits: bytes.iter().flat_map(|&b| bits_of(b)).collect(), bytes }
    }

    /// The same bytes, each with `extra` 0 bits behind it, as a loader that reads more pairs a
    /// byte than it keeps has them on tape.
    pub fn padded(self, extra: usize) -> Frame {
        let bits =
            self.bytes.iter().flat_map(|&b| bits_of(b).chain(std::iter::repeat_n(false, extra))).collect();
        Frame { bits, ..self }
    }

    /// The half-waves with `what` at `x`, behind the opening level and before the tail.
    pub fn build(&self, n: &Nominal, what: Quantity, x: f64) -> Vec<f64> {
        let even = |p: f64| ((p / 2.0).floor(), (p / 2.0).ceil());
        let halves = |bit: bool| {
            let h = if bit { n.one } else { n.zero };
            match what {
                Quantity::ZeroPair if !bit => even(x),
                Quantity::OnePair if bit => even(x),
                Quantity::ShortHalf { one, first } if bit == one => {
                    if first {
                        (x, 2.0 * h - x)
                    } else {
                        (2.0 * h - x, x)
                    }
                }
                _ => (h, h),
            }
        };
        let pilot = if what == Quantity::Pilot { x } else { n.pilot };
        let count = if what == Quantity::PilotCount { x as usize } else { PILOT };
        let mut v = vec![pilot; count];
        v.push(if what == Quantity::Sync1 { x } else { n.sync1 });
        v.push(if what == Quantity::Sync2 { x } else { n.sync2 });
        for &bit in &self.bits {
            let (a, b) = halves(bit);
            v.extend([a, b]);
        }
        if what == Quantity::Speed {
            for t in &mut v {
                *t = (*t * x / 1000.0).round();
            }
        }
        let mut all = vec![OPENING];
        all.extend(v);
        all.push(TAIL);
        all
    }
}

/// Pulses of `halves`, each at no place on any grid.
pub fn pulses(halves: &[f64]) -> Vec<Pulse> {
    halves.iter().map(|&t| Pulse { tstates: t, start: 0.0, quiet: false }).collect()
}

/// At how many phases of `lp`'s sampling loop the loader returns `frame`'s bytes from `halves`,
/// called with `B` at `entry` ([`Loader::entered`]), or as [`Loader::with`] takes it, which puts
/// every phase at a lag of its own against the block.
pub fn phases(lp: Loop, entry: Option<u8>, frame: &Frame, halves: &[f64]) -> usize {
    let p = pulses(halves);
    (0..lp.lock_read() as u32)
        .filter(|&phase| {
            let mut loader = match entry {
                Some(b) => Loader::entered(lp, &p, f64::from(phase), b),
                None => Loader::with(lp, &p, f64::from(phase)),
            };
            let got = loader.load(frame.flag, frame.len);
            got.loaded && got.bytes == frame.bytes
        })
        .count()
}

/// Whether every phase loads `frame` with `what` at `x`.
pub fn every(lp: Loop, frame: &Frame, n: &Nominal, what: Quantity, x: f64) -> bool {
    every_entered(lp, None, frame, n, what, x)
}

/// [`every`], the loader called with `B` at `entry`.
pub fn every_entered(
    lp: Loop,
    entry: Option<u8>,
    frame: &Frame,
    n: &Nominal,
    what: Quantity,
    x: f64,
) -> bool {
    phases(lp, entry, frame, &frame.build(n, what, x)) == lp.lock_read() as usize
}

/// The bound of `what` walked from `from` by `step` (1 or -1, in the quantity's units): the last
/// value at which every phase loads `frame`, contiguous from `from`.
pub fn bound(lp: Loop, frame: &Frame, n: &Nominal, what: Quantity, from: f64, step: f64) -> f64 {
    assert!(every(lp, frame, n, what, from), "{what:?} at {from}: the nominal block loads");
    let mut x = from;
    while x + step >= 1.0 && every(lp, frame, n, what, x + step) {
        x += step;
    }
    x
}

/// Each `(what, at, past)`: every phase loads the block with `what` at `at`, and some phase does
/// not one step further from the nominal. And the pilot the ROM's lock needs: 2,126 half-waves,
/// called with `B` at 0, for the second's wait and 256 pairs; two more where the caller's `B`
/// leaves the wait its longest ([`holds_locking`]).
pub fn holds(lp: Loop, frame: &Frame, n: &Nominal, bounds: &[(Quantity, f64, f64)]) {
    holds_locking(lp, frame, n, bounds, (2126.0, 2128.0));
}

/// [`holds`] for a loop whose lock needs `lock` pilot half-waves: called with `B` at 0, and
/// where the caller's `B` leaves its wait the longest.
pub fn holds_locking(
    lp: Loop,
    frame: &Frame,
    n: &Nominal,
    bounds: &[(Quantity, f64, f64)],
    lock: (f64, f64),
) {
    for &(what, at, past) in bounds {
        assert!(every(lp, frame, n, what, at), "{what:?} at {at}: every phase loads");
        assert!(!every(lp, frame, n, what, past), "{what:?} at {past}: some phase does not");
    }
    let count = |entry, x| every_entered(lp, entry, frame, n, Quantity::PilotCount, x);
    assert!(count(Some(0), lock.0) && !count(Some(0), lock.0 - 1.0), "the pilot's count, B at 0");
    assert!(count(None, lock.1) && !count(None, lock.1 - 1.0), "the pilot's count, the longest wait");
}

/// The short half of a bit, the other making up its pair, for both bits and both halves.
pub fn short_halves(read: f64) -> Vec<(Quantity, f64, f64)> {
    [(false, true), (false, false), (true, true), (true, false)]
        .map(|(one, first)| (Quantity::ShortHalf { one, first }, read, read - 1.0))
        .to_vec()
}
