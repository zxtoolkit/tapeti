// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! A tape copier's 0x00 behind a header's 19 bytes, read so that it stays in the header's block.

use super::Bits;

impl Bits<'_> {
    /// Whether the byte behind a header's 19, its first bit `bit` at the cursor, is a tape
    /// copier's 0x00, which leaves the cursor behind it.
    ///
    /// A tape copier that saves a header whole, its checksum included, has the ROM's saver add a
    /// checksum of its own: the bytes already add up to zero, so it is a 0x00. The ROM stops at
    /// the 19 bytes, and the byte behind them is read here so that its pulses stay in the block
    /// that owns them and the pause is measured from the true gap. Its last bit is the block's
    /// last, behind which the saver's closing half-wave lies ([`Bits::final_bit`]). A byte that is
    /// no stray zero is not the header's: what the probe read of it, the speed window above all
    /// (`pace`, which `bits_end` reads on from), is put back as the 19 bytes left it.
    pub(super) fn stray_zero(&mut self, bit: usize) -> bool {
        let kept = (self.window, self.taken, self.read, self.at, self.ended);
        // The probe's byte is read by its pairs' sums: a copier's 0x00 or none of the header's.
        let mut extra = 0u8;
        let got = self.by_sums(|bits| {
            (bit..bit + 8).all(|b| {
                let one =
                    if b == bit + 7 { bits.final_bit(b) } else { bits.pair(b, false).map(|p| bits.whole(p)) };
                one.map(|one| extra = extra << 1 | u8::from(one)).is_some()
            })
        });
        if got && extra == 0x00 {
            return true;
        }
        (self.window, self.taken, self.read, self.at, self.ended) = kept;
        false
    }
}
