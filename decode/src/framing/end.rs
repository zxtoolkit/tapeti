// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Where a block's bits end that no length ends: at the next block's pilot.
//!
//! The ROM is told how many bytes to load and reads no further. Here a block may have no header
//! in front to say, or stop short of what one said, and it ends where the next block's pilot
//! starts: a pilot run at the block's own speed ([`pilot_run_at`]), a tone at the speed of the
//! bits before it (`tone_at`), or a lead-in that wow or flutter has carried off both
//! (`lead_in_at`). The bit loop asks in front of every pair and between its halves
//! (`Bits::ends_before`, `Bits::ended_between`).

use super::{Bits, Pace, Scheme, BYTE_PULSES, SPEED_BITS, WIDTH};
use crate::fallback::TONE_RUN;
use crate::pulses::Pulse;

/// Whether the `TONE_RUN` pulses from `i` are a pilot tone, by pairs.
///
/// Each pulse is one the sync loop takes for more pilot ([`Scheme::pilot_pulse`]) at the speed
/// `pilot_half` measures, and pairs with a neighbour into a pilot pair, two of that half within
/// 10%. No byte of data holds such a run: a 1 bit's pair is 3,420 T against a 4,336 T pilot
/// pair, 21% under it, so a single pair cannot tell a pilot half from a plausible 1 bit's half,
/// but a run of them can. The pairs, not the halves, are the measure: a data half still pairs
/// with the pilot half behind it only 10.6% short, even on a recording that moves one kind of
/// edge against the other. A glitch, the two pulses hiss cuts into a half-wave, is folded into
/// it before pairing ([`super::GLITCH_MOST`]), as the ROM, waiting after every edge, never sees it.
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

impl Bits<'_> {
    /// Whether the block ends in front of bit `bit` (counted from the flag's first): at a byte
    /// boundary the next block's pilot starts, there or behind one pulse, or at any bit its
    /// lead-in does. `asked` where a length the block has not reached yet was asked for.
    ///
    /// A pilot run cannot be data ([`pilot_run_at`]), so neither can a byte whose first
    /// half-wave is followed by one: that pulse is what the gap left, such as a pause level cut
    /// in two.
    ///
    /// The next block's lead-in ([`lead_in_at`]) is also looked for at every bit and between a
    /// bit's halves, wherever a run is: a lead-in that wow or flutter has carried off the
    /// block's leader starts inside a byte, and the bit loop would read on into it as 1 bits.
    ///
    /// Where no length was asked for, nothing but the next pilot says where the block ends, and
    /// once [`SPEED_BITS`] bits are read it is also looked for byte by byte at the speed of the
    /// bits before the boundary ([`tone_at`]). Against the block's own pilot, measured before its
    /// bits, wow can carry the next pilot out of the 10% a run allows, and hum clipped on its
    /// crests leaves one half of each crest paired with neither neighbour; the bit loop then
    /// reads on through that pilot as 1 bits, and an even number of its bytes, each 0xFF, keeps
    /// the checksum.
    pub(super) fn ends_before(&self, bit: usize, asked: bool) -> bool {
        if self.ended {
            return true;
        }
        if bit > 0 && self.lead_in() {
            return true;
        }
        if bit > 0 && bit.is_multiple_of(8) {
            let bits = (!asked && self.taken >= SPEED_BITS).then(|| self.pilot_half * self.bits_speed());
            // A run ends the block: a reading begun inside a pilot reads the rest of it as 1 bits at
            // the pilot's pace, and hiss breaks a pilot short of a leader's length. So does a run of 1
            // bits the wow slows to a pilot's pace, where the ROM, told a length, reads it as bits.
            let run = |at: usize| {
                pilot_run_at(self.pulses, at, self.pilot_half, self.scheme)
                    || bits.is_some_and(|half| tone_at(self.pulses, at, half, self.scheme))
            };
            return run(self.at) || run(self.at + 1);
        }
        false
    }

    /// The pair of a bit whose first half, `a` T-states, is a half-wave within `timeout` and has
    /// the next block's lead-in behind it: the half doubled, the block ended there, so that no
    /// other pair follows.
    pub(super) fn ended_between(&mut self, a: f64, timeout: f64) -> Option<f64> {
        if a <= timeout && self.lead_in() {
            self.ended = true;
            return Some(2.0 * a);
        }
        None
    }

    /// Whether the next block's lead-in starts at the cursor ([`lead_in_at`]).
    fn lead_in(&self) -> bool {
        lead_in_at(self.pulses, self.at, self.pilot_half, self.bit1_half(), self.scheme)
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
pub(super) fn bits_end(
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
