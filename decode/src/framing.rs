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

mod closing;
mod end;
mod last_bit;
mod lobe;
mod measured;
mod merged;
mod short_leader;
mod stray_zero;

pub use end::pilot_run_at;
pub use measured::{measure, Measured, TWO_CLASSES};
pub use merged::{ASK, DECIDE, WIDTH};
pub use short_leader::{LOADER_LEADER_PAIRS, SHORT_LEADER_PAIRS};

use end::bits_end;
use lobe::{Lobes, Long};

use crate::proof;
use crate::pulses::Pulse;
use std::sync::atomic::{AtomicBool, Ordering};
use tapeti_core::types::RomTimings;

/// How many pairs in a row the ROM's leader loop checks before it looks for the sync, behind the
/// one it takes unchecked ([`Scheme::leader_pairs`]).
pub const LEADER_PAIRS: usize = 256;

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
/// reads only to about 1.47 slow, where a 0 bit's pair reaches the threshold. Wow on a tape 15%
/// to 30% off speed, or jitter on one 40% slow, reads with the scaling and not without.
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
    /// the ROM's longer one (`sync_behind`). A turbo loader's blocks are none of that.
    pub headers: bool,
    /// The most half-waves the saver writes in a data block's pilot: the ROM's 3,223. Behind a
    /// leader that broke short the sync loop reads no further than that many, or a header's
    /// 8,063 where `headers` says so (`sync_behind`).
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

/// A block read from pulses.
#[derive(Clone, Debug, PartialEq)]
pub struct RawBlock {
    /// The bytes, flag and checksum included, whole bytes only.
    pub data: Vec<u8>,
    /// The first pulse of the pilot tone the leader locked on: a break in the pilot ends the tone.
    pub tone: usize,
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
    /// How many of its pairs held a lost lobe and were read as the two bits each holds
    /// (`Bits::lobe`).
    pub lost_lobes: usize,
    /// Whether its checksum holds, and read otherwise at a pair that holds a lost lobe it is other
    /// bytes whose checksum holds too (`lobe::read`): read by its pairs' sums, with such a pair as
    /// its two bits, the pair one of `asymmetric`; read with such pairs as their two bits
    /// (`lost_lobes`), with one of them read as a 0 and a 1 as three 0 bits.
    pub disputed: bool,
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
/// for, as long and its checksum good ([`proof::Proof::Answer`]); or a header that the next block
/// answers, whatever its name ([`proof::between`]).
pub fn next_block(
    pulses: &[Pulse],
    from: usize,
    expected: Option<usize>,
    scheme: &Scheme,
    cancel: &AtomicBool,
) -> Option<RawBlock> {
    search(pulses, from, Bound::Leader(usize::MAX), expected, scheme, cancel, true)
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
    search(pulses, from, Bound::Leader(until), expected, scheme, cancel, true)
}

/// [`next_block`] where the block it reads has its tone ([`RawBlock::tone`]) in front of `before`;
/// `None` where it has not.
///
/// A caller to which a block whose tone begins at `before` or later makes no difference need not
/// have the search go on to the recording's end: it stops at the first lock whose tone cannot reach
/// back in front of `before`.
pub fn next_block_before(
    pulses: &[Pulse],
    from: usize,
    before: usize,
    expected: Option<usize>,
    scheme: &Scheme,
    cancel: &AtomicBool,
) -> Option<RawBlock> {
    search(pulses, from, Bound::Tone(before), expected, scheme, cancel, true).filter(|b| b.tone < before)
}

/// A leader and sync found by a scheme's loader, with no byte read behind them: for a reader
/// whose bytes are its own ([`next_lock`]).
pub(crate) struct Lock {
    /// The first pulse of the pilot tone the leader locked on ([`RawBlock::tone`]).
    pub tone: usize,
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
                let tone = tone_start(pulses, from, first_checked, scheme);
                let pilot_pulses = bits.saturating_sub(2).saturating_sub(tone);
                return Some(Lock { tone, pilot_half, pilot_pulses, bits });
            }
            Err(Lost::Leader(i, _) | Lost::At(i)) => start = i.max(start + 1),
            Err(Lost::End) => return None,
        }
    }
}

/// How far [`search`] looks.
#[derive(Clone, Copy)]
enum Bound {
    /// For a leader from no pulse past this one ([`next_block_by`]).
    Leader(usize),
    /// For a block whose tone begins in front of this pulse ([`next_block_before`]).
    Tone(usize),
}

