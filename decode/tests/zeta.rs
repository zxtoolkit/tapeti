// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! ZetaLoad's routine run at every phase (`common::zeta`): each bound of its loops reproduced
//! from the counts, the constants and schemes `loaders::zeta` holds checked against them, and
//! the game's own loader behind the part (`common::rom`, [`Loop::ZETA_BODY`]). Then the
//! signature.

mod common;

use common::bounds::{holds_locking, payload, short_halves, Frame, Nominal, Quantity};
use common::rom::{Loader, Loop};
use common::zeta::{self as oracle, as_l, load, Pair};
use tapeti_decode::framing::Scheme;
use tapeti_decode::loaders::speedlock::Count;
use tapeti_decode::loaders::zeta::{
    DATA, DATA_BYTE, DATA_CP, DATA_FIRST_BYTE, DATA_SECONDS, DATA_STRETCH_FIRST, DATA_TAIL_FIRST, FLAG,
    FLAG_BITS, FLAG_CP, FLAG_FIRST, FLAG_VALUE, KEY, KEY_STEP, LEADER, LEADER_CP, LEADER_PAIRS, READ,
    STRETCH_FLAG, STRETCH_FLAG_BITS, STRETCH_FLAG_FIRST, STRETCH_FLAG_VALUE, SYNC_BEHIND_PILOT, SYNC_FROM,
    SYNC_FROM_LEADER, SYNC_PILOT, SYNC_SECOND, ZETA, ZETA_DATA,
};
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature, ZETA_BODY};

/// The level before the pilot and the one behind the block: longer than any count.
const OPENING: f64 = 8000.0;
/// How long before the pilot's first edge `LD-START`'s read comes in the bounds' sweeps: 20
/// reads before the first pair's first read would see it.
const LAG: f64 = oracle::START_FIRST + 20.0 * READ;
const TAIL: f64 = 1_000_000.0;
/// The saver's half-waves as the files in circulation carry them.
const PILOT: f64 = 2168.0;
const SYNC: f64 = 714.0;
const FLAG_HALVES: [f64; 2] = [856.0, 1712.0];
const DATA_HALVES: [f64; 2] = [564.5, 1129.0];

/// A pair of `pair` T-states split as evenly as it goes.
fn split(pair: f64) -> [f64; 2] {
    [(pair / 2.0).floor(), (pair / 2.0).ceil()]
}

/// The bytes as they play, each stored as `(byte XOR key) XOR FFh`, the key stepping on.
fn encrypt(plain: &[u8], key: &mut u8) -> Vec<u8> {
    plain
        .iter()
        .map(|&p| {
            let t = (p ^ 0xFF) ^ *key;
            *key = key.wrapping_add(KEY_STEP);
            t
        })
        .collect()
}

fn xor(bytes: impl IntoIterator<Item = u8>) -> u8 {
    bytes.into_iter().fold(0, |x, b| x ^ b)
}

/// Where a bit of a call lies, for varying one position's pairs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pos {
    FlagFirst,
    FlagLater,
    /// The first data byte's first bit.
    FirstByte,
    /// A later byte's first bit, behind the store.
    ByteFirst,
    Mid,
    StretchFlagFirst,
    StretchFlagLater,
    /// A stretch's first bit.
    StretchFirst,
    /// The check byte's first bit.
    TailFirst,
}

impl Pos {
    fn flag(self) -> bool {
        matches!(self, Pos::FlagFirst | Pos::FlagLater)
    }

    fn stretch_flag(self) -> bool {
        matches!(self, Pos::StretchFlagFirst | Pos::StretchFlagLater)
    }
}

/// What a shape varies, each at `x`: a pilot half (one of them at `PilotAt`), how many pilot
/// halves, a sync pulse, the pairs of flag, stretch flag or data bits of one value, or every
/// half-wave, by `x` thousandths.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Vary {
    None,
    Pilot,
    PilotAt(usize),
    PilotCount,
    Sync1,
    Sync2,
    Flag(bool),
    StretchFlag(bool),
    Data(bool),
    Speed,
}

/// A call's block as it plays: Block 1's form, or Block 2's with its stretches and check byte.
struct Shape {
    de: usize,
    /// The `DE + 1` bytes as they play.
    data: Vec<u8>,
    stretches: Vec<Vec<u8>>,
    tail: Option<u8>,
    pilot_halves: usize,
    flag: [bool; 5],
    stretch_flag: [bool; 7],
}

fn bits_of(value: u8, n: u8) -> impl Iterator<Item = bool> {
    (0..n).map(move |k| value >> (7 - k) & 1 == 1)
}

impl Shape {
    /// Block 1's form: `de` bytes stored and the check byte, the first byte's first bit as it
    /// plays `first_bit`.
    fn block_1(de: usize, first_bit: bool) -> Shape {
        let mut key = KEY;
        let mut data = encrypt(&payload(7, de), &mut key);
        data[0] = data[0] & 0x7F | u8::from(first_bit) << 7;
        data.push(xor(data.iter().copied()));
        Shape::new(de, data, Vec::new(), None)
    }

    /// Block 2's form: `de + 1` bytes stored, a stretch of each of `lens` bytes, the check byte;
    /// each first byte's first bit as it plays `first_bit`, the check byte's too.
    fn block_2(de: usize, lens: &[usize], first_bit: bool) -> Shape {
        let mut key = KEY;
        let mut data = encrypt(&payload(7, de + 1), &mut key);
        data[0] = data[0] & 0x7F | u8::from(first_bit) << 7;
        let mut stretches: Vec<Vec<u8>> = lens
            .iter()
            .map(|&len| {
                let mut s = encrypt(&payload(11 + len as u64, len), &mut key);
                s[0] = s[0] & 0x7F | u8::from(first_bit) << 7;
                s
            })
            .collect();
        let mut tail = xor(data.iter().chain(stretches.iter().flatten()).copied());
        if (tail >> 7 == 1) != first_bit {
            *stretches.last_mut().unwrap().last_mut().unwrap() ^= 0x80;
            tail ^= 0x80;
        }
        Shape::new(de, data, stretches, Some(tail))
    }

    fn new(de: usize, data: Vec<u8>, stretches: Vec<Vec<u8>>, tail: Option<u8>) -> Shape {
        let mut flag = [false; 5];
        for (k, b) in bits_of(FLAG_VALUE, FLAG_BITS).enumerate() {
            flag[k] = b;
        }
        let mut stretch_flag = [false; 7];
        for (k, b) in bits_of(STRETCH_FLAG_VALUE, STRETCH_FLAG_BITS).enumerate() {
            stretch_flag[k] = b;
        }
        Shape { de, data, stretches, tail, pilot_halves: 100, flag, stretch_flag }
    }

    fn lens(&self) -> Option<Vec<usize>> {
        self.tail.map(|_| self.stretches.iter().map(Vec::len).collect())
    }

    /// Every bit as it plays, with its position.
    fn bits(&self) -> Vec<(bool, Pos)> {
        let mut out = Vec::new();
        for (i, &b) in self.flag.iter().enumerate() {
            out.push((b, if i == 0 { Pos::FlagFirst } else { Pos::FlagLater }));
        }
        let bytes = |out: &mut Vec<(bool, Pos)>, bytes: &[u8], first: Pos| {
            for (k, &byte) in bytes.iter().enumerate() {
                for (j, b) in bits_of(byte, 8).enumerate() {
                    let pos = match (k, j) {
                        (_, 1..) => Pos::Mid,
                        (0, 0) => first,
                        _ => Pos::ByteFirst,
                    };
                    out.push((b, pos));
                }
            }
        };
        bytes(&mut out, &self.data, Pos::FirstByte);
        if let Some(tail) = self.tail {
            for s in &self.stretches {
                for (i, &b) in self.stretch_flag.iter().enumerate() {
                    out.push((b, if i == 0 { Pos::StretchFlagFirst } else { Pos::StretchFlagLater }));
                }
                bytes(&mut out, s, Pos::StretchFirst);
            }
            bytes(&mut out, &[tail], Pos::TailFirst);
        }
        out
    }

