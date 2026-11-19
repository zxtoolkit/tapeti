// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! A block's timings measured from its own pulses, behind a pilot the ROM locked on: what a
//! turbo block that no loader in front named is read by.
//!
//! The ROM loads such a block as it loads any: it locks on the pilot, takes the sync pair, and
//! reads every pair under its threshold as a 0 bit, so a loader's faster bits come out as bytes
//! of 0x00 whose checksum holds. The measurement takes the pilot and sync the lock already
//! took, and the two classes of pair behind them, as the ROM's bit loop reads them, as the
//! saver's 0 and 1 bits, and reads the same pilot once more by the ROM's loop at the pace those
//! bits give ([`Measured::scheme`]).

use super::merged::KIND_WIDTH;
use super::{rom_pulse, Bits, RawBlock, Scheme, BYTE_PULSES, GLITCH_MOST, ROM, ZERO_PAIR_MOST};
use crate::pulses::Pulse;

/// How many times the longer class's median pair must exceed the shorter's for the bits to be
/// two classes.
///
/// From below, one class alone: over a 65,535-byte block, hiss as loud as the slicer reads through
/// spreads one bit's pairs to 1.46 of each other at the widest. From above, the closest two
/// classes any loader's saver writes lie 1.714 apart. 1.6 is chosen between.
pub const TWO_CLASSES: f64 = 1.6;

/// The most pairs shorter than a bit that one click leaves: it adds two edges inside a half, so
/// the pair holding its first piece and the one holding the rest. A class of so few pairs at
/// either end is no class: hiss can leave a single pair long among a block's 0 bits too.
const CLICK_PAIRS: usize = 2;

/// A block's timings measured from its own pulses: the saver's half-waves, in T-states.
///
/// The sync pair is the saver's, in its order, which the block is read by; it is written with
/// [`Measured::written_sync`], shorter first where the first is one the ROM's sync loop takes for
/// pilot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measured {
    /// Half a pilot pair, the mean of those the leader checked.
    pub pilot: f64,
    /// The saver's two sync pulses, as they are on the tape.
    pub sync1: f64,
    pub sync2: f64,
    /// Half the median pair of the shorter class of bits, and of the longer.
    pub zero: f64,
    pub one: f64,
}

/// The timings of `b`, the ROM's reading of a block behind a pilot it locked on, measured from
/// `pulses`.
///
/// `None` where its sync loop took no sync pair, or its bits are not two classes. The sync pair
/// is the sync loop's own ([`RawBlock::sync`]), whatever form of it the bits were read by: a
/// loader's bits a bit out of step pair as the ROM's 0 bits do, so the ROM's reading of them, which
/// proves nothing either way, can start half a bit early behind a sync pair off the ROM's own. The
/// bits are the pairs the ROM's bit loop reads from behind that pair to where it stops
/// (`Bits::pair`).
///
/// Where the pulse in front of that pair may be the saver's first sync pulse (`sync_in_front`),
/// the bits are read from both places, half a bit apart, and the one in step with them is kept.
/// The saver writes a bit as two equal halves, so in step every pair is one bit's, and half a bit
/// out a pair holds the halves of two bits, one of each class wherever a 0 and a 1 meet: a pair
/// between the classes ([`Classes::astride`]). Runs of equal bits pair alike at either phase and
/// can leave two classes half a bit out as well, so whether the bits are two classes cannot tell
/// the two readings apart; the pairs astride can. Where both hold as many, the sync loop's own
/// pair stands. A pair kept from in front is the saver's, in its order, and is written the other
/// way round ([`Measured::written_sync`]).
pub fn measure(pulses: &[Pulse], b: &RawBlock) -> Option<Measured> {
    let (at, second) = b.sync?;
    let (sync2, start) = rom_pulse(pulses, second)?;
    let own = classes(pulses, b, rom_pulse(pulses, at)?.0, sync2, start);
    // The saver's first sync pulse where the sync loop took it for more pilot: the sync pair is
    // that pulse and the one the loop took for the first, and the bits begin at the pulse it took
    // for the second.
    let in_front = sync_in_front(pulses, at, b.pilot_half)
        .and_then(|front| classes(pulses, b, front, rom_pulse(pulses, at)?.0, second));
    // The bits are read from both places, half a bit apart, and the one in step with them is kept,
    // by the pairs astride. Where both hold as many, the sync loop's own pair stands.
    match (own, in_front) {
        // A pair kept from in front is the saver's, in its order, and is written the other way round
        // ([`Measured::written_sync`]).
        (Some(own), Some(front)) if front.astride < own.astride => Some(front.measured),
        (own, front) => own.or(front).map(|c| c.measured),
    }
}

