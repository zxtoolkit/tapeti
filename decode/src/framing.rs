// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Framing: standard blocks read from pulses as the 48K ROM's loader (`056B` to `0604`) reads
//! them, with its windows and nothing wider.
//!
//! The ROM counts how many times its 59 T-state sampling loop runs between two edges, giving
//! `c + 59 × reads` T-states, where `c` is the loop's other work: delay, edge search, calls,
//! returns and bookkeeping. An edge can fall anywhere in a 59 T band, so every limit here is the
//! band's low end: the counts are the ROM's, the T-states the plain sum. Past the leader, the
//! sync and bit windows scale with the tape's speed, measured from the leader's own pairs
//! ([`Speed`]). The windows are uncontended: on a 48K in the screen's lines a read can wait for
//! the ULA, widening every window by 2.6 to 4%, so these are the strictest a real machine applies.

mod measured;
mod merged;

pub use measured::{measure, Measured, TWO_CLASSES};
pub use merged::{ASK, DECIDE, WIDTH};

use crate::fallback::TONE_RUN;
use crate::proof::{self, Proof};
use crate::pulses::Pulse;
use std::sync::atomic::{AtomicBool, Ordering};
use tapeti_core::types::RomTimings;

/// How many pairs in a row the ROM's leader loop checks before it looks for the sync, behind the
/// one it takes unchecked ([`Scheme::leader_pairs`]).
pub const LEADER_PAIRS: usize = 256;

/// The fewest pairs a leader the ROM gives up on may hold and still be locked on.
///
/// The block behind such a leader stands only where it proves itself ([`next_block`]). The
/// count is a tone of `TONE_RUN` pulses, the run that makes a burst block-shaped. The ROM's 256
/// pairs, and the second it waits before them, are its guard against reading noise as a block;
/// a recording that starts inside a pilot, or a dropout that breaks one, leaves fewer pairs in
/// front of the sync, and the ROM loads nothing there. Where a scheme's lock checks more pairs than
/// the floor ([`Scheme::leader_pairs`]: the ROM's 256, BleepLoad's 100, ZetaLoad's 32), its saver's
/// pilots, 65 half-waves and more, lock whole and one that breaks between the two is cut short.
/// From below, a fragment of a dozen, which no loader above the floor loads, is no tone.
pub const SHORT_LEADER_PAIRS: usize = TONE_RUN / 2;

/// The fewest leader pairs behind which a block no ROM header asks for may stand on its checksum
/// alone ([`next_block`]).
///
/// A game's own copy of `LD-BYTES` may cut the ROM's wait and leader count and still write ROM
/// blocks, flag `0xFF` and a checksum: one patches its leader to 100 pairs behind a block of its
/// own that sets the length, so no ROM header is there to answer. Behind fewer pairs a checksum
/// is not enough: out of blank tape a 4-byte block reads with one that holds by chance, and under
/// flutter a block reads on into the next pilot by two bytes alike, which keep it.
pub const LOADER_LEADER_PAIRS: usize = 100;

/// How fast a block plays against the saver's own timing, from its leader: half the mean pilot
/// pair over the scheme's pilot half ([`Scheme::speed`]), 1.1 for a tape playing 10% slow.
///
/// The ROM's windows are counts of its sampling loop, so a tape off speed moves every pair
/// towards one side of a fixed threshold, and a pair at the edge of a window falls out of it. Once
/// the leader has locked, the sync and bit windows are scaled by the speed, as they would be in
/// a Spectrum whose clock ran as far off: the pilot is the tape's longest and steadiest signal,
/// and its 256 pairs are measured before any of it is read. The leader's own window cannot
/// follow the speed it measures and stays the loop's own, which for the ROM bounds the speed to
/// 0.78 to 1.55; so do the pilot pulses the sync loop takes and [`GLITCH_MOST`]. The ROM itself
/// reads only to about 1.47 slow, where a 0 bit's pair reaches the threshold. Measured on worn
/// renders, wow on a tape 15% to 30% off speed, or jitter on one 40% slow, reads with the scaling
/// and not without, and no distortion tried reads worse.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Speed(pub f64);

impl Speed {
    /// `t` T-states of the saver's timing at this speed.
    pub fn of(self, t: f64) -> f64 {
        self.0 * t
    }
}

/// The decision threshold: where a bit's pair stops being a 0 and becomes a 1.
///
/// A pair of 28 reads or more is a 1, and the first bit of a byte runs more instructions than the
/// others, so the threshold lies by position: above 2,481 T mid-byte, 2,478 T at a data byte's
/// first bit, 2,482 T at the first data byte's and 2,493 T at the flag's. Every band lies inside
/// 2,478 to 2,551 T, and any threshold there reads a pair as the ROM does wherever the ROM's verdict
/// does not turn on the phase. The threshold is one for every position, inside the mid-byte bits'
/// own band (2,481 to 2,540 T), where all but one in eight bits fall. A block is read with it
/// at its own [`Speed`].
pub const ONE_ABOVE: f64 = 2510.0;

/// The bottom of the ROM's threshold band: a pair under it reads as a 0 at every position and
/// every phase.
///
/// The lowest position's, a data byte's first bit ([`ONE_ABOVE`]). A block every pair of which
/// lies under it, at its own [`Speed`], is bytes of 0x00 to the ROM whatever the saver wrote: a
/// turbo loader's, read by timings measured from its own pulses ([`measure`]).
pub const ZERO_PAIR_MOST: f64 = 2478.0;

/// The top of the ROM's threshold band: a pair from it on reads as a 1 at every position and every
/// phase, the flag's first bit's ([`ONE_ABOVE`]).
///
/// A scheme whose 0 pair lies under [`ZERO_PAIR_MOST`] and whose 1 pair from here on writes bits
/// the ROM reads to the same bytes.
pub const ONE_PAIR_LEAST: f64 = 2552.0;

/// A loader's timings and the constants of its leader, sync and bit loops, as one scheme: what the readers
/// here read by.
///
/// The ROM's scheme is [`ROM`]. A loader that is the ROM's routine with other constants has a
/// scheme of its own and no other code: the three loops stay this module's, and each window is the
/// scheme's other work plus so many reads of its sampling loop ([`Scheme::after`]). A scheme's
/// windows are derived from its loop, never copied from another reader's: the counter a loop
/// starts at and the value it compares against give the read counts, and the loop's bounds at
/// every phase give its other work by position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scheme {
    /// The saver's pilot half-wave, in T-states.
    pub pilot: f64,
    /// The saver's first sync pulse.
    pub sync1: f64,
    /// The saver's second sync pulse.
    pub sync2: f64,
    /// The saver's 0 bit half-wave.
    pub zero: f64,
    /// The saver's 1 bit half-wave.
    pub one: f64,
    /// The T-states the sampling loop takes for each read: the unit every window of the three
    /// loops is counted in. The ROM's `LD-SAMPLE` takes 59; a copy with one instruction changed
    /// takes another.
    pub read: f64,
    /// The leader loop's other work for a pair of pulses, in T-states. A pair is pilot when it
    /// takes more than `leader_too_few` reads and at most `leader_most`
    /// ([`Scheme::leader_pair`]).
    pub leader_c: f64,
    /// Its other work for the first pair it checks, which enters the loop past the instructions
    /// that close it.
    pub leader_first_c: f64,
    /// A pair of this many reads or fewer is too short for pilot.
    pub leader_too_few: f64,
    /// The leader loop's counter runs out after this many reads.
    pub leader_most: f64,
    /// How many pairs in a row the leader loop checks before it looks for the sync, behind the one
    /// it takes unchecked: the ROM's 256 ([`LEADER_PAIRS`]), or the rounds a loader's own counter
    /// gives its copy of the loop, down to Dinaload's one. A leader that breaks short of them but
    /// past [`SHORT_LEADER_PAIRS`] is the short-leader path's; a count at or under that floor
    /// has no such path.
    pub leader_pairs: usize,
    /// The sync loop's other work behind a pulse it read itself. The loop reads one pulse at a
    /// time: a pulse of `sync_most_reads` reads or fewer is the first sync pulse, a longer one
    /// is more pilot, and at the read past `sync_timeout_reads` its counter runs out and the
    /// loader starts again ([`Scheme::pilot_pulse`]).
    pub sync_c: f64,
    /// Its other work for the first pulse it reads, straight out of the leader loop.
    pub sync_from_leader_c: f64,
    /// The most reads a first sync pulse takes.
    pub sync_most_reads: f64,
    /// The reads the sync loop's counter allows a pulse before it runs out.
    pub sync_timeout_reads: f64,
    /// The sync loop's other work for the second sync pulse.
    pub sync2_c: f64,
    /// The reads the second sync pulse has, less those the first took: it only has to arrive
    /// before the same counter runs out.
    pub sync2_share: f64,
    /// Where a bit's pair stops being a 0 and becomes a 1 ([`ONE_ABOVE`] for the ROM).
    pub one_above: f64,
    /// The reads the bit loop runs out after, when the load stops.
    pub bit_most: f64,
    /// The bit loop's other work at a bit inside a byte.
    pub bit_c: f64,
    /// Its other work at the first bit of a data byte from the second on.
    pub bit_c_byte: f64,
    /// Its other work at the first data byte's first bit.
    pub bit_c_first_byte: f64,
    /// Its other work at the flag's first bit.
    pub bit_c_flag: f64,
    /// The pairs the bit loop reads for each byte: the ROM's 8, or more where a loader reads a
    /// pair behind every byte and throws it away. The count says only which pair is a byte's
    /// first to the loop's counter ([`Scheme::bit_timeout`]); the pairs are read, and written,
    /// as they play, eight to a byte.
    pub pairs_per_byte: usize,
    /// The longest second half the last bit of a block of known length pairs with
    /// (`Bits::final_bit`): a 1 bit's half and 35% over it, which leaves out a player's 1 ms
    /// pause level, 3,500 T, standing in its place.
    pub second_half_most: f64,
    /// Whether the saver writes ROM headers: a block whose flag reads 0x00 is one and stops at
    /// its 19 bytes, a 0x00 behind them is a tape copier's, and the pilot a header carries is
    /// the ROM's longer one (`tone_start`). A turbo loader's blocks are none of that.
    pub headers: bool,
    /// The most half-waves the saver writes in a data block's pilot: the ROM's 3,223 (a header's
    /// 8,063 where `headers` and the flag say so). A break in a pilot is reached back over no
    /// further than that many (`tone_start`); a tone a saver writes in front of a shorter pilot,
    /// with a pause between, lies beyond it and is no part of the block.
    pub pilot_halves: u16,
    /// Whether the saver ends every block in the ROM's checksum, so that the bytes, flag
    /// included, XOR to zero: whole bytes that do prove where the block ends, and bits behind
    /// them are the boundary (`block_from`). A saver that writes none writes none over the bytes as
    /// read here, and its blocks end inside a byte as often as not, so bytes that XOR to 0 do so by
    /// chance.
    pub checksum: bool,
    /// Whether the loader reads its blocks in whole bytes of eight pairs and its saver writes
    /// nothing behind the last, so that bits past the last whole byte are the boundary even where no
    /// checksum says where the block ends (`block_from`).
    pub whole_bytes: bool,
}

