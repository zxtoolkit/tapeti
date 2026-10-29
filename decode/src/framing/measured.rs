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
/// the pair holding its first piece and the one holding the rest.
const CLICK_PAIRS: usize = 2;

/// A block's timings measured from its own pulses: the saver's half-waves, in T-states.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measured {
    /// Half a pilot pair, the mean of those the leader checked.
    pub pilot: f64,
    /// The two pulses the sync loop took, as they are.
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
pub fn measure(pulses: &[Pulse], b: &RawBlock) -> Option<Measured> {
    let (at, second) = b.sync?;
    let (sync1, _) = rom_pulse(pulses, at)?;
    let (sync2, start) = rom_pulse(pulses, second)?;
    let speed = ROM.speed(b.pilot_half);
    // A pair counts from [`GLITCH_MOST`], under which two pulses are a glitch the bit loop folds
    // into the half before them: savers write 0 bits shorter than any the ROM loads at every
    // phase (425 T a half).
    let (least, most) = (speed.of(GLITCH_MOST), speed.of(ZERO_PAIR_MOST));
    let mut bits = Bits::new(pulses, start, b.pilot_half, &ROM);
    let mut pairs = Vec::new();
    let mut bit = 0;
    // Pairs, not half-waves: one kind of edge late, as a worn head gives it, parts every bit's
    // halves without moving their sum, while a lost lobe or a click, which take or add two edges,
    // leave the pairs behind them in step.
    while let Some(pair) = bits.pair(bit, false) {
        // It counts to [`ZERO_PAIR_MOST`]. Over it lie a 1 bit the ROM reads as one, whose block is
        // the ROM's to read, and the pair holding a merged pulse, which would move the midpoint
        // past the 1 bits.
        if pair >= least && pair < most {
            pairs.push(pair);
        }
        bit += 1;
    }
    if pairs.len() < BYTE_PULSES / 2 {
        return None;
    }
    pairs.sort_by(f64::total_cmp);
    let mid = (pairs[0] + pairs[pairs.len() - 1]) / 2.0;
    let (short, long) = pairs.split_at(pairs.partition_point(|&t| t <= mid));
    // The shorter class must hold more than the pairs one click leaves shorter than a bit, which a
    // floor under the ROM's 0 pairs would otherwise take for a class of their own.
    if short.len() <= CLICK_PAIRS || long.is_empty() {
        return None;
    }
    let (zero, one) = (median(short) / 2.0, median(long) / 2.0);
    if one <= TWO_CLASSES * zero {
        return None;
    }
    Some(Measured { pilot: b.pilot_half, sync1, sync2, zero, one })
}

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
        let k = (self.zero + self.one) / ROM.speed(self.pilot).of(ROM.zero + ROM.one);
        Scheme {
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
    fn a_one_pair_at_the_bottom_of_the_roms_band_measures_nothing() {
        // 2 × 1,239 = 2,478 T, the bottom of the band: the ROM reads the pair as a 0 at every
        // phase only under it.
        assert_eq!(ZERO_PAIR_MOST, 2478.0);
        const { assert!(ZERO_PAIR_MOST < ONE_ABOVE) };
        assert_eq!(measured(&block(2400, [667, 735], 564, 1239, &bytes(300))).1, None);
        let (b, m) = measured(&block(2400, [667, 735], 564, 1238, &bytes(300)));
        assert!(b.data.iter().all(|&v| v == 0));
        assert_eq!(m.map(|m| m.one), Some(1238.0));
        // At a slower speed the band scales with it.
        let slow: Vec<u64> =
            block(2400, [667, 735], 564, 1239, &bytes(300)).iter().map(|t| t * 11 / 10).collect();
        assert!(measured(&slow).1.is_some());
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