/// The two classes of a block's bits, and how many of its pairs lie between them.
struct Classes {
    measured: Measured,
    /// The pairs nearer the sum of a 0 half and a 1 half than either class's pair: a 0 and a 1
    /// read as one pair, half a bit out.
    ///
    /// The saver writes a bit as two equal halves, so in step every pair is one bit's, and half a
    /// bit out a pair holds the halves of two bits, one of each class wherever a 0 and a 1 meet.
    /// Runs of equal bits pair alike at either phase and can leave two classes half a bit out as
    /// well, so whether the bits are two classes cannot tell the two readings apart; these can.
    astride: usize,
}

/// The pulse in front of `at`, the one the ROM's sync loop took for its first sync pulse, where
/// it is the saver's first sync pulse: longer than any first sync pulse the loop takes
/// ([`Scheme::pilot_pulse`]), so taken for more pilot, and under the leader's pilot half by more
/// than hiss as loud as the slicer reads through moves a half ([`KIND_WIDTH`]), so no half of it.
///
/// A loader's sync loop may take a longer first sync pulse than the ROM's 1,048 T: 1,050 to
/// 1,368 T, behind a second of 241 to 525 T, on 128K releases' blocks. The ROM's loop takes that
/// pulse for pilot and the short second for its first sync pulse, and the first data half for its
/// second, and reads every bit from its second half and the next bit's first: half a bit out, so
/// that no two classes of pair lie there to measure, or the wrong ones.
fn sync_in_front(pulses: &[Pulse], at: usize, pilot_half: f64) -> Option<f64> {
    let t = pulses.get(at.checked_sub(1)?)?.tstates;
    let speed = ROM.speed(pilot_half);
    // A pilot pulse long or short by a merged lobe or a click lies over the pilot, or within the
    // hiss of it, or pairs as no bits do behind it, and measures nothing at this phase.
    (ROM.pilot_pulse(t / speed.0) && t < (1.0 - KIND_WIDTH) * pilot_half).then_some(t)
}