/// The ROM's scheme.
///
/// `SA-LEADER`'s pilot, `SA-SYNC-1` and `SA-SYNC-2`, `SA-BIT-1`'s bits; `LD-SAMPLE` reads every
/// 59 T. The read counts and the other work are those of `LD-LEADER` (`0580`), `LD-SYNC` and
/// `LD-8-BITS`. The first leader pair checked comes in at `0580` and skips the loop's
/// `LD A,C6 … JR NZ`, 34 T less. The flag's first bit has 900 T of other work, and its counter
/// starts at `B0h` straight from the sync.
pub const ROM: Scheme = Scheme {
    pilot: 2168.0,
    sync1: 667.0,
    sync2: 735.0,
    zero: 855.0,
    one: 1710.0,
    read: 59.0,
    leader_c: 895.0,
    leader_first_c: 861.0,
    leader_too_few: 42.0,
    leader_most: 99.0,
    leader_pairs: LEADER_PAIRS,
    sync_c: 458.0,
    sync_from_leader_c: 464.0,
    sync_most_reads: 10.0,
    sync_timeout_reads: 54.0,
    sync2_c: 505.0,
    sync2_share: 53.0,
    one_above: ONE_ABOVE,
    bit_most: 79.0,
    bit_c: 888.0,
    bit_c_byte: 885.0,
    bit_c_first_byte: 889.0,
    bit_c_flag: 900.0,
    pairs_per_byte: 8,
    second_half_most: 2308.0,
    headers: true,
    pilot_halves: RomTimings::PILOT_DATA,
    checksum: true,
    whole_bytes: true,
};

impl Scheme {
    /// The speed a leader of pilot pairs whose halves average `pilot_half` T-states measures.
    pub fn speed(&self, pilot_half: f64) -> Speed {
        Speed(pilot_half / self.pilot)
    }

    /// The T-states of `reads` reads in a loop whose other work is `c`.
    pub const fn after(&self, c: f64, reads: f64) -> f64 {
        c + self.read * reads
    }

    /// Whether the leader loop takes `pair` T-states as a pilot pair; `first` for the first it
    /// checks.
    pub fn leader_pair(&self, pair: f64, first: bool) -> bool {
        let c = if first { self.leader_first_c } else { self.leader_c };
        pair > self.after(c, self.leader_too_few) && pair <= self.after(c, self.leader_most)
    }

    /// The longest pulse the sync loop still takes as pilot, on its usual path.
    pub const fn pilot_pulse_most(&self) -> f64 {
        self.after(self.sync_c, self.sync_timeout_reads)
    }

    /// Whether the sync loop, on its usual path, takes a pulse of `t` T-states as more pilot:
    /// longer than a sync pulse, before its counter runs out.
    pub fn pilot_pulse(&self, t: f64) -> bool {
        t > self.after(self.sync_c, self.sync_most_reads) && t <= self.pilot_pulse_most()
    }

    /// The longest pair the loop reads as the bit at `bit` (counted from the flag's first).
    ///
    /// Past it, the load stops. A decoder that does not know the length takes that as the
    /// block's end. A block is read with it at its own [`Speed`].
    pub fn bit_timeout(&self, bit: usize) -> f64 {
        let c = match (bit / self.pairs_per_byte, bit % self.pairs_per_byte) {
            (_, 1..) => self.bit_c,
            (0, 0) => self.bit_c_flag,
            (1, 0) => self.bit_c_first_byte,
            _ => self.bit_c_byte,
        };
        self.after(c, self.bit_most)
    }

    /// The most the two halves of a bit may differ and the bit be one a saver wrote: 1.5 of a
    /// 0 bit's halves, 1,282.5 T for the ROM, at a block's own [`Speed`].
    ///
    /// The saver writes both halves of a bit through the same delay loop, alike within a few T-states.
    /// A lobe the signal loses, such as a short one treble loss shrank or one a wander lifted off the
    /// line, merges three half-waves into one and sums its pair to a 1's or more, misreading two bits
    /// as one that the checksum passes one time in 256. The sum cannot tell such a pair but its halves
    /// can, since the merge puts a 0 bit's pair, 1,710 T, between them. The bound lies between how far
    /// a genuine bit's halves part from below, 957 T (a wander-lifted lobe), and from above, 1,543 T
    /// (the 0 bit's pair less three crossings' worth of hiss).
    pub fn asymmetric_halves(&self) -> f64 {
        1.5 * self.zero
    }

    /// The longest pair that is a bit a saver wrote, at its own speed, 3,847.5 T for the ROM: midway
    /// between a 1 bit's pair, 3,420 T, and 4,275 T, the shortest pair whose sum tells a lost lobe.
    ///
    /// That pair is the half a lost lobe merged, three halves of 0 bits, with the half of a 1
    /// beside it that the bit loop pairs it with: four of the saver's halves in one pair. Where one
    /// kind of edge also runs late, every pair's halves part, and those of such a pair can part
    /// less than [`Scheme::asymmetric_halves`] asks; its sum is still the four halves', which no
    /// bit holds. Four halves of 0 bits sum to a 1's (for a saver whose 1 is twice its 0) and are
    /// told by their halves alone. A 1 pair's two outer crossings, each moved by hiss as loud as
    /// the slicer reads through, lie well inside.
    pub fn merged_pair_least(&self) -> f64 {
        (2.0 * self.one + 3.0 * self.zero + self.one) / 2.0
    }
}

/// Whether the `TONE_RUN` pulses from `i` are a pilot tone, by pairs.
///
/// Each pulse is one the sync loop takes for more pilot ([`Scheme::pilot_pulse`]) at the speed
/// `pilot_half` measures, and pairs with a neighbour into a pilot pair, two of that half within
/// 10%. No byte of data holds such a run: a 1 bit's pair is 3,420 T against a 4,336 T pilot
/// pair, 21% under it, so a single pair cannot tell a pilot half from a plausible 1 bit's half,
/// but a run of them can. The pairs, not the halves, are the measure: a data half still pairs
/// with the pilot half behind it only 10.6% short, even on a recording that moves one kind of
/// edge against the other. A glitch, the two pulses hiss cuts into a half-wave, is folded into
/// it before pairing ([`GLITCH_MOST`]), as the ROM, waiting after every edge, never sees it.
pub fn pilot_run_at(pulses: &[Pulse], i: usize, pilot_half: f64, scheme: &Scheme) -> bool {
    pilot_run_of(pulses, i, pilot_half, TONE_RUN, scheme)
}

/// Whether the `n` half-waves from pulse `i` are pilot, as [`pilot_run_at`] judges its run: each
/// one the sync loop takes for pilot, pairing with a neighbour into a pilot pair. Read a half at
/// a time, so that data, whose halves fail at once, costs a pulse or two.
fn pilot_run_of(pulses: &[Pulse], i: usize, pilot_half: f64, n: usize, scheme: &Scheme) -> bool {
    let speed = scheme.speed(pilot_half);
    let mut halves = Bits::new(pulses, i, pilot_half, scheme);
    let pair = |a: f64, b: f64| (a + b - 2.0 * pilot_half).abs() <= 0.2 * pilot_half;
    // The half before the last read, and whether it paired with the one before it.
    let (mut prev, mut paired_back) = (None, false);
    for _ in 0..n {
        let Some(t) = halves.half(f64::INFINITY) else { return false };
        if !scheme.pilot_pulse(t / speed.0) {
            return false;
        }
        if let Some(p) = prev {
            let forward = pair(p, t);
            if !paired_back && !forward {
                return false;
            }
            paired_back = forward;
        }
        prev = Some(t);
    }
    paired_back
}

/// Whether the `TONE_RUN` half-waves from pulse `i` are a pilot tone by the bytes the bit loop
/// would read from them: each half one the sync loop takes for pilot, and each byte's 16 halves
/// together as long as that many pilot halves within 10%.
///
/// Summing a byte at a time survives a crossing moved within it, such as hum clipped on a
/// pilot's crests, which [`pilot_run_at`]'s pairing test would miss. No byte of data is that
/// long: 16 data halves lie 21% under 16 pilot halves, so the run is looked for at a byte
/// boundary or one pulse behind it (`Bits::pair`), holding a byte of data, or 15 of its halves
/// 20% under, if it starts a byte early. A sum tells a pilot from bits only at the speed the
/// bits were read at: drag slows bits until bytes of them sum to a pilot's against the speed
/// of the pilot before them.
fn tone_at(pulses: &[Pulse], i: usize, pilot_half: f64, scheme: &Scheme) -> bool {
    let speed = scheme.speed(pilot_half);
    let mut halves = Bits::new(pulses, i, pilot_half, scheme);
    let want = BYTE_PULSES as f64 * pilot_half;
    (0..TONE_RUN / BYTE_PULSES).all(|_| {
        let mut sum = 0.0;
        for _ in 0..BYTE_PULSES {
            match halves.half(f64::INFINITY) {
                Some(t) if scheme.pilot_pulse(t / speed.0) => sum += t,
                _ => return false,
            }
        }
        (sum - want).abs() <= 0.1 * want
    })
}

/// Whether the next block's lead-in starts at pulse `i`, behind a block read at `pilot_half`
/// whose bits so far run at `bit1_half` a 1 bit's half.
///
/// The pulse is longer than any 1 bit's half ([`Scheme::second_half_most`] at the block's speed), and
/// the [`TONE_RUN`] pulses from it are each inside the pilot window ([`WIDTH`]) and over the 1
/// bit's top at the larger of the block's speed and its bits', none quiet, and a tone: the
/// largest at most 1.1 / 0.9 times the smallest, as [`pilot_run_at`] pairs a tone. The saver
/// writes no half in data longer than a 1 bit's, so such a run holds no bit of this block's, at
/// whatever pace against its leader: a lead-in that wow or flutter has carried off it. A run
/// whose mean lies within 10% of the block's pilot is left out on purpose: asked at every bit,
/// the mean takes the pilot behind a sync that hiss made inside a pilot, stopping the reading
/// after a byte or two read as 1s, with two 0xFF bytes keeping the checksum.
fn lead_in_at(pulses: &[Pulse], i: usize, pilot_half: f64, bit1_half: f64, scheme: &Scheme) -> bool {
    let speed = scheme.speed(pilot_half);
    let Some(run) = pulses.get(i..i + TONE_RUN) else { return false };
    let pilot = |t: f64| (t - pilot_half).abs() <= WIDTH * pilot_half;
    if run[0].tstates <= speed.of(scheme.second_half_most) || !run.iter().all(|p| pilot(p.tstates)) {
        return false;
    }
    let top = scheme.second_half_most / scheme.one * bit1_half.max(speed.of(scheme.one));
    let (lo, hi) =
        run.iter().fold((f64::INFINITY, 0.0f64), |(lo, hi), p| (lo.min(p.tstates), hi.max(p.tstates)));
    run.iter().all(|p| p.tstates > top && !p.quiet) && hi <= lo * 1.1 / 0.9
}

