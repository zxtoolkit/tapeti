// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Edge's parts: the routine its BASIC loader carries ([`routine`]), the table of blocks that
//! routine loads ([`table`]), and the length it asks of the next block ([`asks`]).
//!
//! Line 1's REM holds a stub that copies 256 bytes of the program to `FF00` and jumps there; line
//! 2's `RANDOMIZE USR` enters the stub. The routine at `FF00` is the ROM's `LD-BYTES` with a
//! shorter wait, a leader of 60 pairs and no flag ([`crate::loaders::EDGE`]), and loads one block
//! for each entry of a table its head walks down from `nn`, each block `DE + 1` bytes on tape. Behind
//! the last the routine jumps into the game, which loads anything further through the ROM. Every
//! address in the routine is its base and a fixed offset, so the base is read from one of its
//! jumps rather than taken as `FF00`.

use super::{recognise, Signature};
use crate::proof;
use tapeti_core::types::{Block, Body};

/// The routine's wait, unchecked pair and leader, from its offset `0x2E` on, `LD L,18h` to `INC
/// H; JR NZ`: relative jumps and calls into the ROM's `LD-EDGE-2`, the same wherever the routine
/// sits.
pub const LOCK: [u8; 31] = [
    0x2E, 0x18, 0x10, 0xFE, 0x2D, 0x20, 0xFB, 0xCD, 0xE3, 0x05, 0x30, 0xEC, 0x26, 0xC4, 0x2E, 0x00, 0x06,
    0x9C, 0xCD, 0xE3, 0x05, 0x30, 0xE1, 0x3E, 0xC6, 0xB8, 0x30, 0xDF, 0x24, 0x20, 0xF1,
];
/// Where [`LOCK`] lies in the routine.
pub const LOCK_AT: usize = 0x2E;
/// The bit loop's compare, `LD A,BDh; CP B; RL L; LD B,B0h`, which tells this routine from
/// another loader's copy of the same lock with the ROM's bit loop behind it.
pub const COMPARE: [u8; 7] = [0x3E, 0xBD, 0xB8, 0xCB, 0x15, 0x06, 0xB0];
/// Where [`COMPARE`] lies in the routine.
pub const COMPARE_AT: usize = 0x77;
/// Where the bit loop's `JP NC` lies in the routine: the jump back to its `CALL LD-EDGE-2`.
pub const JUMP_AT: usize = 0x7E;
/// Where that `CALL LD-EDGE-2`, the `JP NC`'s target, lies past the routine's base.
pub const BIT_LOOP: u16 = 0x72;
/// The head's walk down the table, from its offset 8: `PUSH BC; LD DE,FFFAh; ADD HL,DE; PUSH HL`,
/// `DE` and then `IX` from the entry.
pub const WALK: [u8; 16] =
    [0xC5, 0x11, 0xFA, 0xFF, 0x19, 0xE5, 0x5E, 0x23, 0x56, 0x23, 0x4E, 0x23, 0x46, 0xC5, 0xDD, 0xE1];

/// One entry of the routine's table: a block it loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// `DE`, the bytes the routine stores; the block holds one more, the parity.
    pub count: u16,
    /// `IX`, where it stores them.
    pub at: u16,
}

impl Entry {
    /// The block's length on tape: the bytes stored and the parity byte.
    pub fn tape_len(self) -> usize {
        usize::from(self.count) + 1
    }
}

/// Where the routine starts in the standard block `data` (flag and checksum included): [`LOCK`]
/// anywhere in it, at [`LOCK_AT`] of the routine, with [`COMPARE`] at [`COMPARE_AT`].
pub fn routine(data: &[u8]) -> Option<usize> {
    data.windows(LOCK.len())
        .enumerate()
        .filter(|(_, w)| *w == LOCK)
        .filter_map(|(i, _)| i.checked_sub(LOCK_AT))
        .find(|&start| data.get(start + COMPARE_AT..).is_some_and(|d| d.starts_with(&COMPARE)))
}