/// The two classes of the bits the ROM's bit loop reads from pulse `start` on, behind a sync
/// pair of `sync1` and `sync2`, as [`measure`] has them.
///
/// Where the pairs under the band's bottom are no two classes, and those under the midpoint of the
/// shortest and the band's bottom are a 0 bit shorter than any the ROM's saver writes
/// (`ROM_ZERO_PAIR_LEAST`), every pair over that midpoint counts as the longer class, up to the
/// shortest pair a lost lobe leaves ([`Scheme::merged_pair_least`]): a saver whose 1 bit is more
/// than twice its 0, 1,392 to 1,461 T against 615 T, or whose 1 pair lies in the ROM's band.
fn classes(pulses: &[Pulse], b: &RawBlock, sync1: f64, sync2: f64, start: usize) -> Option<Classes> {
    let speed = ROM.speed(b.pilot_half);
    // A pair counts from [`GLITCH_MOST`], under which two pulses are a glitch the bit loop folds
    // into the half before them: savers write 0 bits shorter than any the ROM loads at every
    // phase (425 T a half).
    let (least, most) = (speed.of(GLITCH_MOST), speed.of(ZERO_PAIR_MOST));
    let mut bits = Bits::new(pulses, start, b.pilot_half, &ROM);
    let (mut pairs, mut over) = (Vec::new(), Vec::new());
    let mut bit = 0;
    // Pairs, not half-waves: one kind of edge late, as a worn head gives it, parts every bit's
    // halves without moving their sum, while a lost lobe or a click, which take or add two edges,
    // leave the pairs behind them in step.
    while let Some(pair) = bits.pair(bit, false) {
        // It counts to [`ZERO_PAIR_MOST`]. Over it lie a 1 bit the ROM reads as one, or by the
        // phase, and the pair holding a merged pulse, which would move the midpoint past the 1
        // bits: those are kept apart, and count only behind 0 bits no ROM saver writes.
        if pair >= least && pair < most {
            pairs.push(pair);
        } else if pair >= most && pair < speed.of(ROM.merged_pair_least()) {
            over.push(pair);
        }
        bit += 1;
    }
    if pairs.len() < BYTE_PULSES / 2 {
        return None;
    }
    pairs.sort_by(f64::total_cmp);
    let two = |short: &[f64], long: &[f64]| {
        // Each class must hold more than the pairs one click leaves ([`CLICK_PAIRS`]): a floor
        // under the ROM's 0 pairs would otherwise take a click's for a class of their own.
        if short.len() <= CLICK_PAIRS || long.len() <= CLICK_PAIRS {
            return None;
        }
        let (zero, one) = (median(short) / 2.0, median(long) / 2.0);
        // A 1 pair must lie under the shortest pair a lost lobe leaves at these halves, three 0 halves
        // merged and paired with a 1's ([`Scheme::merged_pair_least`]), or no sum tells the two apart:
        // a 1 three times its 0 or more, which no saver writes; pieces of a pilot half hiss splits pair so.
        let lobe = Scheme { zero, one, ..ROM }.merged_pair_least();
        (one > TWO_CLASSES * zero && 2.0 * one < lobe).then_some(Measured {
            pilot: b.pilot_half,
            sync1,
            sync2,
            zero,
            one,
        })
    };
    let mid = (pairs[0] + pairs[pairs.len() - 1]) / 2.0;
    let (short, long) = pairs.split_at(pairs.partition_point(|&t| t <= mid));
    // The ROM reads such a block's 1 bits as 1s or by the phase, and its 0 bits as 0s; but a 1 that
    // long against its 0 is a pilot's half at the speed the ROM's 2:1 bit loop takes the bits to
    // run at, so two 0xFF bytes end its reading as the next block's pilot (`tone_at`).
    two(short, long)
        .or_else(|| {
            // The 0s are the pairs under the midpoint of the shortest and the band's bottom, the 1s every
            // pair over it, under the band or over it: where the 1 pair lies about the band's bottom, a
            // whole number of samples puts a few of them under it.
            let split = (pairs[0] + most) / 2.0;
            let (zeros, under) = pairs.split_at(pairs.partition_point(|&t| t <= split));
            let mut ones: Vec<f64> = under.iter().chain(&over).copied().collect();
            ones.sort_by(f64::total_cmp);
            (median(zeros) < speed.of(ROM_ZERO_PAIR_LEAST)).then(|| two(zeros, &ones)).flatten()
        })
        .map(|measured| {
            // Nearer a 0 half and a 1 half's sum than either class's pair.
            let (zero, one) = (measured.zero, measured.one);
            let (low, high) = (1.5 * zero + 0.5 * one, 0.5 * zero + 1.5 * one);
            let astride = pairs.iter().chain(&over).filter(|&&t| t > low && t < high).count();
            Classes { measured, astride }
        })
}

/// The shortest 0 bit's pair the ROM's saver writes that hiss can leave: its 1,710 T less as far
/// as hiss as loud as the slicer reads through moves a half ([`KIND_WIDTH`]), 1,517.6 T. A ROM
/// block's 0 pairs lie in the ROM saver's own, and its blocks stay the ROM's to read.
const ROM_ZERO_PAIR_LEAST: f64 = (1.0 - KIND_WIDTH) * 2.0 * ROM.zero;