/// Whether a pilot as long as the ROM's leader, [`LEADER_PAIRS`] pairs, starts at pulse `i`: the
/// tone a Spectrum locks on the next block from, which a run of 1 bits slowed to a pilot's pace
/// is not.
fn leader_run_at(pulses: &[Pulse], i: usize, pilot_half: f64, scheme: &Scheme) -> bool {
    pilot_run_of(pulses, i, pilot_half, 2 * LEADER_PAIRS, scheme)
}

/// Whether a pilot run ([`pilot_run_at`]) starts at any of the half-waves of a byte from pulse
/// `at` on, or with `through_ones` further on while their pairs read as 1 bits: where bits read
/// from `at` would be the pilot they were taken in.
///
/// A ROM block holds a flag and a checksum at least, so the next block's pilot cannot start
/// inside its first byte, and a pilot run is no data. Bits that begin there begin at a glitch
/// inside a pilot, which spoils the half-waves behind it too, so the run is looked for at each
/// of the byte's. A pilot read as bits reads as 1s, and a glitch can spoil more than a byte;
/// but so does a block of nothing but 0xFF bytes saved with no pause, behind a sync pair that
/// says a block is there. So the run is looked for on through the 1s only behind a sync that
/// was not read but inferred ([`merged`]), whose reading must bear it out; and there, 1s to the
/// end of the recording are the pilot too, one that the recording ends inside.
fn pilot_runs_on(pulses: &[Pulse], at: usize, pilot_half: f64, through_ones: bool, scheme: &Scheme) -> bool {
    match look_for_pilot(pulses, at, pilot_half, through_ones, scheme) {
        Look::Found(_) => true,
        Look::Stopped(_) => false,
        Look::Ended(no_one) => no_one.is_none(),
    }
}

/// How [`pilot_runs_on`]'s look for a pilot run ended.
pub(super) enum Look {
    /// A pilot run starts at this pulse, the first looked at that one does.
    Found(usize),
    /// None does, and the look stopped at this pulse: a pair that reads as no 1 bit, at an even
    /// count of half-waves from where it began, or the first behind the byte.
    Stopped(usize),
    /// It went on through the 1s to the recording's end; the first pair from where it began, at an
    /// even count, that reads as no 1 bit, where one does: the 1s ran to the end where none does.
    Ended(Option<usize>),
}

/// [`pilot_runs_on`], saying where the look found a pilot run or stopped.
///
/// Every half-wave it looks at lies in front of that pulse, and every pair it reads as a 1 bit at
/// an even count from where it began, so a look through the 1s from a later pulse at the same
/// parity reads the same pairs on to the same pulse and ends there the same way: where it found
/// the run, from any pulse up to it; where it stopped, from any whose byte lies in front of it;
/// where it went on to the recording's end, from any, and through 1s to the end as well unless the
/// first pair it read as no 1 bit lies at or behind that pulse. A caller that looks from every
/// pulse of a long run of 1s need not read the run again from each ([`merged`]).
pub(super) fn look_for_pilot(
    pulses: &[Pulse],
    at: usize,
    pilot_half: f64,
    through_ones: bool,
    scheme: &Scheme,
) -> Look {
    let speed = scheme.speed(pilot_half);
    let one = |k: usize| {
        pulses.get(k..k + 2).is_some_and(|p| {
            let pair = p[0].tstates + p[1].tstates;
            pair > speed.of(scheme.one_above) && pair <= speed.of(scheme.bit_timeout(1))
        })
    };
    let mut k = 0;
    loop {
        if through_ones && at + k + TONE_RUN > pulses.len() {
            return Look::Ended((at..pulses.len().saturating_sub(1)).step_by(2).find(|&k| !one(k)));
        }
        if pilot_run_at(pulses, at + k, pilot_half, scheme) {
            return Look::Found(at + k);
        }
        k += 1;
        if k >= BYTE_PULSES && (!through_ones || k.is_multiple_of(2) && !one(at + k)) {
            return Look::Stopped(at + k);
        }
    }
}

/// A block read from pulses.
#[derive(Clone, Debug, PartialEq)]
pub struct RawBlock {
    /// The bytes, flag and checksum included, whole bytes only.
    pub data: Vec<u8>,
    /// The first pulse of the pilot tone.
    pub tone: usize,
    /// The first pulse of the tone the leader locked on: `tone`, or where `tone` reaches back
    /// across a break in the pilot (`tone_start`), the first pulse behind the last break.
    pub lock: usize,
    /// The pulse after the last whole byte.
    pub end: usize,
    /// Where the block's bits stop: past `end` where it runs on by whole bytes beyond the length
    /// it was asked for, at `end` otherwise.
    pub bits_end: usize,
    /// Half a pilot pair, the mean of those the leader loop checked.
    pub pilot_half: f64,
    /// How many pulses the pilot tone held, from `tone` to the sync, each with an edge of its own;
    /// a pilot rising out of a pause has one more, its first half at the pause's level, which the
    /// caller that knows the pause adds.
    pub pilot_pulses: usize,
    /// Whether the bits ran out before `expected` bytes were read.
    pub short: bool,
    /// Whether a 0x00 byte behind a header, a tape copier's, was read and left out of `data`.
    pub stray_zero: bool,
    /// How many bits of the last byte were read, 1 to 8; the rest of it is 0s.
    pub used_bits: u8,
    /// Whether the sync pair had merged into a half-wave beside it, or lay past the ROM's window,
    /// and the bits were read where they are (`merged`).
    pub merged_sync: bool,
    /// The two pulses the ROM's sync loop took for the sync pair, where it took one: the first
    /// and the second, each as `rom_pulse` measures it. The bits begin elsewhere where a merged
    /// form stands (`merged_sync`).
    pub sync: Option<(usize, usize)>,
    /// Whether the leader in front held fewer pairs than the scheme's lock checks
    /// ([`Scheme::leader_pairs`]), and the block stands on its own proof ([`SHORT_LEADER_PAIRS`]).
    pub short_leader: bool,
    /// How many of its bits were read from two half-waves that differ as no saver writes a bit's
    /// ([`Scheme::asymmetric_halves`]).
    pub asymmetric: usize,
    /// The bits of `data`, counted from the flag's first, whose pair lay within the noise's reach
    /// of the threshold it was read at (`Bits::one`), in order.
    pub near: Vec<u32>,
    /// Whether drag slowed the block past the pilot's speed and its bits were read at the
    /// speed of the bits before each ([`SPEED_BITS`]).
    pub drag: bool,
    /// The bits of `data` a gap in the signal took, where the block was read on behind it
    /// (`read_on`): 0s here, never read.
    pub lost: Option<std::ops::Range<usize>>,
}

/// What stopped a lock.
enum Lost {
    /// The pulse at this index broke it; the ROM starts again from there.
    At(usize),
    /// A leader pair broke it, the pulse at this index, behind this many pairs that held.
    Leader(usize, usize),
    /// The pulses ran out.
    End,
}

/// The next block in `pulses` from `from` on, as the ROM finds and reads it, by `scheme`.
///
/// `None` when there is none or `cancel` is set. `expected` is the length the ROM was asked for,
/// flag and checksum included, when a header said; without it the block ends where a pair times
/// out. Either way it ends at the next block's pilot ([`pilot_run_at`]).
///
/// A lock the ROM gives up on, or one that reads no whole byte, is searched past from where it
/// broke, as the ROM starts again: from the next edge, never from an earlier one. Where a leader
/// breaks short of the scheme's pairs ([`Scheme::leader_pairs`]) but past [`SHORT_LEADER_PAIRS`],
/// the sync and the bits behind it are read all the same, and the block stands where it proves
/// itself beyond any misreading: a ROM header in every field, or the block a header in front asked
/// for, as long and its checksum good ([`Proof::Answer`]); or a header that the next block answers,
/// whatever its name ([`proof::between`]).
pub fn next_block(
    pulses: &[Pulse],
    from: usize,
    expected: Option<usize>,
    scheme: &Scheme,
    cancel: &AtomicBool,
) -> Option<RawBlock> {
    next_block_behind(pulses, from, usize::MAX, expected, scheme, cancel, true)
}

/// [`next_block`], its leader looked for from no pulse past `until`.
///
/// A caller that takes only a block whose tone begins right behind `from` need not have the
/// search go on to the recording's end. A block whose leader the search finds from `until` or
/// before is the one [`next_block`] reads.
pub fn next_block_by(
    pulses: &[Pulse],
    from: usize,
    until: usize,
    expected: Option<usize>,
    scheme: &Scheme,
    cancel: &AtomicBool,
) -> Option<RawBlock> {
    next_block_behind(pulses, from, until, expected, scheme, cancel, true)
}

/// [`next_block`], a header behind a short leader asking the next block for its answer where
/// `look_behind` is set, the search stopping past `until` ([`next_block_by`]).
///
/// A glitch can stand inside a pilot where a sync pair would: a click, or a stretch of other
/// signal such as a recording's own audio copied in over it, whose first pulses the sync loop
/// takes for a sync. The leader has locked there, and the pilot runs on behind the bits.
fn next_block_behind(
    pulses: &[Pulse],
    from: usize,
    until: usize,
    expected: Option<usize>,
    scheme: &Scheme,
    cancel: &AtomicBool,
    look_behind: bool,
) -> Option<RawBlock> {
    let b = search(pulses, from, from, until, expected, scheme, cancel, look_behind)?;
    let speed = scheme.speed(b.pilot_half);
    let ran_out = pulses
        .get(b.end..b.end + 2)
        .is_some_and(|p| p[0].tstates + p[1].tstates > speed.of(scheme.bit_timeout(8 * b.data.len())));
    let runs_at = |k: usize| pilot_run_at(pulses, k, b.pilot_half, scheme);
    // The bits run out at a pair past the timeout or, the pilot's own pairs read as 1 bits behind
    // a click, stop at the first byte boundary where the pilot runs on clean.
    let stopped = ran_out || runs_at(b.end) || runs_at(b.end + 1);
    // Bits that prove nothing, with the pilot running on right behind them, can be the glitch. The
    // ROM fails such a reading at its flag or checksum and searches on, or reads through the pilot
    // and fails at the block's end.
    let glitch = scheme.headers
        && stopped
        && raw_proof(&b, expected) < Proof::Checksum
        && (b.end + 1..=b.end + 3).any(runs_at);
    if !glitch {
        return Some(b);
    }
    // Where the bits begin: at the sync pair the sync loop took, or as many pulses before their
    // end as they take.
    let bits = b.sync.map_or(b.end.saturating_sub(16 * b.data.len()), |(first, _)| first);
    // A block whose tone starts no earlier than a header's last 1 bits and the pause behind them,
    // which the sync loop takes for pilot too, is the next block.
    match search(pulses, from, b.end, usize::MAX, expected, scheme, cancel, look_behind) {
        // A block that locks on the pilot behind the bits and proves itself is the pilot's own: the
        // bits were the glitch, and its tone reaches back over them ([`tone_start`]), whatever
        // later break in the pilot its leader locked behind.
        Some(c) if c.tone < bits && (c.short_leader || raw_proof(&c, expected) >= Proof::Checksum) => Some(c),
        // The reading stands where nothing behind proves itself.
        _ => Some(b),
    }
}