/// The blocks the routine in the standard block `data` loads, in the order it loads them.
///
/// The routine's base is its bit loop's `JP NC` target less [`BIT_LOOP`]; its head is `LD SP,nn;
/// LD HL,nn; LD B,n` and [`WALK`], entry `k` (from 1) at `nn - 6k`, `n` entries, 0 counting 256.
/// An entry is six bytes, `DE` and `IX` its first four.
/// `None` where the block holds no such routine, or an entry lies outside the block.
pub fn table(data: &[u8]) -> Option<Vec<Entry>> {
    let code = &data[routine(data)?..];
    let word = |at: usize| code.get(at..at + 2).map(|w| u16::from_le_bytes([w[0], w[1]]));
    let head = code.first() == Some(&0x31) && code.get(3) == Some(&0x21) && code.get(6) == Some(&0x06);
    if !head || !code.get(8..).is_some_and(|c| c.starts_with(&WALK)) || code.get(JUMP_AT) != Some(&0xD2) {
        return None;
    }
    let base = word(JUMP_AT + 1)?.wrapping_sub(BIT_LOOP);
    let top = word(4)?;
    let n = match code[7] {
        0 => 256,
        n => u16::from(n),
    };
    (1..=n)
        .map(|k| {
            let at = usize::from(top.wrapping_sub(6 * k).wrapping_sub(base));
            Some(Entry { count: word(at)?, at: word(at + 2)? })
        })
        .collect()
}

/// The length the routine asks of the next block on tape, its parity byte included.
///
/// The routine is the one the last standard block among `blocks` carries, and its table's entries
/// are paired in order with the turbo blocks behind that block.
///
/// `None` where no block carries it, every entry has its block, a block is not the length of its
/// entry or not read whole, or a standard block stands where the next entry's would.
pub fn asks(blocks: &[Block]) -> Option<usize> {
    match stand(blocks)? {
        Stand::Asks(len) => Some(len),
        Stand::Cut | Stand::Over => None,
    }
}

/// Whether the routine's part ended short of its table, so that the blocks behind are still its
/// saver's.
///
/// That is behind a block not read whole at its entry's length, entries left, or behind a block
/// that names the routine but whose table cannot be read: those blocks are read without an entry
/// to pair them with.
pub fn cut(blocks: &[Block]) -> bool {
    matches!(stand(blocks), Some(Stand::Cut))
}

/// Where the routine named last among a decode's blocks stands.
enum Stand {
    /// The next entry asks this many bytes.
    Asks(usize),
    /// A block was not read whole at its entry, or the table cannot be read.
    Cut,
    /// Every entry has its block, or a standard block stands in an entry's place: the game loads
    /// on through the ROM.
    Over,
}

