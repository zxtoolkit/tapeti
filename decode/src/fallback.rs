// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The fallback: a segment of pulses no reader took, sorted into what is signal and what is
//! the gap around it.
//!
//! Signal is a burst shaped like a block, a tone with a payload behind it, which whatever loader
//! made it can still read, or a block's bits, with no tone in front, the rest of a block that did
//! not read (`bits_in`), or behind a pilot the ROM locks on, a block that did not read
//! (`burst_behind`): it goes into a CSW block on the grid it came on, every pulse as it is. The
//! rest loads as a gap on every machine: blank tape (pulses the edge detector found quiet),
//! segments with no edge for longer than any block holds, and bursts with none of those, such as
//! clicks, hum, hiss or an orphaned pilot tone. It plays as the pause it lasts.

use crate::capture::csw_of_runs;
use crate::framing::{Scheme, BYTE_PULSES, GLITCH_MOST, LEADER_PAIRS, ROM, SHORT_LEADER_PAIRS};
use crate::pulses::Pulse;
use std::ops::Range;
use tapeti_core::audio::TSTATES_PER_SEC;
use tapeti_core::types::{Block, RomTimings};

/// A pulse longer than this is a gap, whatever it holds: 18.7 ms, the longest pulse a TZX block
/// stores. From below, the longest segment without an edge inside a block the ROM loads is a
/// pilot pair at its timeout, 6,710 T. From above, the edge detector takes 20 ms under its slicing level
/// for silence and goes idle (`IDLE_AFTER_MS`).
const LONGEST_SIGNAL_PULSE: f64 = 65535.0;

/// A burst is block-shaped when it holds a tone of this many pulses with as many faster ones
/// somewhere behind it.
///
/// From above, every loader but Dinaload writes 65 half-waves or more in front of a block;
/// Dinaload's sub-blocks lie behind 11 to 23 (`crate::loaders::dinaload::opens_group`). From
/// below, a dropout can break a
/// pilot the tape held whole, and the run behind the break must still be a tone; a fragment of
/// a dozen is not. 32 is chosen between.
pub const TONE_RUN: usize = 32;

/// The pulses of a tone lie within ±10% of some mean: the longest at most 1.1 / 0.9 of the
/// shortest. Under the ROM's pilot against its own 1 bits (2,168 T against 1,710 T, 1.27), so a
/// tone does not run on into its payload; the windows slide, so a tone that drifts slowly stays
/// one.
pub(crate) const TONE_SPREAD: f64 = 1.1 / 0.9;

/// A payload's pulses are under this share of the tone's mean. Every loader's data is well under
/// its pilot, the ROM's 1 bits closest at 0.79 of it; a wobbling orphan tone falls under 0.9
/// only for moments, never for [`TONE_RUN`] pulses in a row. Behind a ROM pilot, 32 pulses of
/// 1,900 T (under 1,951 T) are a payload and 32 of 2,000 T a second tone.
const PAYLOAD_SHARE: f64 = 0.9;

/// One part of a segment, as a range of its pulses.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    /// Plays as a pause of its length.
    Gap(Range<usize>),
    /// Kept as it is.
    Signal(Range<usize>),
}

/// `segment` in gaps and signal, in order, with no two parts of one kind side by side.
///
/// The first `keep` pulses and the last `tail` are signal whatever they are, and a burst is signal
/// where it is block-shaped (`block_shaped`) or `bits` says it holds a block's bits (`bits_in`,
/// with a pilot in front of them or none).
pub fn sort(segment: &[Pulse], keep: usize, tail: usize, bits: impl Fn(&[Pulse]) -> bool) -> Vec<Part> {
    let gap = |p: &Pulse| !signal(p);
    let mut parts = Vec::new();
    let mut push = |part: Part| match (parts.last_mut(), part) {
        (Some(Part::Gap(r)), Part::Gap(n)) | (Some(Part::Signal(r)), Part::Signal(n)) => r.end = n.end,
        (_, part) => parts.push(part),
    };
    let keep = keep.min(segment.len());
    let tail = segment.len() - tail.min(segment.len() - keep);
    if keep > 0 {
        push(Part::Signal(0..keep));
    }
    let mut i = keep;
    while i < tail {
        let start = i;
        if gap(&segment[i]) {
            while i < tail && gap(&segment[i]) {
                i += 1;
            }
            push(Part::Gap(start..i));
            continue;
        }
        while i < tail && !gap(&segment[i]) {
            i += 1;
        }
        let burst = &segment[start..i];
        push(if block_shaped(burst) || bits(burst) { Part::Signal(start..i) } else { Part::Gap(start..i) });
    }
    if tail < segment.len() {
        push(Part::Signal(tail..segment.len()));
    }
    parts
}

/// Whether a pulse can be signal: not blank tape, and no longer than a block holds.
pub(crate) fn signal(p: &Pulse) -> bool {
    !p.quiet && p.tstates <= LONGEST_SIGNAL_PULSE
}

