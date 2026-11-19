// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! A block's last 0 bit whose second half ran into the half-wave the saver closes the block with.

use super::Bits;

/// The half-wave the saver closes a block with, behind its last bit's (`SA-BYTES`' last edge).
const CLOSING_HALF: f64 = 945.0;

/// The longest pair a last 0 bit makes with the saver's closing half run into its second half:
/// 855 + 855 + 945 = 2,655 T, and 11.25% over it, the most hiss as loud as the slicer reads
/// through moves a half ([`super::HALF_CREST`]). A 1 bit's pair, 3,420 T, lies over it by as much
/// under.
const CLOSED_ZERO_MOST: f64 = 2954.0;

impl Bits<'_> {
    /// Whether `pair`, the last bit's of a block of known length, its first half `first` T-states
    /// and its second one that proved itself (`Bits::final_bit`), is a 0 bit's run into the
    /// saver's closing half-wave, which the first half then decides alone.
    ///
    /// The saver closes the block with a half-wave of its own ([`CLOSING_HALF`]), and where that
    /// lobe fades into the silence a last 0's second half runs into it, 1,800 T, a half its pair
    /// proves, and pairs over the threshold to a 1, as the ROM reads it. Its halves are no bit's,
    /// which the saver writes alike, and the pair lies between the threshold and
    /// [`CLOSED_ZERO_MOST`], which no whole bit's does; there, with the second half the longer by
    /// over half the closing half, the first decides.
    pub(super) fn closed_zero(&self, pair: f64, first: f64) -> bool {
        pair > self.threshold()
            && pair <= self.speed.of(CLOSED_ZERO_MOST)
            && pair - 2.0 * first > self.speed.of(CLOSING_HALF / 2.0)
    }
}
