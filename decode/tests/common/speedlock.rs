// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! SpeedLock's loops run over a list of half-waves, read by read, at each of the 54 phases their
//! sampling loop can have against the signal: the clicking train's pair, its marker and data
//! loops, the mid-sync, and the composite lead-in and its tones. Each is an edge-pair counter: `B`
//! from a start value across two edge calls, one read every 54 T, then a compare.
//!
//! The phase is the lag of the read that saw the edge in front of the loop, 0 to 53 T: every
//! decision is a count of reads, so that lag is the only freedom a pulse list leaves. The T-states of
//! the work around each edge call are counted from the code for the clicking train's pair ([`CLICK`])
//! and its marker and data loops ([`DATA`]), and for the others read off one of each loop's bounds,
//! its other bounds then reproduced as the check.

#![allow(dead_code)]

/// One read of the EAR bit: the ROM's `LD-SAMPLE` without its BREAK test (`RET NC`, 5 T), so
/// every bound of every SpeedLock loop is a band 54 T wide.
pub const READ: f64 = 54.0;

/// An edge-pair call's delays: from the read that saw an edge to the first read for the next.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pair {
    /// To the first read for the pair's first edge.
    pub first: f64,
    /// To the first read for its second edge.
    pub second: f64,
    /// `B` at the pair's start.
    pub from: u8,
}

/// The clicking train's pair behind a burst: `B` from `60h`, two edge calls behind `16h` delays,
/// counted from the code read off releases' memory.
///
/// The edge routine is back in the loop 84 T after the read that saw an edge ([`DATA`]); a call
/// with the `16h` delay is 384 T to its first read: `CALL`, 17 T, the delay, 347 T, then `AND A`,
/// `INC B`, `RET Z` and `LD A,7Fh`, 20 T. To the first edge's first read, behind the burst's last
/// pair: `JR NC`, `LD A,CDh`, `CP B`, `JR NC`, `INC H`, `JR NZ`, `LD B,60h`, `LD A,16h`, 50 T.
/// To the second's: `JR NC`, `LD A,16h`, 14 T. A one-count train's loop and a table's run the
/// same instructions here.
pub const CLICK: Pair = Pair { first: 518.0, second: 482.0, from: 0x60 };
/// A pair whose `B` ends at this or lower is a click's sync; above it, the train's end.
pub const CLICK_CP: u8 = 0xAB;

/// A burst's half-wave: `B` from [`BURST_FROM`], one edge call behind a `16h` delay, counted
/// from the code read off releases' memory. To its first read, behind the half in front: the
/// edge routine's 84 T, `JR NC`, `LD A,CDh`, `CP B`, `JR NC`, `INC H`, `JR NZ` taken, `LD B,C4h`
/// and `LD A,16h`, 55 T, and the call's 384 ([`CLICK`]).
pub const BURST_FIRST: f64 = 523.0;
/// `B` at a burst half's start.
pub const BURST_FROM: u8 = 0xC4;
/// A half whose `B` ends at this or lower is too short: the loop looks for a click's sync again.
pub const BURST_CP: u8 = 0xCD;

/// The mid-sync's pair: `B` from `B3h`, two edge calls behind `0Ch` and `0Eh` delays. Their sum is
/// read off the bound of a 0 (to 2,763 T), the first off the shortest 0 pair read (410 T).
pub const MID_SYNC: Pair = Pair { first: 356.0, second: 355.0, from: 0xB3 };
/// A mid-sync pair whose `B` ends above this is a 1.
pub const MID_SYNC_CP: u8 = 0xDB;

/// The clicking loaders' data loop, a bit of a block's bytes: `B` from `C4h`, two edge calls
/// behind `0Ch` and `0Eh` delays, counted from the code read off releases' memory.
///
/// The edge routine is back in the loop 84 T after the read that saw an edge (the read's own
/// `IN`, `RRA`, `XOR C`, `AND 20h`, the `JR Z` that falls through, the border's `OUT`, `SCF`,
/// `RET`). To the second edge's first read: `RET NC`, `LD A,B`, `EX AF,AF'`, `LD A,0Eh`, `CALL`,
/// 37 T, and the `0Eh` delay with the work in front of the read, 239 T. To the next bit's: the
/// compare, `RL L`, `LD B,C4h`, `JP NC`, `LD A,0Ch`, `CALL`, 72 T, and the `0Ch` delay's 207 T.
/// Releases that decrypt as they store write `NOP; NOP` in place of `LD A,B; EX AF,AF'`, the same
/// 8 T, so their loop is this one but at a byte's first bit ([`DATA_BYTE`], [`DATA_FIRST_BYTE`]).
pub const DATA: Pair = Pair { first: 363.0, second: 360.0, from: 0xC4 };
/// A data pair whose `B` ends above this is a 1.
pub const DATA_CP: u8 = 0xD7;

