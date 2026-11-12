// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! SpeedLock's loops run at every phase (`common::speedlock`): each bound the loaders take,
//! reproduced from a loop's counters and the delays read off one of its bounds, and the constants
//! `loaders::speedlock` holds checked against the loops. A loop is held to ending on the edge it
//! should: a pair two edges inside one read vanishes, and the pair behind it stands in for it.

mod common;

use common::speedlock::{
    self as oracle, behind_burst, bit, burst_half, marker, mid_sync, train, Behind, Edges, Pair,
};
use tapeti_decode::loaders::speedlock::{
    Count, Tone, BURST_CP, BURST_HALF, CLICK, CLICKING, CLICK_CP, LEADER, LEADER_CP, LEADER_PAIRS, MARKERS,
    MID_SYNC, MID_SYNC_BYTES, MID_SYNC_CP, MID_SYNC_HALVES, MID_SYNC_LEN, PILOT, READ, SCHEMES, SHORT_TONES,
    TONES,
};

/// The level behind a loop: longer than any count.
const TAIL: f64 = 1_000_000.0;

/// A pair of `pair` T-states split as evenly as it goes.
fn split(pair: f64) -> [f64; 2] {
    [(pair / 2.0).floor(), (pair / 2.0).ceil()]
}

/// Whether `ok` holds at all 54 phases.
fn every(ok: impl Fn(f64) -> bool) -> bool {
    (0..54).all(|p| ok(f64::from(p)))
}

/// The last value from `from`, a T-state at a time by `step`, at which `ok` holds at every
/// phase, contiguous from `from`.
fn bound(from: f64, step: f64, ok: impl Fn(f64, f64) -> bool) -> f64 {
    assert!(every(|p| ok(from, p)), "{from}: the nominal holds");
    let mut x = from;
    while x + step >= 1.0 && every(|p| ok(x + step, p)) {
        x += step;
    }
    x
}

/// The bits of `bytes`, `n` of them, first bit first.
fn bits(bytes: &[u8], n: usize) -> Vec<bool> {
    bytes.iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1)).take(n).collect()
}

#[test]
fn the_pair_behind_a_burst_is_a_click_to_4942_t_and_the_trains_end_to_9478_t() {
    let behind = |pair: f64, phase: f64| {
        let [a, b] = split(pair);
        behind_burst(&mut Edges::at(&[PILOT, a, b, TAIL], phase))
    };
    let is = |what: Behind| move |pair: f64, phase: f64| behind(pair, phase) == what;
    let click = 2.0 * 715.0;
    let end = 2.0 * 3153.0;
    assert_eq!(bound(click, -1.0, is(Behind::Click)), 572.0);
    assert_eq!(bound(click, 1.0, is(Behind::Click)), 4942.0);
    assert_eq!(bound(end, -1.0, is(Behind::End)), 4996.0);
    assert_eq!(bound(end, 1.0, is(Behind::End)), 9478.0);
    assert_eq!(bound(20_000.0, -1.0, is(Behind::Fails)), 9532.0);
    // The constants say the same: a band of a read between a click and the end, and between the
    // end and a failed load.
    assert_eq!(CLICK.least(), 572.0);
    assert_eq!([CLICK.to(CLICK_CP), CLICK.to(CLICK_CP) + READ], [4942.0, 4996.0]);
    assert_eq!([CLICK.most(), CLICK.most() + READ], [9478.0, 9532.0]);
}

#[test]
fn a_burst_half_is_pilot_from_1009_t_to_3655_t_and_too_short_to_955_t() {
    let half = |t: f64, phase: f64| burst_half(&mut Edges::at(&[PILOT, t, TAIL], phase));
    assert_eq!(bound(PILOT, -1.0, |t, p| half(t, p) == Some(true)), 1009.0);
    assert_eq!(bound(PILOT, 1.0, |t, p| half(t, p) == Some(true)), 3655.0);
    assert_eq!(bound(715.0, 1.0, |t, p| half(t, p) == Some(false)), 955.0);
    assert_eq!(bound(20_000.0, -1.0, |t, p| half(t, p).is_none()), 3709.0);
    // The constants say the same, a band of a read at either end.
    assert_eq!([BURST_HALF.to(BURST_CP), BURST_HALF.to(BURST_CP) + READ], [955.0, 1009.0]);
    assert_eq!([BURST_HALF.most(), BURST_HALF.most() + READ], [3655.0, 3709.0]);
}