    /// The half-waves, with `vary` at `x` wherever `at` says of a bit's position and index.
    fn halves(&self, vary: Vary, x: f64, at: &dyn Fn(Pos, usize) -> bool) -> Vec<f64> {
        let pilot = if vary == Vary::Pilot { x } else { PILOT };
        let count = if vary == Vary::PilotCount { x as usize } else { self.pilot_halves };
        let mut v = vec![pilot; count];
        if let Vary::PilotAt(k) = vary {
            v[k] = x;
        }
        v.push(if vary == Vary::Sync1 { x } else { SYNC });
        v.push(if vary == Vary::Sync2 { x } else { SYNC });
        for (i, (one, pos)) in self.bits().into_iter().enumerate() {
            let flagged = pos.flag() || pos.stretch_flag();
            let h = if flagged { FLAG_HALVES[usize::from(one)] } else { DATA_HALVES[usize::from(one)] };
            let varied = match vary {
                Vary::Flag(b) => pos.flag() && one == b,
                Vary::StretchFlag(b) => pos.stretch_flag() && one == b,
                Vary::Data(b) => !flagged && one == b,
                _ => false,
            };
            let pair = if varied && at(pos, i) { split(x) } else { split(2.0 * h) };
            v.extend(pair);
        }
        if vary == Vary::Speed {
            for t in &mut v {
                *t = (*t * x / 1000.0).round();
            }
        }
        std::iter::once(OPENING).chain(v).chain(std::iter::once(TAIL)).collect()
    }

    /// Whether the routine loads this block from `halves`, `LD-START`'s read `lag` T-states
    /// before the pilot's first edge: everything as it plays.
    fn loads(&self, halves: &[f64], lag: f64) -> bool {
        let got = load(halves, lag, self.de, self.lens().as_deref());
        got.loaded && got.data == self.data && got.stretches == self.stretches && got.tail == self.tail
    }

    /// Whether every phase loads it with `vary` at `x`, at the positions `at` says: `LD-START`'s
    /// read 20 reads before the first pair's would see the pilot's first edge, so that the first
    /// pair counts, and each of the 54 lags of that read against the signal.
    fn every(&self, vary: Vary, x: f64, at: &dyn Fn(Pos, usize) -> bool) -> bool {
        let h = self.halves(vary, x, at);
        (0..54).all(|p| self.loads(&h, LAG + f64::from(p)))
    }

    /// The last value from `from`, a T-state (or a half, or a thousandth) at a time by `step`,
    /// at which every phase loads, contiguous from `from`.
    fn bound(&self, vary: Vary, from: f64, step: f64, at: &dyn Fn(Pos, usize) -> bool) -> f64 {
        assert!(self.every(vary, from, at), "{vary:?} at {from}: the nominal loads");
        let mut x = from;
        while x + step >= 1.0 && self.every(vary, x + step, at) {
            x += step;
        }
        x
    }
}

fn any(_: Pos, _: usize) -> bool {
    true
}

fn at(pos: Pos) -> impl Fn(Pos, usize) -> bool {
    move |p, _| p == pos
}

#[test]
fn the_lock_takes_63_to_66_pilot_halves_by_where_the_routine_started() {
    let s = Shape::block_1(0x0F, false);
    // 32 pairs, the last ending on the sync pair's first edge; the reads spent waiting count in the first
    // pair: 63 where `LD-START`'s read comes early enough, 65 where the edge was past (pair too short, 32
    // counted again from the third half), 64 where the count ran out waiting for the second edge, 66 where
    // the pair behind that restart is short too.
    let at = |count: f64, lag: f64| s.loads(&s.halves(Vary::PilotCount, count, &any), lag);
    let lags = || (0..6000).map(f64::from);
    assert!(lags().all(|lag| at(66.0, lag)));
    for count in [65.0, 64.0, 63.0] {
        assert!(!lags().all(|lag| at(count, lag)) && lags().any(|lag| at(count, lag)), "{count}");
    }
    assert!(!lags().any(|lag| at(62.0, lag)));
    let counts = |lag: f64| (at(63.0, lag), at(64.0, lag), at(65.0, lag));
    assert_eq!(counts(oracle::START_FIRST + 20.0 * READ), (true, true, true));
    assert_eq!(counts(oracle::START_FIRST), (false, false, true));
}

#[test]
fn a_pilot_half_is_read_from_1501_to_3120_t() {
    let s = Shape::block_1(0x1F, false);
    assert_eq!(s.bound(Vary::Pilot, PILOT, 1.0, &any), 3120.0);
    assert_eq!(s.bound(Vary::Pilot, PILOT, -1.0, &any), 1501.0);
    // A pair counts from 3,001 T at every phase, never at 2,947 or less, and to 6,241 before the
    // counter runs out; `leader_pair` takes the low end of that 2,947 to 3,001 T range.
    assert_eq!([LEADER.to(LEADER_CP) + READ, LEADER.most()], [3001.0, 6241.0]);
    assert!(!ZETA.leader_pair(2947.0, false) && ZETA.leader_pair(2948.0, false));
    assert!(ZETA.leader_pair(6241.0, false) && !ZETA.leader_pair(6242.0, false));
    assert_eq!(ZETA.leader_pair(4336.0, true), ZETA.leader_pair(4336.0, false));
    assert_eq!(LEADER_PAIRS, 32);
}

#[test]
fn the_first_sync_pulse_is_ten_reads_and_pilot_runs_to_54() {
    let s = Shape::block_1(0x1F, false);
    assert_eq!(s.bound(Vary::Sync1, SYNC, 1.0, &any), 998.0);
    assert!(!ZETA.pilot_pulse(998.0) && ZETA.pilot_pulse(999.0));
    // A pilot half read by the sync loop, behind pulses it read itself, is pilot to 54 reads; the
    // leader's own window is the stricter on every other half.
    assert_eq!(s.bound(Vary::PilotAt(80), PILOT, 1.0, &any), 3374.0);
    assert_eq!(ZETA.pilot_pulse_most(), 3374.0);
    // The second sync pulse has what the first left of the counter; `framing`'s share by the
    // reads the first took, 3,092 T behind a 714 T pulse, lies under the loop's own 3,106.
    assert_eq!(s.bound(Vary::Sync2, SYNC, 1.0, &any), 3106.0);
    let reads = ((SYNC - ZETA.sync_c) / ZETA.read).ceil();
    assert_eq!(ZETA.after(ZETA.sync2_c, ZETA.sync2_share - reads), 3092.0);
}

#[test]
fn a_flag_bit_is_a_0_to_2354_t_and_a_1_from_2415_t() {
    let s = Shape::block_1(0x1F, false);
    let (zero, one) = (2.0 * FLAG_HALVES[0], 2.0 * FLAG_HALVES[1]);
    // The flag's 0 bits lie behind its first; a 1 at the first bit has 7 T more of work in front.
    assert_eq!(
        [s.bound(Vary::Flag(false), zero, 1.0, &any), s.bound(Vary::Flag(false), zero, -1.0, &any)],
        [2354.0, 570.0]
    );
    assert_eq!(
        [s.bound(Vary::Flag(true), one, -1.0, &any), s.bound(Vary::Flag(true), one, 1.0, &any)],
        [2415.0, 5162.0]
    );
    let later = at(Pos::FlagLater);
    assert_eq!(
        [s.bound(Vary::Flag(true), one, -1.0, &later), s.bound(Vary::Flag(true), one, 1.0, &later)],
        [2408.0, 5162.0]
    );
    let first = at(Pos::FlagFirst);
    assert_eq!(
        [s.bound(Vary::Flag(true), one, -1.0, &first), s.bound(Vary::Flag(true), one, 1.0, &first)],
        [2415.0, 5169.0]
    );
    // The constants say the same, a band of a read between a 0 and a 1 at each position.
    assert_eq!(
        [FLAG.to(FLAG_CP), FLAG.to(FLAG_CP) + READ, FLAG.most(), FLAG.least()],
        [2354.0, 2408.0, 5162.0, 570.0]
    );
    let first = Count { first: FLAG_FIRST, ..FLAG };
    assert_eq!([first.to(FLAG_CP), first.to(FLAG_CP) + READ, first.most()], [2361.0, 2415.0, 5169.0]);
    // The scheme: the threshold inside both positions' bands, and the loop's run-out by position.
    const { assert!(ZETA.one_above > 2361.0 && ZETA.one_above <= 2408.0) };
    assert_eq!([ZETA.bit_timeout(0), ZETA.bit_timeout(1), ZETA.bit_timeout(8)], [5169.0, 5162.0, 5162.0]);
}