/// [`next_block`]'s search from pulse `from`, starting again behind each lock that breaks or reads
/// no byte, as the ROM does (`LD-START`, `056C`), as far as `bound`.
///
/// A block's tone reaches back no further than `from`, and a header behind a short leader asks the
/// next block for its answer where `look_behind` is set ([`short_leader::block`]).
fn search(
    pulses: &[Pulse],
    from: usize,
    bound: Bound,
    expected: Option<usize>,
    scheme: &Scheme,
    cancel: &AtomicBool,
    look_behind: bool,
) -> Option<RawBlock> {
    let (floor, mut start) = (from, from);
    // Under `Bound::Tone`, the pulses up to this one are pilot to the sync loop, from the one in
    // front of the bound on.
    let mut pilot_to = match bound {
        Bound::Tone(before) => floor.max(before.saturating_sub(1)),
        Bound::Leader(_) => floor,
    };
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        match bound {
            Bound::Leader(until) if start > until => return None,
            // A lock's tone reaches back from the pair it checks first over every pulse the sync loop
            // takes for pilot, no further than `floor` ([`tone_start`]). Behind a pulse that is none,
            // from the one in front of `before` on, this lock's tone and every later lock's begin there.
            Bound::Tone(before) => {
                if floor >= before {
                    return None;
                }
                let first_checked = (start + 2).min(pulses.len());
                while pilot_to < first_checked {
                    if !scheme.pilot_pulse(pulses[pilot_to].tstates) {
                        return None;
                    }
                    pilot_to += 1;
                }
            }
            Bound::Leader(_) => {}
        }
        match lock(pulses, start, expected, scheme) {
            Ok(locked) => {
                let bits = locked.bits;
                if let Some(b) = block_from(pulses, floor, locked, expected, scheme) {
                    return Some(b);
                }
                start = bits.pulse();
            }
            Err(Lost::Leader(i, pairs)) => {
                let short =
                    short_leader::block(pulses, floor, start, pairs, expected, scheme, cancel, look_behind);
                if short.is_some() {
                    return short;
                }
                start = i.max(start + 1);
            }
            Err(Lost::At(i)) => start = i.max(start + 1),
            Err(Lost::End) => return None,
        }
    }
}

/// The block `locked` reads, its tone reaching back no further than `floor`; `None` where it
/// reads no byte.
fn block_from(
    pulses: &[Pulse],
    floor: usize,
    locked: Locked,
    expected: Option<usize>,
    scheme: &Scheme,
) -> Option<RawBlock> {
    let Locked { first_checked, bits, pilot_half, merged_sync, sync } = locked;
    let by = |long: Long| read_bytes(pulses, bits, expected, false, pilot_half, long, scheme);
    let mut read = lobe::read(scheme, by);
    let lost_lobes = read.lost_lobes();
    let used_bits = read.last_byte(scheme);
    let Read { bytes, end, short, gate, stray_zero, asymmetric, mut near, pace, disputed, .. } = read;
    if bytes.is_empty() {
        return None;
    }
    // Bits past the bytes kept, the boundary's, are none of the block's.
    near.retain(|&bit| (bit as usize) < 8 * bytes.len());
    let tone = tone_start(pulses, floor, first_checked, scheme);
    // Only a length can stop the ROM short of the bits; the bytes run out where they do
    // otherwise.
    let stopped = gate.is_some_and(|n| bytes.len() >= n);
    let bits_end =
        if stopped { bits_end(pulses, end, 8 * bytes.len(), pilot_half, pace, scheme) } else { end };
    Some(RawBlock {
        data: bytes,
        tone,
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
        lost_lobes,
        disputed,
    })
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
    /// At the first sync pulse, from `at`, with a second too long behind it from `second`.
    LongSecond { at: usize, second: usize },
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
    sync_behind(pulses, first_checked, scheme.leader_pairs, expected, None, scheme)
}

/// The first pulse of the pilot tone the leader locked on, the pair at `first_checked` in it: back
/// over every pulse before it that the sync loop would take as more pilot
/// ([`Scheme::pilot_pulse`]), no further than `floor`.
fn tone_start(pulses: &[Pulse], floor: usize, first_checked: usize, scheme: &Scheme) -> usize {
    let mut i = first_checked;
    while i > floor && scheme.pilot_pulse(pulses[i - 1].tstates) {
        i -= 1;
    }
    i
}