#[test]
fn a_mid_sync_0_is_a_pair_of_410_to_2763_t_and_a_1_one_of_2817_to_4707_t() {
    let pattern = bits(&MID_SYNC_BYTES, MID_SYNC_LEN);
    assert_eq!(pattern.iter().filter(|&&b| b).count(), 11);
    let (zero, one) = MID_SYNC_HALVES;
    // Bit `k`'s pair at `pair`, behind a block's last edge, a data 1 bit behind the mid-sync.
    let reads = |k: usize, pair: f64, phase: f64| {
        let mut h = vec![PILOT];
        for (i, &b) in pattern.iter().enumerate() {
            let half = if b { one } else { zero };
            h.extend(if i == k { split(pair) } else { [half, half] });
        }
        h.extend([1129.0, 1129.0, TAIL]);
        let mut e = Edges::at(&h, phase);
        mid_sync(&mut e).as_deref() == Some(&pattern[..]) && e.last() == 2 * MID_SYNC_LEN
    };
    for (k, &b) in pattern.iter().enumerate() {
        let nominal = 2.0 * if b { one } else { zero };
        let ok = |pair, phase| reads(k, pair, phase);
        let want = if b { [2817.0, 4707.0] } else { [410.0, 2763.0] };
        assert_eq!([bound(nominal, -1.0, ok), bound(nominal, 1.0, ok)], want, "bit {k}");
    }
    assert_eq!(MID_SYNC.least(), 410.0);
    assert_eq!([MID_SYNC.to(MID_SYNC_CP), MID_SYNC.to(MID_SYNC_CP) + READ], [2763.0, 2817.0]);
    assert_eq!(MID_SYNC.most(), 4707.0);
    // A data 1 of SpeedLock 1 to 5, a 2,258 T pair, reads as a 0 up to 22% slow.
    let data_one = 2.0 * SCHEMES[0].one;
    assert!(data_one * 1.22 <= MID_SYNC.to(MID_SYNC_CP) && data_one * 1.23 > MID_SYNC.to(MID_SYNC_CP));
}

/// The halves of a lead-in of `n` pilot halves behind the edge in front, `tones` behind it, then
/// the marker `111010` at 564 / 1,129 T.
fn lead_in(n: usize, front: &[f64], tones: &[f64]) -> Vec<f64> {
    let mut h = vec![PILOT];
    h.extend(front);
    h.extend(std::iter::repeat_n(PILOT, n));
    h.extend(tones);
    for b in [1, 1, 1, 0, 1, 0] {
        let half = if b == 1 { 1129.0 } else { 564.0 };
        h.extend([half, half]);
    }
    h.push(TAIL);
    h
}

fn written(tones: &[Tone]) -> Vec<f64> {
    tones.iter().flat_map(|t| [t.half, t.half]).collect()
}

/// Whether the lead-in and `tones` load from `halves` at `phase`, ending on the last tone's edge.
fn loads(halves: &[f64], tones: &[oracle::Tone], phase: f64) -> bool {
    let last = halves.len() - 1 - 12 - 1;
    train(&mut Edges::at(halves, phase), tones) == Some(last)
}