#[test]
fn a_data_bit_is_a_0_to_1560_t_and_a_1_from_1683_t_over_its_positions() {
    let s = Shape::block_1(0x1F, false);
    let so = Shape::block_1(0x1F, true);
    let (zero, one) = (2.0 * DATA_HALVES[0], 2.0 * DATA_HALVES[1]);
    // Over every position: the first data byte's bound for a 0, a byte's first bit's for a 1.
    assert_eq!(s.bound(Vary::Data(false), zero, 1.0, &any), 1560.0);
    assert_eq!(so.bound(Vary::Data(true), one, -1.0, &any), 1683.0);
    // Inside a byte.
    let mid = at(Pos::Mid);
    assert_eq!(
        [s.bound(Vary::Data(false), zero, 1.0, &mid), s.bound(Vary::Data(true), one, -1.0, &mid)],
        [1624.0, 1678.0]
    );
    assert_eq!(s.bound(Vary::Data(true), one, 1.0, &mid), 3136.0);
    // A run of short 0 pairs inside a byte drifts the read grid 47 T a pair later, the loop's two
    // delays being 706 T, until two edges fall between reads: seven in a row read to 660 T; one
    // alone to 426.
    assert_eq!(s.bound(Vary::Data(false), zero, -1.0, &mid), 660.0);
    let lone = s.bits().iter().position(|&(one, pos)| !one && pos == Pos::Mid).unwrap();
    assert_eq!(s.bound(Vary::Data(false), zero, -1.0, &|_, i| i == lone), 426.0);
    // A byte's first bit behind the store, counted from D2h.
    let byte = at(Pos::ByteFirst);
    assert_eq!(
        [s.bound(Vary::Data(false), zero, 1.0, &byte), s.bound(Vary::Data(false), zero, -1.0, &byte)],
        [1629.0, 539.0]
    );
    assert_eq!(
        [s.bound(Vary::Data(true), one, -1.0, &byte), s.bound(Vary::Data(true), one, 1.0, &byte)],
        [1683.0, 3141.0]
    );
    // The first data byte's first bit, behind the flag's compare: 69 T under a byte's first bit's.
    let first = at(Pos::FirstByte);
    assert_eq!(
        [s.bound(Vary::Data(false), zero, 1.0, &first), s.bound(Vary::Data(false), zero, -1.0, &first)],
        [1560.0, 470.0]
    );
    assert_eq!(
        [so.bound(Vary::Data(true), one, -1.0, &first), so.bound(Vary::Data(true), one, 1.0, &first)],
        [1614.0, 3072.0]
    );
    // The constants say the same at each position.
    assert_eq!(
        [DATA.to(DATA_CP), DATA.to(DATA_CP) + READ, DATA.most(), DATA.least()],
        [1624.0, 1678.0, 3136.0, 426.0]
    );
    assert_eq!([DATA_BYTE.to(DATA_CP), DATA_BYTE.most(), DATA_BYTE.least()], [1629.0, 3141.0, 539.0]);
    assert_eq!(
        [DATA_FIRST_BYTE.to(DATA_CP), DATA_FIRST_BYTE.most(), DATA_FIRST_BYTE.least()],
        [1560.0, 3072.0, 470.0]
    );
    // The scheme: the figures by position, the run-out by position, and the threshold inside the
    // mid-byte band under every state of the loading-screen effect, which no position's band
    // beside a byte's first bit's shares.
    assert_eq!(
        (ZETA_DATA.bit_c, ZETA_DATA.bit_c_byte, ZETA_DATA.bit_c_flag),
        (DATA.c(), DATA_BYTE.c() - 2.0 * READ, DATA_FIRST_BYTE.c() - 2.0 * READ)
    );
    assert_eq!(ZETA_DATA.bit_c_first_byte, ZETA_DATA.bit_c_byte);
    assert_eq!(
        [
            ZETA_DATA.bit_timeout(1),
            ZETA_DATA.bit_timeout(8),
            ZETA_DATA.bit_timeout(16),
            ZETA_DATA.bit_timeout(0)
        ],
        [3136.0, 3141.0, 3141.0, 3072.0]
    );
    for second in DATA_SECONDS {
        let mid = Count { second, ..DATA }.to(DATA_CP);
        let byte = Count { second, ..DATA_BYTE }.to(DATA_CP);
        assert!(ZETA_DATA.one_above > mid && ZETA_DATA.one_above <= mid + READ, "{second}");
        assert!(ZETA_DATA.one_above > byte && ZETA_DATA.one_above <= byte + READ, "{second}");
    }
    assert!(ZETA_DATA.one_above > DATA_FIRST_BYTE.to(DATA_CP) + READ);
    assert_eq!(DATA_SECONDS[4], DATA.second);
}

#[test]
fn a_stretch_and_the_check_byte_read_at_their_own_first_bits() {
    let s = Shape::block_2(0x0F, &[9, 6], false);
    let so = Shape::block_2(0x0F, &[9, 6], true);
    let (zero, one) = (2.0 * DATA_HALVES[0], 2.0 * DATA_HALVES[1]);
    assert!(s.every(Vary::None, 0.0, &any) && so.every(Vary::None, 0.0, &any));
    let stretch = at(Pos::StretchFirst);
    assert_eq!(
        [s.bound(Vary::Data(false), zero, 1.0, &stretch), s.bound(Vary::Data(false), zero, -1.0, &stretch)],
        [1506.0, 416.0]
    );
    assert_eq!(
        [so.bound(Vary::Data(true), one, -1.0, &stretch), so.bound(Vary::Data(true), one, 1.0, &stretch)],
        [1560.0, 3018.0]
    );
    let tail = at(Pos::TailFirst);
    assert_eq!(
        [s.bound(Vary::Data(false), zero, 1.0, &tail), s.bound(Vary::Data(false), zero, -1.0, &tail)],
        [1638.0, 548.0]
    );
    assert_eq!(
        [so.bound(Vary::Data(true), one, -1.0, &tail), so.bound(Vary::Data(true), one, 1.0, &tail)],
        [1692.0, 3150.0]
    );
    assert_eq!(
        [DATA_STRETCH_FIRST.to(DATA_CP), DATA_STRETCH_FIRST.most(), DATA_STRETCH_FIRST.least()],
        [1506.0, 3018.0, 416.0]
    );
    assert_eq!(
        [DATA_TAIL_FIRST.to(DATA_CP), DATA_TAIL_FIRST.most(), DATA_TAIL_FIRST.least()],
        [1638.0, 3150.0, 548.0]
    );
    // The stretch flag: its first bit from B2h behind the store and the page, the rest the block
    // flag's loop 4 T shorter to its second edge.
    let (fzero, fone) = (2.0 * FLAG_HALVES[0], 2.0 * FLAG_HALVES[1]);
    let first = at(Pos::StretchFlagFirst);
    assert_eq!(
        [
            s.bound(Vary::StretchFlag(true), fone, -1.0, &first),
            s.bound(Vary::StretchFlag(true), fone, 1.0, &first)
        ],
        [2401.0, 5155.0]
    );
    let later = at(Pos::StretchFlagLater);
    assert_eq!(
        [
            s.bound(Vary::StretchFlag(false), fzero, 1.0, &later),
            s.bound(Vary::StretchFlag(false), fzero, -1.0, &later)
        ],
        [2350.0, 570.0]
    );
    assert_eq!(
        [
            s.bound(Vary::StretchFlag(true), fone, -1.0, &later),
            s.bound(Vary::StretchFlag(true), fone, 1.0, &later)
        ],
        [2404.0, 5158.0]
    );
    assert_eq!([STRETCH_FLAG_FIRST.to(FLAG_CP) + READ, STRETCH_FLAG_FIRST.most()], [2401.0, 5155.0]);
    assert_eq!(
        [STRETCH_FLAG.to(FLAG_CP), STRETCH_FLAG.most(), STRETCH_FLAG.least()],
        [2350.0, 5158.0, 570.0]
    );
}