/// The data loop's `first` at a byte's first bit, in the two forms of the store: behind the store
/// and the `06h` delay, and behind the decrypting store (`LD A,k; XOR L; ADD A,k'`) and `05h`.
pub const DATA_BYTE: [f64; 2] = [364.0, 366.0];
/// Its `first` at the first byte's first bit, behind the marker's compare, in the same two forms:
/// `LD H,A` and the `08h` delay, or `LD IY,nn` and `07h`.
pub const DATA_FIRST_BYTE: [f64; 2] = [364.0, 358.0];

/// The marker loop's pair: [`DATA`]'s delays and work, `B` from `B0h`.
pub const MARKER_BIT: Pair = Pair { from: 0xB0, ..DATA };
/// A marker pair whose `B` ends above this is a 1.
pub const MARKER_CP: u8 = 0xC3;
/// Its `first` at the marker's first bit, behind the end pair's compare: where the train's loop
/// falls through to it (`JR NC`), and where it jumps (`JR C`).
pub const MARKER_FIRST: [f64; 2] = [365.0, 370.0];

/// One of the composite train's tones: `LD B,(HL)`, the edge pair, `LD A,(HL); CP B`, a pair
/// whose `B` ends at `cp` or lower too short.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub pair: Pair,
    pub cp: u8,
}

/// The tones' `first` behind the first tone, read off the shortest last tone read (606 T).
const TONE: f64 = 552.0;
/// The first tone's `first`, behind the lead-in's one edge more: read off its shortest pair (583 T).
const TONE_FIRST: f64 = 529.0;

// `second` is the ROM's `LD-EDGE-2` falling into `LD-EDGE-1` at 54 T a read: 468 less 5.
const fn tone(first: f64, from: u8, cp: u8) -> Tone {
    Tone { pair: Pair { first, second: 463.0, from }, cp }
}

/// The table the SpeedLock 4 to 7 loaders read seven tones from: 2,450 Hz, 1,225 Hz, three of
/// 815 Hz, 1,225 Hz and 2,450 Hz.
pub const TONES: [Tone; 7] = [
    tone(TONE_FIRST, 0xE9, 0xEA),
    tone(TONE, 0xD2, 0xE2),
    tone(TONE, 0xB6, 0xE0),
    tone(TONE, 0xB6, 0xE0),
    tone(TONE, 0xB6, 0xE0),
    tone(TONE, 0xD2, 0xE2),
    tone(TONE, 0xEC, 0xED),
];

/// The early SpeedLock 4 loader's five, `LD E,05h`: the same entries but two of the 815 Hz tones.
pub const SHORT_TONES: [Tone; 5] = [TONES[0], TONES[1], TONES[2], TONES[5], TONES[6]];

/// The composite lead-in's pair: `LD B,9Ch`, the tones' edge pair, a pair whose `B` ends at
/// [`LEADER_CP`] or lower restarting the count. No bound gives its `first`; it is taken as the
/// tones'.
pub const LEADER: Pair = Pair { first: TONE, second: 463.0, from: 0x9C };
pub const LEADER_CP: u8 = 0xC2;
/// `LD E,20h`: the pairs the lead-in counts before its one edge more.
pub const LEADER_PAIRS: usize = 32;

/// The signal at some point of a loop.
pub struct Edges {
    /// Where each half-wave ends, in T-states; edge 0 is the one in front of the loop.
    edges: Vec<f64>,
    /// The read that saw the last edge, or where the last call ran out.
    now: f64,
    /// How many edges lie at or before `now`.
    seen: usize,
}

impl Edges {
    /// `halves` with edge 0, the end of the first, seen by a read `phase` T-states after it.
    pub fn at(halves: &[f64], phase: f64) -> Self {
        let mut t = 0.0;
        let edges: Vec<f64> = halves
            .iter()
            .map(|h| {
                t += h;
                t
            })
            .collect();
        let now = edges[0] + phase;
        Edges { edges, now, seen: 1 }
    }

    /// `halves` with edge 0 still to come, `lag` T-states after the read `now`: for a loop whose
    /// first edge is the first it counts, behind a read of the level at no edge.
    pub fn before(halves: &[f64], lag: f64) -> Self {
        let mut e = Self::at(halves, 0.0);
        e.now = e.edges[0] - lag;
        e.seen = 0;
        e
    }

    /// The edge the last call saw, by its index.
    pub fn last(&self) -> usize {
        self.seen - 1
    }

