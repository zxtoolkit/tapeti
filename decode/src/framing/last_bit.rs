// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! A block's last bit, read from its first half where its second is the gap behind the block.
//!
//! The ROM reads the last bit as it reads every other, by its two edges. The saver writes both
//! halves of a bit alike, so one half tells the bit, and a recording can leave the last bit's
//! second half with no edge to close it: the signal settles into silence, or a pause level runs
//! together with it. [`Bits::last_before_gap`] reads such a bit wherever the gap behind it is
//! plain, and [`Bits::final_bit`] the last bit of a block of known length, whose second half must
//! prove itself.

use super::{pilot_run_at, Bits, GLITCH_MOST};

impl Bits<'_> {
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
    pub(super) fn last_before_gap(&mut self, bit: usize) -> Option<bool> {
        let first = self.half_before_gap(bit)?;
        self.at += 1;
        Some(self.one(2.0 * first))
    }

    /// The half-wave at the cursor where bit `bit` would be read from it alone, its second half
    /// the gap ([`Bits::last_before_gap`]).
    fn half_before_gap(&self, bit: usize) -> Option<f64> {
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
        gap.then_some(first)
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
    pub(super) fn final_bit(&mut self, bit: usize) -> Option<bool> {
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
                // A pair can prove its second half and still not be the bit's, where a last 0's second
                // half ran into the half-wave the saver closes the block with: there the first decides.
                if self.closed_zero(pair, first) {
                    self.disturbed = false;
                    return Some(self.one(2.0 * first));
                }
                return Some(self.whole(pair));
            }
            self.at = at;
        }
        Some(self.one(2.0 * first))
    }
}