#[test]
fn the_walk_reads_each_stretch_at_its_length_and_the_check_byte_closes_it() {
    let s = Shape::block_2(0x0F, &[9, 6], false);
    let h = s.halves(Vary::None, 0.0, &any);
    let got = load(&h, 10.0, s.de, s.lens().as_deref());
    assert_eq!((got.data.len(), got.stretches.iter().map(Vec::len).collect::<Vec<_>>()), (16, vec![9, 6]));
    assert_eq!(got.tail, s.tail);
    assert!(got.loaded);
    // The check byte off by a bit: everything read, the load failed.
    let mut wrong = Shape::block_2(0x0F, &[9, 6], false);
    wrong.tail = wrong.tail.map(|t| t ^ 0x01);
    let got = load(&wrong.halves(Vary::None, 0.0, &any), 10.0, wrong.de, wrong.lens().as_deref());
    assert!(!got.loaded && got.tail == wrong.tail);
    // A stretch flag of another value: the load failed at it.
    let mut flagged = Shape::block_2(0x0F, &[9, 6], false);
    flagged.stretch_flag[6] = true;
    let got = load(&flagged.halves(Vary::None, 0.0, &any), 10.0, flagged.de, flagged.lens().as_deref());
    assert!(!got.loaded && got.stretches.is_empty() && got.data.len() == 16);
    // A block flag of another value: the leader is counted again behind it, and nothing follows.
    let mut flagged = Shape::block_1(0x1F, false);
    flagged.flag[4] = true;
    let got = load(&flagged.halves(Vary::None, 0.0, &any), 10.0, flagged.de, None);
    assert!(!got.loaded && got.data.is_empty());
    // The flags as written and as the loops compare them.
    assert_eq!(as_l(FLAG_VALUE, FLAG_BITS, oracle::FLAG_SEED), oracle::FLAG_L);
    assert_eq!(
        as_l(STRETCH_FLAG_VALUE, STRETCH_FLAG_BITS, oracle::STRETCH_FLAG_SEED),
        oracle::STRETCH_FLAG_L
    );
    assert_eq!((FLAG_VALUE, FLAG_BITS, STRETCH_FLAG_VALUE, STRETCH_FLAG_BITS), (0xD0, 5, 0xB4, 7));
}

#[test]
fn the_constants_are_the_loops() {
    assert_eq!(READ, oracle::READ);
    let same = |a: Count, b: Pair| (a.first, a.second, a.from) == (b.first, b.second, b.from);
    assert!(
        same(LEADER, oracle::LEADER)
            && LEADER_CP == oracle::LEADER_CP
            && LEADER_PAIRS == oracle::LEADER_PAIRS
    );
    assert_eq!(
        (SYNC_FROM_LEADER, SYNC_BEHIND_PILOT, SYNC_SECOND, SYNC_FROM, SYNC_PILOT),
        (
            oracle::SYNC_FROM_LEADER,
            oracle::SYNC_BEHIND_PILOT,
            oracle::SYNC_SECOND,
            oracle::SYNC_FROM,
            oracle::SYNC_PILOT
        )
    );
    assert!(same(FLAG, oracle::FLAG) && FLAG_FIRST == oracle::FLAG_FIRST && FLAG_CP == oracle::FLAG_CP);
    assert!(same(STRETCH_FLAG, oracle::STRETCH_FLAG) && same(STRETCH_FLAG_FIRST, oracle::STRETCH_FLAG_FIRST));
    for (a, b) in [
        (DATA, oracle::DATA),
        (DATA_BYTE, oracle::DATA_BYTE),
        (DATA_FIRST_BYTE, oracle::DATA_FIRST_BYTE),
        (DATA_STRETCH_FIRST, oracle::DATA_STRETCH_FIRST),
        (DATA_TAIL_FIRST, oracle::DATA_TAIL_FIRST),
    ] {
        assert!(same(a, b), "{a:?}");
    }
    assert_eq!((DATA_CP, DATA_SECONDS), (oracle::DATA_CP, oracle::DATA_SECONDS));
    // The lock's scheme is the leader and sync loops, as `framing` reads them; the first pair's
    // window is every other's, since nothing but `LD-START`'s read of the level comes before it.
    assert_eq!((ZETA.read, ZETA.leader_c, ZETA.leader_first_c), (READ, LEADER.c(), LEADER.c()));
    assert_eq!(
        (ZETA.leader_too_few, ZETA.leader_most),
        (f64::from(LEADER_CP - LEADER.from), f64::from(255 - LEADER.from))
    );
    assert_eq!(ZETA.leader_pairs, LEADER_PAIRS);
    assert_eq!(
        (ZETA.sync_c, ZETA.sync_from_leader_c, ZETA.sync2_c),
        (SYNC_BEHIND_PILOT - READ, SYNC_FROM_LEADER - READ, SYNC_SECOND)
    );
    assert_eq!(
        (ZETA.sync_most_reads, ZETA.sync_timeout_reads),
        (f64::from(SYNC_PILOT - SYNC_FROM - 1), f64::from(255 - SYNC_FROM))
    );
    assert_eq!(
        (ZETA.bit_c, ZETA.bit_c_flag, ZETA.bit_most),
        (FLAG.c(), FLAG_FIRST + FLAG.second - 2.0 * READ, f64::from(255 - FLAG.from))
    );
    assert_eq!((ZETA_DATA.bit_most, ZETA_DATA.read), (f64::from(255 - DATA.from), READ));
    // The data scheme reads by the lock's scheme.
    let lock = |s: &Scheme| (s.leader_c, s.leader_pairs, s.sync_c, s.sync2_c, s.pilot, s.sync1, s.sync2);
    assert_eq!(lock(&ZETA_DATA), lock(&ZETA));
    const { assert!(!ZETA.headers && !ZETA.checksum && !ZETA_DATA.headers && !ZETA_DATA.checksum) };
}

// ---- the body ---------------------------------------------------------------------------

/// The body's saver: the ROM's pilot and sync, bits at 3,100 and 1,550 Hz.
const BODY: Nominal = Nominal { pilot: 2168.0, sync1: 667.0, sync2: 735.0, zero: 564.5, one: 1129.0 };

/// A body block: the page byte for a flag, 64 bytes, the ROM's parity byte.
fn body_frame(flag: u8) -> Frame {
    let mut bytes = vec![flag];
    bytes.extend(payload(1, 64));
    bytes.push(bytes.iter().fold(0, |x, &b| x ^ b));
    let bits = bytes.iter().flat_map(|&b| bits_of(b, 8)).collect();
    Frame { flag, len: 64, bits, bytes }
}

#[test]
fn the_bodys_loop_holds_its_bounds() {
    // No delay behind an edge, 58 T a read: a pilot half from 1,486 to 3,312 T; the first sync pulse
    // to 1,032 T; a 0 pair from 360 T to 1,745 at a byte's first bit; a 1 pair from 1,821 T at the
    // flag's, the loop run out past 3,833; a tape to 1.527 slow and 0.806 fast; any half a read falls in.
    let mut b = vec![
        (Quantity::Speed, 1527.0, 1528.0),
        (Quantity::Speed, 807.0, 806.0),
        (Quantity::Pilot, 3312.0, 3313.0),
        (Quantity::Pilot, 1486.0, 1485.0),
        (Quantity::Sync1, 58.0, 57.0),
        (Quantity::Sync1, 1032.0, 1033.0),
        (Quantity::Sync2, 58.0, 57.0),
        (Quantity::ZeroPair, 360.0, 359.0),
        (Quantity::ZeroPair, 1745.0, 1746.0),
        (Quantity::OnePair, 1821.0, 1820.0),
        (Quantity::OnePair, 3833.0, 3834.0),
    ];
    b.extend(short_halves(58.0));
    // The lock takes 256 pairs: 511 half-waves with an edge of their own, 513 here, where the pilot's
    // first edge, 100 T behind the start, is past at the first read; nothing waits for the caller's `B`.
    holds_locking(Loop::ZETA_BODY, &body_frame(0x91), &BODY, &b, (513.0, 513.0));
    // The threshold lies inside every position's band, 1,763 to 1,803 T.
    assert_eq!(ZETA_BODY.one_above, 1783.0);
    assert_eq!(
        [ZETA_BODY.bit_timeout(0), ZETA_BODY.bit_timeout(1), ZETA_BODY.bit_timeout(8)],
        [3851.0, 3834.0, 3837.0]
    );
    const { assert!(ZETA_BODY.checksum && ZETA_BODY.whole_bytes && !ZETA_BODY.headers) };
}