/// A leader and sync found by a scheme's loader, with no byte read behind them: for a reader
/// whose bytes are its own ([`next_lock`]).
pub(crate) struct Lock {
    /// The first pulse of the pilot tone ([`RawBlock::tone`]).
    pub tone: usize,
    /// The first pulse of the run the leader locked on ([`RawBlock::lock`]).
    pub lock: usize,
    /// Half a pilot pair, the mean of those the leader loop checked.
    pub pilot_half: f64,
    /// How many pulses the pilot held from `tone` to the sync, each with an edge of its own.
    pub pilot_pulses: usize,
    /// The first pulse of the bits behind the sync.
    pub bits: usize,
}

/// The next lock in `pulses` from `from` on by `scheme`: the leader of the scheme's pairs and
/// the sync, searched past from where one breaks as [`next_block`] searches, `None` where there
/// is none or `cancel` is set.
///
/// A leader that breaks short of the scheme's pairs is passed over: the readers that lock here
/// read savers whose pilots run far past their lock, and the block behind is theirs to judge.
pub(crate) fn next_lock(pulses: &[Pulse], from: usize, scheme: &Scheme, cancel: &AtomicBool) -> Option<Lock> {
    let mut start = from;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        match lock(pulses, start, None, scheme) {
            Ok(Locked { first_checked, bits, pilot_half, .. }) => {
                let bits = bits.pulse();
                let (tone, lock) = tone_start(pulses, from, first_checked, bits, pilot_half, 0xFF, scheme);
                let pilot_pulses = bits.saturating_sub(2).saturating_sub(tone);
                return Some(Lock { tone, lock, pilot_half, pilot_pulses, bits });
            }
            Err(Lost::Leader(i, _) | Lost::At(i)) => start = i.max(start + 1),
            Err(Lost::End) => return None,
        }
    }
}

/// How far `b` proves itself, read where a header in front asked for `expected` bytes: its last
/// byte filled out with 0s proves nothing ([`proof::filled_out`]), nor do a gap's bits.
fn raw_proof(b: &RawBlock, expected: Option<usize>) -> Proof {
    let p = match expected {
        Some(n) => proof::answering(&b.data, n),
        None => proof::of(&b.data),
    };
    if b.used_bits < 8 || b.lost.is_some() {
        proof::filled_out(p)
    } else {
        p
    }
}

/// The search of [`next_block_behind`] from pulse `start`, a block's tone reaching back no
/// further than `from`, and no leader looked for from past `until`.
#[allow(clippy::too_many_arguments)]
fn search(
    pulses: &[Pulse],
    from: usize,
    start: usize,
    until: usize,
    expected: Option<usize>,
    scheme: &Scheme,
    cancel: &AtomicBool,
    look_behind: bool,
) -> Option<RawBlock> {
    let mut start = start;
    loop {
        if cancel.load(Ordering::Relaxed) || start > until {
            return None;
        }
        match lock(pulses, start, expected, scheme) {
            Ok(locked) => {
                let bits = locked.bits;
                if let Some(b) = block_from(pulses, from, locked, expected, scheme) {
                    return Some(b);
                }
                start = bits.pulse();
            }
            Err(Lost::Leader(i, pairs)) => {
                if pairs >= SHORT_LEADER_PAIRS {
                    let found = sync_behind(pulses, start + 2, pairs, expected, true, scheme)
                        .ok()
                        .and_then(|locked| block_from(pulses, from, locked, expected, scheme));
                    let proof = |b: &RawBlock| raw_proof(b, expected);
                    let enough = if pairs >= LOADER_LEADER_PAIRS { Proof::Verified } else { Proof::Answer };
                    // A header the next block answers proves itself by that block, which is read
                    // as the ROM would read it behind the header, at the length it asks for.
                    let answered = |b: &RawBlock| {
                        let asks = proof::asks(&b.data).filter(|_| look_behind && b.used_bits == 8);
                        asks.and_then(|n| {
                            next_block_behind(pulses, b.end, usize::MAX, Some(n), scheme, cancel, false)
                        })
                        .is_some_and(|next| proof::between(None, &b.data, Some(&next.data)) >= enough)
                    };
                    // A saver that writes no ROM blocks gives a reader nothing to ask of the bytes:
                    // its loader was put in force by a signature in front, and the block stands as
                    // that loader reads it, as the ROM's own would behind a whole leader.
                    if let Some(b) = found.filter(|b| !scheme.headers || proof(b) >= enough || answered(b)) {
                        return Some(RawBlock { short_leader: true, ..b });
                    }
                }
                start = i.max(start + 1);
            }
            Err(Lost::At(i)) => start = i.max(start + 1),
            Err(Lost::End) => return None,
        }
    }
}

/// The block `locked` reads, the search having begun at `from`; `None` where it reads no byte.
fn block_from(
    pulses: &[Pulse],
    from: usize,
    locked: Locked,
    expected: Option<usize>,
    scheme: &Scheme,
) -> Option<RawBlock> {
    let Locked { first_checked, bits, pilot_half, merged_sync, sync } = locked;
    let Read {
        mut bytes,
        mut end,
        mut short,
        gate,
        stray_zero,
        mut remainder,
        mut asymmetric,
        mut near,
        drag,
        pace,
        ..
    } = read_bytes(pulses, bits, expected, false, pilot_half, scheme);
    let mut lost = None;
    if let Some(n) = expected.filter(|_| short && gate == expected && !bytes.is_empty()) {
        if let Some(on) = read_on(pulses, &bytes, remainder, end, n, pilot_half, pace, scheme) {
            (bytes, end, short, remainder, lost) = (on.data, on.end, false, None, Some(on.lost));
            asymmetric.extend(on.asymmetric);
            near.extend(on.near);
        }
    }
    let mut used_bits = 8;
    // Bits past the last whole byte. Behind bytes that make a whole block, whose checksum
    // proves where it ends, they are the boundary: such as a recording's decay behind the saver's
    // last edge, whose pulses pair into a bit, or the next block's pilot where no pause comes between.
    let boundary = if scheme.checksum { complete(&bytes) } else { scheme.whole_bytes };
    // Behind any other bytes nothing says where the block ended: the bits are the best read there is
    // of a damaged block, kept as a last byte filled with 0s.
    if let Some((last, n, after)) = remainder.filter(|_| !bytes.is_empty() && !boundary) {
        bytes.push(last);
        end = after;
        used_bits = n;
    }
    if bytes.is_empty() {
        return None;
    }
    // Bits past the bytes kept, the boundary's, are none of the block's.
    near.retain(|&bit| (bit as usize) < 8 * bytes.len());
    let (tone, lock) = tone_start(pulses, from, first_checked, bits.pulse(), pilot_half, bytes[0], scheme);
    // Only a length can stop the ROM short of the bits; the bytes run out where they do
    // otherwise.
    let stopped = gate.is_some_and(|n| bytes.len() >= n);
    let bits_end =
        if stopped { bits_end(pulses, end, 8 * bytes.len(), pilot_half, pace, scheme) } else { end };
    Some(RawBlock {
        data: bytes,
        tone,
        lock,
        pilot_pulses: bits.pulse().saturating_sub(2).saturating_sub(tone),
        end,
        bits_end,
        pilot_half,
        short,
        stray_zero,
        used_bits,
        merged_sync,
        sync,
        short_leader: false,
        asymmetric: asymmetric.len(),
        near,
        drag,
        lost,
    })
}

/// The bits read behind a gap ([`read_on`]), the pulse after them, the asymmetric pairs among
/// them as [`Read::asymmetric`] keeps them, and those of the block's bits among them read near
/// the threshold ([`Read::near`]).
type Behind = (Vec<bool>, usize, Vec<(usize, bool)>, Vec<u32>);

/// A block read on behind a gap ([`read_on`]).
struct ReadOn {
    /// All the bytes asked for, the gap's bits 0s.
    data: Vec<u8>,
    /// The bits the gap took.
    lost: std::ops::Range<usize>,
    /// The pulse after the last bit.
    end: usize,
    /// The asymmetric pairs read behind the gap, as [`Read::asymmetric`] keeps them.
    asymmetric: Vec<(usize, bool)>,
    /// The block's bits behind the gap read near the threshold, as [`Read::near`] keeps them.
    near: Vec<u32>,
}

/// The block asked for `asked` bytes whose bits stopped short at a gap, read on behind it: the
/// bits before (`bytes`, then `remainder`'s, the bit loop having stopped at `end` or behind the
/// remainder, at a pair past its timeout), the gap's as 0s, and the bits behind it to where the
/// bit loop stops again; `None` where they do not make the block.
///
/// A dropout takes the signal for a moment, the bit loop runs out at the pair that holds it, and
/// the ROM's load fails there; but the saver went on writing bits at its pace, and behind the
/// gap they read again. What the gap held is not known, so the block proves nothing; another
/// reading of it can fill it (`crate::combine`).
#[allow(clippy::too_many_arguments)]
fn read_on(
    pulses: &[Pulse],
    bytes: &[u8],
    remainder: Option<(u8, u8, usize)>,
    end: usize,
    asked: usize,
    pilot_half: f64,
    pace: Pace,
    scheme: &Scheme,
) -> Option<ReadOn> {
    let stop = remainder.map_or(end, |(_, _, after)| after);
    let before = 8 * bytes.len() + remainder.map_or(0, |(_, n, _)| usize::from(n));
    let total = 8 * asked;
    let speed = scheme.speed(pilot_half);
    // The bits stopped at a pair past the bit loop's timeout, not at a pilot or a lead-in.
    let timed_out = pulses
        .get(stop..stop + 2)
        .is_some_and(|p| p[0].tstates + p[1].tstates > speed.of(scheme.bit_timeout(before)));
    if !timed_out {
        return None;
    }
    let (zero_pair, one_pair) = (speed.of(2.0 * scheme.zero), speed.of(2.0 * scheme.one));
    let tail = |from: usize, first: usize| -> Behind {
        let mut bits = Bits::new(pulses, from, pilot_half, scheme);
        // The bits read at the speed the block ended at.
        (bits.window, bits.taken, bits.read) = pace;
        bits.decided = first;
        let mut out = Vec::new();
        while first + out.len() < total {
            let bit = first + out.len();
            // The block ends at its last bit, read from its first half where the second runs into
            // the pause ([`Bits::last_before_gap`]).
            let before_gap = bits.last_before_gap(bit);
            let Some(one) = before_gap.or_else(|| bits.pair(bit, true).map(|p| bits.whole(p))) else {
                break;
            };
            out.push(one);
            if before_gap.is_some() {
                break;
            }
        }
        (out, bits.at, bits.asymmetric, bits.near)
    };
    let mut best: Option<(usize, Behind)> = None;
    let mut gap = 0.0;
    // No sync says where a bit begins, so the bits are read from each of the four pulses behind
    // the stop, either phase of the first two bits behind a gap of one pulse.
    for from in stop + 1..(stop + 5).min(pulses.len()) {
        gap += pulses[from - 1].tstates;
        // Counted first, then read again where they lie: the first bit of a byte has a timeout
        // of its own.
        let (counted, ..) = tail(from, before + 1);
        // Only the end of the block says where the bits lie: the length asked for leaves the gap
        // the bits neither side reads.
        let Some(lost) = total.checked_sub(before + counted.len()).filter(|&l| l > 0) else { continue };
        let behind = tail(from, before + lost);
        // The gap must last what its bits take, at least a 0 bit's pair for each and at most a 1's,
        // give or take a pair for the edges either end. A gap that is none, such as a run of lost
        // edges the bits behind stop at again or the next block's pilot, leaves bits that do not fit.
        let fits = behind.0.len() == counted.len()
            && gap >= lost as f64 * zero_pair - one_pair
            && gap <= (lost + 1) as f64 * one_pair;
        // Of the starts that fit, the one through the fewest asymmetric halves is the bits' own
        // phase: a start a pulse out pairs each bit's second half with the next one's first, and
        // every 0 beside a 1 makes such a pair.
        if fits && best.as_ref().is_none_or(|(_, b)| behind.2.len() < b.2.len()) {
            best = Some((lost, behind));
        }
    }
    let (lost, (behind, end, asymmetric, near)) = best?;
    let mut all: Vec<bool> =
        remainder.map(|(byte, n, _)| (0..n).map(|k| byte & (0x80 >> k) != 0).collect()).unwrap_or_default();
    all.extend(std::iter::repeat_n(false, lost));
    all.extend(behind);
    let mut data = bytes.to_vec();
    data.extend(all.chunks(8).map(|c| c.iter().fold(0u8, |b, &one| b << 1 | u8::from(one))));
    Some(ReadOn { data, lost: before..before + lost, end, asymmetric, near })
}

