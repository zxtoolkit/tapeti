// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! A sync pair the recording merged into a neighbouring half-wave, or moved past the ROM's
//! window, read where the block's bits are.
//!
//! The sync pair carries a block's highest tone (2.6/2.4 kHz against a 0 bit's 2 kHz and the
//! pilot's 807 Hz), so a recording that loses its treble loses it first. A lost lobe merges
//! with a neighbouring half-wave: backward into the pilot (about 3,570 T), forward into the
//! first data half (the bits begin half a bit on), or forward into a half that itself passes
//! for pilot (2,257 T). Each form's length predicts the merged pulse and decides within
//! [`DECIDE`]; within [`ASK`] only the readings decide, the one that proves most prevailing. A
//! pair whose split a skewed recording moved can miss the ROM's window and still be a sync pair
//! by its sum, within [`WIDTH`] widened by the pilot's own skew (`Boundary::skew`). The ROM's own
//! reading prevails wherever no reading proves more than it or displaces it at the right phase
//! (`Boundary::half_a_bit_out`), and wherever nothing answers.

use super::{read_bytes, Long, Scheme, Speed, Start, BYTE_PULSES, GLITCH_MOST, HALF_CREST};
use crate::fallback::TONE_RUN;
use crate::proof::{self, Proof};
use crate::pulses::Pulse;
use std::cell::OnceCell;

/// How near the merged pulse must come to a form's prediction for its length to decide.
///
/// From below, the form the length can tell where a tape's hiss is as loud as the slicer reads
/// through: a backward merge behind which the first bit is a 0, its crossings moved by a
/// quarter of a lobe each way, lies 6.7% short of its prediction, and must still be taken, or
/// the block behind it reads a bit late. From above, [`ASK`]: past it nothing is asked of the
/// bytes that could overrule the length. 10% is chosen between.
pub const DECIDE: f64 = 0.10;

/// How near the merged pulse must come to a form's prediction to be asked at all.
///
/// The length cannot decide here, only open the question, and the block each reading makes
/// answers it (`Boundary::rank`). From below, a band-pass on a worn tape annihilates the second sync
/// pulse and moves the crossings around it: the merged pulse then misses its prediction by
/// 11.4% to 14.6%, and a header still reads past it up to 17.5%. From above nothing bounds it
/// but that test, since a wider window only puts more boundaries to the bytes: at 0.20 a real
/// program is lost, and at 0.30 nothing changes but a few chance blocks of five bytes. 0.25 is
/// chosen.
pub const ASK: f64 = 0.25;

/// The share either way of the leader's pilot half that a pulse may lie and still be pilot, and
/// of the saver's sync pair that a pair's sum may lie and still be a sync pair.
///
/// The ROM judges a single half-wave only once, the first sync pulse, and that behind a leader
/// of over 2,000 half-waves; everything else it judges by pairs. Hiss as loud as the slicer reads
/// through moves a half by up to 11.25%, and wow adds 0.42%. From below, the sum window holds the
/// longest first sync pulse the ROM takes beside a saver's second, 1,048 + 735 T, 27.2% over the
/// saver's 1,402; and the pilot window holds the fastest pilot the ROM loads, 0.831 of the
/// saver's, with a half moved by the hiss and the wow, 26.6% under it. From above, a run of 1
/// bits passes for pilot at 1,710 / 2,168 of the speed, and the 0 bit behind it, its pair short
/// by the hiss at its two outer crossings, must stay out of the sum window read at that speed:
/// under 45.9%. At the saver's split, a pair whose first pulse the ROM refuses, 1,049 T, sums to
/// 2,205 T, 57% over, out of the window. 0.35 is chosen between.
pub const WIDTH: f64 = 0.35;

/// How near a pulse past [`WIDTH`] must come to the leader's halves of its parity to be pilot
/// (`Boundary::pilot`): the most hiss as loud as the slicer reads through moves a half, as
/// [`WIDTH`] has it.
pub(super) const KIND_WIDTH: f64 = 0.1125;