#[test]
fn the_bodys_lock_takes_511_to_514_pilot_halves_by_where_the_loader_started() {
    // The reads spent waiting count in the first pair: 511 halves lock where the first read comes early
    // enough, 513 where the edge was past and the pair short, 512 where the count ran out waiting for
    // the second edge, 514 where the pair behind that restart is short. The caller's `A` is the flag.
    let frame = body_frame(0x91);
    let pulses = |count: usize| {
        let mut v = vec![8000.0];
        v.extend(std::iter::repeat_n(BODY.pilot, count));
        v.extend([BODY.sync1, BODY.sync2]);
        for &bit in &frame.bits {
            let h = if bit { BODY.one } else { BODY.zero };
            v.extend(split(2.0 * h));
        }
        v.push(TAIL);
        common::bounds::pulses(&v)
    };
    let locks = |count: usize, phase: f64| {
        let p = pulses(count);
        let got = Loader::with(Loop::ZETA_BODY, &p, phase).load(frame.flag, frame.len);
        got.loaded && got.bytes == frame.bytes
    };
    let phases = || (0..8000).map(f64::from);
    assert!(phases().all(|p| locks(514, p)));
    for count in [513, 512, 511] {
        assert!(!phases().all(|p| locks(count, p)) && phases().any(|p| locks(count, p)), "{count}");
    }
    assert!(!phases().any(|p| locks(510, p)));
}

// ---- the signature ----------------------------------------------------------------------

/// A BASIC program block of 771 bytes (flag and parity byte included) carrying `text` at `at`,
/// the rest filler.
fn program(text: &[u8], at: usize, len: usize) -> Vec<u8> {
    let mut d = vec![0xFFu8];
    d.extend(payload(3, len - 2));
    d[at..at + text.len()].copy_from_slice(text);
    let parity = d.iter().fold(0, |x, &b| x ^ b);
    d.push(parity);
    d
}

#[test]
fn the_text_its_basic_loader_prints_names_it() {
    assert_eq!(recognise(&program(b"Zeta Load - \x7f 1994 RAMSOFT", 0x40, 771)), Some(Signature::Zeta));
    assert_eq!(recognise(&program(b"Zeta Load -", 0x50, 771)), Some(Signature::Zeta));
    assert_eq!(recognise(&program(b"Zeta Load -", 0x51, 771)), None);
    assert_eq!(recognise(&program(b"Zeta Load -", 0x200, 10_000)), None);
    assert_eq!(recognise(&program(b"ZetaLoad", 0x40, 771)), None);
    assert_eq!(Signature::Zeta.loader(), By::Zeta);
    assert_eq!(
        (Signature::Zeta.title(), By::Zeta.title(), By::Zeta.name()),
        ("ZetaLoad", "ZetaLoad", "zeta")
    );
    assert_eq!(By::by_name("zeta"), Some(By::Zeta));
    assert_eq!(By::Zeta.schemes(), std::slice::from_ref(&ZETA_BODY));
    assert!(By::Zeta.checksum());
    assert_eq!(Loaders::all().iter().position(|l| *l == Loaders::Only(By::Zeta)), Some(10));
}

// ---- the reader -------------------------------------------------------------------------

use common::degrade::{hiss, wow};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{
    encode_wav, playback_order, render_tape, tape_duration, FlowOptions, RenderOptions,
};
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding, Loss};
use tapeti_decode::loaders::zeta::{self, BLOCK_1_LEN, GROUP_1, GROUP_2, TABLE_AT};
use tapeti_decode::pulses::{from_tstates, of_blocks};
use tapeti_decode::waveform::filter::Filter;

fn standard(data: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::Standard { pause, data })
}

/// A header of type `kind` named `name` asking for `len` bytes.
fn header(kind: u8, name: &str, len: usize) -> Block {
    let mut h = vec![0x00, kind];
    h.extend(format!("{name:<10}").as_bytes());
    h.extend((len as u16).to_le_bytes());
    h.extend([0x00, 0x80, 0x00, 0x80]);
    h.push(h.iter().fold(0, |x, &b| x ^ b));
    standard(h, 1000)
}

/// The BASIC loader's header and program block, the text at 0x40 of its 771 bytes.
fn front() -> Vec<Block> {
    vec![header(0, "zeta", 769), standard(program(b"Zeta Load - \x7f 1994 RAMSOFT", 0x40, 771), 2000)]
}

/// A part's bytes as they play: Block 1 with its call and table, Block 2, its stretches and the
/// check byte.
struct Part {
    block_1: Vec<u8>,
    block_2: Vec<u8>,
    stretches: Vec<Vec<u8>>,
    tail: u8,
}

/// A part whose Block 1 calls for `block_2` bytes and names a stretch of each of `lens` bytes at
/// `pages`, every byte otherwise filler from `seed`.
fn part(block_2: usize, lens: &[usize], pages: &[u8], seed: u64) -> Part {
    let mut plain = payload(seed, BLOCK_1_LEN - 1);
    let de = (block_2 - 1) as u16;
    plain[0x19..0x23].copy_from_slice(&[
        0xDD,
        0x21,
        0x00,
        0x40,
        0x11,
        de as u8,
        (de >> 8) as u8,
        0xCD,
        0x8A,
        0xFD,
    ]);
    let mut at = TABLE_AT;
    for (&len, &page) in lens.iter().zip(pages) {
        let de = (len - 1) as u16;
        plain[at..at + 5].copy_from_slice(&[page, de as u8, (de >> 8) as u8, 0x00, 0x80]);
        at += 5;
    }
    plain[at..at + 5].fill(0);
    let mut key = KEY;
    let mut block_1 = encrypt(&plain, &mut key);
    block_1.push(xor(block_1.iter().copied()));
    let mut key = KEY;
    let block_2 = encrypt(&payload(seed + 1, block_2), &mut key);
    let stretches: Vec<Vec<u8>> = lens
        .iter()
        .enumerate()
        .map(|(i, &len)| encrypt(&payload(seed + 2 + i as u64, len), &mut key))
        .collect();
    let tail = xor(block_2.iter().chain(stretches.iter().flatten()).copied());
    Part { block_1, block_2, stretches, tail }
}

fn tone(count: u16) -> Block {
    Block::new(Body::PureTone { pulse_len: 2165, count })
}

fn sync() -> Block {
    Block::new(Body::PulseSeq { pulses: vec![714, 714] })
}

fn flag(value: u8, bits: u8) -> Block {
    Block::new(Body::PureData { zero: 856, one: 1712, used_bits: bits, pause: 0, data: vec![value] })
}

fn data(bytes: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::PureData { zero: 564, one: 1129, used_bits: 8, pause, data: bytes })
}

/// The part as the files in circulation write it, `flag_1` the first block's flag.
fn written(p: &Part, flag_1: u8, pause_1: u16, pause_2: u16) -> Vec<Block> {
    written_as(p, Written { flag_1, ..Written::default() }, pause_1, pause_2)
}

/// How a part is written: Block 1's pilot as its pieces, each block's flag and the first
/// stretch's.
struct Written {
    pilot_1: Vec<Block>,
    flag_1: u8,
    flag_2: u8,
    stretch_flag_1: u8,
}

impl Default for Written {
    fn default() -> Self {
        Written { pilot_1: vec![tone(1612)], flag_1: 0xD0, flag_2: 0xD0, stretch_flag_1: 0xB4 }
    }
}