/// Where a block's bits begin.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Start {
    /// At this pulse.
    At(usize),
    /// With a first bit of which only one half-wave is left, this long, and the rest from the
    /// pulse.
    Lone(f64, usize),
}

impl Start {
    /// The first pulse read as a whole bit's.
    fn pulse(self) -> usize {
        match self {
            Start::At(i) | Start::Lone(_, i) => i,
        }
    }
}

/// A leader and a sync.
struct Locked {
    first_checked: usize,
    bits: Start,
    /// Half the mean pair the leader checked.
    pilot_half: f64,
    merged_sync: bool,
    /// The sync loop's own sync pair ([`RawBlock::sync`]).
    sync: Option<(usize, usize)>,
}

/// Where the sync loop stopped.
enum SyncLoop {
    /// At the first sync pulse, from `at`, with a second behind it from `second`, and the bits
    /// from `bits`.
    Sync { at: usize, second: usize, bits: usize },
    /// At this pulse, the counter run out.
    Timeout(usize),
    /// At the first sync pulse, from `at`, with a second too long behind it from `second`, and
    /// what follows that from `bits`.
    LongSecond { at: usize, second: usize, bits: usize },
}

/// The leader and the sync from the unchecked pair at `start`, as the scheme's loader finds them
/// (its [`Scheme::leader_pairs`] pairs checked), or as a merged sync left them ([`merged`]).
/// `expected` is the length a header in front asked for.
fn lock(pulses: &[Pulse], start: usize, expected: Option<usize>, scheme: &Scheme) -> Result<Locked, Lost> {
    let len = |i: usize| pulses.get(i).map(|p| p.tstates).ok_or(Lost::End);
    let first_checked = start + 2;
    for n in 0..scheme.leader_pairs {
        let i = first_checked + 2 * n;
        if !scheme.leader_pair(len(i)? + len(i + 1)?, n == 0) {
            return Err(Lost::Leader(i + 1, n));
        }
    }
    sync_behind(pulses, first_checked, scheme.leader_pairs, expected, false, scheme)
}

/// The sync behind the `pairs` leader pairs from `first_checked`, as the ROM finds it or as a
/// merged sync left it ([`merged`]), read at the speed the pairs measure.
///
/// Behind a `short` leader, one that broke short of the scheme's pairs ([`SHORT_LEADER_PAIRS`]),
/// the sync loop reads no further than a whole pilot, as many half-waves as the saver writes in a
/// pilot ([`Scheme::pilot_halves`], a header's where the scheme writes ROM headers), and past them
/// stops as at a timeout. Such a leader is a pilot cut short in front of its sync, by a recording
/// that starts inside it or a dropout that breaks it, so its sync stands where the leader broke,
/// or behind more of the same pilot where a glitch or flutter broke it.
fn sync_behind(
    pulses: &[Pulse],
    first_checked: usize,
    pairs: usize,
    expected: Option<usize>,
    short: bool,
    scheme: &Scheme,
) -> Result<Locked, Lost> {
    let behind = first_checked + 2 * pairs;
    let sum: f64 = pulses[first_checked..behind].iter().map(|p| p.tstates).sum();
    let pilot_half = sum / (2 * pairs) as f64;
    let whole_pilot = if scheme.headers { RomTimings::PILOT_HEADER } else { scheme.pilot_halves };
    // A leader that breaks in a block's data, on a run of 1 bits as long as the short leader's
    // floor, would otherwise walk to the recording's end once for every such run, and the search
    // starts again at each break.
    let until = short.then(|| behind + usize::from(whole_pilot));
    let mut from = behind;
    // A pulse short enough for a first sync pulse with the pilot running on behind it is a glitch
    // inside the pilot, a click that split a half-wave ([`pilot_runs_on`]): no block begins there,
    // so the sync loop goes on behind it. The ROM loads only from a leader whose pairs lie behind it.
    let stop = loop {
        match sync_loop(pulses, from, scheme.speed(pilot_half), until, scheme)? {
            SyncLoop::Sync { second, bits, .. } | SyncLoop::LongSecond { second, bits, .. }
                if pilot_runs_on(pulses, bits, pilot_half, false, scheme) =>
            {
                from = second;
            }
            stop => break stop,
        }
    };
    let (anchor, rom, sync) = match stop {
        SyncLoop::Sync { at, second, bits } => (at, Some(bits), Some((at, second))),
        SyncLoop::Timeout(at) | SyncLoop::LongSecond { at, .. } => (at, None, None),
    };
    let locked = |bits, merged_sync| Locked { first_checked, bits, pilot_half, merged_sync, sync };
    if let Some(bits) = merged::bits_start(pulses, behind, anchor, rom, pilot_half, expected, scheme) {
        return Ok(locked(bits, true));
    }
    match stop {
        SyncLoop::Sync { bits, .. } => Ok(locked(Start::At(bits), false)),
        SyncLoop::Timeout(i) => Err(Lost::At(i)),
        SyncLoop::LongSecond { second, .. } => Err(Lost::At(second)),
    }
}

/// The sync loop from pulse `i`, behind the leader, at the tape's `speed`, by `scheme`'s
/// constants, each pulse as the ROM measures it ([`rom_pulse`]).
///
/// Where `until` is set, the loop takes no pulse from there on for pilot and stops there as at a
/// timeout.
fn sync_loop(
    pulses: &[Pulse],
    mut i: usize,
    speed: Speed,
    until: Option<usize>,
    scheme: &Scheme,
) -> Result<SyncLoop, Lost> {
    let mut c = scheme.sync_from_leader_c;
    loop {
        let (t, second) = rom_pulse(pulses, i).ok_or(Lost::End)?;
        if t <= speed.of(scheme.after(c, scheme.sync_most_reads)) {
            // The reads the first sync pulse took, at least one, at the tape's speed.
            let reads = ((t / speed.0 - c) / scheme.read).ceil().max(1.0);
            let (sync2, bits) = rom_pulse(pulses, second).ok_or(Lost::End)?;
            if sync2 > speed.of(scheme.after(scheme.sync2_c, scheme.sync2_share - reads)) {
                return Ok(SyncLoop::LongSecond { at: i, second, bits });
            }
            return Ok(SyncLoop::Sync { at: i, second, bits });
        }
        if t > scheme.after(c, scheme.sync_timeout_reads) {
            return Ok(SyncLoop::Timeout(i));
        }
        if until.is_some_and(|u| i >= u) {
            return Ok(SyncLoop::Timeout(i));
        }
        c = scheme.sync_c;
        i = second;
    }
}

/// The pulse from `i` as the ROM measures it, and the pulse after it; `None` past the last.
///
/// After every edge it finds, the ROM reads no level for a while: 358 T in `LD-DELAY` and its
/// callers' work, 468 T or more in all, 505 T behind the first sync pulse. Two edges inside that
/// wait, a comparator's chatter or a click, are none, and the time they take is the pulse's
/// after them: pairs of pulses lasting together under [`GLITCH_MOST`], which the bit loop
/// folds alike ([`Bits::half`]), are added to the pulse behind them. The sync loop judges one
/// pulse at a time, so it is where this matters most; inside a block a glitch sits behind a
/// half-wave and is folded into it, which comes to the same pair.
fn rom_pulse(pulses: &[Pulse], mut i: usize) -> Option<(f64, usize)> {
    let mut lead = 0.0;
    while let (Some(a), Some(b), Some(_)) = (pulses.get(i), pulses.get(i + 1), pulses.get(i + 2)) {
        if lead + a.tstates + b.tstates >= GLITCH_MOST {
            break;
        }
        lead += a.tstates + b.tstates;
        i += 2;
    }
    pulses.get(i).map(|p| (lead + p.tstates, i + 1))
}

/// The most two pulses inside a bit may last together and be a glitch rather than data.
///
/// A recording kept as samples of one bit, a CSW file or a Direct Recording, carries its
/// comparator's chatter as pulses: a glitch in a transition, one sample high and one low, turns
/// one bit into two, and every byte after it reads a bit out. Two pulses that together last less
/// than this, behind a half-wave and before one, are time the half before them took: they are
/// added to it, as a pair so the levels after them keep their order. It is their sum that is
/// bounded, not each pulse, because a genuine half skewed by its neighbour can be as short as
/// the longest glitch on the same tape; several pairs in a row fold while their sum stays under
/// it. Two bounds. From above, a genuine pair: behind a half, the next two genuine halves last at
/// least a 0 bit's pair at the fastest speed the ROM loads, 2 × 855 × 0.831 = 1,421 T, and past
/// that a real 0 bit would fold. From below, a smaller bound folds fewer glitches and never
/// misreads: the chatter of a real one-bit recording needed 480 T to read whole. 485 T, half the
/// shortest 0 pair the ROM loads at every phase over random bytes, is chosen between.
pub const GLITCH_MOST: f64 = 485.0;

/// The half-wave the saver closes a block with, behind its last bit's (`SA-BYTES`' last edge).
const CLOSING_HALF: f64 = 945.0;

/// The longest pair a last 0 bit makes with the saver's closing half run into its second half:
/// 855 + 855 + 945 = 2,655 T, and 11.25% over it, the most hiss as loud as the slicer reads
/// through moves a half ([`WIDTH`]). A 1 bit's pair, 3,420 T, lies over it by as much under.
const CLOSED_ZERO_MOST: f64 = 2954.0;