/// The sync behind the `pairs` leader pairs from `first_checked`, as the ROM finds it or as a
/// merged sync left it ([`merged`]), read at the speed the pairs measure.
///
/// Where `until` is set, the sync loop reads no pulse from there on and stops there as at a
/// timeout ([`sync_loop`]): behind a leader that broke short ([`short_leader`]).
fn sync_behind(
    pulses: &[Pulse],
    first_checked: usize,
    pairs: usize,
    expected: Option<usize>,
    until: Option<usize>,
    scheme: &Scheme,
) -> Result<Locked, Lost> {
    let behind = first_checked + 2 * pairs;
    let sum: f64 = pulses[first_checked..behind].iter().map(|p| p.tstates).sum();
    let pilot_half = sum / (2 * pairs) as f64;
    let stop = sync_loop(pulses, behind, scheme.speed(pilot_half), until, scheme)?;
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
                return Ok(SyncLoop::LongSecond { at: i, second });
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

/// How far hiss as loud as the slicer reads through moves a crossing, as a share of the half-wave
/// it closes: the crest the slicing level leaves on a lobe's slope, √2 / 4π, 11.25%.
pub const HALF_CREST: f64 = std::f64::consts::SQRT_2 / (4.0 * std::f64::consts::PI);

/// The peak of a consumer transport's wow, 0.3% RMS, as a sinusoid's: 0.42%.
pub const WOW_PEAK: f64 = std::f64::consts::SQRT_2 * 0.003;

/// How many whole bits before a pair give the speed of the bits there: their median (`Bits::bits_speed`).
///
/// From below, three are the fewest whose median holds the speed through one disturbed bit, which
/// moves a mean; from above, each more lags a change of speed by another bit.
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
    /// The last [`SPEED_BITS`] whole bits, oldest first, each as a 0 bit's pair at its speed (a
    /// 1's halved), and how many have been taken. A pair counted asymmetric is kept out
    /// (`disturbed`): it is a merge's, no speed of the tape's.
    window: [f64; SPEED_BITS],
    taken: usize,
    disturbed: bool,
    /// How far, as a share of the speed, the noise moves a bit's pair on this source: the crest
    /// on its two outer crossings, the wow's peak, and a step of the source's grid.
    reach: f64,
    /// How many bits the threshold has decided so far ([`Bits::one`]), the bits before the first
    /// read here counted in, and which of them it decided within the noise's `reach` of itself.
    decided: usize,
    near: Vec<u32>,
    /// The T-states of every whole pair read so far, and what the saver's timing gives the same
    /// bits: the block's speed as read ([`Bits::bit1_half`]).
    read: [f64; 2],
    /// Whether the block ended between a bit's halves at the next block's lead-in
    /// (`end::lead_in_at`): the bit was read from its first half, and no other follows.
    ended: bool,
    /// What the loop keeps of the pairs that hold a lost lobe, and whether it reads each as the
    /// two bits it holds ([`lobe`]).
    lobes: Lobes,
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
            window: [0.0; SPEED_BITS],
            taken: 0,
            disturbed: false,
            reach: HALF_CREST / 2.0 + WOW_PEAK + grid / speed.of(2.0 * scheme.zero),
            decided: 0,
            near: Vec::new(),
            read: [0.0; 2],
            ended: false,
            lobes: Lobes::default(),
        }
    }

    /// The pair of halves `a` and `b`, from pulses `at`, kept where it is none a saver writes as a
    /// bit ([`Bits::unsaved`]).
    fn cell(&mut self, a: f64, b: f64, at: [usize; 2]) -> f64 {
        // A pair parted wider than [`Scheme::asymmetric_halves`], up to 1,030 and 2,345 T on a
        // recording whose one kind of edge comes late, is still read by its sum and only counted
        // ([`RawBlock::asymmetric`]).
        if self.unsaved(a, b) {
            self.asymmetric.push(if a > b { (at[0], true) } else { (at[1], false) });
            self.disturbed = true;
        }
        a + b
    }

    /// Whether the halves `a` and `b` make a pair no saver writes as a bit: they differ as none
    /// does ([`Scheme::asymmetric_halves`]) or sum to more than any bit at the speed of the bits
    /// before them ([`Scheme::merged_pair_least`]).
    fn unsaved(&self, a: f64, b: f64) -> bool {
        // The longer half must exceed a 1 bit's: a pair the ROM reads as a 0 with one half all but
        // gone, 59 and 1,651 T, parts as far without being a merge.
        let halves = (a - b).abs() > self.speed.of(self.scheme.asymmetric_halves())
            && a.max(b) > self.speed.of(self.scheme.one);
        // The bound's margin over a 1 bit's pair holds the flutter. A bound scaled by a window read
        // short would count every 1 bit's pair as over any bit, keep it out of the window and never
        // let the window recover.
        halves || a + b > self.scheme.merged_pair_least() * self.one_half() / self.scheme.one
    }

    /// A 1 bit's half at the speed of the bits before the cursor ([`Bits::bits_speed`]), which
    /// drag and flutter move along; before there are enough, at that of every pair read so far.
    /// The bits' speed counts only where they run slower than the pilot, as drag slows them.
    fn one_half(&self) -> f64 {
        if self.taken >= SPEED_BITS {
            // Faster than the pilot the window is pairs read short, no speed of the tape's: a
            // reading out of step reads each 1 bit's second half with the next 0's first, a sum the
            // threshold splits either way.
            self.speed.of(self.scheme.one) * self.bits_speed().max(1.0)
        } else {
            self.bit1_half()
        }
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
    /// stops: the pair times out, the pulses run out, or the next block starts in front of it
    /// ([`Bits::ends_before`]). The cursor is left where it was then. `asked` where a length the
    /// block has not reached yet was asked for.
    ///
    /// Where the next block's lead-in starts between the bit's halves, the bit is read from its
    /// first half ([`Bits::ended_between`]).
    fn pair(&mut self, bit: usize, asked: bool) -> Option<f64> {
        if self.ends_before(bit, asked) {
            return None;
        }
        let start = self.at;
        let timeout = self.speed.of(self.scheme.bit_timeout(bit));
        let first = self.half(timeout);
        if let Some(pair) = first.and_then(|a| self.ended_between(a, timeout)) {
            return Some(pair);
        }
        let second = self.at;
        let halves = first.zip(self.half(timeout));
        // A pair that holds a lost lobe, however long: two 1 bits' lasts past the timeout.
        if let Some(sum) = halves.and_then(|(a, b)| self.lost_lobe(a, b)) {
            return Some(sum);
        }
        match halves {
            Some((a, b)) if a + b <= timeout => Some(self.cell(a, b, [start, second])),
            _ => {
                self.at = start;
                None
            }
        }
    }

    /// Bit `bit` read from its pair ([`Bits::pair`]) and taken into the window ([`Bits::whole`]):
    /// `None` where the bit loop stops.
    ///
    /// A pair that holds a lost lobe is two bits where it is read so ([`Bits::lobe`]): the first
    /// here, and the second kept for the caller to take in front of the next bit
    /// ([`Bits::second_of_two`]). Neither is taken into the window, whose pairs are one bit's.
    fn bit(&mut self, bit: usize, asked: bool) -> Option<bool> {
        let pair = self.pair(bit, asked)?;
        if let Some(first) = self.first_of_two(pair) {
            return Some(first);
        }
        Some(self.whole(pair))
    }

    /// Bit `bit` by the reading its place asks for, and whether it is one read in front of the gap
    /// behind the block ([`Bits::last_before_gap`]), which no bit follows; `None` where the bit
    /// loop stops.
    ///
    /// The second bit of a pair that holds a lost lobe is read already ([`Bits::bit`]) and comes
    /// first. `last` says the bit is an asked length's last, read as a block's last
    /// ([`Bits::final_bit`]); `asked` that a length was asked for.
    fn next_bit(&mut self, bit: usize, last: bool, asked: bool) -> Option<(bool, bool)> {
        if let Some(second) = self.second_of_two() {
            return Some((second, false));
        }
        if let Some(one) = self.last_before_gap(bit) {
            return Some((one, true));
        }
        let one = if last { self.final_bit(bit) } else { self.bit(bit, asked) };
        one.map(|one| (one, false))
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

    /// Whether the pair `pair` is a 1 bit, read at the threshold in force ([`Bits::threshold`]).
    ///
    /// A pair within the noise's `reach` of that threshold is kept as read near it (`near`): the
    /// noise that moves a pair so far can have carried it across, and the bit is as likely the
    /// other. No bit a saver writes lies there, a 0's pair a third under the ROM's threshold and
    /// a 1's a third over it, so what does was moved by more than the noise: halves a mix of two
    /// tracks out of step lengthens, an edge the baseline carries late.
    fn one(&mut self, pair: f64) -> bool {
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
        }
        one
    }

    /// The threshold a pair is read at: the pilot's speed's.
    fn threshold(&self) -> f64 {
        self.speed.of(self.scheme.one_above)
    }

    /// The speed of the last [`SPEED_BITS`] whole bits against the pilot's: their median.
    fn bits_speed(&self) -> f64 {
        let mut w = self.window;
        w.sort_by(f64::total_cmp);
        w[SPEED_BITS / 2] / self.speed.of(2.0 * self.scheme.zero)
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
    /// The last [`SPEED_BITS`] whole bits read and how many were taken, and the block's pairs
    /// against the saver's timing, as `Bits` keeps them: the speed the block ended at.
    pace: Pace,
    /// Whether a pair that holds a lost lobe was read as the two bits it holds ([`Bits::lobe`]),
    /// how many such pairs the read met, and how many of those it read as a 0 and a 1 whose lone
    /// half is the 0's ([`lobe::Long::Zeros`]).
    split: bool,
    lobes: usize,
    mixed: usize,
    /// Whether the block is other bytes whose checksum holds too where it is read otherwise at a
    /// pair that holds a lost lobe: as its two bits where it was read by its sum, or as three 0
    /// bits where it was read as a 0 and a 1 ([`lobe::read`]).
    pub(crate) disputed: bool,
}

impl Read {
    /// Takes the bits past the last whole byte for the block's last byte where its saver ends a
    /// block inside one, and says how many bits of the last byte were read: 8 where they are left
    /// out.
    ///
    /// A saver that ends its blocks in a checksum, or writes whole bytes, ends them on a byte: such
    /// bits are none of the block's. Behind a whole block they are the boundary, such as a
    /// recording's decay behind the saver's last edge, whose pulses pair into a bit, or the next
    /// block's pilot where no pause comes between; behind a damaged one, bits of a rest that did
    /// not read. A saver that writes neither ends a block where its bits end, inside a byte as often
    /// as not: the bits are its last byte, filled with 0s.
    fn last_byte(&mut self, scheme: &Scheme) -> u8 {
        let boundary = scheme.checksum || scheme.whole_bytes;
        let Some((last, n, after)) = self.remainder.filter(|_| !self.bytes.is_empty() && !boundary) else {
            return 8;
        };
        self.bytes.push(last);
        self.end = after;
        n
    }
}

/// How fast a block's bits ran, as [`Bits`] keeps it: its window of the last [`SPEED_BITS`]
/// whole bits, how many were taken, and its pairs against the saver's timing.
type Pace = ([f64; SPEED_BITS], usize, [f64; 2]);

/// A ROM header's length, flag and checksum included.
const HEADER_LEN: usize = proof::HEADER_LEN;

/// The half-waves of a byte: eight bits of two each, the fewest a byte read takes, since a folded
/// glitch only adds pulses.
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
    read_bytes(pulses, Start::At(at), None, false, pilot_half, Long::Bit, scheme)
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
    read_bytes(pulses, Start::At(at), Some(expected), runs_on, pilot_half, Long::Bit, scheme)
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

/// What the byte loop read ([`byte_loop`]).
struct Loaded {
    /// The whole bytes, and the pulse after the last.
    bytes: Vec<u8>,
    end: usize,
    /// The bits read of the byte the loop stopped in, and how many bits it read in all.
    byte: u8,
    bit: usize,
    /// The length the loop stopped at, if any: `expected`, or a header's 19.
    gate: Option<usize>,
}

/// The byte loop (`LD-LOOP`, `05A9`, around `LD-8-BITS`, `05CA`) over `bits` from `start`: each
/// bit shifted into its byte and each whole byte kept, until the length asked for is read or the
/// bit loop stops.
///
/// `expected`, `runs_on` and `header_gate` are [`read_gated`]'s.
fn byte_loop(
    bits: &mut Bits,
    start: Start,
    expected: Option<usize>,
    runs_on: bool,
    header_gate: bool,
) -> Loaded {
    let (mut bytes, mut end) = (Vec::new(), start.pulse());
    // A first bit of which one half-wave is left is read from it ([`merged`]).
    let (mut byte, mut bit) = match start {
        Start::Lone(half, _) => (u8::from(bits.one(2.0 * half)), 1usize),
        Start::At(_) => (0u8, 0usize),
    };
    let mut gate = expected;
    loop {
        gate = flag_gate(gate, header_gate, &bytes);
        if gate.is_some_and(|n| bytes.len() >= n) {
            break;
        }
        // The asked length's last bit, where the signal runs on, is any other bit; a header's
        // 19 are no ask, and the saver closes them.
        let last =
            gate.is_some_and(|n| bytes.len() + 1 == n) && bit % 8 == 7 && !(runs_on && gate == expected);
        let Some((one, before_gap)) = bits.next_bit(bit, last, gate.is_some()) else {
            break;
        };
        byte = byte << 1 | u8::from(one);
        bit += 1;
        if bit.is_multiple_of(8) {
            bytes.push(byte);
            byte = 0;
            end = bits.at;
        }
        if before_gap {
            break;
        }
    }
    Loaded { bytes, end, byte, bit, gate }
}

/// The length the byte loop stops at once `bytes` are read: a header's 19 where they are a flag
/// of 0x00 and `header_gate` is set, `gate` otherwise.
///
/// The ROM is told which flag to load (`LD-FLAG`, `05B3`) and asks for a header as flag 0x00 and
/// its 17 bytes; a reader that is not told takes the flag for the ask ([`read_bytes`]).
fn flag_gate(gate: Option<usize>, header_gate: bool, bytes: &[u8]) -> Option<usize> {
    if header_gate && bytes.len() == 1 && bytes[0] == 0x00 {
        Some(HEADER_LEN)
    } else {
        gate
    }
}

/// Bytes from `start` until the bit loop stops ([`Bits::pair`]) or `expected` bytes are read,
/// with `runs_on` whether the signal goes on behind them ([`read_asked`]) and `long` what a
/// half-wave longer than any the saver writes is to the loop ([`Long`]). Every bit is read at the
/// speed the pilot measured.
///
/// A block whose flag reads 0x00 is a ROM header and stops at its 19 bytes, whatever was
/// expected: the ROM asks for a header by its flag, and loading data it fails at a header's
/// first byte, reading none of it. Where the 19 ask for nothing ([`proof::asks`]), a data
/// block's first byte read 0x00 by chance, and the block is read again as it would be without
/// that stop.
fn read_bytes(
    pulses: &[Pulse],
    start: Start,
    expected: Option<usize>,
    runs_on: bool,
    pilot_half: f64,
    long: Long,
    scheme: &Scheme,
) -> Read {
    let gated = |header_gate: bool| {
        read_gated(pulses, start, expected, runs_on, pilot_half, header_gate, long, scheme)
    };
    let read = gated(scheme.headers);
    if scheme.headers
        && read.bytes.len() == HEADER_LEN
        && read.bytes[0] == 0x00
        && proof::asks(&read.bytes).is_none()
    {
        return gated(false);
    }
    read
}

/// [`read_bytes`], with `header_gate` whether a 0x00 flag stops the block at 19 bytes: what the
/// byte loop reads ([`byte_loop`]), with a tape copier's 0x00 behind a header
/// ([`Bits::stray_zero`]).
#[allow(clippy::too_many_arguments)]
fn read_gated(
    pulses: &[Pulse],
    start: Start,
    expected: Option<usize>,
    runs_on: bool,
    pilot_half: f64,
    header_gate: bool,
    long: Long,
    scheme: &Scheme,
) -> Read {
    let mut bits = Bits::new(pulses, start.pulse(), pilot_half, scheme);
    bits.read_long(long);
    let Loaded { bytes, mut end, byte, bit, gate } =
        byte_loop(&mut bits, start, expected, runs_on, header_gate);
    // A tape copier's 0x00 behind a header's 19 bytes is read so that its pulses stay in the block
    // that owns them ([`Bits::stray_zero`]). A byte that is none is not the header's: the pairs
    // the probe counted asymmetric are left out with it.
    let (mut stray_zero, mut asymmetric) = (false, bits.asymmetric.clone());
    // The bits read near the threshold are the block's own: the probe's byte is none of it.
    let near = std::mem::take(&mut bits.near);
    if gate == Some(HEADER_LEN) && proof::asks(&bytes).is_some() && bits.stray_zero(bit) {
        end = bits.at;
        stray_zero = true;
        asymmetric = bits.asymmetric.clone();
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
        pace: (bits.window, bits.taken, bits.read),
        split: bits.lobes.split,
        lobes: bits.lobes.met,
        mixed: bits.lobes.mixed,
        disputed: false,
    }
}