/// The part as the files in circulation write it, with `f`'s changes.
fn written_as(p: &Part, f: Written, pause_1: u16, pause_2: u16) -> Vec<Block> {
    let mut v = vec![Block::new(Body::GroupStart { name: GROUP_1.into() })];
    v.extend(f.pilot_1);
    v.extend([
        sync(),
        flag(f.flag_1, 5),
        data(p.block_1.clone(), pause_1),
        Block::new(Body::GroupEnd),
        Block::new(Body::GroupStart { name: GROUP_2.into() }),
        tone(1604),
        sync(),
        flag(f.flag_2, 5),
        data(p.block_2.clone(), 0),
    ]);
    for (i, s) in p.stretches.iter().enumerate() {
        v.push(flag(if i == 0 { f.stretch_flag_1 } else { 0xB4 }, 7));
        v.push(data(s.clone(), 0));
    }
    v.push(data(vec![p.tail], pause_2));
    v.push(Block::new(Body::GroupEnd));
    v
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    let p = of_blocks(tape).unwrap();
    decode_pulses_as(loaders, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

/// `got` holds `want`'s blocks in order, raw signal and pause blocks left out: each the same
/// but for a tone's count within 2 and a pause within 2 ms and 1%.
fn same(got: &Decoded, want: &[Block]) -> Result<(), String> {
    let got: Vec<&Block> =
        got.blocks.iter().filter(|b| !matches!(b.body, Body::Csw { .. } | Body::Pause { .. })).collect();
    let kinds = |b: &[&Block]| b.iter().map(|b| format!("{:02x}", b.id())).collect::<Vec<_>>().join(" ");
    if got.len() != want.len() {
        let w: Vec<&Block> = want.iter().collect();
        return Err(format!(
            "{} blocks [{}] where the tape has {} [{}]",
            got.len(),
            kinds(&got),
            w.len(),
            kinds(&w)
        ));
    }
    let close = |a: u16, b: u16| a.abs_diff(b) <= 2 + b / 100;
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        let alike = match (&g.body, &w.body) {
            (Body::PureTone { pulse_len: a, count: ca }, Body::PureTone { pulse_len: b, count: cb }) => {
                a == b && ca.abs_diff(*cb) <= 2
            }
            (
                Body::PureData { zero: za, one: oa, used_bits: ua, pause: pa, data: da },
                Body::PureData { zero: zb, one: ob, used_bits: ub, pause: pb, data: db },
            ) => (za, oa, ua, da) == (zb, ob, ub, db) && close(*pa, *pb),
            (Body::Standard { data: a, pause: pa }, Body::Standard { data: b, pause: pb }) => {
                a == b && close(*pa, *pb)
            }
            (
                Body::Turbo {
                    pilot: a1,
                    sync1: a2,
                    sync2: a3,
                    zero: a4,
                    one: a5,
                    pilot_len: pa,
                    used_bits: ua,
                    pause: qa,
                    data: da,
                },
                Body::Turbo {
                    pilot: b1,
                    sync1: b2,
                    sync2: b3,
                    zero: b4,
                    one: b5,
                    pilot_len: pb,
                    used_bits: ub,
                    pause: qb,
                    data: db,
                },
            ) => {
                (a1, a2, a3, a4, a5, ua, da) == (b1, b2, b3, b4, b5, ub, db)
                    && pa.abs_diff(*pb) <= 2
                    && close(*qa, *qb)
            }
            (a, b) => a == b,
        };
        if !alike {
            return Err(format!("block {i} is {:?}, not {:?}", g.body, w.body));
        }
    }
    Ok(())
}

/// The blocks `got` says ZetaLoad read, with its check, and those whose signature named it.
fn read_by(got: &Decoded) -> (Vec<(usize, Option<bool>)>, Vec<usize>) {
    let (mut read, mut named) = (Vec::new(), Vec::new());
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: By::Zeta, checked } => read.push((block, checked)),
            Finding::Loader { block, loader: By::Zeta, .. } => named.push(block),
            _ => {}
        }
    }
    (read, named)
}

/// The indices of `got`'s blocks of bytes: Pure Data of whole bytes.
fn bytes_blocks(got: &Decoded) -> Vec<usize> {
    (0..got.blocks.len())
        .filter(|&i| matches!(got.blocks[i].body, Body::PureData { used_bits: 8, .. }))
        .collect()
}

#[test]
fn a_part_reads_whole_and_is_written_as_the_files_carry_it() {
    // The BASIC loader, Block 1 with its call and a table of two entries, Block 2 with its two
    // stretches and the check byte, then a ROM block, which stays the ROM's.
    let p = part(300, &[40, 24], &[0x10, 0x10], 5);
    let mut tape = front();
    tape.extend(written(&p, 0xD0, 1000, 2000));
    let mut rom = vec![0xFF];
    rom.extend(payload(77, 200));
    rom.push(xor(rom.iter().copied()));
    tape.push(standard(rom, 1000));
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    let (read, named) = read_by(&got);
    assert_eq!(named, vec![1]);
    assert_eq!(read.iter().map(|&(b, _)| b).collect::<Vec<_>>(), bytes_blocks(&got), "{:?}", got.findings);
    assert!(read.iter().all(|&(_, c)| c == Some(true)), "{read:?}");
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    // The walk's facts, read off Block 1's bytes.
    let plain = zeta::decrypt(&p.block_1[..BLOCK_1_LEN - 1]);
    assert_eq!((zeta::call_length(&plain), zeta::table(&plain)), (Some(300), Some(vec![40, 24])));
}

#[test]
fn a_check_byte_that_fails_is_said_on_the_last_block_of_bytes() {
    let mut p = part(300, &[40, 24], &[0x10, 0x10], 6);
    p.tail ^= 0x01;
    let mut tape = front();
    tape.extend(written(&p, 0xD0, 1000, 2000));
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    let (read, _) = read_by(&got);
    let bytes = bytes_blocks(&got);
    assert_eq!(read[0], (bytes[0], Some(true)));
    assert!(read[1..].iter().all(|&(_, c)| c == Some(false)), "{read:?}");
    let last = *bytes.last().unwrap();
    assert!(got.findings.contains(&Finding::BadChecksum { block: last }), "{:?}", got.findings);
    assert_eq!(got.findings.iter().filter(|f| matches!(f, Finding::BadChecksum { .. })).count(), 1);
}

#[test]
fn an_entry_of_another_page_is_walked_alike() {
    let p = part(200, &[16, 9, 30], &[0x13, 0x10, 0x11], 8);
    let mut tape = front();
    tape.extend(written(&p, 0xD0, 1000, 2000));
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert!(read_by(&got).0.iter().all(|&(_, c)| c == Some(true)));
}

#[test]
fn a_block_flag_of_another_value_is_read_by_no_one_as_zetaload() {
    // The routine searches on behind a flag that is not its own, so the reader reads nothing
    // there and the pilot is the row's, as the game's own blocks are.
    let p = part(300, &[40], &[0x10], 9);
    let mut tape = front();
    tape.extend(written(&p, 0xC8, 1000, 2000));
    let got = decode(&tape, Loaders::Recognised);
    // The first pilot is read by the row, its parity failing and said to; the routine, still
    // asking for Block 1, takes the next pilot for it, 176 bytes of Block 2.
    let ids: Vec<u8> = got.blocks.iter().map(|b| b.id()).collect();
    assert!(matches!(got.blocks[2].body, Body::Turbo { .. }), "{ids:?}");
    assert!(got.findings.contains(&Finding::BadChecksum { block: 2 }), "{:?}", got.findings);
    let groups = got.blocks.iter().filter(|b| matches!(b.body, Body::GroupStart { .. })).count();
    assert_eq!(groups, 1, "{ids:?}");
    let (read, _) = read_by(&got);
    assert_eq!(read.len(), 2, "{:?}", got.findings);
    assert_eq!(read[0], (2, Some(false)), "{:?}", got.findings);
    assert!(matches!(&got.blocks[read[1].0].body, Body::PureData { data, .. } if data.len() == BLOCK_1_LEN));
}