/// How many bit pairs `Boundary::fit` weighs: past a ROM header's leading run of equal bits, the
/// 0x00 flag and type, 16 bits that pair alike at either phase, and its name's first character,
/// whose first 1 bit comes by bit 19. Past that bound more pairs only average more noise out.
const FIT_BITS: usize = 96;

/// The block's bits where a merged or moved sync pair left them, where that decides against the
/// ROM's own reading; `None` where that prevails.
///
/// `from` is the pulse behind the leader's pairs and `anchor` the pulse the ROM's sync
/// loop stopped at: its first sync pulse, or the pulse it timed out on. `rom` is where the ROM's
/// bits begin, if it read a sync pair. Each pulse behind the leader that is no pilot
/// ([`WIDTH`]) may be where the pilot ends, in order, up to `anchor`; the ROM's own sync ends
/// the search. A pulse with the pilot running on behind it, there or behind bits that read as
/// the pilot does, all 1s, is not where the pilot ends, but a glitch inside it
/// ([`look_for_pilot`]), whatever form its length fits.
pub(super) fn bits_start(
    pulses: &[Pulse],
    from: usize,
    anchor: usize,
    rom: Option<usize>,
    pilot_half: f64,
    expected: Option<usize>,
    scheme: &Scheme,
) -> Option<Start> {
    // The leader's last halves, by their parity: a pilot whose two kinds of edge lie apart
    // alternates between two lengths.
    let (mut sum, mut n) = ([0.0f64; 2], [0usize; 2]);
    for (i, p) in pulses.iter().enumerate().take(from).skip(from.saturating_sub(TONE_RUN)) {
        sum[i % 2] += p.tstates;
        n[i % 2] += 1;
    }
    let kinds = [0, 1].map(|k| if n[k] > 0 { sum[k] / n[k] as f64 } else { pilot_half });
    let boundary = Boundary {
        pulses,
        scheme,
        pilot_half,
        kinds,
        speed: scheme.speed(pilot_half),
        expected,
        rom,
        rom_rank: OnceCell::new(),
    };
    let to = anchor.min(pulses.len().saturating_sub(1));
    // How the last look through the 1s from a pulse of each parity ended ([`Look`]); a later pulse
    // of that parity ends it the same way. The sync loop reads on through a block that is all pilot
    // to it, and every pair of a slow one can read as a 1 bit, to the end of a recording that ends in it.
    let mut looked: [Option<Look>; 2] = [None, None];
    for b in from..=to {
        if b < anchor && boundary.pilot(b) {
            continue;
        }
        let at = b + 1;
        let runs_on = match looked[at % 2] {
            Some(Look::Found(k)) if at <= k => true,
            Some(Look::Stopped(k)) if at + BYTE_PULSES <= k => false,
            Some(Look::Ended(None)) => true,
            Some(Look::Ended(Some(k))) if at <= k => false,
            _ => {
                let look = look_for_pilot(pulses, at, pilot_half, scheme);
                let runs_on = match look {
                    Look::Found(_) => true,
                    Look::Stopped(_) => false,
                    Look::Ended(no_one) => no_one.is_none(),
                };
                looked[at % 2] = Some(look);
                runs_on
            }
        };
        if runs_on {
            continue;
        }
        if let Some(start) = boundary.at(b) {
            return Some(start);
        }
        if rom == Some(b + 2) {
            return boundary.in_front(b);
        }
    }
    None
}

/// How [`look_for_pilot`] ended.
///
/// Every half-wave it looks at lies in front of that pulse, and every pair it reads as a 1 bit at
/// an even count from where it began, so a look through the 1s from a later pulse at the same
/// parity reads the same pairs on to the same pulse and ends there the same way: where it found
/// the run, from any pulse up to it; where it stopped, from any whose byte lies in front of it;
/// where it went on to the recording's end, from any, and through 1s to the end as well unless the
/// first pair it read as no 1 bit lies at or behind that pulse. A caller that looks from every
/// pulse of a long run of 1s need not read the run again from each ([`bits_start`]).
enum Look {
    /// A pilot run starts at this pulse, the first looked at that one does.
    Found(usize),
    /// None does, and the look stopped at this pulse: a pair that reads as no 1 bit, at an even
    /// count of half-waves from where it began, behind the byte.
    Stopped(usize),
    /// It went on through the 1s to the recording's end; the first pair from where it began, at an
    /// even count, that reads as no 1 bit, where one does: the 1s ran to the end where none does.
    Ended(Option<usize>),
}