/// The first run in `gap` of pilot the ROM's leader loop locks on, [`LEADER_PAIRS`] pairs in a
/// row and as many more as follow at their pace ([`PILOT_PACE`]), as a range of its pulses. The
/// leader loop's window is wider than a pilot: it takes a 1 bit's pair too, and the pairs of many
/// a block's bits after treble loss has merged them.
pub(crate) fn rom_pilot(gap: &[Pulse]) -> Option<Range<usize>> {
    let pair = |k: usize| gap[k].tstates + gap[k + 1].tstates;
    (0..2).find_map(|phase| {
        let mut from = phase;
        let mut k = phase;
        while k + 1 < gap.len() {
            if !ROM.leader_pair(pair(k), false) {
                k += 2;
                from = k;
                continue;
            }
            k += 2;
            if k - from >= 2 * LEADER_PAIRS {
                let pace = gap[from..k].iter().map(|p| p.tstates).sum::<f64>() / (k - from) as f64 * 2.0;
                while k + 1 < gap.len() && (pair(k) - pace).abs() <= PILOT_PACE * pace {
                    k += 2;
                }
                return Some(from..k);
            }
        }
        None
    })
}

/// Whether `gap` holds a pilot tone broken into pieces the ROM's leader loop never locks on: runs
/// of [`SHORT_LEADER_PAIRS`] leader pairs or more in a row, at one pace ([`PILOT_PACE`]), that
/// between them hold its [`LEADER_PAIRS`] pairs inside the time of the shortest pilot the saver
/// writes, a data block's; a run reaching past that time counts the part inside it. A run of
/// [`rom_pilot`]'s is one.
///
/// Hiss as loud as the tape breaks a pilot every few dozen pairs, splitting a half into two or
/// merging two, and the leader loop starts again at each break: the tape's pilot is heard, and
/// no Spectrum locks on it. A run is counted once over both phases of the pairs, since a break of
/// an odd number of pulses carries the pilot to the other phase. Hiss alone makes no such run:
/// its crossings come far closer than a pilot's, and the leader loop's window, 43 reads and
/// more a pair, holds none of its pairs sixteen times in a row.
pub(crate) fn pilot_in_pieces(gap: &[Pulse]) -> bool {
    let pair = |k: usize| gap[k].tstates + gap[k + 1].tstates;
    // Each run at either phase, its pulses and its mean pair.
    let mut runs: Vec<(Range<usize>, f64)> = Vec::new();
    for phase in 0..2 {
        let mut k = phase;
        while k + 1 < gap.len() {
            let from = k;
            while k + 1 < gap.len() && ROM.leader_pair(pair(k), false) {
                k += 2;
            }
            if k - from >= 2 * SHORT_LEADER_PAIRS {
                let pace = gap[from..k].iter().map(|p| p.tstates).sum::<f64>() / (k - from) as f64 * 2.0;
                runs.push((from..k, pace));
            }
            k = k.max(from + 2);
        }
    }
    runs.sort_by_key(|(r, _)| r.start);
    // The T-states from the gap's start to each pulse.
    let at: Vec<f64> = std::iter::once(0.0)
        .chain(gap.iter().scan(0.0, |t, p| {
            *t += p.tstates;
            Some(*t)
        }))
        .collect();
    runs.iter().enumerate().any(|(i, (first, pace))| {
        let span = f64::from(RomTimings::PILOT_DATA) * pace / 2.0;
        // The first pulse that starts past the span.
        let limit = at.partition_point(|&t| t - at[first.start] <= span);
        let (mut covered, mut reach) = (0, first.start);
        for (r, p) in &runs[i..] {
            if r.start >= limit {
                break;
            }
            if (p - pace).abs() > PILOT_PACE * pace {
                continue;
            }
            covered += r.end.min(limit).saturating_sub(r.start.max(reach));
            reach = reach.max(r.end);
        }
        covered >= 2 * LEADER_PAIRS
    })
}

/// How far a pilot's pair may lie from the mean of its pairs: 15%, between a pilot's last pairs
/// as it fades into a recording's end (seen to stray 10% to 20%) and a 1 bit's pair, 21% under a
/// pilot pair.
pub(crate) const PILOT_PACE: f64 = 0.15;