#[test]
fn a_stretch_cut_short_by_the_recordings_end_is_cut() {
    let p = part(300, &[40, 24], &[0x10, 0x10], 10);
    let mut tape = front();
    tape.extend(written(&p, 0xD0, 1000, 2000));
    let pulses = of_blocks(&tape).unwrap();
    // The recording ends 12 bytes into the second stretch: the pulses up to that stretch's end,
    // less its last 12 bytes.
    let end = of_blocks(&tape[..tape.len() - 2]).unwrap().len() - 12 * 16;
    let got = decode_pulses_as(
        Loaders::Recognised,
        &pulses[..end],
        3_500_000,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    let bytes = bytes_blocks(&got);
    assert_eq!(bytes.len(), 4, "{:?}", got.blocks.iter().map(|b| b.id()).collect::<Vec<_>>());
    let Body::PureData { data, .. } = &got.blocks[bytes[3]].body else { unreachable!() };
    assert!(data.len() >= 11 && data.len() < 24, "{}", data.len());
    let (read, _) = read_by(&got);
    assert!(read[1..].iter().all(|&(_, c)| c == Some(false)), "{read:?}");
    assert!(matches!(got.blocks.last().map(|b| &b.body), Some(Body::GroupEnd)));
    assert!(!got.findings.iter().any(|f| matches!(f, Finding::Lost { what: Loss::Train, .. })));
}

#[test]
fn a_table_that_runs_off_block_1_asks_for_nothing_behind_it() {
    // Block 1's table has no end inside it, so Block 2 is read as the game's blocks are, by the
    // row, or by the ROM, and no second group is written.
    let mut p = part(300, &[40], &[0x10], 11);
    let mut plain = zeta::decrypt(&p.block_1[..BLOCK_1_LEN - 1]);
    for b in &mut plain[TABLE_AT..] {
        *b = 0x10;
    }
    let mut key = KEY;
    p.block_1 = encrypt(&plain, &mut key);
    p.block_1.push(xor(p.block_1.iter().copied()));
    let mut tape = front();
    tape.extend(written(&p, 0xD0, 1000, 2000));
    let got = decode(&tape, Loaders::Recognised);
    let groups: Vec<&str> = got
        .blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::GroupStart { name } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(groups, vec![GROUP_1], "{:?}", got.findings);
    assert_eq!(zeta::table(&plain), None);
}

#[test]
fn a_pilot_broken_by_a_long_pulse_is_played_for_as_long_as_it_was() {
    let p = part(300, &[40, 24], &[0x10, 0x10], 5);
    let whole = {
        let mut tape = front();
        tape.extend(written(&p, 0xD0, 1000, 2000));
        tape
    };
    // Block 1's pilot of 1,612 halves broken at its 400th by a pulse of 30,000 T.
    let at = whole.iter().position(|b| matches!(b.body, Body::PureTone { count: 1612, .. })).unwrap();
    let mut broken = whole.clone();
    broken.splice(at..=at, [tone(400), Block::new(Body::PulseSeq { pulses: vec![30_000] }), tone(1211)]);
    for (what, tape) in [("whole", whole), ("broken at half-wave 400", broken)] {
        let got = decode(&tape, Loaders::Recognised);
        let group = got
            .blocks
            .iter()
            .position(|b| matches!(&b.body, Body::GroupStart { name } if name == GROUP_1))
            .unwrap_or_else(|| panic!("{what}: no {GROUP_1}: {:?}", got.findings));
        let bytes: Vec<&[u8]> = got.blocks[group + 1..]
            .iter()
            .take_while(|b| !matches!(b.body, Body::GroupEnd))
            .filter_map(|b| match &b.body {
                Body::PureData { data, used_bits: 8, .. } => Some(data.as_slice()),
                _ => None,
            })
            .collect();
        assert_eq!(bytes, vec![p.block_1.as_slice()], "{what}: {:?}", got.findings);
        // The pulses in front of the break are the pilot's, not the pause's in front as well.
        let (a, b) = (tape_duration(&tape).0, tape_duration(&got.blocks).0);
        assert!(
            (a - b).abs() < 0.015,
            "{what}: the tape plays {a:.4} s, the decode {b:.4} s: {:?}",
            got.findings
        );
    }
}

/// `blocks` as the Spectrum plays them, a square wave of ±0.5 at 44.1 kHz.
fn render(blocks: &[Block]) -> Vec<f32> {
    let order = playback_order(blocks, FlowOptions::default());
    render_tape(blocks, RenderOptions { sample_rate: 44100, mic: false, amplitude: 0.5 }, &order)
}

fn decode_wav(samples: &[f32]) -> Decoded {
    let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("none".into()) };
    decode_file(
        "t.wav",
        &encode_wav(samples, 44100, 16),
        Channels::Best,
        Loaders::Recognised,
        Filter::None,
        None,
        &no_zlib,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap()
}

#[test]
fn a_recording_of_the_tape_reads_whole() {
    let p = part(400, &[64, 24], &[0x10, 0x10], 12);
    let mut tape = front();
    tape.extend(written(&p, 0xD0, 1000, 2000));
    let x = render(&tape);
    for (what, worn) in [("clean", x.clone()), ("hiss", hiss(&x, 24, 7)), ("wow", wow(&x, 44100, 0.05, 1.0))]
    {
        let got = decode_wav(&worn);
        same(&got, &tape).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
        assert!(read_by(&got).0.iter().all(|&(_, c)| c == Some(true)), "{what}: {:?}", got.findings);
    }
}

/// A block of the game's own, as a release's files carry one: the page byte for a flag, `n`
/// bytes and the ROM's parity byte, at the body's nominals behind a pilot of 4,346 halves.
fn body_block(flag: u8, n: usize, seed: u64, pause: u16) -> Block {
    let mut data = vec![flag];
    data.extend(payload(seed, n));
    data.push(xor(data.iter().copied()));
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero: 564,
        one: 1129,
        pilot_len: 4346,
        used_bits: 8,
        pause,
        data,
    })
}

#[test]
fn the_games_own_blocks_behind_the_part_are_the_rows_until_a_rom_header() {
    // Behind the part: a body block, a ROM block, another body block, then a ROM header and the
    // block it asks for.
    let p = part(200, &[24], &[0x10], 13);
    let mut tape = front();
    tape.extend(written(&p, 0xD0, 1000, 1500));
    tape.push(body_block(0x11, 300, 20, 1000));
    let mut rom = vec![0xFF];
    rom.extend(payload(21, 150));
    rom.push(xor(rom.iter().copied()));
    tape.push(standard(rom, 1000));
    tape.push(body_block(0x13, 200, 22, 1000));
    tape.push(header(3, "code", 100));
    let mut code = vec![0xFF];
    code.extend(payload(23, 100));
    code.push(xor(code.iter().copied()));
    tape.push(standard(code, 1000));
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    let bodies: Vec<usize> =
        (0..got.blocks.len()).filter(|&i| matches!(got.blocks[i].body, Body::Turbo { .. })).collect();
    assert_eq!(bodies.len(), 2);
    let (read, _) = read_by(&got);
    for b in &bodies {
        assert!(read.contains(&(*b, Some(true))), "{:?}", got.findings);
    }
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    // A body block whose parity fails says so.
    let mut tape = front();
    tape.extend(written(&p, 0xD0, 1000, 1500));
    let mut bad = body_block(0x11, 300, 20, 1000);
    if let Body::Turbo { data, .. } = &mut bad.body {
        data[5] ^= 0x10;
    }
    tape.push(bad);
    let got = decode(&tape, Loaders::Recognised);
    let last = got.blocks.len() - 1;
    assert!(matches!(got.blocks[last].body, Body::Turbo { .. }), "{:?}", got.blocks[last].body);
    assert!(read_by(&got).0.contains(&(last, Some(false))), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::BadChecksum { block: last }));
}

