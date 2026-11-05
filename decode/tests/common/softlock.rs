// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Softlock's stream run over a pulse list, read by read: its copy of `LD-BYTES` loads the first
//! block (`common::rom`, with [`Loop::SOFTLOCK`] or another form's loop), then the walk at `5B00`
//! the first block writes calls the copy at `FF70`, past its lock, for each of four single bytes
//! and then for a sub-block of the length they give, with no pilot and no sync between. Each
//! byte's first bit has the walk's work in front of it in place of the store the bit loop does
//! between two bytes of a block; the figures are counted from the walk's code and the copy's.

#![allow(dead_code)]

use super::rom::{Loader, Loop};
use tapeti_decode::pulses::Pulse;

/// The code the walk runs at `5B1C` between a step's four bytes and its sub-block, written there
/// by a sub-block's load: the first block's, `INC IXH`, `DEC IXH`, `LD IY,nn` and the one that
/// moves the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tail {
    E,
    Plus,
    Minus,
    Y,
    S,
}

/// What the walk's work in front of each of a step's four bytes adds to the bit loop's figure at a
/// byte's first bit ([`Loop::bit_byte`]), from the read that saw the last edge of the byte in front.
///
/// The bit loop goes from a byte to the next through `LD A,H; XOR L; LD H,A; LD A,D; OR E` and `JR
/// NZ` taken, then `EX AF,AF'`, the two `JR`s the store falls through, `LD (IX+0),L`, `JR`, `INC
/// IX`, `DEC DE` and `EX AF,AF'`: 101 T to `FF70`. With `DE` at 0 the copy returns instead, `JR NZ`
/// not taken, `LD A,H; CP 01h; RET`, 48 T, and the walk calls it again: `DEC SP; DEC SP; CALL` behind
/// a block or a sub-block, `LD A,L; LD IXL,A; CALL` or `LD IXH,A` behind a byte of a word, 29 T;
/// behind the first word `PUSH IX` as well, 44 T.
pub const DESCRIPTOR: [f64; 4] = [-24.0, -24.0, -9.0, -24.0];

/// What the walk's work in front of a sub-block's first byte adds to [`Loop::bit_byte`]: behind
/// the fourth byte's return, `LD A,L; LD IXH,A`, 12 T, and the tail up to its `JP FF70`. The first
/// block's, `INC IXH`'s and `DEC IXH`'s, `LD A,IXL` or `INC IXH`, `OR IXH`, `RET Z`, `POP DE`,
/// `JP`, take 41 T, which brings the walk to the store's 101 to the T-state; `LD IY,nn; NOP; POP
/// DE; JP` 38; and `POP DE; POP IY; LD SP,nn; PUSH IY; JP` 59. Every byte behind it is a byte's
/// first bit to the loop.
pub fn sub_first(tail: Tail) -> f64 {
    match tail {
        Tail::E | Tail::Plus | Tail::Minus => 0.0,
        Tail::Y => -3.0,
        Tail::S => 18.0,
    }
}

/// What a run of the stream read.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    /// The first block's bytes as they play, flag and check byte included.
    pub first: Vec<u8>,
    /// Each step's four bytes and its sub-block's `DE + 1`, as they play.
    pub steps: Vec<([u8; 4], Vec<u8>)>,
}

/// The first block of `len` bytes behind the flag `0xFF` and one step under each of `tails` over
/// `pulses` by `lp`, the first read `phase` T-states into them: what was read, or `None` where the
/// first block did not load or a pair ran the counter out.
///
/// The count is the first two bytes and the address the next two, each byte stored as its mirror,
/// least significant bit first. Under the first block's tail an address of 0 returns into the
/// count (`RET Z`); no step here asks for one.
pub fn stream(lp: Loop, pulses: &[Pulse], phase: f64, len: usize, tails: &[Tail]) -> Option<Stream> {
    let mut l = Loader::with(lp, pulses, phase);
    let load = l.load(0xFF, len);
    if !load.loaded {
        return None;
    }
    let mut steps = Vec::new();
    for &tail in tails {
        let mut d = [0u8; 4];
        for (k, v) in d.iter_mut().enumerate() {
            *v = l.byte_on(lp.bit_byte + DESCRIPTOR[k])?;
        }
        let count = usize::from(u16::from_le_bytes([d[0].reverse_bits(), d[1].reverse_bits()]));
        let mut sub = vec![l.byte_on(lp.bit_byte + sub_first(tail))?];
        for _ in 0..count {
            sub.push(l.byte_on(lp.bit_byte)?);
        }
        steps.push((d, sub));
    }
    Some(Stream { first: load.bytes, steps })
}
