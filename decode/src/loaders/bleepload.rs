// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! BleepLoad's parts: what the loader asks of the next sub-block, read off the blocks before it
//! (`asks`), and a sub-block's descriptor as the loader's code reads it.
//!
//! The loader is the ROM's `LD-BYTES` with a leader of 100 pairs and no wait
//! ([`crate::loaders::BLEEPLOAD`]), and its sub-blocks are ROM-timed, each `0x109 + n` bytes
//! between a flag and the ROM's parity byte, stored from `FE00h`. Nothing in a sub-block says how
//! long it is: the length is set by the loader's code in front of it ([`first_length`], and in
//! group 1 [`chain_step`]). Whether a title calls the groups' reader behind a group is not on the
//! tape, so every group behind the first is looked for, not asked for: a sub-block read at the
//! reader's length that opens a group ([`opens_group`]).

use super::{recognise, Signature};
use crate::proof;
use tapeti_core::types::{Block, Body};

/// The stem of a group's name, `BleepLoad group N`, N counted across the tape.
pub const GROUP: &str = "BleepLoad group ";

/// The bytes on tape round the `0x109 + n` the loader counts: the flag and the parity byte.
const FRAME: usize = 2;

/// The length the groups' reader reads every sub-block at, flag and parity byte included: its
/// `LD DE,0109h`.
pub const GROUP_LEN: usize = 0x109 + FRAME;

/// `FF01h`: the index within the group, from 0. The flag counted, the loader stores the bytes behind
/// it from `FE00h`, so `FF00h + i` is byte `0x101 + i` of a sub-block.
const INDEX: usize = 0x102;
/// `FF03h`: the load address's high byte.
const LOAD_HI: usize = 0x104;
/// `FF04h`: `k`, how far group 1's loader walks from `FF04h` to the code it jumps to and the next
/// length's byte, 0 walking 256.
const SELECT: usize = 0x105;
/// `FF05h`: the code jumped to lies at `FF05h + k`; and a group ends where this byte is one over
/// `FF03h`.
const CODE: usize = 0x106;
/// `FF08h`: the next length's byte lies at `FF08h + k`, and it is the groups' check byte, the XOR of
/// `FE01h` to `FF07h`.
const NEXT: usize = 0x109;

/// What the loader asks of the next sub-block, read off the blocks before it ([`asks`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ask {
    walk: Walk,
    /// How many groups the tape holds so far, which numbers the next.
    groups: usize,
}

impl Ask {
    /// The length the sub-block is read at, flag and parity byte included.
    pub fn len(&self) -> usize {
        self.walk.len()
    }

    /// Whether the sub-block is only looked for: a group's first behind a group's end, which is
    /// one where it opens a group ([`opens_group`]) and else nothing the loader asked for.
    pub fn probe(&self) -> bool {
        matches!(self.walk, Walk::Probe)
    }

    /// Whether the sub-block is the first of its group.
    pub fn first(&self) -> bool {
        matches!(self.walk, Walk::Chain { loop_at: None, .. } | Walk::Probe)
    }

    /// The group the sub-block belongs to, numbered across the tape from 1.
    pub fn group(&self) -> usize {
        self.groups + usize::from(self.first())
    }

    /// Whether the group ends behind the sub-block `data`, read whole at the length asked: with
    /// the one sub-block more the chain's code reads, with a sub-block its descriptor ends a
    /// group on, or where the walk cannot go on from it.
    pub fn closes(&self, data: &[u8]) -> bool {
        !matches!(self.walk.behind(data), Some(Walk::Chain { .. } | Walk::HandOver { .. } | Walk::Group))
    }
}

/// Where the loader's walk stands: what it reads next.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Walk {
    /// Group 1's chain: a sub-block of `len` bytes, whose code should jump to `loop_at`, the
    /// loader's read loop, which the first sub-block's jump names.
    Chain { len: usize, loop_at: Option<u16> },
    /// The one sub-block more the code the chain jumps to reads, of `len` bytes: group 1's last.
    HandOver { len: usize },
    /// A group's next sub-block, at the reader's length.
    Group,
    /// A group looked for behind a group's end.
    Probe,
}

impl Walk {
    fn len(&self) -> usize {
        match self {
            Walk::Chain { len, .. } | Walk::HandOver { len } => *len,
            Walk::Group | Walk::Probe => GROUP_LEN,
        }
    }

    /// The walk behind the sub-block `data`, read whole at this length; `None` where it cannot
    /// go on.
    fn behind(&self, data: &[u8]) -> Option<Walk> {
        match self {
            Walk::Chain { loop_at, .. } => {
                let (jump, len) = chain_step(data)?;
                let loop_at = loop_at.unwrap_or(jump);
                Some(if jump == loop_at {
                    Walk::Chain { len, loop_at: Some(loop_at) }
                } else {
                    Walk::HandOver { len }
                })
            }
            Walk::HandOver { .. } => Some(Walk::Probe),
            Walk::Probe if !opens_group(data) => None,
            Walk::Group | Walk::Probe => Some(if ends_group(data) { Walk::Probe } else { Walk::Group }),
        }
    }
}