    /// Whether an edge is left past `now`.
    pub fn left(&self) -> bool {
        self.more()
    }

    fn passed(&self, t: f64) -> usize {
        self.seen + self.edges[self.seen..].partition_point(|&e| e <= t)
    }

    /// One edge call, its first read `first` T-states after `now`, each read counted in `b`
    /// (`INC B; RET Z` before it): whether an edge was seen before `b` ran out. Two edges between
    /// reads leave the level as it was and are no edge.
    pub fn edge(&mut self, first: f64, b: &mut u8) -> bool {
        let mut t = self.now + first;
        loop {
            if *b == 255 {
                *b = 0;
                self.now = t;
                return false;
            }
            *b += 1;
            let seen = self.passed(t);
            if (seen - self.seen) % 2 == 1 {
                self.seen = seen;
                self.now = t;
                return true;
            }
            let reads = self.edges.get(seen).map_or(f64::INFINITY, |&e| ((e - t) / READ).ceil());
            let left = f64::from(255 - *b);
            if reads > left {
                *b = 0;
                self.now = t + READ * (left + 1.0);
                return false;
            }
            *b += (reads - 1.0) as u8;
            t += READ * reads;
        }
    }

    /// A pair of edges by `p`: `B` at the end, or `None` where it ran out.
    pub fn pair(&mut self, p: Pair) -> Option<u8> {
        let mut b = p.from;
        (self.edge(p.first, &mut b) && self.edge(p.second, &mut b)).then_some(b)
    }

    /// Whether the signal has an edge left past `now`.
    fn more(&self) -> bool {
        self.edges.last().is_some_and(|&e| e > self.now)
    }
}

/// What the clicking train's pair behind a burst is to the loader.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Behind {
    /// A click's sync: the next burst follows.
    Click,
    /// The train's end: the marker follows.
    End,
    /// The counter ran out: the load fails.
    Fails,
}

/// What the burst loop makes of the next half-wave, from the read that saw the edge in front:
/// whether it counts it as pilot, or `None` where the counter ran out.
pub fn burst_half(e: &mut Edges) -> Option<bool> {
    let mut b = BURST_FROM;
    e.edge(BURST_FIRST, &mut b).then_some(b > BURST_CP)
}

/// The pair behind a burst, from the read that saw the burst's last edge.
pub fn behind_burst(e: &mut Edges) -> Behind {
    match e.pair(CLICK) {
        None => Behind::Fails,
        Some(b) if b <= CLICK_CP => Behind::Click,
        Some(_) => Behind::End,
    }
}

/// A bit by `pair` and `cp`: a 1 where the count ends above `cp`, or `None` where it ran out.
pub fn bit(e: &mut Edges, pair: Pair, cp: u8) -> Option<bool> {
    e.pair(pair).map(|b| b > cp)
}

/// The mid-sync's 21 bits, or `None` where a pair ran the counter out.
pub fn mid_sync(e: &mut Edges) -> Option<Vec<bool>> {
    (0..21).map(|_| e.pair(MID_SYNC).map(|b| b > MID_SYNC_CP)).collect()
}

/// The composite lead-in and `tones` behind it, from the read that saw edge 0: the index of the
/// edge the last tone ended on, or `None` where the signal ran out first.
///
/// The lead-in counts [`LEADER_PAIRS`] pairs, a pair too short or one that runs the counter out
/// starting the count again, then waits for one edge more; a tone outside its pair's bounds sends
/// it back to the lead-in. The one edge more is counted from `B` at 0 behind the lead-in's own
/// delay: it decides only whether a half-wave that long is waited for.
pub fn train(e: &mut Edges, tones: &[Tone]) -> Option<usize> {
    'lead_in: loop {
        let mut n = 0;
        while n < LEADER_PAIRS {
            if !e.more() {
                return None;
            }
            match e.pair(LEADER) {
                Some(b) if b > LEADER_CP => n += 1,
                _ => n = 0,
            }
        }
        let mut b = 0;
        if !e.edge(LEADER.first, &mut b) {
            continue;
        }
        for t in tones {
            if !e.pair(t.pair).is_some_and(|b| b > t.cp) {
                continue 'lead_in;
            }
        }
        return Some(e.last());
    }
}

/// The marker shifted into `L` from `seed` (`RL L` a bit, until the seed's bit carries out), and
/// how many bits that took.
pub fn marker(bits: &[bool], seed: u8) -> (u8, usize) {
    let mut l = seed;
    for (k, &bit) in bits.iter().enumerate() {
        let carry = l & 0x80 != 0;
        l = l << 1 | u8::from(bit);
        if carry {
            return (l, k + 1);
        }
    }
    (l, bits.len())
}