fn stand(blocks: &[Block]) -> Option<Stand> {
    let named = |b: &Block| proof::standard(b).is_some_and(|d| recognise(d) == Some(Signature::Edge));
    let start = blocks.iter().rposition(named)?;
    let Some(table) = table(proof::standard(&blocks[start])?) else { return Some(Stand::Cut) };
    let mut next = table.iter();
    for b in &blocks[start + 1..] {
        match &b.body {
            Body::Turbo { data, used_bits, .. } => {
                let Some(entry) = next.next() else { return Some(Stand::Over) };
                if *used_bits < 8 || data.len() != entry.tape_len() {
                    return Some(Stand::Cut);
                }
            }
            Body::Standard { .. } | Body::PureData { .. } => return Some(Stand::Over),
            // Pauses and raw signal lie between the blocks.
            _ => {}
        }
    }
    Some(next.next().map_or(Stand::Over, |e| Stand::Asks(e.tape_len())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A routine at `base` with `entries` in its table at `top`, laid out as the releases' are:
    /// the head, [`LOCK`], [`COMPARE`] and the bit loop's jump at their offsets, the table's entries
    /// below `top`, each with two bytes the routine does not read.
    fn routine_at(base: u16, top: u16, entries: &[Entry]) -> Vec<u8> {
        let mut code = vec![0u8; usize::from(top - base)];
        let [tl, th] = top.to_le_bytes();
        code[..8].copy_from_slice(&[0x31, 0xFF, 0xFF, 0x21, tl, th, 0x06, entries.len() as u8]);
        code[8..8 + WALK.len()].copy_from_slice(&WALK);
        code[LOCK_AT..LOCK_AT + LOCK.len()].copy_from_slice(&LOCK);
        code[COMPARE_AT..COMPARE_AT + COMPARE.len()].copy_from_slice(&COMPARE);
        let [jl, jh] = (base + BIT_LOOP).to_le_bytes();
        code[JUMP_AT..JUMP_AT + 3].copy_from_slice(&[0xD2, jl, jh]);
        for (k, e) in entries.iter().enumerate() {
            let at = usize::from(top - base) - 6 * (k + 1);
            let [cl, ch] = e.count.to_le_bytes();
            let [al, ah] = e.at.to_le_bytes();
            code[at..at + 6].copy_from_slice(&[cl, ch, al, ah, 0x00, 0x5D]);
        }
        code
    }

    /// A BASIC block carrying `code` at 0x19, flag and parity byte included.
    fn basic(code: &[u8]) -> Vec<u8> {
        let mut b = vec![0xFF, 0x00, 0x01, 0x0B, 0x01, 0x16, 0xFF, 0xFF, 0xEA, 0x0D, 0x80];
        b.resize(0x19, 0x00);
        b.extend(code);
        b.resize(0x123, 0x00);
        b.push(b.iter().fold(0, |x, &v| x ^ v));
        b
    }

    const SCREEN: Entry = Entry { count: 0x1B00, at: 0x4000 };
    const GAME: Entry = Entry { count: 0x5000, at: 0x9C00 };

    fn turbo(len: usize, used_bits: u8) -> Block {
        Block::new(Body::Turbo {
            pilot: 2168,
            sync1: 667,
            sync2: 735,
            zero: 550,
            one: 1100,
            pilot_len: 250,
            used_bits,
            pause: 0,
            data: vec![0; len],
        })
    }

    fn standard(data: Vec<u8>) -> Block {
        Block::new(Body::Standard { pause: 0, data })
    }

    #[test]
    fn the_table_is_read_from_the_top_down_whatever_the_routines_base() {
        let b = basic(&routine_at(0xFF00, 0xFFC7, &[SCREEN, GAME]));
        assert_eq!(routine(&b), Some(0x19));
        assert_eq!(table(&b), Some(vec![SCREEN, GAME]));
        assert_eq!((SCREEN.tape_len(), GAME.tape_len()), (6913, 20481));
        // Three entries, at another base and another top: the jump gives the base.
        let third = Entry { count: 0x0100, at: 0x5B00 };
        let b = basic(&routine_at(0xFE40, 0xFF07, &[SCREEN, GAME, third]));
        assert_eq!(table(&b), Some(vec![SCREEN, GAME, third]));
        assert_eq!(recognise(&b), Some(Signature::Edge));
    }

    #[test]
    fn a_block_without_the_routine_has_no_table() {
        let code = routine_at(0xFF00, 0xFFC7, &[SCREEN, GAME]);
        // The lock without the compare is another loader's.
        let mut other = code.clone();
        other[COMPARE_AT + 1] = 0xCB;
        assert_eq!(routine(&basic(&other)), None);
        assert_eq!(recognise(&basic(&other)), None);
        // The routine with a head the walk does not know, or no jump to find its base by.
        let mut head = code.clone();
        head[9] = 0x01;
        assert_eq!((routine(&basic(&head)).is_some(), table(&basic(&head))), (true, None));
        let mut jump = code.clone();
        jump[JUMP_AT] = 0xC3;
        assert_eq!(table(&basic(&jump)), None);
        // An entry outside the block.
        let mut low = code;
        low[7] = 40;
        assert_eq!(table(&basic(&low)), None);
        assert_eq!(table(&[0xFF; 300]), None);
    }

    #[test]
    fn each_entry_asks_for_the_next_block_behind_the_one_that_names_it() {
        let named = standard(basic(&routine_at(0xFF00, 0xFFC7, &[SCREEN, GAME])));
        let header = standard(vec![0x00; 21]);
        let mut blocks = vec![header.clone(), named];
        assert_eq!(asks(&blocks), Some(6913));
        blocks.push(Block::new(Body::Pause { pause: 0 }));
        blocks.push(turbo(6913, 8));
        assert_eq!(asks(&blocks), Some(20481));
        blocks.push(turbo(20481, 8));
        assert_eq!(asks(&blocks), None);
        // A block of another length than its entry, one not read whole, a standard block in an
        // entry's place: the table is left.
        let at_screen = &blocks[..2];
        for wrong in [turbo(6912, 8), turbo(6913, 3), standard(vec![0xFF; 6913])] {
            let mut b = at_screen.to_vec();
            b.push(wrong);
            assert_eq!(asks(&b), None);
        }
        assert_eq!(asks(&[header]), None);
    }
}