/// How far hiss as loud as the slicer reads through moves a crossing, as a share of the half-wave
/// it closes: the crest the slicing level leaves on a lobe's slope, √2 / 4π, 11.25%.
pub const HALF_CREST: f64 = std::f64::consts::SQRT_2 / (4.0 * std::f64::consts::PI);

/// The peak of a consumer transport's wow, 0.3% RMS, as a sinusoid's: 0.42%.
pub const WOW_PEAK: f64 = std::f64::consts::SQRT_2 * 0.003;

/// How many bits before a pair give the speed it is read at again where drag slowed the
/// block (`Bits::bits_split`): their median.
///
/// Drag is none of the speed errors the pilot measures or the windows hold: the tape, held
/// back on its way to the capstan by a pack wound tight, a sticking pressure pad or a crease,
/// slips under the pinch roller for a fraction of a second, slows by tens of percent and is let
/// go. No transport bounds its depth, and past 1.47 of the pilot's speed a 0 bit's pair lies
/// past the threshold. From below, three are the fewest whose median holds the speed through one
/// disturbed bit, which moves a mean; from above, each more lags the drag by another bit.
pub const SPEED_BITS: usize = 3;

/// The bits of a block, read a pair of half-waves at a time as the bit loop reads them, with
/// glitches folded ([`GLITCH_MOST`]).
struct Bits<'a> {
    pulses: &'a [Pulse],
    scheme: &'a Scheme,
    /// The next pulse to read.
    at: usize,
    pilot_half: f64,
    speed: Speed,
    /// The pairs read so far whose halves differ as no saver writes a bit's
    /// ([`Scheme::asymmetric_halves`]) or whose sum is longer than any bit's
    /// ([`Scheme::merged_pair_least`]), each by its longer half's first pulse and whether that half
    /// is the pair's first.
    asymmetric: Vec<(usize, bool)>,
    /// Whether each bit is read at the speed of the bits before it rather than the pilot's
    /// ([`Bits::one`]).
    at_bits: bool,
    /// The last [`SPEED_BITS`] whole bits, oldest first, each as a 0 bit's pair at its speed (a
    /// 1's halved), and how many have been taken. A pair counted asymmetric is kept out
    /// (`disturbed`): it is a merge's, no speed of the tape's.
    window: [f64; SPEED_BITS],
    taken: usize,
    disturbed: bool,
    /// Whether the first [`SPEED_BITS`] whole bits ran at the pilot's speed, inside the noise
    /// reach: a block drag can slow.
    opened: bool,
    /// How far, as a share of the speed, the noise moves a bit's pair on this source: the crest
    /// on its two outer crossings, the wow's peak, and a step of the source's grid.
    reach: f64,
    /// Whether a bit read so far reads otherwise at the speed of the bits before it.
    departs: bool,
    /// How many bits the threshold has decided so far ([`Bits::one`]), the bits before the first
    /// read here counted in, and which of them it decided within the noise's `reach` of itself.
    decided: usize,
    near: Vec<u32>,
    /// The T-states of every whole pair read so far, and what the saver's timing gives the same
    /// bits: the block's speed as read ([`Bits::bit1_half`]).
    read: [f64; 2],
    /// Whether the block ended between a bit's halves at the next block's lead-in
    /// ([`lead_in_at`]): the bit was read from its first half, and no other follows.
    ended: bool,
}

impl<'a> Bits<'a> {
    fn new(pulses: &'a [Pulse], at: usize, pilot_half: f64, scheme: &'a Scheme) -> Self {
        let speed = scheme.speed(pilot_half);
        // A pulse's T-states over its length on the source's grid: a sample, or a T-state.
        let grid = match (pulses.get(at), pulses.get(at + 1)) {
            (Some(p), Some(q)) if q.start > p.start => p.tstates / (q.start - p.start),
            _ => 1.0,
        };
        Bits {
            pulses,
            scheme,
            at,
            pilot_half,
            speed,
            asymmetric: Vec::new(),
            at_bits: false,
            window: [0.0; SPEED_BITS],
            taken: 0,
            disturbed: false,
            opened: false,
            reach: HALF_CREST / 2.0 + WOW_PEAK + grid / speed.of(2.0 * scheme.zero),
            departs: false,
            decided: 0,
            near: Vec::new(),
            read: [0.0; 2],
            ended: false,
        }
    }

    /// The pair of halves `a` and `b`, from pulses `at`, kept where they differ as no saver writes a
    /// bit's ([`Scheme::asymmetric_halves`]) or sum to more than any bit at the speed of the bits
    /// before them ([`Scheme::merged_pair_least`]).
    fn cell(&mut self, a: f64, b: f64, at: [usize; 2]) -> f64 {
        // The longer half must exceed a 1 bit's: a pair the ROM reads as a 0 with one half all but
        // gone, 59 and 1,651 T, parts as far without being a merge.
        let halves = (a - b).abs() > self.speed.of(self.scheme.asymmetric_halves())
            && a.max(b) > self.speed.of(self.scheme.one);
        // The speed is the bits' ([`Bits::bits_speed`]), which drag and flutter move along; before
        // there are enough, that of every pair read so far. It moves the bound only where the bits
        // run slower than the pilot, as drag slows them.
        let one = if self.taken >= SPEED_BITS {
            // Faster than the pilot the window is pairs read short, no speed of the tape's: a
            // reading out of step reads each 1 bit's second half with the next 0's first, a sum the
            // threshold splits either way.
            self.speed.of(self.scheme.one) * self.bits_speed().max(1.0)
        } else {
            self.bit1_half()
        };
        // The bound's margin over a 1 bit's pair holds the flutter. A bound scaled by a window read
        // short would count every 1 bit's pair as over any bit, keep it out of the window and never
        // let the window recover.
        let sum = a + b > self.scheme.merged_pair_least() * one / self.scheme.one;
        // A pair parted wider than [`Scheme::asymmetric_halves`], up to 1,030 and 2,345 T on a
        // recording whose one kind of edge comes late, is still read by its sum and only counted
        // ([`RawBlock::asymmetric`]).
        if halves || sum {
            self.asymmetric.push(if a > b { (at[0], true) } else { (at[1], false) });
            self.disturbed = true;
        }
        a + b
    }

    /// The half-wave at the cursor, with the glitches before it ([`rom_pulse`]), which only a
    /// block's first half can have, and those behind it.
    fn half(&mut self, timeout: f64) -> Option<f64> {
        let (h, next) = rom_pulse(self.pulses, self.at)?;
        self.at = next;
        let (mut k, mut sum) = (self.at, 0.0);
        while let (Some(a), Some(b)) = (self.pulses.get(k), self.pulses.get(k + 1)) {
            if sum + a.tstates + b.tstates >= GLITCH_MOST {
                break;
            }
            sum += a.tstates + b.tstates;
            k += 2;
        }
        // Only between two half-waves: chatter with no half-wave behind it is the gap's.
        let half_behind = self.pulses.get(k).is_some_and(|p| p.tstates >= GLITCH_MOST && p.tstates < timeout);
        if k > self.at && half_behind {
            self.at = k;
            return Some(h + sum);
        }
        Some(h)
    }

    /// The pair of bit `bit` (counted from the flag's first), or `None` where the bit loop
    /// stops: the pair times out, the pulses run out, or at a byte boundary the next block's
    /// pilot starts, there or behind one pulse. The cursor is left where it was then. `asked`
    /// where a length the block has not reached yet was asked for.
    ///
    /// A pilot run cannot be data ([`pilot_run_at`]), so neither can a byte whose first
    /// half-wave is followed by one: that pulse is what the gap left, such as a pause level cut
    /// in two. But a run of 1 bits that drag or the wow slows to a pilot's pace is pilot to
    /// [`pilot_run_at`] for as long as it lasts; where a length was asked for, the ROM stops
    /// only there, reads such a run as bits and loads the block. So in a block that opened at
    /// the pilot's speed and whose bits before the boundary now run slower than it past the
    /// noise reach ([`Bits::bits_split`]), only a pilot as long as the ROM's leader ends it short
    /// of that length ([`leader_run_at`]): the next block, saved with no pause behind one
    /// shorter than its header asked. Anywhere else a run ends it: a reading begun inside a
    /// pilot reads the rest of it as 1 bits at the pilot's pace, and hiss breaks a pilot short
    /// of a leader's length.
    ///
    /// The next block's lead-in ([`lead_in_at`]) is also looked for at every bit and between a
    /// bit's halves, wherever a run is: a lead-in that wow or flutter has carried off the
    /// block's leader starts inside a byte, and the bit loop would read on into it as 1 bits.
    /// Where it starts between a bit's halves, the bit is read from its first half.
    ///
    /// Where no length was asked for, nothing but the next pilot says where the block ends, and
    /// once [`SPEED_BITS`] bits are read it is also looked for byte by byte at the speed of the
    /// bits before the boundary ([`tone_at`]). Against the block's own pilot, measured before its
    /// bits, wow can carry the next pilot out of the 10% a run allows, and hum clipped on its
    /// crests leaves one half of each crest paired with neither neighbour; the bit loop then
    /// reads on through that pilot as 1 bits, and an even number of its bytes, each 0xFF, keeps
    /// the checksum.
    fn pair(&mut self, bit: usize, asked: bool) -> Option<f64> {
        if self.ended {
            return None;
        }
        let slowed = self.opened && self.bits_speed() > 1.0 + self.reach;
        let lead_in = |bits: &Self| {
            !(asked && slowed)
                && lead_in_at(bits.pulses, bits.at, bits.pilot_half, bits.bit1_half(), bits.scheme)
        };
        if bit > 0 && lead_in(self) {
            return None;
        }
        if bit > 0 && bit.is_multiple_of(8) {
            let pilot = if asked && slowed {
                let leader = |at: usize| leader_run_at(self.pulses, at, self.pilot_half, self.scheme);
                leader(self.at) || leader(self.at + 1)
            } else {
                let bits = (!asked && self.taken >= SPEED_BITS).then(|| self.pilot_half * self.bits_speed());
                let run = |at: usize| {
                    pilot_run_at(self.pulses, at, self.pilot_half, self.scheme)
                        || bits.is_some_and(|half| tone_at(self.pulses, at, half, self.scheme))
                };
                run(self.at) || run(self.at + 1)
            };
            if pilot {
                return None;
            }
        }
        let start = self.at;
        let timeout = self.speed.of(self.scheme.bit_timeout(bit));
        let first = self.half(timeout);
        if let Some(a) = first.filter(|&a| a <= timeout && lead_in(self)) {
            self.ended = true;
            return Some(2.0 * a);
        }
        let second = self.at;
        match first.zip(self.half(timeout)) {
            Some((a, b)) if a + b <= timeout => Some(self.cell(a, b, [start, second])),
            _ => {
                self.at = start;
                None
            }
        }
    }

