// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! A pair that holds a lost lobe, read as the two bits it holds.
//!
//! A lobe that never crosses the slicing level merges three of the saver's half-waves into one
//! pulse, which the bit loop pairs with the half beside it: two bits' four half-waves in one pair
//! ([`Bits::lobe`]). A loader's loop reads such a pair as one bit, or runs out at it. The bit loop
//! here reads it as its two bits only where it is told to ([`Long::Lobe`]), and a block is read
//! so only where lost lobes then account for it ([`read`]).

use super::{Bits, Read, Scheme, SPEED_BITS};
use crate::proof::{self, Proof};

/// What the bit loop does with a pair one of whose halves is longer than any the saver writes
/// ([`Bits::no_half`]).
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Long {
    /// Reads it as one bit by its sum, as the loader's loop does.
    Bit,
    /// Reads it as the two bits it holds where it holds a lost lobe ([`Bits::lobe`]), and as
    /// one bit where it holds none.
    Lobe,
}

/// What the bit loop keeps of the pairs that hold a lost lobe ([`Bits::lobe`]).
#[derive(Default)]
pub(super) struct Lobes {
    /// Whether such a pair is read as the two bits it holds ([`Long::Lobe`]).
    pub(super) split: bool,
    /// How many such pairs the loop met: each read as its two bits, or, where they are not, as
    /// one by its sum or as the pair the loop ran out at.
    pub(super) met: usize,
    /// The two bits of the pair last read, where it is read as them, and the second of two such
    /// bits until it is handed out ([`Bits::second_of_two`]).
    two: Option<[bool; 2]>,
    held: Option<bool>,
}

/// The block `by` reads, the byte loop told what such a pair is to it: as the loader's loop reads
/// it, or with each pair that holds a lost lobe as its two bits where lost lobes then account for
/// the block.
///
/// A pair that holds a lost lobe is two bits ([`Bits::lobe`]), but pairs that look the same are
/// one: a bit of a recording that moves one kind of edge against the other, and pulses of noise.
/// So the block as the loader's loop reads it stands where it is whole and its checksum holds.
/// Where it is not and it met such a pair, the block read with each as its two bits stands in its
/// place if lost lobes then account for it: it reads no other pair that no saver writes
/// ([`Bits::unsaved`]), it is whole, and its checksum holds over bytes a misread does not leave
/// as readily ([`Proof::Checksum`]). A checksum alone holds one time in 256 over a misread, and a
/// block that noise broke holds such pairs of every shape. A scheme with no checksum has only the
/// first to ask.
///
/// Where the block as the loop reads it stands and met such a pair, it is read once with each as
/// its two bits as well, and nothing more is tried: a pair that holds a lost lobe and a bit whose
/// one kind of edge comes late last alike, so where that reading is whole and its checksum holds
/// too over other bytes, one of the two holds it by chance and nothing in the pairs says which.
/// The block stays as the loop reads it, as a Spectrum loads it, said to be in dispute
/// ([`Read::disputed`]).
pub(super) fn read(scheme: &Scheme, by: impl Fn(Long) -> Read) -> Read {
    let explained = |r: &Read| r.lobes > 0 && r.asymmetric.is_empty();
    if scheme.checksum {
        let proven = |r: &Read| !r.short && proof::of(&r.bytes) >= Proof::Checksum;
        let read = by(Long::Bit);
        if read.lobes == 0 {
            read
        } else if !read.short && complete(&read.bytes) {
            let split = by(Long::Lobe);
            let disputed = proven(&split) && split.bytes != read.bytes;
            Read { disputed, ..read }
        } else {
            Some(by(Long::Lobe)).filter(|r| explained(r) && proven(r)).unwrap_or(read)
        }
    } else {
        // With no lobe lost the two readings are one.
        let read = by(Long::Lobe);
        if read.lobes == 0 || explained(&read) {
            read
        } else {
            by(Long::Bit)
        }
    }
}

/// Whether `data` is a whole ROM block: a flag and at least a checksum, which holds.
fn complete(data: &[u8]) -> bool {
    proof::of(data) >= Proof::Trivial
}

impl Read {
    /// How many of its pairs held a lost lobe and were read as the two bits each holds.
    pub(super) fn lost_lobes(&self) -> usize {
        if self.split {
            self.lobes
        } else {
            0
        }
    }
}