#[test]
fn each_tone_is_its_pair_inside_its_bounds_in_both_trains() {
    let long = [(583.0, 2072.0), (1825.0, 3337.0), (3229.0, 4849.0), (3229.0, 4849.0), (3229.0, 4849.0)];
    let long = [long.as_slice(), &[(1825.0, 3337.0), (606.0, 1933.0)]].concat();
    let short = [long[0], long[1], long[2], long[5], long[6]];
    for (name, oracle_tones, tones, want) in [
        ("long", &oracle::TONES[..], &TONES[..], &long[..]),
        ("short", &oracle::SHORT_TONES, &SHORT_TONES, &short),
    ] {
        let nominal = written(tones);
        for (k, t) in tones.iter().enumerate() {
            let ok = |pair: f64, phase: f64| {
                let mut v = nominal.clone();
                [v[2 * k], v[2 * k + 1]] = split(pair);
                loads(&lead_in(65, &[], &v), oracle_tones, phase)
            };
            let got = (bound(2.0 * t.half, -1.0, ok), bound(2.0 * t.half, 1.0, ok));
            assert_eq!(got, want[k], "{name} train, tone {k}");
            assert_eq!((t.least(), t.count.most()), want[k], "{name} train, tone {k}'s constants");
        }
    }
    // The fifth tones' pairs lie apart, so no train is both.
    assert!(SHORT_TONES[4].count.most() < TONES[4].least());
}

#[test]
fn the_lead_in_is_65_halves_and_a_bad_pair_counts_it_again() {
    let tones = written(&TONES);
    let at = |n: usize, front: &[f64]| {
        let h = lead_in(n, front, &tones);
        (every(|p| loads(&h, &oracle::TONES, p)), (0..54).any(|p| loads(&h, &oracle::TONES, f64::from(p))))
    };
    assert_eq!(2 * LEADER_PAIRS + 1, 65);
    assert_eq!(at(65, &[]), (true, true));
    assert_eq!(at(64, &[]), (false, false));
    // Ten halves of lead-in, then a pair too short for it: the count starts again behind it.
    let glitch: Vec<f64> = std::iter::repeat_n(PILOT, 10).chain([600.0, 600.0]).collect();
    assert_eq!(at(65, &glitch), (true, true));
    assert_eq!(at(64, &glitch), (false, false));
}

#[test]
fn a_marker_is_read_whole_at_the_width_its_seed_gives() {
    for m in MARKERS {
        let width = m.width() as usize;
        assert_eq!(marker(&bits(&[m.value << (8 - width)], width), m.seed), (m.value, width), "{m:?}");
    }
    assert_eq!(MARKERS.map(|m| m.width()), [5, 6, 7, 7, 7, 7, 7, 7, 8]);
    // A prefix of `7Ch` at five bits, and a ROM block's flag `FFh` read on from its sync at seven,
    // are no marker.
    let values = MARKERS.map(|m| m.value);
    assert!(!values.contains(&marker(&[true; 5], 0x08).0));
    assert!(!values.contains(&marker(&[true, true, true, true, true, true, false], 0x02).0));
}

#[test]
fn the_constants_are_the_loops() {
    assert_eq!(READ, oracle::READ);
    let same = |a: Count, b: oracle::Pair| (a.first, a.second, a.from) == (b.first, b.second, b.from);
    assert!(same(CLICK, oracle::CLICK) && CLICK_CP == oracle::CLICK_CP);
    assert_eq!(
        (BURST_HALF.first, BURST_HALF.from, BURST_CP),
        (oracle::BURST_FIRST, oracle::BURST_FROM, oracle::BURST_CP)
    );
    assert!(same(MID_SYNC, oracle::MID_SYNC) && MID_SYNC_CP == oracle::MID_SYNC_CP);
    assert!(same(LEADER, oracle::LEADER) && LEADER_CP == oracle::LEADER_CP);
    assert_eq!(LEADER_PAIRS, oracle::LEADER_PAIRS);
    for (a, b) in TONES.iter().zip(oracle::TONES).chain(SHORT_TONES.iter().zip(oracle::SHORT_TONES)) {
        assert!(same(a.count, b.pair) && a.cp == b.cp, "{a:?}");
    }
}

/// What `pair` and `cp` read of a pair of `t` T-states behind the edge in front, at `phase`.
fn data_bit(p: Pair, cp: u8, t: f64, phase: f64) -> Option<bool> {
    let [a, b] = split(t);
    bit(&mut Edges::at(&[PILOT, a, b, TAIL], phase), p, cp)
}