/// Whether behind `pilot`, a run of [`rom_pilot`] in `gap`, lies the signal of a block that did
/// not read ([`bits_in`] at the pilot's speed).
///
/// A pilot alone says no block was lost: a recording that starts inside one, or ends inside one
/// as the next program's pilot fades, or a block cut by a hole in its pilot and read from what
/// follows the hole, leaves a pilot and at most fragments of it behind in the gap. A block that
/// fades under the edge detector's minimum level leaves the same, and so does a pilot with no block
/// behind it on the tape; the pulses cannot tell them apart ([`crate::entry::Finding::Collapsed`]
/// names the pilot). A pair at the pilot's pace, such as the rest of a pilot behind a hole or its
/// last pairs as it fades, neither counts nor breaks the run. Such a burst is `crate::entry::Loss::Pilot`.
pub(crate) fn burst_behind(gap: &[Pulse], pilot: Range<usize>) -> bool {
    let half = gap[pilot.clone()].iter().map(|p| p.tstates).sum::<f64>() / pilot.len() as f64;
    bits_in(&gap[pilot.end..], &ROM, half)
}

/// Whether `pulses` hold the signal of a block's bits: at least a flag and a checksum of pairs
/// `scheme`'s bit loop reads as bits at the speed a pilot half-wave of `half` T-states measures,
/// [`BYTE_PULSES`] pairs in a row at either phase, none of them a gap.
///
/// A bit is a pair the bit loop takes before it runs out ([`crate::framing::Scheme::bit_timeout`])
/// and longer than [`GLITCH_MOST`] twice, half the shortest 0 bit's pair the ROM loads: treble loss
/// that merges a block's halves moves its edges but keeps its pairs about a bit long, where the
/// tone of a motor or a deck's noise behind a pilot that a recording ends inside keeps pairs
/// longer, and hiss shorter, than any bit. A pair at the pilot's pace ([`PILOT_PACE`]) is a tone,
/// which the bit loop reads as 1 bits, and neither counts nor breaks the run.
pub(crate) fn bits_in(pulses: &[Pulse], scheme: &Scheme, half: f64) -> bool {
    let speed = scheme.speed(half);
    let bit = |pair: f64| pair > speed.of(2.0 * GLITCH_MOST) && pair <= speed.of(scheme.bit_timeout(1));
    (0..2).any(|phase| {
        let mut run = 0;
        for k in (phase..pulses.len().saturating_sub(1)).step_by(2) {
            let (a, b) = (&pulses[k], &pulses[k + 1]);
            let pair = a.tstates + b.tstates;
            if !signal(a) || !signal(b) || !bit(pair) {
                run = 0;
            } else if (pair - 2.0 * half).abs() > PILOT_PACE * 2.0 * half {
                run += 1;
                if run >= BYTE_PULSES {
                    return true;
                }
            }
        }
        false
    })
}

/// Whether `burst` holds a tone of [`TONE_RUN`] pulses followed, anywhere after it, by as many
/// in a row under [`PAYLOAD_SHARE`] of its mean.
pub(crate) fn block_shaped(burst: &[Pulse]) -> bool {
    let w = TONE_RUN;
    if burst.len() < 2 * w {
        return false;
    }
    let tight = |win: &[Pulse]| {
        let (lo, hi) =
            win.iter().fold((f64::INFINITY, 0.0f64), |(lo, hi), p| (lo.min(p.tstates), hi.max(p.tstates)));
        hi <= lo * TONE_SPREAD
    };
    let mut k = 0;
    while k + w <= burst.len() {
        if !tight(&burst[k..k + w]) {
            k += 1;
            continue;
        }
        // The tone runs on while the window, slid a pulse at a time, stays tight.
        let mut q = k;
        while q + 1 + w <= burst.len() && tight(&burst[q + 1..q + 1 + w]) {
            q += 1;
        }
        let tone = &burst[k..q + w];
        let fast = PAYLOAD_SHARE * tone.iter().map(|p| p.tstates).sum::<f64>() / tone.len() as f64;
        let mut run = 0;
        for p in &burst[q + w..] {
            run = if p.tstates < fast { run + 1 } else { 0 };
            if run >= w {
                return true;
            }
        }
        k = q + 1;
    }
    false
}

/// `pulses` in a CSW block at `grid_hz`, the rate of the source they came from, or `None` when
/// they round to nothing on it.
///
/// A player plays each pulse to an edge at its end, the first at the level it finds. Behind a
/// pause (`behind_pause`) the edge that ended it is the signal's first, and the half in front of
/// it lay at the pause's level, as a pilot's first half does (`Reading::add_pilot_pulse`):
/// a pulse as long as the first goes in front for it, or the block holds one edge too few and
/// every block behind it plays on the other level.
pub fn raw_signal(pulses: &[Pulse], behind_pause: bool, grid_hz: u32) -> Option<Block> {
    let scale = f64::from(grid_hz) / f64::from(TSTATES_PER_SEC);
    let run = |p: &Pulse| (p.tstates * scale).round().max(0.0) as u64;
    let runs: Vec<u64> = pulses.iter().map(run).collect();
    let lead = pulses.first().filter(|_| behind_pause).map(|p| run(p).max(1));
    runs.iter()
        .any(|&n| n > 0)
        .then(|| csw_of_runs(grid_hz, &lead.into_iter().chain(runs).collect::<Vec<_>>()))
}