    /// A 1 bit's half at the speed this block's bits have been read at: every pair read so far
    /// against what the saver's timing gives the same bits; at the pilot's speed before any.
    fn bit1_half(&self) -> f64 {
        let [read, nominal] = self.read;
        if nominal > 0.0 {
            self.scheme.one * read / nominal
        } else {
            self.speed.of(self.scheme.one)
        }
    }

    /// Bit `bit` read from its first half alone, where its second is the gap after the block:
    /// `None` where it is not.
    ///
    /// The saver writes both halves of a bit through the same delay loops (`SA-BIT-1`, and
    /// `SA-SET` for a 1, at 0511 to 0525), so they differ by a few instructions only, and one
    /// half alone tells the bit. No half it writes in data is longer than a 1 bit's, so a second
    /// half past [`Scheme::second_half_most`] is no data. It is the gap when what follows it is no data
    /// either: the next block's pilot, silence past the bit loop's timeout, or the end of the
    /// recording. That is a recording whose last half-wave settles into silence with no edge to
    /// close it, or a pause level that never crosses zero, run together with it.
    fn last_before_gap(&mut self, bit: usize) -> Option<bool> {
        let half_wave =
            |t: f64| (self.speed.of(GLITCH_MOST)..=self.speed.of(self.scheme.second_half_most)).contains(&t);
        let first = self.pulses.get(self.at)?.tstates;
        if !half_wave(first) {
            return None;
        }
        let gap = match self.pulses.get(self.at + 1) {
            None => true,
            Some(second) => {
                second.tstates > self.speed.of(self.scheme.second_half_most)
                    && (self.at + 2 >= self.pulses.len()
                        || second.tstates > self.speed.of(self.scheme.bit_timeout(bit))
                        || pilot_run_at(self.pulses, self.at + 2, self.pilot_half, self.scheme))
            }
        };
        if !gap {
            return None;
        }
        self.at += 1;
        Some(self.one(2.0 * first))
    }

    /// Bit `bit` as the last of a block whose length is known, or `None` where the bit loop stops.
    ///
    /// No length behind it catches a misread, and a gap too short for a pause can stand where
    /// its second half was: the signal settles into silence with no edge to close the half, or a
    /// player's 1 ms pause level follows it. So the second half must prove itself: a data
    /// half-wave, between the shortest half of a 0 bit's pair the ROM reads ([`GLITCH_MOST`])
    /// and [`Scheme::second_half_most`], with no pilot run starting at it. Proven, the pair decides as
    /// every other bit's does; otherwise the first half decides alone, and the pulse after it is
    /// left to the gap.
    ///
    /// A pair can prove its second half and still not be the bit's: the saver closes the block
    /// with a half-wave of its own ([`CLOSING_HALF`]), and where that lobe fades into the
    /// silence a last 0's second half runs into it, 1,800 T, a half its pair proves, and pairs over
    /// the threshold to a 1, as the ROM reads it. Its halves are no bit's, which the saver writes alike,
    /// and the pair lies between the threshold and [`CLOSED_ZERO_MOST`], which no whole bit's does;
    /// there, with the second half the longer by over half the closing half, the first decides.
    fn final_bit(&mut self, bit: usize) -> Option<bool> {
        let start = self.at;
        let timeout = self.speed.of(self.scheme.bit_timeout(bit));
        let first = self.half(timeout).filter(|&h| h <= timeout);
        let Some(first) = first else {
            self.at = start;
            return None;
        };
        let second = self.pulses.get(self.at).map(|p| p.tstates);
        let half_wave =
            |t: f64| (self.speed.of(GLITCH_MOST)..=self.speed.of(self.scheme.second_half_most)).contains(&t);
        if second.is_some_and(half_wave) && !pilot_run_at(self.pulses, self.at, self.pilot_half, self.scheme)
        {
            let at = self.at;
            if let Some(pair) =
                self.half(timeout).filter(|&h| first + h <= timeout).map(|h| self.cell(first, h, [start, at]))
            {
                let closed = pair > self.threshold()
                    && pair <= self.speed.of(CLOSED_ZERO_MOST)
                    && pair - 2.0 * first > self.speed.of(CLOSING_HALF / 2.0);
                if closed {
                    self.disturbed = false;
                    return Some(self.one(2.0 * first));
                }
                return Some(self.whole(pair));
            }
            self.at = at;
        }
        Some(self.one(2.0 * first))
    }

    /// Whether the pair `pair` is a 1 bit, read at the threshold in force ([`Bits::threshold`]).
    ///
    /// A pair within the noise's `reach` of that threshold is kept as read near it (`near`): the
    /// noise that moves a pair so far can have carried it across, and the bit is as likely the
    /// other. No bit a saver writes lies there, a 0's pair a third under the ROM's threshold and
    /// a 1's a third over it, so what does was moved by more than the noise: halves a mix of two
    /// tracks out of step lengthens, an edge the baseline carries late.
    fn one(&mut self, pair: f64) -> bool {
        let at_bits = self.bits_split();
        self.departs |= (pair > self.speed.of(self.scheme.one_above)) != (pair > at_bits);
        let threshold = self.threshold();
        if (pair - threshold).abs() <= self.reach * threshold {
            self.near.push(self.decided as u32);
        }
        self.decided += 1;
        pair > threshold
    }

    /// Whether the whole pair `pair` is a 1 bit ([`Bits::one`]), the pair then taken into the
    /// window of the bits before the next.
    fn whole(&mut self, pair: f64) -> bool {
        let one = self.one(pair);
        self.read[0] += pair;
        self.read[1] += 2.0 * if one { self.scheme.one } else { self.scheme.zero };
        if !std::mem::take(&mut self.disturbed) {
            self.window.rotate_left(1);
            self.window[SPEED_BITS - 1] = if one { pair / 2.0 } else { pair };
            self.taken += 1;
            if self.taken == SPEED_BITS {
                self.opened = (self.bits_speed() - 1.0).abs() <= self.reach;
            }
        }
        one
    }

    /// The threshold a pair is read at: the pilot's speed's, or where the block is read at the speed
    /// of the bits before each pair, theirs ([`Bits::bits_split`]).
    fn threshold(&self) -> f64 {
        if self.at_bits {
            self.bits_split()
        } else {
            self.speed.of(self.scheme.one_above)
        }
    }

    /// The speed of the last [`SPEED_BITS`] whole bits against the pilot's: their median.
    fn bits_speed(&self) -> f64 {
        let mut w = self.window;
        w.sort_by(f64::total_cmp);
        w[SPEED_BITS / 2] / self.speed.of(2.0 * self.scheme.zero)
    }

    /// The threshold at the speed of the bits before the pair: the pilot's, moved by as far as they
    /// run slower than it past the noise reach.
    ///
    /// Every bit of a tape drag has not slowed lies inside the reach, so their median does,
    /// and the block reads at the pilot's speed. Drag holds back a tape that ran at its
    /// pilot's speed, and never runs it faster than the capstan the pilot measured: so the
    /// bits' speed counts only in a block whose first bits ran at the pilot's, and only where
    /// they run slower. A block whose bits open off it is no block drag slowed, but another
    /// saver's behind this pilot, which the ROM's threshold reads.
    fn bits_split(&self) -> f64 {
        let speed = self.bits_speed();
        let pilots = self.speed.of(self.scheme.one_above);
        if self.opened && speed > 1.0 + self.reach {
            pilots * speed / (1.0 + self.reach)
        } else {
            pilots
        }
    }
}

/// Bytes read from pulses.
pub(crate) struct Read {
    pub(crate) bytes: Vec<u8>,
    /// The pulse after the last whole byte.
    pub(crate) end: usize,
    /// Whether the bits ran out before the bytes asked for were read.
    pub(crate) short: bool,
    /// Whether the bits stopped at the end of a byte.
    whole: bool,
    /// The length the read stopped at, if any: `expected`, or a header's 19.
    gate: Option<usize>,
    /// Whether a 0x00 behind a header's 19 bytes was read and left out.
    stray_zero: bool,
    /// The 1 to 7 bits read past the last whole byte: as a byte from its top bit, filled with
    /// 0s, how many bits there are, and the pulse after them.
    pub(crate) remainder: Option<(u8, u8, usize)>,
    /// The pairs read whose halves differ as no saver writes a bit's ([`Scheme::asymmetric_halves`]),
    /// each by its longer half's first pulse and whether that half is the pair's first.
    pub(crate) asymmetric: Vec<(usize, bool)>,
    /// The bits of `bytes` and the remainder, counted from the first, whose pair lay within the
    /// noise's reach of the threshold it was read at ([`Bits::one`]), in order.
    pub(crate) near: Vec<u32>,
    /// Whether a bit reads otherwise at the speed of the bits before it ([`Bits::bits_split`]).
    departs: bool,
    /// Whether the bytes were read at the speed of the bits before each pair ([`read_bytes`]).
    pub(crate) drag: bool,
    /// The last [`SPEED_BITS`] whole bits read and how many were taken, and the block's pairs
    /// against the saver's timing, as `Bits` keeps them: the speed the block ended at.
    pace: Pace,
}

/// How fast a block's bits ran, as [`Bits`] keeps it: its window of the last [`SPEED_BITS`]
/// whole bits, how many were taken, and its pairs against the saver's timing.
type Pace = ([f64; SPEED_BITS], usize, [f64; 2]);

/// Whether `data` is a whole ROM block: a flag and at least a checksum, which holds.
fn complete(data: &[u8]) -> bool {
    proof::of(data) >= Proof::Trivial
}

/// A ROM header's length, flag and checksum included.
const HEADER_LEN: usize = proof::HEADER_LEN;

/// The half-waves of a byte: eight bits of two each.
pub(crate) const BYTE_PULSES: usize = 16;

/// Bytes from pulse `at` on by `scheme`, at the speed `pilot_half` measures, until the bit loop
/// stops ([`Bits::pair`]) or, with `until`, until the next pair would start there: for a reader
/// whose lock is its own and whose block ends where something else says.
///
/// The pulses from `until` on are out of sight, so the loop stops there as it does where a
/// recording ends.
pub(crate) fn read_from(
    pulses: &[Pulse],
    at: usize,
    until: Option<usize>,
    pilot_half: f64,
    scheme: &Scheme,
) -> Read {
    let pulses = until.map_or(pulses, |u| &pulses[..u.min(pulses.len())]);
    read_bytes(pulses, Start::At(at), None, false, pilot_half, scheme)
}

/// `expected` bytes from pulse `at` on by `scheme`, at the speed `pilot_half` measures, or fewer
/// where the bit loop stops first ([`Read::short`]): for a reader whose lock is its own and whose
/// loader's code says how many bytes it loads.
///
/// `runs_on` says that the saver wrote more behind the asked length with no gap between: the
/// next piece of a stream the loader reads in several calls. The last bit then has no closing
/// half-wave and no gap behind it, and is read by its pair as every other bit is; otherwise as a
/// block's last ([`Bits::final_bit`]).
pub(crate) fn read_asked(
    pulses: &[Pulse],
    at: usize,
    expected: usize,
    runs_on: bool,
    pilot_half: f64,
    scheme: &Scheme,
) -> Read {
    read_bytes(pulses, Start::At(at), Some(expected), runs_on, pilot_half, scheme)
}