/// The median of `sorted`, which is not empty: the middle value, or the mean of the two.
fn median(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    }
}

impl Measured {
    /// The scheme the block is read by: the ROM's, its bit loop at the pace the measured bits give.
    ///
    /// Every field of the bit loop is the ROM's scaled by `k`, the measured 0 and 1 halves' sum
    /// over the ROM's at the speed the leader measured, so that the threshold and every window
    /// scale by `k` and the threshold lies where the ROM's lies against its own pair; the reading
    /// scales them by the speed again, so a tape off speed keeps its `k`. No loop is solved from
    /// the measured halves: two loaders load the same bits through loops of different periods.
    /// The pilot, sync and leader fields stay the ROM's, whose lock took them. The saver writes no
    /// ROM headers and no checksum, and bits past the last whole byte are kept as read.
    pub fn scheme(&self) -> Scheme {
        let speed = ROM.speed(self.pilot);
        let k = (self.zero + self.one) / speed.of(ROM.zero + ROM.one);
        // A measured first sync pulse longer than any the ROM's sync loop takes is taken here, up to
        // the midpoint between it and the pilot half: the leader checked the pilot's pairs, and the
        // pulse lies under them by more than the hiss moves a half (`sync_in_front`).
        let sync_most_reads = if self.first_is_pilot() {
            ((self.sync1 + self.pilot) / 2.0 / speed.0 - ROM.sync_from_leader_c) / ROM.read
        } else {
            ROM.sync_most_reads
        };
        Scheme {
            sync_most_reads,
            zero: k * ROM.zero,
            one: k * ROM.one,
            one_above: k * ROM.one_above,
            bit_most: k * ROM.bit_most,
            bit_c: k * ROM.bit_c,
            bit_c_byte: k * ROM.bit_c_byte,
            bit_c_first_byte: k * ROM.bit_c_first_byte,
            bit_c_flag: k * ROM.bit_c_flag,
            second_half_most: k * ROM.second_half_most,
            headers: false,
            checksum: false,
            whole_bytes: false,
            ..ROM
        }
    }

    /// The sync pair the block is written with: the saver's, the shorter first where its first
    /// is one the ROM's sync loop takes for pilot.
    ///
    /// The ROM's `LD-SYNC` times the first sync pulse against its window, a longer one being more
    /// pilot, and only waits for the edge that ends the second before its counter runs out: in the
    /// saver's order it takes that first pulse for pilot, the second for its first and the first
    /// data half for its second, and reads every bit half a bit out. A loader whose window holds
    /// the longer pulse, as the one the saver wrote for does, takes either order.
    pub fn written_sync(&self) -> (f64, f64) {
        if self.first_is_pilot() {
            // The shorter then lies in the window and the two end well inside the counter's 54 reads
            // (241 + 1,368 T, 403 + 1,050 T), so the ROM's loop and any of its shape whose window holds
            // the shorter pulse read the bits in step.
            (self.sync2, self.sync1)
        } else {
            (self.sync1, self.sync2)
        }
    }

