// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! ZetaLoad's routine run over a list of half-waves, read by read, at each of the 54 phases its
//! sampling loop can have against the signal: the leader of 32 pairs, the sync loop, the
//! five-bit flag, the bytes at their own speed and, behind Block 2's, each table entry's
//! seven-bit flag and stretch and the check byte. Every loop is an edge-pair counter with one
//! read every 54 T, and every delay is counted from the routine's code read off a release's
//! memory; `decode/src/loaders/zeta.rs` carries the same figures, and `tests/zeta.rs` holds the two
//! together and pins each bound.

#![allow(dead_code)]

#[allow(unused_imports)]
pub use super::speedlock::{Edges, Pair, READ};

/// `LD-START`'s read of the level to the first pair's first read, at no edge.
pub const START_FIRST: f64 = 448.0;
/// The leader's pair: `LD B,9Ch`, two edge calls behind `16h` delays, counted from the code.
pub const LEADER: Pair = Pair { first: 540.0, second: 463.0, from: 0x9C };
/// The first read behind a pair that failed, `JR NC` taken into `LD H,20h`.
pub const LEADER_AGAIN: f64 = 536.0;
/// `LD A,C2h; CP B`: a pair whose count ends here or lower is too short.
pub const LEADER_CP: u8 = 0xC2;
/// `LD H,20h`: the pairs counted before the sync loop.
pub const LEADER_PAIRS: usize = 32;
/// The sync loop's first read straight out of the leader, behind a pulse it took for pilot, and
/// for the second sync pulse; `B` from `C9h`, pilot at `D4h` or above.
pub const SYNC_FROM_LEADER: f64 = 518.0;
pub const SYNC_BEHIND_PILOT: f64 = 512.0;
pub const SYNC_SECOND: f64 = 500.0;
pub const SYNC_FROM: u8 = 0xC9;
pub const SYNC_PILOT: u8 = 0xD4;
/// A block flag's bit, `LD B,B0h`, and its first bit's first read from the second sync pulse's.
pub const FLAG: Pair = Pair { first: 516.0, second: 488.0, from: 0xB0 };
pub const FLAG_FIRST: f64 = 523.0;
/// `LD A,CBh; CP B`: a flag bit above this is a 1, in both flag loops.
pub const FLAG_CP: u8 = 0xCB;
/// `LD L,10h`, and the `L` compared behind five bits: `LD A,58h; CP L`.
pub const FLAG_SEED: u8 = 0x10;
pub const FLAG_L: u8 = 0x58;
/// Behind a flag that compared wrong: the key reset, the border, `LD-START`'s read and the first
/// pair's.
pub const FLAG_AGAIN: f64 = 204.0 + START_FIRST;
/// A stretch flag's bit, and its first with `LD B,B2h` and a 15-turn delay behind the store and
/// the page written to `7FFDh`.
pub const STRETCH_FLAG: Pair = Pair { first: 516.0, second: 484.0, from: 0xB0 };
pub const STRETCH_FLAG_FIRST: Pair = Pair { first: 621.0, second: 484.0, from: 0xB2 };
/// `LD L,40h`, and the `L` compared behind seven bits: `LD A,5Ah; CP L`.
pub const STRETCH_FLAG_SEED: u8 = 0x40;
pub const STRETCH_FLAG_L: u8 = 0x5A;
/// A data bit inside a byte, `LD B,D0h`, its second edge through the loading-screen effect's last
/// state ([`DATA_SECONDS`]); and a byte's first bit from `D2h` behind a store, behind the block
/// flag's compare, behind a stretch flag's compare and the table's work, and the check byte's.
pub const DATA: Pair = Pair { first: 372.0, second: 334.0, from: 0xD0 };
pub const DATA_BYTE: Pair = Pair { first: 485.0, from: 0xD2, ..DATA };
pub const DATA_FIRST_BYTE: Pair = Pair { first: 416.0, from: 0xD2, ..DATA };
pub const DATA_STRETCH_FIRST: Pair = Pair { first: 362.0, from: 0xD2, ..DATA };
pub const DATA_TAIL_FIRST: Pair = Pair { first: 494.0, from: 0xD2, ..DATA };
/// `LD A,E3h; CP B`: a data bit above this is a 1.
pub const DATA_CP: u8 = 0xE3;
/// The second edge's first read in each state of the loading-screen effect; the last is the
/// state every bit of Block 1 and of Block 2's own bytes runs.
pub const DATA_SECONDS: [f64; 5] = [324.0, 329.0, 332.0, 333.0, 334.0];