impl Bits<'_> {
    /// Tells the loop what a pair that holds a lost lobe is to it.
    pub(super) fn read_long(&mut self, long: Long) {
        self.lobes.split = long == Long::Lobe;
    }

    /// The pair of halves `a` and `b` where it holds a lost lobe and is read as its two bits
    /// ([`Long::Lobe`]), which [`Bits::first_of_two`] then hands out; `None` where it holds none,
    /// or is only counted.
    pub(super) fn lost_lobe(&mut self, a: f64, b: f64) -> Option<f64> {
        let two = self.lobe(a, b)?;
        self.lobes.met += 1;
        if !self.lobes.split {
            return None;
        }
        self.lobes.two = Some(two);
        Some(a + b)
    }

    /// The first bit of the pair last read, `pair` T-states long, where it was read as two
    /// ([`Bits::lost_lobe`]), the second kept ([`Bits::second_of_two`]); `None` where the pair is
    /// one bit's.
    pub(super) fn first_of_two(&mut self, pair: f64) -> Option<bool> {
        let [first, second] = self.lobes.two.take()?;
        self.lobes.held = Some(second);
        self.decided += 2;
        let saved = |one: bool| 2.0 * if one { self.scheme.one } else { self.scheme.zero };
        self.read = [self.read[0] + pair, self.read[1] + saved(first) + saved(second)];
        Some(first)
    }

    /// The second bit of a pair read as two, once: the next bit, which reads no pair.
    pub(super) fn second_of_two(&mut self) -> Option<bool> {
        self.lobes.held.take()
    }

    /// What `read` reads with every pair read by its sum, as the loader's loop reads it, and none
    /// counted: the loop is as it was told behind it.
    pub(super) fn by_sums<T>(&mut self, read: impl FnOnce(&mut Self) -> T) -> T {
        let (split, met) = (std::mem::take(&mut self.lobes.split), self.lobes.met);
        let out = read(self);
        (self.lobes.split, self.lobes.met) = (split, met);
        out
    }

    /// The two bits the pair of halves `a` and `b` holds where one of them holds a lost lobe, the
    /// earlier bit first; `None` where the pair holds none.
    ///
    /// A lobe that never crosses the slicing level takes its two edges with it, and the
    /// half-wave either side runs into it: three of the saver's half-waves in one pulse. That is
    /// no hole, where the signal was gone and nothing says for how many bits. The three are a
    /// whole bit and one half of the bit beside it, whose other half stands next to the pulse,
    /// and the bit loop pairs the two. So the pair holds two bits' four half-waves, as it would
    /// with the lobe there, and lasts what they last: four 0 halves for `00`, two of each for
    /// `01` and `10`, four 1 halves for `11`. A bit's first lobe lost runs it into the bit in
    /// front and its second into the bit behind, and either way the pair that holds the long
    /// pulse holds those two bits.
    ///
    /// The sum tells the three lengths apart, at the bounds midway between them: 3,420, 5,130
    /// and 6,840 T for the ROM, parted at 4,275 and 5,985 T. It is the measure a recording that
    /// moves one kind of edge against the other leaves alone, since the pair's two outer edges
    /// are of one kind. `01` and `10` last the same and are told apart by the lone half, a half
    /// of the bit on its own side of the pair: a 0's or a 1's, as the threshold reads the half
    /// doubled.
    ///
    /// Such a pair is told from one bit by its halves: one is longer than any the saver writes
    /// ([`Bits::no_half`]), the other is a half-wave it does write, and the two make no bit of
    /// the saver's ([`Bits::unsaved`]). `01`, `10` and `11` last longer than any bit. `00` lasts
    /// as long as a 1 bit where the saver's 1 is twice its 0, and only its halves tell it, 855
    /// and 2,565 T against 1,710 T twice; a 1 bit of a recording whose one kind of edge comes
    /// late parts its halves nearly as far, 1,030 and 2,345 T, which is why a block that proves
    /// itself read by its pairs' sums is left so ([`read`]). Past four 1 halves the next
    /// length is three bits' six half-waves, two 0s and four 1s, five of them in one pulse: a
    /// hole. The bound lies midway, at four 1 halves and a 0's. Under it a pulse of five 0
    /// halves is as long as a 0's and two 1s', so a hole that took two lobes of three 0 bits
    /// reads here as `01` or `10`; no length tells the two apart, and the block's check is what
    /// says so.
    ///
    /// The ROM's loop reads `00`, `01` and `10` as one bit and every bit behind them a place
    /// early, and runs out at `11`, 6,840 T against its 5,549: no Spectrum loads the block from
    /// such a recording.
    fn lobe(&self, a: f64, b: f64) -> Option<[bool; 2]> {
        let (lone, long) = (a.min(b), a.max(b));
        // The longer half is more than any one half-wave, at any speed of the bits.
        if long <= self.speed.of(self.scheme.second_half_most) {
            return None;
        }
        // The other is one half-wave: nearer a 0's than nothing, and no longer than a 1's.
        let half_wave = lone >= self.speed.of(self.scheme.zero) / 2.0 && !self.no_half(lone);
        // Such a pair is told from one bit by its halves: one is longer than any the saver writes
        // ([`Bits::no_half`]), the other is a half-wave it does write, and the two make no bit of the
        // saver's ([`Bits::unsaved`]).
        if !half_wave || !self.no_half(long) || !self.unsaved(a, b) {
            return None;
        }
        // Four 0 halves for `00`, two of each for `01` and `10`, four 1 halves for `11`: 3,420, 5,130
        // and 6,840 T for the ROM, told apart at the bounds midway between them, 4,275 and 5,985 T.
        let (zero, one) = (self.scheme.zero, self.scheme.one);
        // The sum is the measure a recording that moves one kind of edge against the other leaves
        // alone, since the pair's two outer edges are of one kind.
        let sum = (a + b) * self.scheme.one / self.one_half();
        // Past four 1 halves the next length is three bits' six half-waves, two 0s and four 1s, five
        // of them in one pulse: a hole. The bound lies midway, at four 1 halves and a 0's.
        if sum > zero + 4.0 * one {
            return None;
        }
        // `00` lasts as long as a 1 bit where the saver's 1 is twice its 0, and only its halves tell
        // it, 855 and 2,565 T against 1,710 T twice. A 1 bit whose one kind of edge comes late parts
        // them nearly as far, 1,030 and 2,345 T: a block that proves itself by sums is left so ([`read`]).
        if sum <= 3.0 * zero + one {
            return Some([false, false]);
        }
        // `01`, `10` and `11` last longer than any bit. The ROM's loop reads `00`, `01` and `10` as
        // one bit and every bit behind them a place early, and runs out at `11`, 6,840 T against its
        // 5,549: no Spectrum loads the block from such a recording.
        if sum > zero + 3.0 * one {
            return Some([true, true]);
        }
        // `01` and `10` last the same and are told apart by the lone half, a half of the bit on its
        // own side of the pair: a 0's or a 1's, as the threshold reads the half doubled.
        let lone_is_one = 2.0 * lone > self.threshold();
        // A bit's first lobe lost runs it into the bit in front and its second into the bit behind:
        // either way the pair holds those two bits. A pulse of five 0 halves is as long as a 0's and
        // two 1s', so three 0 bits that lost two lobes read here as `01` or `10` ([`read`]).
        Some(if a < b { [lone_is_one, !lone_is_one] } else { [!lone_is_one, lone_is_one] })
    }

    /// Whether a half-wave of `t` T-states is longer than any the saver writes in data
    /// ([`Scheme::second_half_most`]).
    ///
    /// The bit loop stops where a pair lasts past its timeout: the signal was gone for longer
    /// than any bit. It reads on through less: a hole the band-pass rings an edge into, 4,202
    /// and 2,324 T of 2 ms, pairs with an 853 T and a 1,257 T half either side into two bits;
    /// one the tracked baseline cuts in three, 659, 4,286 and 515 T, pairs in step as well; and
    /// a lobe that never crossed leaves its two neighbours and itself one half-wave. Each such
    /// pair is one bit to the loop where the tape held another number of them, so every bit
    /// behind it is read out of its place, and the checksum says so.
    fn no_half(&self, t: f64) -> bool {
        // At the speed of the bits before it where they run slower than the pilot, as [`Bits::cell`]
        // takes it.
        let slower = if self.taken >= SPEED_BITS { self.bits_speed().max(1.0) } else { 1.0 };
        t > self.speed.of(self.scheme.second_half_most) * slower
    }
}