    /// Whether the saver's first sync pulse is one the ROM's sync loop takes for pilot, at the
    /// speed the leader measured: one [`measure`] found in front of the loop's own pair.
    fn first_is_pilot(&self) -> bool {
        ROM.pilot_pulse(self.sync1 / ROM.speed(self.pilot).0)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{next_block, ONE_ABOVE};
    use super::*;
    use crate::pulses::from_tstates;
    use std::sync::atomic::AtomicBool;

    /// A block's half-waves: 0.1 s of silence, `pilot` pulses of the ROM's pilot, the sync pair,
    /// the bits of `data` at `zero` and `one`, and a second of silence.
    fn block(pilot: usize, sync: [u64; 2], zero: u64, one: u64, data: &[u8]) -> Vec<u64> {
        let mut v = vec![350_000];
        v.extend(std::iter::repeat_n(2168, pilot));
        v.extend(sync);
        for &byte in data {
            for k in (0..8).rev() {
                let half = if byte >> k & 1 == 1 { one } else { zero };
                v.extend([half, half]);
            }
        }
        v.push(3_500_000);
        v
    }

    fn bytes(n: usize) -> Vec<u8> {
        (0..n as u32).map(|i| (i * 37 + 11) as u8).collect()
    }

    /// The ROM's reading of `halves`, and the measurement of it.
    fn measured(halves: &[u64]) -> (RawBlock, Option<Measured>) {
        let p = from_tstates(halves);
        let b = next_block(&p, 0, None, &ROM, &AtomicBool::new(false)).expect("the ROM locks on the pilot");
        let m = measure(&p, &b);
        (b, m)
    }

    #[test]
    fn a_loaders_bits_behind_the_roms_pilot_measure_as_its_halves() {
        // Down to 425 T a half, under any 0 pair the ROM loads at every phase.
        for (zero, one) in [(564, 1129), (550, 1100), (475, 950), (425, 850)] {
            let (b, m) = measured(&block(2400, [667, 735], zero, one, &bytes(300)));
            assert!(b.data.iter().all(|&v| v == 0), "the ROM reads the bits as 0s");
            let want =
                Measured { pilot: 2168.0, sync1: 667.0, sync2: 735.0, zero: zero as f64, one: one as f64 };
            assert_eq!(m, Some(want));
        }
    }

    #[test]
    fn a_merged_half_wave_and_a_click_move_neither_median() {
        let mut v = block(2400, [667, 735], 564, 1129, &bytes(300));
        // Three halves merged into one where a lobe was lost, and a click, a pulse of the other
        // level, inside a 1 bit's half: each takes or adds two edges.
        let at = 1 + 2400 + 2;
        let merged: u64 = v[at + 100..at + 103].iter().sum();
        v.splice(at + 100..at + 103, [merged]);
        assert_eq!(v[at + 8], 1129);
        v.splice(at + 8..at + 9, [300, 60, 769]);
        let (_, m) = measured(&v);
        assert_eq!(m.map(|m| (m.zero, m.one)), Some((564.0, 1129.0)));
    }

    #[test]
    fn a_click_inside_a_rom_block_measures_nothing() {
        // A click, a pulse of the other level, at every place inside the first halves of a ROM
        // block's bits: the two pairs it leaves shorter than a bit are no class.
        let rom = block(2400, [667, 735], 855, 1710, &bytes(300));
        let at = 1 + 2400 + 2;
        for k in 0..16 {
            let h = rom[at + k];
            for x in (50..h).step_by(100) {
                for c in (20..400).step_by(80).filter(|&c| x + c < h) {
                    let mut v = rom.clone();
                    v.splice(at + k..at + k + 1, [x, c, h - x - c]);
                    assert_eq!(measured(&v).1, None, "half {k}, {x} and {c}");
                }
            }
        }
    }

    #[test]
    fn fewer_than_a_bytes_pairs_measure_nothing() {
        let (b, m) = measured(&block(2400, [667, 735], 564, 1129, &bytes(300)));
        assert!(m.is_some());
        let p = from_tstates(&block(2400, [667, 735], 564, 1129, &bytes(1)));
        let short = RawBlock { end: b.sync.unwrap().1 + 1 + 14, ..b };
        assert_eq!(measure(&p[..short.end], &short), None, "7 pairs");
        assert!(measure(&p[..short.end + 2], &short).is_some(), "8 pairs");
    }

    #[test]
    fn one_class_of_half_wave_measures_nothing() {
        for data in [vec![0x00; 40], vec![0xFF; 40]] {
            let (_, m) = measured(&block(2400, [667, 735], 564, 1129, &data));
            assert_eq!(m, None);
        }
        // Two classes 1.6 apart are one; a hair over 1.6 are two.
        assert_eq!(measured(&block(2400, [667, 735], 700, 1120, &bytes(300))).1, None);
        assert!(measured(&block(2400, [667, 735], 700, 1121, &bytes(300))).1.is_some());
    }

    #[test]
    fn a_one_pair_from_the_bottom_of_the_roms_band_on_counts_behind_0s_no_rom_saver_writes() {
        // 2 × 1,239 = 2,478 T, the bottom of the band: under it the ROM reads a pair as a 0 at
        // every phase, from it on by the phase, and over the band as a 1.
        assert_eq!(ZERO_PAIR_MOST, 2478.0);
        const { assert!(ZERO_PAIR_MOST < ONE_ABOVE) };
        for one in [1238, 1239, 1250, 1459] {
            let (b, m) = measured(&block(2400, [667, 735], 564, one, &bytes(300)));
            assert_eq!(m.map(|m| (m.zero, m.one)), Some((564.0, f64::from(one as u32))), "{one}");
            if one < 1239 {
                assert!(b.data.iter().all(|&v| v == 0));
            }
        }
        // Behind 0 bits as long as the ROM's saver's that hiss shortened, 1,517.6 T a pair, or
        // the saver's own, the bits over the band are the ROM's to read.
        assert_eq!(ROM_ZERO_PAIR_LEAST, 1517.625);
        assert!(measured(&block(2400, [667, 735], 758, 1600, &bytes(300))).1.is_some());
        for (zero, one) in [(759, 1600), (855, 1710)] {
            assert_eq!(measured(&block(2400, [667, 735], zero, one, &bytes(300))).1, None, "{zero}");
        }
        // At a slower speed both bounds scale with it.
        let slow: Vec<u64> =
            block(2400, [667, 735], 564, 1239, &bytes(300)).iter().map(|t| t * 11 / 10).collect();
        assert!(measured(&slow).1.is_some());
        let slow: Vec<u64> =
            block(2400, [667, 735], 855, 1710, &bytes(300)).iter().map(|t| t * 11 / 10).collect();
        assert_eq!(measured(&slow).1, None);
    }

    #[test]
    fn a_1_bit_three_times_its_0_or_more_measures_nothing() {
        // Its pair is as long as a lost lobe's among the 0s, three 0 halves and a 1 half: a pilot
        // half of 2,194 T split into 476 and 1,715 T pairs so.
        for (one, measures) in [(1427, true), (1428, false), (1715, false)] {
            let (_, m) = measured(&block(2400, [667, 735], 476, one, &bytes(300)));
            assert_eq!(m.is_some(), measures, "{one}");
        }
        // The widest a saver writes, 2.38 times its 0, is measured.
        assert!(measured(&block(2400, [667, 735], 615, 1461, &bytes(300))).1.is_some());
    }

    #[test]
    fn a_first_sync_pulse_the_roms_loop_takes_for_pilot_is_the_sync_pairs_first() {
        // A first sync pulse past the ROM's 1,048 T, under the pilot by more than hiss moves a half,
        // with a short second: the ROM takes the second for its first sync pulse and the first data
        // half for its second. Runs of equal bits pair into two classes half a bit out as well.
        let runs = [bytes(300), vec![0x0F; 300], [0x00, 0xFF].repeat(150)];
        for ((sync, zero, one), data) in
            [([1050, 403], 571, 1144), ([1368, 241], 625, 1250), ([1050, 525], 576, 1121)]
                .into_iter()
                .flat_map(|t| runs.iter().map(move |d| (t, d)))
        {
            let (b, m) = measured(&block(2400, sync, zero, one, data));
            assert_eq!(b.sync.map(|(at, _)| at), Some(1 + 2400 + 1), "the ROM's sync loop, {sync:?}");
            let want = Measured {
                pilot: 2168.0,
                sync1: f64::from(sync[0] as u32),
                sync2: f64::from(sync[1] as u32),
                zero: f64::from(zero as u32),
                one: f64::from(one as u32),
            };
            assert_eq!(m, Some(want));
            // The scheme's sync loop takes it, and reads the bits from behind the pair.
            let s = m.unwrap().scheme();
            assert!(!s.pilot_pulse(f64::from(sync[0] as u32)) && s.pilot_pulse(2168.0 * 0.9));
            // The block is written with the pair the other way round.
            assert_eq!(m.unwrap().written_sync(), (want.sync2, want.sync1));
        }
        // A pulse within the hiss of the pilot's half is pilot, and the pair the ROM took stands:
        // a sync of 2,068 / 2,386 T, taken for pilot, leaves the first bit's halves as its sync.
        let (_, m) = measured(&block(2400, [2068, 2386], 582, 1164, &bytes(300)));
        assert_eq!(m.map(|m| (m.sync1, m.sync2)), Some((582.0, 582.0)));
        // The ROM's own first sync pulse is the sync loop's, and the scheme's window the ROM's.
        let (_, m) = measured(&block(2400, [667, 735], 564, 1129, &bytes(300)));
        assert_eq!(m.unwrap().scheme().sync_most_reads, ROM.sync_most_reads);
        assert_eq!(m.unwrap().written_sync(), (667.0, 735.0));
    }

    #[test]
    fn a_short_last_pilot_pulse_in_front_of_the_roms_own_sync_is_pilot() {
        // The pilot's last pulse 1,900 T, under its half by more than hiss moves one: read as the
        // first sync pulse, the bits behind it would be half a bit out, and runs of equal bits
        // would still pair into two classes. The bits behind the ROM's own pair are in step.
        for data in [bytes(300), vec![0x0F; 300], [0x00, 0xFF].repeat(150)] {
            let mut v = block(2400, [667, 735], 564, 1129, &data);
            assert_eq!(v[2400], 2168);
            v[2400] = 1900;
            let (b, m) = measured(&v);
            assert_eq!(b.sync.map(|(at, _)| at), Some(1 + 2400), "the ROM's sync loop");
            let want = Measured { pilot: 2168.0, sync1: 667.0, sync2: 735.0, zero: 564.0, one: 1129.0 };
            assert_eq!(m.map(|m| Measured { pilot: 2168.0, ..m }), Some(want), "{:02X?}", &data[..2]);
        }
    }

    #[test]
    fn the_scheme_is_the_roms_bit_loop_at_the_measured_pace_whatever_the_speed() {
        let (_, m) = measured(&block(2400, [667, 735], 564, 1129, &bytes(300)));
        let s = m.unwrap().scheme();
        let k = (564.0 + 1129.0) / (855.0 + 1710.0);
        assert!((s.one_above - k * ONE_ABOVE).abs() < 1e-9);
        assert!((s.bit_timeout(1) - k * ROM.bit_timeout(1)).abs() < 1e-9);
        assert!((s.bit_timeout(0) - k * ROM.bit_timeout(0)).abs() < 1e-9);
        assert_eq!((s.zero, s.one), (k * 855.0, k * 1710.0));
        assert_eq!((s.pilot, s.sync1, s.sync2, s.leader_c, s.sync_c), (2168.0, 667.0, 735.0, 895.0, 458.0));
        assert!(!s.headers && !s.checksum && !s.whole_bytes);
        // A tape 10% slow: the leader measures the speed, and the pace against it is the same.
        let slow: Vec<u64> =
            block(2400, [667, 735], 564, 1129, &bytes(300)).iter().map(|t| t * 11 / 10).collect();
        let (b, m) = measured(&slow);
        assert!((ROM.speed(b.pilot_half).0 - 1.1).abs() < 1e-3);
        let t = m.unwrap().scheme();
        assert!((t.one_above / s.one_above - 1.0).abs() < 1e-3, "{} against {}", t.one_above, s.one_above);
        assert!((t.bit_most / s.bit_most - 1.0).abs() < 1e-3);
    }
}