/// What one call of the routine read.
#[derive(Clone, Debug, PartialEq)]
pub struct Load {
    /// The `DE + 1` bytes as they play: Block 1's last its check byte, Block 2's last stored.
    pub data: Vec<u8>,
    /// Each stretch's bytes, in the table's order.
    pub stretches: Vec<Vec<u8>>,
    /// The check byte behind the table's end.
    pub tail: Option<u8>,
    /// Whether the routine returned loaded: everything read, and `H` 0 at the end.
    pub loaded: bool,
}

/// One call over `halves`, the pilot's first edge the end of `halves[0]` and still to come,
/// `phase` T-states after `LD-START`'s read; `de` the `DE` the call passes; `walk` the stretch
/// lengths (each `DE + 1`) the table names where it is Block 2's call, `None` for Block 1's.
///
/// A pair that runs the counter out in the flag loop returns with `H` still 0, which the
/// routine's caller takes as loaded; it counts as a failure here, as a timeout anywhere else
/// does.
pub fn load(halves: &[f64], phase: f64, de: usize, walk: Option<&[usize]>) -> Load {
    let mut e = Edges::before(halves, phase);
    let (mut data, mut stretches) = (Vec::new(), Vec::new());
    let failed = |data, stretches| Load { data, stretches, tail: None, loaded: false };
    let mut first = START_FIRST;
    'lock: loop {
        let mut n = 0;
        while n < LEADER_PAIRS {
            if !e.left() {
                return failed(data, stretches);
            }
            match e.pair(Pair { first, ..LEADER }) {
                Some(b) if b > LEADER_CP => {
                    n += 1;
                    first = LEADER.first;
                }
                _ => {
                    n = 0;
                    first = LEADER_AGAIN;
                }
            }
        }
        let mut f = SYNC_FROM_LEADER;
        loop {
            let mut b = SYNC_FROM;
            if !e.edge(f, &mut b) {
                first = LEADER_AGAIN;
                continue 'lock;
            }
            if b < SYNC_PILOT {
                if !e.edge(SYNC_SECOND, &mut b) {
                    first = LEADER_AGAIN;
                    continue 'lock;
                }
                break;
            }
            f = SYNC_BEHIND_PILOT;
        }
        match flag(&mut e, FLAG_SEED, Pair { first: FLAG_FIRST, ..FLAG }, FLAG) {
            Some(l) if l == FLAG_L => break,
            Some(_) => first = FLAG_AGAIN,
            None => return failed(data, stretches),
        }
    }
    let mut h = 0u8;
    for k in 0..=de {
        let Some(b) = byte(&mut e, if k == 0 { DATA_FIRST_BYTE } else { DATA_BYTE }) else {
            return failed(data, stretches);
        };
        h ^= b;
        data.push(b);
    }
    let Some(lens) = walk else {
        return Load { data, stretches, tail: None, loaded: h == 0 };
    };
    for &len in lens {
        if flag(&mut e, STRETCH_FLAG_SEED, STRETCH_FLAG_FIRST, STRETCH_FLAG) != Some(STRETCH_FLAG_L) {
            return failed(data, stretches);
        }
        let mut s = Vec::with_capacity(len);
        for k in 0..len {
            let Some(b) = byte(&mut e, if k == 0 { DATA_STRETCH_FIRST } else { DATA_BYTE }) else {
                return failed(data, stretches);
            };
            h ^= b;
            s.push(b);
        }
        stretches.push(s);
    }
    let Some(t) = byte(&mut e, DATA_TAIL_FIRST) else {
        return failed(data, stretches);
    };
    h ^= t;
    Load { data, stretches, tail: Some(t), loaded: h == 0 }
}

/// A flag shifted into `L` from `seed` with `RR L` a bit, until the seed's bit drops out: `L`,
/// or `None` where a pair ran the counter out. The first bit's pair is `first`, the rest `rest`.
fn flag(e: &mut Edges, seed: u8, first: Pair, rest: Pair) -> Option<u8> {
    let mut l = seed;
    let mut p = first;
    loop {
        let b = e.pair(p)?;
        let out = l & 1;
        l = l >> 1 | u8::from(b > FLAG_CP) << 7;
        if out == 1 {
            return Some(l);
        }
        p = rest;
    }
}

/// A byte, its first bit by `first` and the rest by [`DATA`], shifted into `L` from `01h` with
/// `RL L`; `None` where a pair ran the counter out.
fn byte(e: &mut Edges, first: Pair) -> Option<u8> {
    let mut v = 0u8;
    for j in 0..8 {
        let b = e.pair(if j == 0 { first } else { DATA })?;
        v = v << 1 | u8::from(b > DATA_CP);
    }
    Some(v)
}

/// The value a flag loop leaves in `L` from the flag's `bits` as written, first bit at the top
/// of `value`.
pub fn as_l(value: u8, bits: u8, seed: u8) -> u8 {
    let mut l = seed;
    for k in 0..bits {
        let bit = value >> (7 - k) & 1;
        l = l >> 1 | bit << 7;
    }
    l
}