/// Whether a pilot run ([`super::pilot_run_at`]) starts at any of the half-waves of a byte from
/// pulse `at` on, or further on while their pairs read as 1 bits: where bits read from `at` would
/// be the pilot they were taken in.
///
/// A ROM block holds a flag and a checksum at least, so the next block's pilot cannot start
/// inside its first byte, and a pilot run is no data. Bits that begin there begin at a glitch
/// inside a pilot, which spoils the half-waves behind it too, so the run is looked for at each
/// of the byte's. A pilot read as bits reads as 1s, and a glitch can spoil more than a byte;
/// but so does a block of nothing but 0xFF bytes saved with no pause, behind a sync pair that
/// says a block is there.
fn look_for_pilot(pulses: &[Pulse], at: usize, pilot_half: f64, scheme: &Scheme) -> Look {
    let speed = scheme.speed(pilot_half);
    let one = |k: usize| {
        pulses.get(k..k + 2).is_some_and(|p| {
            let pair = p[0].tstates + p[1].tstates;
            pair > speed.of(scheme.one_above) && pair <= speed.of(scheme.bit_timeout(1))
        })
    };
    let mut k = 0;
    loop {
        // 1s to the end of the recording are the pilot too, one that the recording ends inside.
        if at + k + TONE_RUN > pulses.len() {
            return Look::Ended((at..pulses.len().saturating_sub(1)).step_by(2).find(|&k| !one(k)));
        }
        if super::pilot_run_at(pulses, at + k, pilot_half, scheme) {
            return Look::Found(at + k);
        }
        k += 1;
        // The run is looked for on through the 1s all the same: the sync here was not read but
        // inferred ([`bits_start`]), and its reading must bear it out.
        if k >= BYTE_PULSES && k.is_multiple_of(2) && !one(at + k) {
            return Look::Stopped(at + k);
        }
    }
}

/// What every reading behind one leader shares.
struct Boundary<'a> {
    pulses: &'a [Pulse],
    scheme: &'a Scheme,
    pilot_half: f64,
    /// The leader's last halves at even pulses and at odd ones, on average.
    kinds: [f64; 2],
    speed: Speed,
    expected: Option<usize>,
    /// Where the ROM's own bits begin, if it read a sync pair, and what they prove.
    rom: Option<usize>,
    rom_rank: OnceCell<Proof>,
}