#[test]
fn a_clicking_data_bit_is_a_0_to_1641_t_and_a_1_from_1695_t_to_3801_t() {
    let is = |want: Option<bool>| {
        move |t: f64, phase: f64| data_bit(oracle::DATA, oracle::DATA_CP, t, phase) == want
    };
    let (zero, one) = (2.0 * CLICKING.zero, 2.0 * CLICKING.one);
    assert_eq!([bound(zero, -1.0, is(Some(false))), bound(zero, 1.0, is(Some(false)))], [417.0, 1641.0]);
    assert_eq!([bound(one, -1.0, is(Some(true))), bound(one, 1.0, is(Some(true)))], [1695.0, 3801.0]);
    assert_eq!(bound(5000.0, -1.0, is(None)), 3855.0);
    // A mid-sync's 1 pair, as written, is a 1 to the data loop.
    assert!(every(|p| data_bit(oracle::DATA, oracle::DATA_CP, 2.0 * MID_SYNC_HALVES.1, p) == Some(true)));
    // The marker loop's bands are the data loop's, its counter running out 20 reads later.
    let marker_is =
        |want| move |t: f64, phase: f64| data_bit(oracle::MARKER_BIT, oracle::MARKER_CP, t, phase) == want;
    assert_eq!(bound(zero, 1.0, marker_is(Some(false))), 1641.0);
    assert_eq!(
        [bound(one, -1.0, marker_is(Some(true))), bound(one, 1.0, marker_is(Some(true)))],
        [1695.0, 4881.0]
    );
}

/// The longest pair `p` and `cp` read as a 0 at every phase, and the longest read at all.
fn bands(p: Pair, cp: u8) -> (f64, f64) {
    let count = Count { first: p.first, second: p.second, from: p.from };
    (count.to(cp), count.most())
}

#[test]
fn the_clicking_scheme_is_its_loop() {
    let (zero_to, most) = bands(oracle::DATA, oracle::DATA_CP);
    assert_eq!(
        (CLICKING.bit_c, CLICKING.read),
        (zero_to - READ * f64::from(oracle::DATA_CP - oracle::DATA.from), READ)
    );
    assert_eq!(CLICKING.bit_most, f64::from(0xFF - oracle::DATA.from));
    // The threshold is the mid-byte band's middle, and inside every position's band of both forms
    // of the loop: mid-byte, a byte's first bit, the first byte's first bit; and the marker's.
    assert_eq!(CLICKING.one_above, zero_to + READ / 2.0);
    let firsts = [oracle::DATA_BYTE, oracle::DATA_FIRST_BYTE].concat();
    let data =
        std::iter::once(oracle::DATA).chain(firsts.iter().map(|&first| Pair { first, ..oracle::DATA }));
    let marker = oracle::MARKER_FIRST.iter().map(|&first| Pair { first, ..oracle::MARKER_BIT });
    for (p, cp) in data.map(|p| (p, oracle::DATA_CP)).chain(marker.map(|p| (p, oracle::MARKER_CP))) {
        let zero_to = bands(p, cp).0;
        assert!(CLICKING.one_above >= zero_to && CLICKING.one_above < zero_to + READ, "{p:?}");
    }
    // The run-out is the loop's at each position of the first form.
    for (bit, first) in [
        (1, oracle::DATA.first),
        (0, oracle::DATA_FIRST_BYTE[0]),
        (8, oracle::DATA_BYTE[0]),
        (16, oracle::DATA_BYTE[0]),
    ] {
        assert_eq!(
            CLICKING.bit_timeout(bit),
            bands(Pair { first, ..oracle::DATA }, oracle::DATA_CP).1,
            "bit {bit}"
        );
    }
    assert_eq!(most, 3801.0);
}

#[test]
fn the_composite_data_loops_bounds_are_stand_ins_at_the_saved_pairs_midpoint() {
    // A 1 above the midpoint of the 0 and 1 pairs, the loop run out as far above the 1 pair.
    for (s, above, out) in [(&SCHEMES[0], 1693.5, 2822.5), (&SCHEMES[1], 2142.9, 3571.5)] {
        assert!((s.one_above - above).abs() < 1e-9, "{}", s.one_above);
        for bit in 0..17 {
            assert!((s.bit_timeout(bit) - out).abs() < 1e-9, "{}", s.bit_timeout(bit));
        }
    }
}