#[test]
fn a_one_bit_with_unequal_halves_at_the_end_of_block_2_reads_as_a_one() {
    // Block 1 calls for 300 bytes of Block 2 and names no stretch; Block 2's last bit is a 1 with
    // the check byte straight behind it.
    let p = (5..).map(|seed| part(300, &[], &[], seed)).find(|p| p.block_2[299] & 1 == 1).unwrap();
    let mut tape = front();
    tape.extend(written(&p, 0xD0, 1000, 2000));
    let pulses = of_blocks(&tape).unwrap();
    let n = of_blocks(&tape[..tape.len() - 2]).unwrap().len();
    assert_eq!([pulses[n - 2].tstates, pulses[n - 1].tstates], [1129.0, 1129.0]);
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("clean: {e}\n{:?}", got.findings));
    assert!(read_by(&got).0.iter().all(|&(_, c)| c == Some(true)), "clean: {:?}", got.findings);

    // The pair's halves 380 T apart, the sum unchanged: the bit loop reads a 1 by the pair, and so
    // does the routine, which reads the check byte with no gap in front of it.
    let mut lengths: Vec<u64> = pulses.iter().map(|p| p.tstates as u64).collect();
    (lengths[n - 2], lengths[n - 1]) = (749, 1509);
    let p = from_tstates(&lengths);
    let got =
        decode_pulses_as(Loaders::Recognised, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    same(&got, &tape).unwrap_or_else(|e| panic!("749/1509: {e}\n{:?}", got.findings));
    let read = read_by(&got).0;
    assert_eq!(read.len(), 3, "749/1509: {:?}", got.findings);
    assert!(read.iter().all(|&(_, c)| c == Some(true)), "749/1509: {:?}", got.findings);
}

/// Whether `got` holds a turbo block of `want`'s bytes that ZetaLoad read with its check holding.
fn read_as_body(got: &Decoded, want: &Block) -> bool {
    let Body::Turbo { data: want, .. } = &want.body else { unreachable!() };
    let (read, _) = read_by(got);
    got.blocks.iter().enumerate().any(|(i, b)| {
        matches!(&b.body, Body::Turbo { data, .. } if data == want) && read.contains(&(i, Some(true)))
    })
}

/// The whole-byte Pure Data blocks inside the first group named `name`.
fn in_group<'a>(got: &'a Decoded, name: &str) -> Vec<&'a [u8]> {
    let Some(at) =
        got.blocks.iter().position(|b| matches!(&b.body, Body::GroupStart { name: n } if n == name))
    else {
        return Vec::new();
    };
    got.blocks[at + 1..]
        .iter()
        .take_while(|b| !matches!(b.body, Body::GroupEnd))
        .filter_map(|b| match &b.body {
            Body::PureData { data, used_bits: 8, .. } => Some(data.as_slice()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_later_sides_body_blocks_are_read_as_the_games_own_under_zetaload_alone() {
    let bodies = [body_block(0x11, 300, 20, 1000), body_block(0x13, 200, 22, 1000)];
    // Behind a part, under the forced pick, the body blocks are the row's.
    let p = part(200, &[24], &[0x10], 13);
    let mut tape = front();
    tape.extend(written(&p, 0xD0, 1000, 1500));
    tape.extend(bodies.clone());
    let got = decode(&tape, Loaders::Only(By::Zeta));
    for b in &bodies {
        assert!(read_as_body(&got, b), "behind a part: {:?}", got.findings);
    }
    // A recording of nothing but those blocks, a later side: the routine asks for Block 1 at
    // every pilot and reads none, and the row reads each.
    let got = decode(&bodies, Loaders::Only(By::Zeta));
    for b in &bodies {
        assert!(read_as_body(&got, b), "on their own: {:?}", got.findings);
    }
}

#[test]
fn a_body_block_behind_a_block_2_that_did_not_read_is_still_the_games_own() {
    let p = part(200, &[24], &[0x10], 13);
    let body = body_block(0x11, 300, 20, 1000);
    let tape = |flag_2: u8| {
        let mut tape = front();
        tape.extend(written_as(&p, Written { flag_2, ..Written::default() }, 1000, 1500));
        tape.push(body.clone());
        tape
    };
    let got = decode(&tape(0xD0), Loaders::Recognised);
    assert!(read_as_body(&got, &body), "Block 2 whole: {:?}", got.findings);
    // Block 2's five-bit flag of another value: the routine reads no Block 2 there, and goes on
    // asking for it at the body block's pilot.
    let got = decode(&tape(0xC8), Loaders::Recognised);
    assert_eq!(in_group(&got, GROUP_1), vec![p.block_1.as_slice()], "{:?}", got.findings);
    assert!(read_as_body(&got, &body), "Block 2's flag C8: {:?}", got.findings);
}

#[test]
fn stretches_lost_behind_a_stretch_flag_that_reads_wrong_are_said_to_be_lost() {
    // Stretches so long that the ROM's reading of the pilot is no standard block, with no byte of
    // 00 or FF, so that no run of their bits looks like a tone. Lost, they are bits all the same,
    // kept as raw signal and said to be the rest of the part.
    let mut p = part(300, &[40_000, 30_000], &[0x10, 0x10], 5);
    for b in p.stretches.iter_mut().flatten() {
        *b = match *b {
            0x00 => 0x01,
            0xFF => 0xFE,
            b => b,
        };
    }
    p.tail = xor(p.block_2.iter().chain(p.stretches.iter().flatten()).copied());
    let tape = |stretch_flag_1: u8| {
        let mut tape = front();
        tape.extend(written_as(&p, Written { stretch_flag_1, ..Written::default() }, 1000, 2000));
        let mut rom = vec![0xFF];
        rom.extend(payload(77, 200));
        rom.push(xor(rom.iter().copied()));
        tape.push(standard(rom, 1000));
        tape
    };
    let lost = |got: &Decoded| {
        got.findings.iter().any(|f| matches!(f, Finding::Lost { what: Loss::Bits { rest: true }, .. }))
    };
    let got = decode(&tape(0xB4), Loaders::Recognised);
    let lens: Vec<usize> = in_group(&got, GROUP_2).iter().map(|d| d.len()).collect();
    assert_eq!(lens, vec![300, 40_000, 30_000, 1], "{:?}", got.findings);
    assert!(!lost(&got), "{:?}", got.findings);
    // The first stretch's flag 1 0 1 1 0 1 1: the routine restarts from Block 1, and the
    // stretches behind are lost to it.
    let got = decode(&tape(0xB6), Loaders::Recognised);
    assert!(lost(&got), "{:?}", got.findings);
}

#[test]
fn block_1_reads_behind_a_click_in_its_pilot_that_looks_like_a_sync_and_a_flag() {
    let p = part(300, &[40, 24], &[0x10, 0x10], 5);
    let tape = |pilot_1: Vec<Block>| {
        let mut tape = front();
        tape.extend(written_as(&p, Written { pilot_1, ..Written::default() }, 1000, 2000));
        tape
    };
    // At half-wave 200 a pair the sync loop takes, then 20 pulses of 1,300 T (a flag of 1s), then
    // the pilot going on: the routine counts the leader again behind the flag it refuses.
    let spliced = vec![
        tone(200),
        Block::new(Body::PulseSeq { pulses: vec![700, 700] }),
        Block::new(Body::PulseSeq { pulses: vec![1300; 20] }),
        tone(1400),
    ];
    let got = decode(&tape(spliced), Loaders::Recognised);
    assert_eq!(in_group(&got, GROUP_1), vec![p.block_1.as_slice()], "{:?}", got.findings);
    assert_eq!(in_group(&got, GROUP_2).first(), Some(&p.block_2.as_slice()), "{:?}", got.findings);
}

#[test]
fn block_2_stands_where_a_stretch_flag_reads_wrong() {
    // The first stretch's flag `B6h` for `B4h`: the routine stops there, and the part is cut short
    // behind Block 2. The ROM reads ZetaLoad's bits as 0s, so its reading running on past the cut
    // keeps nothing, and Block 2 stands as the routine read it.
    let p = part(300, &[40, 24], &[0x10, 0x10], 5);
    let tape = |stretch_flag_1: u8| {
        let mut tape = front();
        tape.extend(written_as(&p, Written { stretch_flag_1, ..Written::default() }, 1000, 2000));
        let mut rom = vec![0xFF];
        rom.extend(payload(77, 200));
        rom.push(rom.iter().fold(0, |x, &b| x ^ b));
        tape.push(Block::new(Body::Standard { pause: 1000, data: rom }));
        tape
    };
    for flag in [0xB4, 0xB6] {
        let got = decode(&tape(flag), Loaders::Recognised);
        assert_eq!(
            in_group(&got, GROUP_2).first(),
            Some(&p.block_2.as_slice()),
            "{flag:02X}: {:?}",
            got.findings
        );
    }
}