impl Boundary<'_> {
    /// The bits as the pulse at `b` ends the pilot, where that decides against the ROM.
    fn at(&self, b: usize) -> Option<Start> {
        let len = |k: usize| self.pulses.get(k).map(|p| p.tstates);
        let breaker = len(b)?;
        let syncs = self.speed.of(self.scheme.sync1 + self.scheme.sync2);
        let off = |pred: f64| (breaker - pred).abs() / pred;
        let back_off = off(self.pilot_half + syncs);
        let orphan = len(b + 1).filter(|&o| self.data_half(o));
        let fwd_off = orphan.map_or(f64::INFINITY, |o| off(syncs + o));
        let back = Start::At(b + 1);
        let fwd = |o: f64| self.orphan(o, b + 2);

        // The length decides, unless the other form is open and its reading proves more.
        if let Some(o) = orphan.filter(|_| fwd_off <= DECIDE && fwd_off < back_off) {
            if back_off <= ASK && self.rank(back) > self.rank(fwd(o)) {
                return Some(back);
            }
            return Some(fwd(o));
        }
        if back_off <= DECIDE {
            if let Some(o) = orphan.filter(|_| fwd_off <= ASK) {
                if self.rank(fwd(o)) > self.rank(back) {
                    return Some(fwd(o));
                }
            }
            return Some(back);
        }
        if let Some(start) = self.hidden(b, syncs) {
            return Some(start);
        }
        if self.rom == Some(b + 2) {
            return None;
        }
        // The pair whole, by its sum, unless the ROM's reading proves more. Where the ROM took
        // the pair's second pulse for its sync, its reading lies half a bit out and a block
        // there is one by chance; between two that prove as much, the phase decides
        // (`half_a_bit_out`).
        let (kind, last) = self.skew(b);
        let pair = len(b + 1).map(|t| breaker + t);
        let (floor, ceiling) =
            ((1.0 - WIDTH) * syncs - kind.max(0.0), (1.0 + WIDTH) * syncs + (-kind).max(0.0));
        let whole = Start::At(b + 2);
        if pair.is_some_and(|p| (floor..=ceiling).contains(&p)) {
            let (sum, rom) = (self.rank(whole), self.rom_rank());
            // A ROM reading that proves nothing yields to the pair only under a scheme whose saver
            // writes a checksum. Under one that writes none nothing proves, and only the phase
            // decides, since a loader's 1 and 0 half side by side sum into the window too.
            let unproven = rom == Proof::None && self.scheme.checksum;
            if sum > rom || unproven || sum == rom && self.half_a_bit_out(b + 2) {
                return Some(whole);
            }
        }
        // Only asked: the reading that proves most prevails, the pair whole before either form and
        // one form before the other only where both read the same bytes. The window opens by
        // where the pilot's last edge lies: one half-wave is as far off on hiss as on a pilot.
        let back_open = back_off <= ASK;
        let fwd_open = orphan.filter(|_| fwd_off <= ASK);
        let last_open = pair.is_some_and(|p| p >= floor - (-last).max(0.0) && p <= ceiling + last.max(0.0));
        if !back_open && fwd_open.is_none() && !last_open {
            return None;
        }
        let sum = self.rank(whole);
        let fwd_read = fwd_open.map(|o| (fwd(o), self.reading(fwd(o))));
        let back_read = back_open.then(|| self.reading(back));
        let ask = |r: &Option<(Start, (Proof, Vec<u8>))>| r.as_ref().map_or(Proof::None, |(_, (p, _))| *p);
        let top = sum.max(ask(&fwd_read)).max(back_read.as_ref().map_or(Proof::None, |(p, _)| *p));
        if top < Proof::Checksum || self.rom_rank() >= top {
            return None;
        }
        if sum == top {
            return Some(whole);
        }
        match (fwd_read, back_read) {
            (Some((f, (fp, fwd_bytes))), Some((bp, back_bytes))) if fp == top && bp == top => {
                (fwd_bytes == back_bytes).then_some(if fwd_off < back_off { f } else { back })
            }
            (Some((f, (fp, _))), _) if fp == top => Some(f),
            _ => Some(back),
        }
    }

    /// The bits where the pulse in front of the ROM's anchor, which the sync loop took for
    /// pilot, held the sync pair or part of it: where the ROM's own reading proves nothing and
    /// a reading from there proves a header in every field or answers the header in front.
    ///
    /// The sync loop takes any pulse up to 3,644 T for pilot and judges only the first sync
    /// pulse, so two such boundaries pass it whole. A first sync pulse stretched into the pilot's
    /// window leaves the second for the ROM's first and the block's first half-wave for its
    /// second: the block reads half a bit late, losing a data block's flag of 1 bits, and the
    /// bits start at the ROM's second sync pulse. A backward merge of the pilot's last half
    /// with the sync pair, up to 24% short of its prediction and still within [`ASK`], leaves
    /// the ROM a header's first 0 bit for its sync, read a bit late with its spaces as `0x40`;
    /// the bits start at the ROM's first sync pulse. A header read a bit late is found by its
    /// bytes: the bit the ROM took for its sync pair is the flag's top bit, a header's flag
    /// `0x00` makes it a 0, and shifting back from there finds a header in every field, which a
    /// reading a bit out is not. Any other block proves itself only by its checksum, which such
    /// a reading often keeps, so it stands only behind a pulse that cannot be pilot (off the
    /// pilot past [`HALF_CREST`] and off the leader's halves of its parity, [`KIND_WIDTH`]), and
    /// for the merged form longer than the pilot; it stands as the block a header asked for,
    /// with its checksum good, rarely by chance where the ROM's own reading has failed. Such a
    /// block is read again at its header's length.
    fn in_front(&self, anchor: usize) -> Option<Start> {
        if self.rom_rank() != Proof::None {
            return None;
        }
        let b = anchor.checked_sub(1)?;
        let (t, first) = (self.pulses[b].tstates, self.pulses.get(anchor)?.tstates);
        let off_pilot = (t - self.pilot_half).abs() > HALF_CREST * self.pilot_half
            && (t - self.kinds[b % 2]).abs() > KIND_WIDTH * self.pilot_half;
        let stretched =
            (t + first <= self.speed.of(self.scheme.one_above)).then_some((Start::At(anchor + 1), off_pilot));
        let merged = (Start::At(anchor), off_pilot && t > self.pilot_half);
        stretched.into_iter().chain([merged]).find_map(|(start, boundary)| match self.rank(start) {
            Proof::Header => Some(start),
            p if boundary && self.expected.is_some() && p >= Proof::Verified => Some(start),
            _ => None,
        })
    }

    /// Whether the bytes read from `start` and the ROM's own both check out, and prove as much
    /// ([`proof::of`]): a header whose name holds colour codes proves no more than its checksum
    /// holding over a header's shape, as a reading half a bit out does where its checksum holds.
    fn checks_out_as_rom(&self, start: Start) -> bool {
        let proof = self.reading(start).0;
        proof >= Proof::Trivial && self.rom.is_some_and(|at| self.reading(Start::At(at)).0 == proof)
    }

    /// What the ROM's own reading proves ([`rank`]): nothing where it read no sync pair.
    fn rom_rank(&self) -> Proof {
        *self.rom_rank.get_or_init(|| self.rom.map_or(Proof::None, |at| self.rank(Start::At(at))))
    }

    /// Whether the ROM's reading lies half a bit behind the bits read from pulse `at`: it begins
    /// one pulse later, and the reading from `at` is a block whose pairs lie nearer the bits'
    /// own lengths ([`fit`]).
    ///
    /// Half a bit out, a pair straddles two bits; where they differ it lies between a 0's pair
    /// and a 1's, and decides by which side of the threshold the recording moved it. A recording
    /// that lengthens the second half of a 1 bit and the first of the 0 after it (two channels
    /// a few samples apart, mixed) puts a 1 then a 0 over the threshold and a 0 then a 1 under it,
    /// so most bits read right and a byte goes wrong only where a pair lands just past the
    /// threshold. The checksum is the XOR of every byte, so two such bytes wrong in the same bit
    /// leave it holding.
    fn half_a_bit_out(&self, at: usize) -> bool {
        // Under a scheme whose saver writes a checksum, the reading from `at` must also check out.
        self.rom == Some(at + 1)
            && (!self.scheme.checksum || self.rank(Start::At(at)) >= Proof::Checksum)
            && self.fit(at) < self.fit(at + 1)
    }

    /// Whether the pulse at `b` is pilot: within [`WIDTH`] of the leader's half, or within
    /// [`KIND_WIDTH`] of the leader's halves of its parity.
    ///
    /// Falls slow by a millisecond and more part the pilot's halves by more than [`WIDTH`]
    /// either way, the pairs held, and each long one is then as long as a backward merge: read
    /// from each, the rest of the pilot is 1 bits, 0xFF bytes that leave the checksum as it
    /// was, and of a thousand such readings one holds by chance. Every half of a kind is as
    /// long as the others of its kind, and no merge is: a backward merge is longer by the sync
    /// pair, and the half a forward merge leaves is a bit's. Pairs cannot tell the two apart:
    /// a merged pulse and the half behind it can sum to a pilot pair.
    fn pilot(&self, b: usize) -> bool {
        let t = self.pulses[b].tstates;
        (t - self.pilot_half).abs() <= WIDTH * self.pilot_half
            || (t - self.kinds[b % 2]).abs() <= KIND_WIDTH * self.pilot_half
    }

    /// How far the pilot's edges lie off their transitions, from its halves up to pulse `b`: how
    /// much later its last kind of edge lies than the other kind, and how much earlier its last
    /// edge lies than the others of its kind. Both are 0 where fewer than [`TONE_RUN`] halves are
    /// pilot.
    ///
    /// A pilot's halves are equal on the tape, and a half that starts on one kind of edge and ends
    /// on the other measures its length plus the first edge's displacement less the second's, so
    /// the halves of the two kinds differ by twice the displacement between the kinds. The sync
    /// pair runs from the pilot's last edge to the next edge of that kind, so a skew common to one
    /// kind cancels in its sum, and what is left is how far each of its edges lies off, which
    /// grows with the lobe the edge closes; the pilot's lobes are the longest a block holds, so
    /// their skew bounds the pair's, on the side it names. The pilot's last half starts on an
    /// edge of the other kind like the others of its kind, so it falls short of them by as much
    /// as its own last edge lies early.
    fn skew(&self, b: usize) -> (f64, f64) {
        let (mut sum, mut n) = ([0.0f64; 2], [0usize; 2]);
        let mut last_half = 0.0;
        for (k, i) in (0..b).rev().enumerate() {
            if !self.pilot(i) {
                break;
            }
            let t = self.pulses[i].tstates;
            if k == 0 {
                last_half = t;
            }
            sum[k % 2] += t;
            n[k % 2] += 1;
        }
        if n[0] + n[1] < TONE_RUN || n[1] == 0 {
            return (0.0, 0.0);
        }
        let kind = (sum[0] / n[0] as f64 - sum[1] / n[1] as f64) / 2.0;
        let last = (sum[0] - last_half) / (n[0] - 1) as f64 - last_half;
        (kind, last)
    }

    /// Whether a half-wave of `t` T-states can be half a bit: the bit loop reads it doubled as
    /// one, and it is no glitch.
    fn data_half(&self, t: f64) -> bool {
        t >= GLITCH_MOST && 2.0 * t <= self.speed.of(self.scheme.bit_timeout(0))
    }

    /// The bits of a forward merge: a first bit of which only `orphan` is left, the rest from
    /// pulse `at`. A ROM header's first bit, the flag's top bit, is a 0, so where the orphan
    /// reads as a 1 and the reading with a 0 there is a header, the bit is the header's: only a
    /// crossing the recording moved past the threshold read it otherwise.
    fn orphan(&self, orphan: f64, at: usize) -> Start {
        let start = Start::Lone(orphan, at);
        if 2.0 * orphan <= self.speed.of(self.scheme.one_above) {
            return start;
        }
        let zero = Start::Lone(self.speed.of(self.scheme.zero), at);
        match self.reading(zero) {
            (Proof::Header, _) => zero,
            _ => start,
        }
    }

    /// The bytes read from `start` as the block a header in front asks for, or without one,
    /// and what they prove ([`proof::of`]): nothing where they do not end at a byte, or run
    /// short of what the header asked.
    fn reading(&self, start: Start) -> (Proof, Vec<u8>) {
        let read =
            read_bytes(self.pulses, start, self.expected, false, self.pilot_half, Long::Bit, self.scheme);
        if read.short || !read.whole {
            return (Proof::None, read.bytes);
        }
        (proof::of(&read.bytes), read.bytes)
    }

    /// What the bytes read from `start` prove, as a block: nothing short of a checksum that holds
    /// over more than a misread leaves ([`Proof::Checksum`]; a header must be one in every
    /// field, which one read a bit out is not).
    fn rank(&self, start: Start) -> Proof {
        match self.reading(start).0 {
            p if p >= Proof::Checksum => p,
            _ => Proof::None,
        }
    }

    /// The bits of a hidden forward merge at `b`, where the pulse before it is the merged one
    /// and passed for pilot.
    ///
    /// Neither of the two lengths tested alone decides: a merge with a 0 bit's half is 4% off a pilot
    /// half-wave, and a sync pair stretched by wow passes both tests, so the readings are weighed.
    fn hidden(&self, b: usize, syncs: f64) -> Option<Start> {
        let len = |k: usize| self.pulses.get(k).map(|p| p.tstates);
        let (before, orphan, next) = (len(b.checked_sub(1)?)?, len(b)?, len(b + 1)?);
        // `b` must be half a bit.
        if !self.data_half(orphan) {
            return None;
        }
        let pair = orphan + next;
        let off = |nominal: f64| (pair - nominal).abs() / nominal;
        let (zero, one) = (self.speed.of(2.0 * self.scheme.zero), self.speed.of(2.0 * self.scheme.one));
        // With the pulse behind it, it must lie nearer a bit's pair than the sync pair's sum `syncs`:
        // a real sync pair misses a 0 bit's pair by 18%.
        if off(zero).min(off(one)) >= off(syncs) {
            return None;
        }
        let pred = syncs + orphan;
        let merge_off = (before - pred).abs() / pred;
        // The pulse before must lie within [`ASK`] of `syncs` and `b` together.
        if merge_off > ASK {
            return None;
        }
        // Past [`DECIDE`] the merge is only asked: the band-pass on a worn tape can move the crossing
        // the merged pulse shares with `b` by 18% to 21% of the prediction. Without the two tests
        // inside, only the end of a lock on noise is asked, answered by a checksum holding by chance.
        if merge_off > DECIDE {
            let bit = if 2.0 * orphan > self.speed.of(self.scheme.one_above) { one } else { zero };
            let (sum, merge, run) =
                (before + orphan, syncs + bit, self.pilot_half + self.speed.of(self.scheme.sync1));
            // The two pulses' sum must also lie nearer the sync pair and the whole bit than a pilot
            // half and a first sync pulse, and the merged pulse must be longer than the pilot: a merge
            // holds the sync pair and a whole half, 2,257 T at least.
            if before <= self.pilot_half || (sum - merge).abs() / merge >= (sum - run).abs() / run {
                return None;
            }
            let start = self.orphan(orphan, b + 1);
            // It prevails where its reading proves more, or where both readings check out, prove as
            // much (`checks_out_as_rom`) and its bits pair nearer.
            let in_step = || self.checks_out_as_rom(start) && self.fit(b + 1) < self.fit(b + 2);
            return (self.rank(start) > self.rom_rank() || in_step()).then_some(start);
        }
        let start = self.orphan(orphan, b + 1);
        // Within [`DECIDE`] the merge prevails where its reading proves more than the ROM's, or, tied,
        // where its bits pair nearer the bits' own lengths ([`fit`]).
        let (merge, rom) = (self.rank(start), self.rom_rank());
        let decided = self.fit(b + 1) < self.fit(b + 2);
        (merge > rom || merge == rom && decided).then_some(start)
    }

    /// How far the pairs from pulse `from` lie from the bits' own lengths, on average, as a share:
    /// [`FIT_BITS`] of them at most, as far as the block goes.
    ///
    /// Half a bit out, each pair straddles two bits, and is as long as either wherever the two
    /// are equal; only where they differ does it lie between a 0's pair and a 1's, as far from
    /// both as a pair can. So the phase shows over many pairs, and in none alone.
    fn fit(&self, from: usize) -> f64 {
        let (zero, one) = (self.speed.of(2.0 * self.scheme.zero), self.speed.of(2.0 * self.scheme.one));
        let (mut total, mut n) = (0.0, 0usize);
        for k in 0..FIT_BITS {
            let i = from + 2 * k;
            let (Some(a), Some(b)) = (self.pulses.get(i), self.pulses.get(i + 1)) else { break };
            let pair = a.tstates + b.tstates;
            if pair > self.speed.of(self.scheme.bit_timeout(1))
                || super::pilot_run_at(self.pulses, i, self.pilot_half, self.scheme)
                || super::pilot_run_at(self.pulses, i + 1, self.pilot_half, self.scheme)
            {
                break;
            }
            let off = |nominal: f64| (pair - nominal).abs() / nominal;
            total += off(zero).min(off(one));
            n += 1;
        }
        if n == 0 {
            f64::INFINITY
        } else {
            total / n as f64
        }
    }
}