/// `n` bits from pulse `at` on, each a pair read by `scheme`'s bit loop as a bit inside a byte
/// at the speed `pilot_half` measures, and the pulse after them; `None` where the loop stops
/// first.
pub(crate) fn read_bits(
    pulses: &[Pulse],
    at: usize,
    n: usize,
    pilot_half: f64,
    scheme: &Scheme,
) -> Option<(Vec<bool>, usize)> {
    let mut bits = Bits::new(pulses, at, pilot_half, scheme);
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let pair = bits.pair(1, false)?;
        out.push(bits.whole(pair));
    }
    Some((out, bits.at))
}

/// Bytes from `start` until the bit loop stops ([`Bits::pair`]) or `expected` bytes are read,
/// with `runs_on` whether the signal goes on behind them ([`read_asked`]).
///
/// Every bit is read at the speed the pilot measured. Where drag slowed the block past it
/// ([`SPEED_BITS`]), the checksum fails, and some pair lies between the threshold at the pilot's
/// speed and the threshold at the speed of the bits before it, the block is read again once at the
/// bits' speed. That reading stands where it is the same bits, to the same pulse, and its
/// checksum holds: a window lags drag let go at once, reads the 1 bits past it as 0s, and the
/// checksum is what refuses that reading.
fn read_bytes(
    pulses: &[Pulse],
    start: Start,
    expected: Option<usize>,
    runs_on: bool,
    pilot_half: f64,
    scheme: &Scheme,
) -> Read {
    let read = read_at(pulses, start, expected, runs_on, pilot_half, false, scheme);
    if read.departs && !proof::xor_ok(&read.bytes) {
        let again = read_at(pulses, start, expected, runs_on, pilot_half, true, scheme);
        let same = again.end == read.end
            && again.bytes.len() == read.bytes.len()
            && again.remainder.map(|(_, n, at)| (n, at)) == read.remainder.map(|(_, n, at)| (n, at));
        if same && complete(&again.bytes) {
            return Read { drag: true, ..again };
        }
    }
    read
}

/// [`read_bytes`] at the speed of the pilot, or `at_bits` of the bits before each pair.
///
/// A block whose flag reads 0x00 is a ROM header and stops at its 19 bytes, whatever was
/// expected: the ROM asks for a header by its flag, and loading data it fails at a header's
/// first byte, reading none of it. Where the 19 ask for nothing ([`proof::asks`]), a data
/// block's first byte read 0x00 by chance, and the block is read again as it would be without
/// that stop.
fn read_at(
    pulses: &[Pulse],
    start: Start,
    expected: Option<usize>,
    runs_on: bool,
    pilot_half: f64,
    at_bits: bool,
    scheme: &Scheme,
) -> Read {
    let read = read_gated(pulses, start, expected, runs_on, pilot_half, scheme.headers, at_bits, scheme);
    if scheme.headers
        && read.bytes.len() == HEADER_LEN
        && read.bytes[0] == 0x00
        && proof::asks(&read.bytes).is_none()
    {
        return read_gated(pulses, start, expected, runs_on, pilot_half, false, at_bits, scheme);
    }
    read
}

/// [`read_at`], with `header_gate` whether a 0x00 flag stops the block at 19 bytes.
#[allow(clippy::too_many_arguments)]
fn read_gated(
    pulses: &[Pulse],
    start: Start,
    expected: Option<usize>,
    runs_on: bool,
    pilot_half: f64,
    header_gate: bool,
    at_bits: bool,
    scheme: &Scheme,
) -> Read {
    let mut bits = Bits::new(pulses, start.pulse(), pilot_half, scheme);
    bits.at_bits = at_bits;
    let (mut bytes, mut end) = (Vec::new(), start.pulse());
    // A pilot running on inside the first byte is the pilot the sync was taken in, whose pairs
    // the bit loop would read as 1 bits ([`pilot_runs_on`]).
    if pilot_runs_on(pulses, start.pulse(), pilot_half, false, scheme) {
        let short = expected.is_some();
        return Read {
            bytes,
            end,
            short,
            whole: true,
            gate: expected,
            stray_zero: false,
            remainder: None,
            asymmetric: Vec::new(),
            near: Vec::new(),
            departs: false,
            drag: false,
            pace: ([0.0; SPEED_BITS], 0, [0.0; 2]),
        };
    }
    let mut byte = 0u8;
    let mut bit = 0usize;
    if let Start::Lone(half, _) = start {
        byte = u8::from(bits.one(2.0 * half));
        bit = 1;
    }
    let mut gate = expected;
    loop {
        if header_gate && bytes.len() == 1 && bytes[0] == 0x00 {
            gate = Some(HEADER_LEN);
        }
        if gate.is_some_and(|n| bytes.len() >= n) {
            break;
        }
        // The asked length's last bit, where the signal runs on, is any other bit; a header's
        // 19 are no ask, and the saver closes them.
        let last =
            gate.is_some_and(|n| bytes.len() + 1 == n) && bit % 8 == 7 && !(runs_on && gate == expected);
        let before_gap = bits.last_before_gap(bit);
        let Some(one) = before_gap.or_else(|| {
            if last {
                bits.final_bit(bit)
            } else {
                bits.pair(bit, gate.is_some()).map(|p| bits.whole(p))
            }
        }) else {
            break;
        };
        byte = byte << 1 | u8::from(one);
        bit += 1;
        if bit.is_multiple_of(8) {
            bytes.push(byte);
            byte = 0;
            end = bits.at;
        }
        if before_gap.is_some() {
            break;
        }
    }
    // A tape copier that saves a header whole, its checksum included, has the ROM's saver add a
    // checksum of its own: the bytes already add up to zero, so it is a 0x00. The ROM stops at
    // the 19 bytes, and the byte behind them is read here so that its pulses stay in the
    // block that owns them and the pause is measured from the true gap.
    // Its last bit is the block's last, behind which the saver's closing half-wave lies
    // ([`Bits::final_bit`]). A byte that is no stray zero is not the header's: what the probe
    // read of it, the speed window above all (`pace`, which [`bits_end`] reads on from), is
    // put back as the 19 bytes left it.
    let (mut stray_zero, mut asymmetric) = (false, bits.asymmetric.clone());
    // The bits read near the threshold are the block's own: the probe's byte is none of it.
    let near = std::mem::take(&mut bits.near);
    if gate == Some(HEADER_LEN) && proof::asks(&bytes).is_some() {
        let kept = (bits.window, bits.taken, bits.read, bits.departs, bits.at, bits.ended);
        let mut extra = 0u8;
        let got = (bit..bit + 8).all(|b| {
            let one =
                if b == bit + 7 { bits.final_bit(b) } else { bits.pair(b, false).map(|p| bits.whole(p)) };
            one.map(|one| extra = extra << 1 | u8::from(one)).is_some()
        });
        if got && extra == 0x00 {
            end = bits.at;
            stray_zero = true;
            asymmetric = bits.asymmetric.clone();
        } else {
            (bits.window, bits.taken, bits.read, bits.departs, bits.at, bits.ended) = kept;
        }
    }
    // Short of a length a header asked for; a header's own 19 are no request.
    let short = expected.is_some_and(|n| bytes.len() < n) && gate == expected;
    let rest = bit % 8;
    let remainder = (rest > 0).then(|| (byte << (8 - rest), rest as u8, bits.at));
    Read {
        bytes,
        end,
        short,
        whole: rest == 0,
        gate,
        stray_zero,
        remainder,
        asymmetric,
        near,
        departs: bits.departs,
        drag: false,
        pace: (bits.window, bits.taken, bits.read),
    }
}

/// Where the last whole byte ends that the bit loop reads from pulse `end` on, counting on from
/// bit `read`, which the caller has read already.
///
/// Whole bytes only, as a block with no length ends: 1 to 7 bits behind the last are the boundary,
/// such as a recording's decay behind the saver's last edge, whose pulses pair into a bit.
///
/// They end, as such a block does, where the next block's pilot starts, at the speed of the
/// block's own last bits, `pace` ([`Read::pace`]), too: a header saved with no pause runs into
/// its block's pilot, and flutter can carry that pilot out of a run measured against the
/// header's leader, seconds before. The pairs read past the end move no speed: the pilot, read
/// as bits, would move it to its own.
fn bits_end(
    pulses: &[Pulse],
    end: usize,
    read: usize,
    pilot_half: f64,
    pace: Pace,
    scheme: &Scheme,
) -> usize {
    let mut bits = Bits::new(pulses, end, pilot_half, scheme);
    (bits.window, bits.taken, bits.read) = pace;
    let (mut bit, mut whole) = (read, end);
    while bits.pair(bit, false).is_some() {
        bit += 1;
        if bit.is_multiple_of(8) {
            whole = bits.at;
        }
    }
    whole
}

/// Where the tone holding the pair at `first_checked` begins, and where the run of it the leader
/// locked on does: back over every pulse before it that the sync loop would take as more pilot
/// ([`Scheme::pilot_pulse`]), no further than `floor`.
///
/// The ROM saves its pilot as one unbroken tone, as many half-waves as the `flag` asks for, and
/// a loader's saver as many as its own ([`Scheme::pilot_halves`]). So a dropout or a click that
/// breaks the tone does not end it: pilot heard in front of the break, a run of it
/// ([`pilot_run_at`] at the block's `pilot_half`), is the same pilot's front, as long as it lies
/// inside that many half-waves, counted back from the bits at `bits` past the sync.
/// Counted as pause, it would lengthen the pause in front by its own length, and be said to be a
/// pilot the pause holds. Noise with no pilot run in it moves nothing, and neither does a pilot
/// heard whole: it fills the count by itself.
fn tone_start(
    pulses: &[Pulse],
    floor: usize,
    first_checked: usize,
    bits: usize,
    pilot_half: f64,
    flag: u8,
    scheme: &Scheme,
) -> (usize, usize) {
    let back = |mut i: usize| {
        while i > floor && scheme.pilot_pulse(pulses[i - 1].tstates) {
            i -= 1;
        }
        i
    };
    let lock = back(first_checked);
    let mut tone = lock;
    let halves = if scheme.headers && flag < 0x80 { RomTimings::PILOT_HEADER } else { scheme.pilot_halves };
    let speed = scheme.speed(pilot_half);
    let most = f64::from(halves) * pilot_half + speed.of(scheme.sync1 + scheme.sync2);
    let mut held: f64 = pulses[tone..bits].iter().map(|p| p.tstates).sum();
    let mut k = tone;
    while k > floor {
        k -= 1;
        held += pulses[k].tstates;
        if held > most {
            break;
        }
        if pilot_run_at(pulses, k, pilot_half, scheme) {
            // The run's front, as far as the count reaches.
            while k > floor
                && scheme.pilot_pulse(pulses[k - 1].tstates)
                && held + pulses[k - 1].tstates <= most
            {
                k -= 1;
                held += pulses[k].tstates;
            }
            tone = k;
        }
    }
    (tone, lock)
}