/// What the loader asks of the next sub-block, by the blocks read since its loader block, the
/// last standard block among `blocks` that carries its signature; `None` where none does, or
/// where the walk from it cannot go on: a block of another length than asked or not read whole, a
/// chain sub-block whose code is no `JP` or whose next length's byte lies outside the bytes the
/// loader stored, or a group looked for that did not open.
pub(crate) fn asks(blocks: &[Block]) -> Option<Ask> {
    let named = |b: &Block| proof::standard(b).is_some_and(|d| recognise(d) == Some(Signature::Bleepload));
    let start = blocks.iter().rposition(named)?;
    let groups = blocks
        .iter()
        .filter(|b| matches!(&b.body, Body::GroupStart { name } if name.starts_with(GROUP)))
        .count();
    let first = first_length(proof::standard(&blocks[start])?)?;
    let mut walk = Walk::Chain { len: first, loop_at: None };
    for b in &blocks[start + 1..] {
        let (data, whole) = match &b.body {
            Body::Turbo { data, used_bits, .. } => (data, *used_bits == 8),
            Body::Standard { data, .. } => (data, true),
            // Tones, pauses, raw signal and the groups' own framing lie between sub-blocks.
            _ => continue,
        };
        if !whole || data.len() != walk.len() {
            return None;
        }
        walk = walk.behind(data)?;
    }
    Some(Ask { walk, groups })
}

/// The length the loader block `loader` (flag and parity byte included) sets for the first
/// sub-block.
///
/// `0x109 + n` and the frame, `n` the operand of its `LD A,n; LD (nn),A` where `nn` is the
/// variable its length code `LD A,(nn); LD DE,0109h` reads, 0 counting 256; `None` where the
/// block holds no such code.
pub fn first_length(loader: &[u8]) -> Option<usize> {
    let code = loader.get(1..loader.len().checked_sub(1)?)?;
    let var = code.windows(6).find(|w| w[0] == 0x3A && w[3..] == [0x11, 0x09, 0x01]).map(|w| [w[1], w[2]])?;
    let n = code.windows(5).find(|w| w[0] == 0x3E && w[2] == 0x32 && w[3..] == var).map(|w| w[1])?;
    Some(GROUP_LEN + if n == 0 { 256 } else { usize::from(n) })
}

/// Where group 1's loader goes behind the sub-block `data`: the address the code at `FF05h + k`
/// jumps to, and the length it sets for the next sub-block from the byte at `FF08h + k` (`AND 7;
/// INC A`).
///
/// `None` where that code is no `JP`, or either lies outside the bytes the loader stored, which
/// end before the parity byte, or past the top of memory, where the walk lands in the ROM.
pub fn chain_step(data: &[u8]) -> Option<(u16, usize)> {
    let stored = data.get(..data.len().checked_sub(1)?)?;
    let k = match *data.get(SELECT)? {
        0 => 256,
        k => usize::from(k),
    };
    if 0xFF08 + k > 0xFFFF {
        return None;
    }
    let jump = match stored.get(CODE + k..CODE + k + 3)? {
        [0xC3, lo, hi] => u16::from_le_bytes([*lo, *hi]),
        _ => return None,
    };
    let next = usize::from(stored.get(NEXT + k)? & 7) + 1;
    Some((jump, GROUP_LEN + next))
}

/// Whether the groups' reader takes `data` as a group's first sub-block: read at its length,
/// its index 0, and the XOR of `FE01h` to `FF07h` the byte at `FF08h`.
pub fn opens_group(data: &[u8]) -> bool {
    data.len() == GROUP_LEN && data[INDEX] == 0 && data[2..NEXT].iter().fold(0, |x, &b| x ^ b) == data[NEXT]
}

/// Whether the groups' reader ends a group behind the sub-block `data`: the byte at `FF05h` less
/// one is the one at `FF03h`.
pub fn ends_group(data: &[u8]) -> bool {
    data.get(CODE).zip(data.get(LOAD_HI)).is_some_and(|(c, l)| c.wrapping_sub(1) == *l)
}

/// Whether the last of the groups among `blocks` is still open: its start has no end behind it,
/// the walk having broken off inside it, or the tape having ended there.
pub(crate) fn open_group(blocks: &[Block]) -> bool {
    blocks
        .iter()
        .rev()
        .find_map(|b| match &b.body {
            Body::GroupStart { name } => Some(name.starts_with(GROUP)),
            Body::GroupEnd => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}
