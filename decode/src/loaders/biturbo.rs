// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Biturbo's part headers read as the code they are: which blocks a part loads, and through which
//! of the loader's routines ([`calls`]).
//!
//! A part header is a standard block holding a BASIC program of one line that runs code `n` bytes into
//! the program. What a part loads is said by that code, not by a field: each `LD IX,address; LD
//! DE,count` and `CALL` or `JP` into one of the loader's routines ([`Routine`]) is one block of the
//! part. The reader steps through the code without running it, keeping only what the loads and the
//! one branch the lists take on state depend on (`State`). `asks` gives what the code asks of the
//! next pilot, by the blocks read since the header, and [`calls`] reads the code.

use super::{recognise, Signature, BITURBO};
use crate::framing::Scheme;
use crate::proof;
use std::collections::HashMap;
use tapeti_core::types::{Block, Body};

/// The bytes on tape round the `count` a call loads: the flag and the check byte.
const FRAME: usize = 2;

/// One of the loader's routines, as a part header's code copies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Routine {
    /// The routine at `FF4B` of the headers of types 1 and 2, whatever way a release writes the
    /// border on the way out of an edge ([`BITURBO`]'s first scheme).
    Biturbo,
    /// BITURBO II at `FE00`, whose border routine writes its own first instruction over by what
    /// `H` holds (the second scheme).
    BiturboII,
    /// BITURBO II with a border routine 41 T shorter that writes nothing over, the one that prints
    /// `BITURBO III` (the third scheme).
    BiturboIII,
}

/// The bytes of the routine at `FF4B` that are its loops, each run at its offset from the entry.
///
/// All but the flag its `LD A,n` loads (offset 1), the border colour its lock writes (`OR n`,
/// offset 0x0D) and the way out of its edge routine from offset 0x97 on, which its releases write
/// in four ways.
pub const BITURBO_PIECES: [(usize, &[u8]); 3] = [
    (0x00, &[0x3E]),
    (0x02, &[0x37, 0x14, 0x08, 0x15, 0xF3, 0xDB, 0xFE, 0x1F, 0xE6, 0x20, 0xF6]),
    (
        0x0E,
        &[
            0x4F, 0xBF, 0xC0, 0xCD, 0xCD, 0xFF, 0x30, 0xFA, 0x21, 0x15, 0x04, 0x10, 0xFE, 0x2B, 0x7C, 0xB5,
            0x20, 0xF9, 0xCD, 0xC9, 0xFF, 0x30, 0xEB, 0x06, 0x9C, 0xCD, 0xC9, 0xFF, 0x30, 0xE4, 0x3E, 0xC6,
            0xB8, 0x30, 0xE0, 0x24, 0x20, 0xF1, 0x06, 0xC9, 0xCD, 0xCD, 0xFF, 0x30, 0xD5, 0x78, 0xFE, 0xD4,
            0x30, 0xF4, 0xCD, 0xCD, 0xFF, 0xD0, 0x79, 0xEE, 0x03, 0x4F, 0x26, 0x00, 0x06, 0xD0, 0x18, 0x18,
            0x08, 0x20, 0x05, 0xDD, 0x75, 0x00, 0x18, 0x0A, 0xCB, 0x11, 0xAD, 0xC0, 0x79, 0x1F, 0x4F, 0x13,
            0x18, 0x02, 0xDD, 0x23, 0x1B, 0x08, 0x06, 0xD2, 0x2E, 0x01, 0xCD, 0xC9, 0xFF, 0xD0, 0x3E, 0xDC,
            0xB8, 0xCB, 0x15, 0x06, 0xD0, 0xD2, 0xB3, 0xFF, 0x7C, 0xAD, 0x67, 0x7A, 0xB3, 0x20, 0xD1, 0xC9,
            0xCD, 0xCD, 0xFF, 0xD0, 0x3E, 0x0D, 0x3D, 0x20, 0xFD, 0xA7, 0x04, 0xC8, 0x3E, 0x7F, 0xDB, 0xFE,
            0x1F, 0xA9, 0xE6, 0x20, 0x28, 0xF4, 0x79, 0x2F, 0x4F,
        ],
    ),
];

/// The bytes of BITURBO II at `FE00` that are its loops, in both its forms.
///
/// All but the flag its `LD A,n` loads (offset 9), the border colour its lock writes (offset 0x38),
/// where its tail goes on to in the header's code (offsets 0xC3 and 0xC6), the border routine at
/// offset 0x100, which tells the two forms apart ([`BITURBO_II_BORDER`], [`BITURBO_III_BORDER`]), and
/// the drawing of the count from offset 0x154 on.
pub const BITURBO_II_PIECES: [(usize, &[u8]); 6] = [
    (0x00, &[0x31, 0xFE, 0xFD, 0x21, 0x87, 0xFD, 0xE5, 0x37, 0x3E]),
    (
        0x0A,
        &[
            0x14, 0x08, 0x15, 0xF3, 0xD5, 0xD9, 0xE1, 0x11, 0x00, 0x00, 0x01, 0x40, 0x00, 0xA7, 0xED, 0x42,
            0x38, 0x0C, 0x7B, 0xC6, 0x01, 0x27, 0x5F, 0x7A, 0xCE, 0x00, 0x27, 0x57, 0x18, 0xEF, 0x26, 0x3D,
            0x01, 0x01, 0x40, 0xD9, 0x3E, 0x0F, 0xD3, 0xFE, 0xDB, 0xFE, 0x1F, 0xE6, 0x20, 0xF6,
        ],
    ),
    (
        0x39,
        &[
            0x4F, 0xBF, 0xC0, 0xCD, 0xEA, 0xFE, 0x30, 0xFA, 0x21, 0x15, 0x04, 0x10, 0xFE, 0x2B, 0x7C, 0xB5,
            0x20, 0xF9, 0xCD, 0xE6, 0xFE, 0x30, 0xEB, 0x06, 0x9C, 0xCD, 0xE6, 0xFE, 0x30, 0xE4, 0x3E, 0xC6,
            0xB8, 0x30, 0xE0, 0x24, 0x20, 0xF1, 0x06, 0xC9, 0xCD, 0xEA, 0xFE, 0x30, 0xD5, 0x78, 0xFE, 0xD4,
            0x30, 0xF4, 0xCD, 0xEA, 0xFE, 0xD0, 0x79, 0xE6, 0xF8, 0x4F, 0xFD, 0x21, 0x54, 0xFF, 0x06, 0x07,
            0x10, 0xFE, 0x60, 0x06, 0xB0, 0x18, 0x20, 0x08, 0x20, 0x08, 0x30, 0x10, 0xDD, 0x75, 0x00, 0x00,
            0x18, 0x0F, 0xCB, 0x11, 0xAD, 0xC0, 0x79, 0x1F, 0x4F, 0x13, 0x18, 0x07, 0xDD, 0x7E, 0x00, 0xAD,
            0xC0, 0xDD, 0x23, 0x1B, 0x08, 0x06, 0xB0, 0x2E, 0x01, 0xCD, 0xC8, 0xFE, 0xD0, 0x3E, 0xC9, 0xB8,
            0xCB, 0x15, 0x06, 0xB0, 0xD2, 0x24, 0xFF, 0x7C, 0xAD, 0x67, 0x7A, 0xB3, 0x20, 0xC9, 0x7C, 0xFE,
            0x01, 0xD2, 0x87, 0xFD, 0xDD, 0xE3, 0xF1, 0xFE, 0x9B, 0xCA,
        ],
    ),
    (0xC5, &[0xC3]),
    (
        0xC8,
        &[
            0xCD, 0xD1, 0xFE, 0xD0, 0x3E, 0x10, 0x3D, 0x20, 0xFD, 0xA7, 0x04, 0xC8, 0x3E, 0x7F, 0xDB, 0xFE,
            0x1F, 0xA9, 0xE6, 0x20, 0x28, 0xF4, 0x79, 0x2F, 0x4F, 0xCD, 0x00, 0xFF, 0x37, 0xC9, 0xCD, 0xEA,
            0xFE, 0xD0, 0x3E, 0x16, 0x3D, 0x20, 0xFD, 0xA7, 0x04, 0xC8, 0x3E, 0x7F, 0xDB, 0xFE, 0x1F, 0xA9,
            0xD8, 0xE6, 0x20, 0x28, 0xF3, 0x79, 0x2F, 0x4F,
        ],
    ),
    (
        0x124,
        &[
            0xD9, 0x0D, 0xCA, 0x31, 0xFF, 0xFD, 0xE9, 0xFD, 0xE1, 0xD9, 0xC3, 0xA2, 0xFE, 0x0E, 0x07, 0x05,
            0xCA, 0x40, 0xFF, 0x3E, 0x04, 0x3D, 0x20, 0xFD, 0xD9, 0xC3, 0xA2, 0xFE, 0x7B, 0xD6, 0x01, 0x27,
            0x5F, 0x7A, 0x98, 0x27, 0x57, 0x06, 0x40, 0xFD, 0x21, 0x54, 0xFF, 0x26, 0x3D, 0xC3, 0x3C, 0xFF,
        ],
    ),
];

/// BITURBO II's border routine past its first instruction, which it writes over itself (`LD A,B;
/// NOP`, or `LD A,R` while `H` is `FFh`): the border from `B`, the test of `H` and the two
/// rewrites.
pub const BITURBO_II_BORDER: (usize, &[u8]) = (
    0x102,
    &[
        0xE6, 0x07, 0xF6, 0x08, 0xD3, 0xFE, 0x7C, 0xFE, 0xFF, 0x20, 0x0C, 0x3E, 0xED, 0x32, 0x00, 0xFF, 0x3E,
        0x5F, 0x32, 0x01, 0xFF, 0x37, 0xC9, 0x3E, 0x78, 0x32, 0x00, 0xFF, 0xAF, 0x32, 0x01, 0xFF, 0x37, 0xC9,
    ],
);

/// The shorter border routine: `LD A,R; AND 07h; OR 08h; OUT (FEh),A; LD A,08h; OUT (FEh),A; SCF;
/// RET`.
pub const BITURBO_III_BORDER: (usize, &[u8]) =
    (0x100, &[0xED, 0x5F, 0xE6, 0x07, 0xF6, 0x08, 0xD3, 0xFE, 0x3E, 0x08, 0xD3, 0xFE, 0x37, 0xC9]);

/// Where the routine of types 1 and 2 is entered.
pub const BITURBO_AT: u16 = 0xFF4B;
/// Where BITURBO II is entered.
pub const BITURBO_II_AT: u16 = 0xFE00;
/// Where BITURBO II's tail keeps where it goes on to: `JP Z,nn` behind a load whose end's high
/// byte is [`SCREEN_END`], `JP nn` behind any other.
pub const TAIL_SCREEN: u16 = 0xFEC3;
pub const TAIL_OTHER: u16 = 0xFEC6;
/// The high byte of where a screen loaded at `8000h` ends, which BITURBO II's tail compares the
/// end of every load with (`EX (SP),IX; POP AF; CP 9Bh`).
pub const SCREEN_END: u8 = 0x9B;

/// The most instructions the reader steps through, every path counted; past it there is no part. The
/// longest list of loads, with its screen fill and texts, takes a few hundred.
const STEPS: usize = 4096;

/// The most branches the reader follows one inside another, each taken both ways; past it there is
/// no part. The walk takes a frame of the stack for each, so this, not [`STEPS`], is what keeps it
/// within a small thread's stack: code that branches at every instruction nests as deep as it
/// runs. The deepest list of loads, type 3's with its 128K test, its screen fill and its print
/// loop, nests four; the bound leaves sixteen times that, and at some 3.5 KB a frame in an
/// unoptimised build takes under half of a 512 KB stack.
const FORKS: usize = 64;

impl Routine {
    /// The routine whose loops stand at `at` in `image`, if one does: its pieces at their offsets
    /// from where it is entered.
    fn at(image: &Image, at: u16) -> Option<Routine> {
        let holds = |pieces: &[(usize, &[u8])]| {
            pieces.iter().all(|&(off, bytes)| {
                bytes
                    .iter()
                    .enumerate()
                    .all(|(i, &b)| image.code(at.wrapping_add((off + i) as u16)) == Some(b))
            })
        };
        match at {
            BITURBO_AT if holds(&BITURBO_PIECES) => Some(Routine::Biturbo),
            BITURBO_II_AT if holds(&BITURBO_II_PIECES) => {
                if holds(&[BITURBO_II_BORDER]) {
                    Some(Routine::BiturboII)
                } else if holds(&[BITURBO_III_BORDER]) {
                    Some(Routine::BiturboIII)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// The scheme its blocks are read by: one of [`BITURBO`]'s.
    pub fn scheme(self) -> &'static Scheme {
        match self {
            Routine::Biturbo => &BITURBO[0],
            Routine::BiturboII => &BITURBO[1],
            Routine::BiturboIII => &BITURBO[2],
        }
    }
}

/// One load a part header's code makes: `len` bytes stored from `load`, `len + 2` on tape with the
/// flag and the check byte around them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Call {
    pub load: u16,
    pub len: u16,
}

/// What a part header's code loads, in order, and the routine every load goes through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Calls {
    pub routine: Routine,
    pub calls: Vec<Call>,
}

/// What a part header's code asks of the next pilot ([`asks`]): one load through its routine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ask {
    pub routine: Routine,
    pub call: Call,
}

impl Ask {
    /// The length the block is read at, flag and check byte included.
    pub fn len(&self) -> usize {
        usize::from(self.call.len) + FRAME
    }

    /// The scheme the block is read by: the routine's.
    pub fn scheme(&self) -> &'static Scheme {
        self.routine.scheme()
    }
}

/// What the loader's code asks of the next pilot, by the blocks read since the part header, the last
/// standard block among `blocks` carrying the signature.
///
/// That is the first call while no block has been read behind the header, and each later call behind a
/// block read whole at the length of the call before, or longer where the saver wrote more than the
/// call loads. It is `None` where no such header is among `blocks`, where its code cannot be followed
/// to a routine ([`calls`]), and where every call has its block. It is also `None` where the part
/// ended, at a block short of a call's length or at a standard block, the ROM's, in a call's place.
pub(crate) fn asks(blocks: &[Block]) -> Option<Ask> {
    match stand(blocks)? {
        Stand::Asks(ask) => Some(ask),
        Stand::Cut | Stand::Over => None,
    }
}

/// Whether the part ended at a block short of its call's length, calls left: the blocks behind
/// are still the routine's saver's, read without a call to pair them with.
pub(crate) fn cut(blocks: &[Block]) -> bool {
    matches!(stand(blocks), Some(Stand::Cut))
}

/// Where the part named last among a decode's blocks stands.
enum Stand {
    /// The next call.
    Asks(Ask),
    /// A block was short of its call.
    Cut,
    /// Every call has its block, the code cannot be followed, or a standard block stands in a
    /// call's place: the menu loads on through the ROM.
    Over,
}

fn stand(blocks: &[Block]) -> Option<Stand> {
    let named = |b: &Block| proof::standard(b).is_some_and(|d| recognise(d) == Some(Signature::Biturbo));
    let start = blocks.iter().rposition(named)?;
    let Some(Calls { routine, calls }) = calls(proof::standard(&blocks[start])?) else {
        return Some(Stand::Over);
    };
    let mut next = calls.iter();
    for b in &blocks[start + 1..] {
        match &b.body {
            Body::Turbo { data, used_bits, .. } => {
                let Some(call) = next.next() else { return Some(Stand::Over) };
                if *used_bits < 8 || data.len() < usize::from(call.len) + FRAME {
                    return Some(Stand::Cut);
                }
            }
            Body::Standard { .. } | Body::PureData { .. } => return Some(Stand::Over),
            // Pauses and raw signal lie between a part's blocks.
            _ => {}
        }
    }
    Some(next.next().map_or(Stand::Over, |&call| Stand::Asks(Ask { routine, call })))
}

/// What a part header's code loads ([`Calls`]), from the header's standard block, flag and check
/// byte included.
///
/// `None` where it is no part header, the reader cannot follow its code to one of the routines, or the
/// code loads nothing.
pub fn calls(header: &[u8]) -> Option<Calls> {
    let program = header.get(1..header.len().checked_sub(1)?)?;
    let n = usr_offset(program)?;
    let stub = program.get(n..n + 19)?;
    let word = |at: usize| u16::from_le_bytes([stub[at], stub[at + 1]]);
    // The stub: `DI; LD SP,nn; LD HL,0013h; ADD HL,BC; LD DE,dest; LD BC,len; LDIR; JP dest`.
    let shape = [0xF3, 0x31, 0, 0, 0x21, 0x13, 0x00, 0x09, 0x11, 0, 0, 0x01, 0, 0, 0xED, 0xB0, 0xC3, 0, 0];
    let operands = [2, 3, 9, 10, 12, 13, 17, 18];
    let fits = stub.iter().zip(shape).enumerate().all(|(i, (&b, s))| operands.contains(&i) || b == s);
    if !fits || word(17) != word(9) {
        return None;
    }
    let at = word(9);
    let len = usize::from(word(12)).min(usize::from(u16::MAX - at) + 1);
    let from = n + 19;
    let bytes = &program[from.min(program.len())..(from + len).min(program.len())];
    // The stub copies the program's bytes behind it, the list of loads and the routines after it, to
    // `dest`; from there the code is stepped through.
    let mut reader = Reader { image: Image { at, bytes }, steps: 0, seen: HashMap::new() };
    match reader.walk(State::at(at), &mut Vec::new()) {
        Outcome::Ends(state) => {
            let routine = state.routine?;
            Some(Calls { routine, calls: state.calls })
        }
        Outcome::Loops | Outcome::Fails => None,
    }
}

/// The `n` of the first line's `RANDOMIZE USR (PEEK 23635+256*PEEK 23636+n)`, where its code starts
/// in the program: behind `RANDOMIZE` or `PRINT`, either of which runs the code as it evaluates
/// `USR`. Other statements may come in front of it.
fn usr_offset(program: &[u8]) -> Option<usize> {
    let len = usize::from(u16::from_le_bytes([*program.get(2)?, *program.get(3)?]));
    let line = program.get(4..(4 + len).min(program.len()))?;
    let at = line.windows(4).position(|w| matches!(w, [0xF9 | 0xF5, 0xC0, 0x28, 0xBE]))? + 4;
    let rest = &mut &line[at..];
    // `PEEK 23635 + 256 * PEEK 23636 + n )`: PROG's two bytes, and `n` past them.
    let prog_low = number(rest)?;
    token(rest, b"+")?;
    let times = number(rest)?;
    token(rest, &[b'*', 0xBE])?;
    let prog_high = number(rest)?;
    token(rest, b"+")?;
    let n = number(rest)?;
    token(rest, b")")?;
    ((prog_low, times, prog_high) == (23635, 256, 23636)).then_some(usize::from(n))
}

/// A number at the start of `rest`, taken off it: its digits, `0Eh` and the five bytes of a small
/// whole number, `00 00 lo hi 00`, whose value it is. The five bytes are what the interpreter adds
/// behind the digits.
fn number(rest: &mut &[u8]) -> Option<u16> {
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let n = rest.get(digits..digits + 6).filter(|n| digits > 0 && n[..3] == [0x0E, 0, 0] && n[5] == 0)?;
    let value = u16::from_le_bytes([n[3], n[4]]);
    *rest = &rest[digits + 6..];
    Some(value)
}

/// `t` at the start of `rest`, taken off it.
fn token(rest: &mut &[u8], t: &[u8]) -> Option<()> {
    let tail = rest.strip_prefix(t)?;
    *rest = tail;
    Some(())
}

/// The bytes a part header's stub copies, where it copies them.
struct Image<'a> {
    at: u16,
    bytes: &'a [u8],
}

impl Image<'_> {
    /// The byte the image holds at `a`, if it holds one there.
    fn code(&self, a: u16) -> Option<u8> {
        a.checked_sub(self.at).and_then(|i| self.bytes.get(usize::from(i))).copied()
    }

    /// The word at `a`, low byte first.
    fn word(&self, a: u16) -> Option<u16> {
        Some(u16::from_le_bytes([self.code(a)?, self.code(a.wrapping_add(1))?]))
    }
}

/// What the reader keeps of the machine: the registers the loads and the branches it follows read,
/// each `None` where the code has made it something the reader does not follow, the bytes the code
/// has stored where it said (a counted form's count), the stack and the loads so far.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct State {
    pc: u16,
    a: Option<u8>,
    zero: Option<bool>,
    de: Option<u16>,
    hl: Option<u16>,
    ix: Option<u16>,
    stored: Vec<(u16, Option<u8>)>,
    stack: Vec<Option<u16>>,
    routine: Option<Routine>,
    calls: Vec<Call>,
}

impl State {
    fn at(pc: u16) -> State {
        State {
            pc,
            a: None,
            zero: None,
            de: None,
            hl: None,
            ix: None,
            stored: Vec::new(),
            stack: Vec::new(),
            routine: None,
            calls: Vec::new(),
        }
    }

    /// The byte at `a` as the code reads it: what it stored there, else the image's byte, else 0.
    /// No list reads a byte it neither holds nor stores but the counter at `FFFFh`, the last row
    /// of the UDG `U`, which the ROM sets to 0.
    fn read(&self, image: &Image, a: u16) -> Option<u8> {
        match self.stored.iter().find(|(at, _)| *at == a) {
            Some(&(_, v)) => v,
            None => Some(image.code(a).unwrap_or(0)),
        }
    }

    /// A store of `v` at `HL`: kept where `HL` is known. A store through an `HL` the reader does not
    /// follow (the screen and attribute fills) is not kept: no list reads such a byte back.
    fn store(&mut self, v: Option<u8>) {
        if let Some(a) = self.hl {
            self.stored.retain(|(at, _)| *at != a);
            self.stored.push((a, v));
            self.stored.sort_unstable_by_key(|(at, _)| *at);
        }
    }

    /// Whether `a` lies in a block the code has loaded.
    fn loaded(&self, a: u16) -> bool {
        self.calls.iter().any(|c| a >= c.load && u32::from(a) < u32::from(c.load) + u32::from(c.len))
    }

    /// Everything a call into the ROM or a routine may change.
    fn clobber(&mut self) {
        (self.a, self.zero, self.de, self.hl, self.ix) = (None, None, None, None, None);
    }
}

/// Where a path through the code goes.
#[derive(Clone)]
enum Outcome {
    /// It ends, with the state at its end.
    Ends(State),
    /// It comes round to a state it was in before, so it never ends: the branch that left it decides.
    Loops,
    /// It goes where the reader cannot follow.
    Fails,
}

/// What a step leads to.
enum Next {
    Go(State),
    Fork(State, State),
    Done(Outcome),
}

/// The code a part header copies, stepped through from where the stub jumps to.
struct Reader<'a> {
    image: Image<'a>,
    steps: usize,
    /// The outcome of each branch, by the two states it leads to, so that paths that meet are
    /// followed once. A branch one way of which only came round is not kept: whether it comes
    /// round depends on the path it was reached by.
    seen: HashMap<(State, State), Outcome>,
}

impl Reader<'_> {
    /// Where the path from `state` goes; `path` holds the states the branches on the way here were
    /// taken from. A branch on something the reader does not follow is taken both ways, and both
    /// must load the same blocks, or come round and leave it to the other.
    fn walk(&mut self, mut state: State, path: &mut Vec<State>) -> Outcome {
        loop {
            self.steps += 1;
            if self.steps > STEPS {
                return Outcome::Fails;
            }
            match self.step(state) {
                Next::Go(next) => state = next,
                Next::Done(outcome) => return outcome,
                Next::Fork(taken, not) => {
                    if path.contains(&taken) {
                        return Outcome::Loops;
                    }
                    let key = (taken, not);
                    if let Some(known) = self.seen.get(&key) {
                        return known.clone();
                    }
                    if path.len() >= FORKS {
                        return Outcome::Fails;
                    }
                    path.push(key.0.clone());
                    let one = self.walk(key.1.clone(), path);
                    let other = self.walk(key.0.clone(), path);
                    path.pop();
                    let came_round = matches!(one, Outcome::Loops) || matches!(other, Outcome::Loops);
                    let outcome = match (one, other) {
                        (Outcome::Loops, o) | (o, Outcome::Loops) => o,
                        (Outcome::Ends(a), Outcome::Ends(b))
                            if a.calls == b.calls && a.routine == b.routine =>
                        {
                            Outcome::Ends(a)
                        }
                        _ => Outcome::Fails,
                    };
                    if !came_round {
                        self.seen.insert(key, outcome.clone());
                    }
                    return outcome;
                }
            }
        }
    }

    /// One instruction from `s`.
    fn step(&self, mut s: State) -> Next {
        let image = &self.image;
        let pc = s.pc;
        let Some(op) = image.code(pc) else { return Next::Done(Outcome::Fails) };
        let byte = |k: u16| image.code(pc.wrapping_add(k));
        let word = |k: u16| image.word(pc.wrapping_add(k));
        let rel = |k: u16| byte(k).map(|d| pc.wrapping_add(k + 1).wrapping_add(d as i8 as u16));
        let fails = Next::Done(Outcome::Fails);
        macro_rules! or_fail {
            ($e:expr) => {
                match $e {
                    Some(v) => v,
                    None => return fails,
                }
            };
        }
        // Where the next instruction is, by the length of this one.
        let mut len = 1u16;
        match op {
            0x00 | 0xF3 | 0xFB | 0x0B | 0x03 => {}
            // LD BC,nn; LD DE,nn; LD HL,nn; LD SP,nn.
            0x01 => len = 3,
            0x11 => (s.de, len) = (Some(or_fail!(word(1))), 3),
            0x21 => (s.hl, len) = (Some(or_fail!(word(1))), 3),
            0x31 => (s.stack, len) = (Vec::new(), 3),
            // LD HL,(nn): a system variable, not followed.
            0x2A => (s.hl, len) = (None, 3),
            // INC/DEC of a pair the fills and copies step through, not followed.
            0x13 | 0x1B => s.de = None,
            0x23 | 0x2B => s.hl = None,
            // LD r,n for registers not followed; LD A,n.
            0x06 | 0x0E | 0x16 | 0x1E | 0x26 | 0x2E => {
                len = 2;
                match op {
                    0x16 | 0x1E => s.de = None,
                    0x26 | 0x2E => s.hl = None,
                    _ => {}
                }
            }
            0x3E => (s.a, len) = (Some(or_fail!(byte(1))), 2),
            // XOR A.
            0xAF => (s.a, s.zero) = (Some(0), Some(true)),
            // LD A,r, ALU on a register and rotates: `A` and the flags no longer followed.
            0x78..=0x7D | 0xB0..=0xB7 | 0xA8..=0xAE | 0xA0..=0xA6 | 0x07 | 0x0F | 0x17 | 0x1F | 0x1A => {
                (s.a, s.zero) = (None, None)
            }
            // LD A,(HL).
            0x7E => s.a = s.hl.and_then(|a| s.read(image, a)),
            // AND n, OR n, XOR n.
            0xE6 | 0xF6 | 0xEE => {
                let n = or_fail!(byte(1));
                s.a = s.a.map(|a| match op {
                    0xE6 => a & n,
                    0xF6 => a | n,
                    _ => a ^ n,
                });
                s.zero = s.a.map(|a| a == 0);
                len = 2;
            }
            // CP n; CP (HL).
            0xFE => (s.zero, len) = (s.a.zip(byte(1)).map(|(a, n)| a == n), 2),
            0xBE => s.zero = None,
            // LD A,(nn); LD (nn),A.
            0x3A => {
                let a = or_fail!(word(1));
                (s.a, len) = (s.read(image, a), 3);
            }
            0x32 => {
                let a = or_fail!(word(1));
                let hl = s.hl;
                s.hl = Some(a);
                s.store(s.a);
                (s.hl, len) = (hl, 3);
            }
            // LD (HL),A; LD (HL),r; LD (HL),n; INC (HL).
            0x77 => s.store(s.a),
            0x70..=0x75 => s.store(None),
            0x36 => {
                s.store(byte(1));
                len = 2;
            }
            0x34 => {
                let v = s.hl.and_then(|a| s.read(image, a)).map(|v| v.wrapping_add(1));
                s.store(v);
                s.zero = v.map(|v| v == 0);
            }
            // OUT (n),A.
            0xD3 => len = 2,
            // PUSH and POP: `DE` and `HL` kept, the others not followed.
            0xC5 | 0xD5 | 0xE5 | 0xF5 => s.stack.push(match op {
                0xD5 => s.de,
                0xE5 => s.hl,
                _ => None,
            }),
            0xC1 | 0xD1 | 0xE1 | 0xF1 => {
                let v = s.stack.pop().flatten();
                match op {
                    0xD1 => s.de = v,
                    0xE1 => s.hl = v,
                    0xF1 => (s.a, s.zero) = (None, None),
                    _ => {}
                }
            }
            // RST 10h: the ROM's print, which returns.
            0xD7 => (s.a, s.zero) = (None, None),
            // DJNZ, JR NZ, JR Z, JR NC, JR C: branches on what the reader does not follow but `Z`.
            0x10 | 0x20 | 0x28 | 0x30 | 0x38 => {
                let to = or_fail!(rel(1));
                let mut taken = s.clone();
                taken.pc = to;
                s.pc = pc.wrapping_add(2);
                return match (op, s.zero) {
                    (0x20, Some(z)) | (0x28, Some(z)) if z == (op == 0x28) => Next::Go(taken),
                    (0x20 | 0x28, Some(_)) => Next::Go(s),
                    _ => Next::Fork(taken, s),
                };
            }
            0x18 => {
                s.pc = or_fail!(rel(1));
                return Next::Go(s);
            }
            // RET, RET Z, RET NZ.
            0xC9 | 0xC8 | 0xC0 => {
                let returns = match (op, s.zero) {
                    (0xC9, _) => Some(true),
                    (_, Some(z)) => Some(z == (op == 0xC8)),
                    _ => None,
                };
                let mut not = s.clone();
                not.pc = pc.wrapping_add(1);
                if returns == Some(false) {
                    return Next::Go(not);
                }
                let Some(Some(to)) = s.stack.pop() else { return fails };
                s.pc = to;
                return if returns == Some(true) { Next::Go(s) } else { Next::Fork(s, not) };
            }
            // JP nn, JP Z, JP NZ, CALL nn.
            0xC3 | 0xCA | 0xC2 | 0xCD => {
                let to = or_fail!(word(1));
                let next = pc.wrapping_add(3);
                if op == 0xCA || op == 0xC2 {
                    let mut taken = s.clone();
                    taken.pc = to;
                    s.pc = next;
                    return match s.zero {
                        Some(z) if z == (op == 0xCA) => Next::Go(taken),
                        Some(_) => Next::Go(s),
                        None => Next::Fork(taken, s),
                    };
                }
                return self.transfer(s, to, (op == 0xCD).then_some(next));
            }
            0xDD | 0xFD => match byte(1) {
                // LD IX,nn; LD IY,nn.
                Some(0x21) => {
                    let w = or_fail!(word(2));
                    if op == 0xDD {
                        s.ix = Some(w);
                    }
                    len = 4;
                }
                _ => return fails,
            },
            0xED => match byte(1) {
                // LDIR; OUT (C),A; LD R,A; LD I,A; IM 1.
                Some(0xB0) => (s.de, s.hl, len) = (None, None, 2),
                Some(0x79 | 0x4F | 0x47 | 0x56) => len = 2,
                _ => return fails,
            },
            // An instruction the reader does not know: there is no part.
            _ => return fails,
        }
        s.pc = pc.wrapping_add(len);
        Next::Go(s)
    }

    /// A `JP` (`ret` `None`) or `CALL` to `to` from `s`.
    fn transfer(&self, mut s: State, to: u16, ret: Option<u16>) -> Next {
        let fails = Next::Done(Outcome::Fails);
        // A `JP` into a loaded block or the ROM ends the list.
        if ret.is_none() && (to < 0x4000 || s.loaded(to)) {
            return Next::Done(Outcome::Ends(s));
        }
        // A `CALL` or `JP` where a routine stands records a load of `DE` bytes from `IX`.
        if let Some(r) = Routine::at(&self.image, to) {
            // A load whose address or count the code has not set is no part.
            let (Some(load), Some(len)) = (s.ix, s.de) else { return fails };
            // So is a second routine.
            if s.routine.is_some_and(|known| known != r) {
                return fails;
            }
            s.routine = Some(r);
            s.calls.push(Call { load, len });
            s.clobber();
            // The walk goes on behind the `CALL` for the first routine, which returns. BITURBO II keeps
            // a stack of its own, so it goes on where its tail goes by the load's end.
            match r {
                Routine::Biturbo => match ret {
                    Some(back) => s.pc = back,
                    None => match s.stack.pop() {
                        Some(Some(back)) => s.pc = back,
                        _ => return fails,
                    },
                },
                Routine::BiturboII | Routine::BiturboIII => {
                    let end = (load.wrapping_add(len) >> 8) as u8;
                    let at = if end == SCREEN_END { TAIL_SCREEN } else { TAIL_OTHER };
                    let Some(back) = self.image.word(at) else { return fails };
                    s.pc = back;
                    s.stack.clear();
                }
            }
            return Next::Go(s);
        }
        // A `CALL` into the ROM returns. A jump or call anywhere else the image does not hold is no part.
        match ret {
            Some(back) if to < 0x4000 => {
                s.clobber();
                s.pc = back;
            }
            Some(back) if self.image.code(to).is_some() => {
                s.stack.push(Some(back));
                s.pc = to;
            }
            None if self.image.code(to).is_some() => s.pc = to,
            _ => return fails,
        }
        Next::Go(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A number as a BASIC line holds it: the digits shown, then `0Eh` and the five bytes of `v`.
    fn num(shown: &str, v: u16) -> Vec<u8> {
        let mut b = shown.as_bytes().to_vec();
        b.extend([0x0E, 0, 0]);
        b.extend(v.to_le_bytes());
        b.push(0);
        b
    }

    /// The line `PAPER NOT PI: BORDER NOT PI: INK NOT PI: CLS: RANDOMIZE USR (PEEK 23635+256*PEEK
    /// 23636+n)` with "56" shown for `n`, then `:` and the title, its length running to the code.
    fn line(peek: u16, n: u16, title: &[u8]) -> Vec<u8> {
        let mut t = vec![0xDA, 0xC3, 0xA7, b':', 0xE7, 0xC3, 0xA7, b':', 0xD9, 0xC3, 0xA7, b':', 0xFB, b':'];
        t.extend([0xF9, 0xC0, b'(', 0xBE]);
        t.extend(num("23635", 23635));
        t.push(b'+');
        t.extend(num("256", 256));
        t.extend([b'*', 0xBE]);
        t.extend(num("23636", peek));
        t.push(b'+');
        t.extend(num("56", n));
        t.extend([b')', b':', 0x16, 0, 0, 0x7F, b' ']);
        t.extend(title);
        let mut l = vec![0, 0];
        l.extend((n - 1).to_le_bytes());
        l.extend(t);
        l
    }

    /// A part header's block of `total` bytes: the line, the stub at `n` copying `image` to `dest`,
    /// the flag and the check byte.
    fn header_at(n: u16, peek: u16, title: &[u8], dest: u16, image: &[u8], total: usize) -> Vec<u8> {
        let mut p = line(peek, n, title);
        p.resize(usize::from(n), 0x06);
        p.extend([0xF3, 0x31, 0x00, 0x00, 0x21, 0x13, 0x00, 0x09, 0x11]);
        p.extend(dest.to_le_bytes());
        p.push(0x01);
        p.extend((image.len() as u16).to_le_bytes());
        p.extend([0xED, 0xB0, 0xC3]);
        p.extend(dest.to_le_bytes());
        p.extend(image);
        p.resize(total - 2, 0x80);
        let mut block = vec![0xFF];
        block.extend(p);
        block.push(block.iter().fold(0, |x, &b| x ^ b));
        block
    }

    fn header(dest: u16, image: &[u8], total: usize) -> Vec<u8> {
        header_at(91, 23636, b"G.B. MAX", dest, image, total)
    }

    /// Memory from `at`, written a piece at a time at its address.
    struct Mem {
        at: u16,
        bytes: Vec<u8>,
    }

    impl Mem {
        fn new(at: u16, len: usize) -> Mem {
            Mem { at, bytes: vec![0; len] }
        }
        fn put(&mut self, a: u16, b: &[u8]) {
            let i = usize::from(a - self.at);
            self.bytes[i..i + b.len()].copy_from_slice(b);
        }
        fn pieces(&mut self, at: u16, pieces: &[(usize, &[u8])]) {
            for &(off, b) in pieces {
                self.put(at + off as u16, b);
            }
        }
    }

    fn le(v: u16) -> [u8; 2] {
        v.to_le_bytes()
    }

    /// `JR`-type `op` from `from` to `to`.
    fn jr(op: u8, from: u16, to: u16) -> [u8; 2] {
        [op, to.wrapping_sub(from + 2) as u8]
    }

    /// `LD IX,load; LD DE,len` and the call, or three `NOP`s in its place.
    fn slot(load: u16, len: u16, call: bool) -> Vec<u8> {
        let mut s = vec![0xDD, 0x21, le(load)[0], le(load)[1], 0x11, le(len)[0], le(len)[1]];
        s.extend(if call { [0xCD, 0x4B, 0xFF] } else { [0x00; 3] });
        s
    }

    /// The routine at `FF4B` with the flag, the border and a way out of its edge routine.
    fn routine(m: &mut Mem, flag: u8, exit: &[u8]) {
        m.pieces(BITURBO_AT, &BITURBO_PIECES);
        m.put(BITURBO_AT + 1, &[flag]);
        m.put(BITURBO_AT + 0x0D, &[0x04]);
        m.put(BITURBO_AT + 0x97, exit);
    }

    const EXIT: [u8; 8] = [0xE6, 0x04, 0xF6, 0x08, 0xD3, 0xFE, 0x37, 0xC9];
    const EXIT_B: [u8; 9] = [0x78, 0xE6, 0x07, 0xF6, 0x08, 0xD3, 0xFE, 0x37, 0xC9];
    const EXIT_B_NOP: [u8; 10] = [0x78, 0x00, 0xE6, 0x07, 0xF6, 0x08, 0xD3, 0xFE, 0x37, 0xC9];
    const EXIT_R: [u8; 10] = [0xED, 0x5F, 0xE6, 0x07, 0xF6, 0x08, 0xD3, 0xFE, 0x37, 0xC9];

    /// The header of types 1 and 2: two slots at `FF30`, `EI; LD SP,0; JP game` and the routine.
    fn two_slots(first: Vec<u8>, second: Vec<u8>, game: u16, exit: &[u8]) -> Vec<u8> {
        let mut m = Mem::new(0xFF30, 0xC2);
        m.put(0xFF30, &first);
        m.put(0xFF3A, &second);
        m.put(0xFF44, &[0xFB, 0x31, 0x00, 0x00, 0xC3, le(game)[0], le(game)[1]]);
        routine(&mut m, 0xFF, exit);
        header(0xFF30, &m.bytes[..0xBC], 300)
    }

    fn call(load: u16, len: u16) -> Call {
        Call { load, len }
    }

    #[test]
    fn a_header_of_type_2_loads_its_screen_and_its_game() {
        let h = two_slots(slot(0x4000, 0x1B00, true), slot(0x61A8, 0x9A74, true), 0x61A8, &EXIT);
        let got = calls(&h).unwrap();
        assert_eq!(got.routine, Routine::Biturbo);
        assert_eq!(got.calls, [call(0x4000, 0x1B00), call(0x61A8, 0x9A74)]);
        assert_eq!(got.routine.scheme(), &BITURBO[0]);
        // Every way a release writes the border on the way out is the same routine.
        for exit in [&EXIT_B[..], &EXIT_B_NOP, &EXIT_R] {
            let h = two_slots(slot(0x4000, 0x1B00, true), slot(0x61A8, 0x9A74, true), 0x61A8, exit);
            assert_eq!(calls(&h).unwrap().calls.len(), 2);
        }
        // `PRINT USR` in the line's place runs the same code.
        let mut print = h.clone();
        let at = print.windows(4).position(|w| w == [0xF9, 0xC0, b'(', 0xBE]).unwrap();
        print[at] = 0xF5;
        let last = print.len() - 1;
        print[last] ^= 0xF9 ^ 0xF5;
        assert_eq!(calls(&print), Some(got));
        // The game's slot first, the screen's behind it: the order the code calls them in.
        let h = two_slots(slot(0x6000, 0x9F00, true), slot(0x4000, 0x1B00, true), 0x8002, &EXIT);
        assert_eq!(calls(&h).unwrap().calls, [call(0x6000, 0x9F00), call(0x4000, 0x1B00)]);
        // A game run from the ROM ends the list as well.
        let h = two_slots(slot(0x4000, 0x1B00, true), slot(0x5B00, 0x4000, true), 0x12FC, &EXIT);
        assert_eq!(calls(&h).unwrap().calls.len(), 2);
    }

    #[test]
    fn a_header_of_type_1_loads_one_block_where_the_screens_call_is_nopped() {
        let h = two_slots(slot(0x4000, 0x1B00, false), slot(0x4000, 0xBC8F, true), 0x5DC0, &EXIT);
        assert_eq!(calls(&h).unwrap().calls, [call(0x4000, 0xBC8F)]);
        let mut first = slot(0x4000, 0x1B00, false);
        first[7] = 0xF3;
        let h = two_slots(first, slot(0x4000, 0xBC8F, true), 0x5DC0, &EXIT);
        assert_eq!(calls(&h).unwrap().calls, [call(0x4000, 0xBC8F)]);
    }

    #[test]
    fn a_jump_into_the_block_just_loaded_ends_the_list() {
        // `DI; LD SP,0; JP FE00h` behind the one call, `FE00h` inside the block it loaded.
        let mut m = Mem::new(0xFF30, 0xC2);
        m.put(0xFF30, &slot(0x4000, 0x1B00, false));
        m.put(0xFF3A, &slot(0x4000, 0xBE1F, true));
        m.put(0xFF44, &[0xF3, 0x31, 0x00, 0x00, 0xC3, 0x00, 0xFE]);
        routine(&mut m, 0xFF, &EXIT);
        let h = header(0xFF30, &m.bytes[..0xBC], 300);
        assert_eq!(calls(&h).unwrap().calls, [call(0x4000, 0xBE1F)]);
        // A jump anywhere else the image does not hold is no part.
        m.put(0xFF44, &[0xF3, 0x31, 0x00, 0x00, 0xC3, 0x00, 0xFF]);
        assert_eq!(calls(&header(0xFF30, &m.bytes[..0xBC], 300)), None);
    }

    #[test]
    fn a_header_that_writes_the_system_variables_between_its_slots_calls_once() {
        let mut m = Mem::new(0xFF2B, 0xD5);
        let mut list = slot(0x4000, 0x1B00, false)[..7].to_vec();
        list.extend([0x2A, 0x59, 0x5C, 0x36, 0xF7, 0x23, 0x36, 0x0D]);
        list.extend(slot(0x5B00, 0xA000, true));
        list.extend([0xFB, 0x31, 0x00, 0x00, 0xC3, 0x00, 0x5B]);
        m.put(0xFF2B, &list);
        routine(&mut m, 0xFF, &EXIT);
        let h = header(0xFF2B, &m.bytes[..0xC0], 300);
        assert_eq!(calls(&h).unwrap().calls, [call(0x5B00, 0xA000)]);
    }

    #[test]
    fn the_earliest_headers_start_their_code_further_in() {
        let mut m = Mem::new(0xFF30, 0xC2);
        m.put(0xFF30, &slot(0x4000, 0x1B00, true));
        m.put(0xFF3A, &slot(0x5B00, 0x4000, true));
        m.put(0xFF44, &[0xFB, 0x31, 0x00, 0x00, 0xC3, 0xFC, 0x12]);
        routine(&mut m, 0x00, &EXIT);
        let h = header_at(106, 23636, b"SPECIAL PLAY 85G.B. MAX", 0xFF30, &m.bytes[..0xBC], 313);
        assert_eq!(h.windows(8).position(|w| w == b"G.B. MAX"), Some(0x58));
        assert_eq!(calls(&h).unwrap().calls, [call(0x4000, 0x1B00), call(0x5B00, 0x4000)]);
    }

    #[test]
    fn the_counted_screen_loads_three_times_before_the_game() {
        let mut m = Mem::new(0xFF26, 0xDA);
        m.put(0xFF26, &[0xAF, 0x21, 0x00, 0x5B, 0x77, 0xD5, 0xD1]);
        m.put(0xFF2D, &slot(0x8000, 0x1B00, true));
        m.put(0xFF37, &[0x21, 0x00, 0x5B, 0x34, 0xCD, 0xEB, 0xFF]);
        m.put(0xFF3E, &slot(0x61A8, 0x7601, true));
        m.put(0xFF48, &[0xC3, 0xA8, 0x61]);
        routine(&mut m, 0xFF, &EXIT_B);
        // `FFEBh`: the screen copied down, then `LD A,(5B00h); CP 3; RET Z`, or round again.
        m.put(0xFFEB, &[0x21, 0x00, 0x80, 0x11, 0x00, 0x40, 0x01, 0x00, 0x1B, 0xED, 0xB0]);
        m.put(0xFFF6, &[0x3A, 0x00, 0x5B, 0x00, 0xFE, 0x03, 0xC8, 0xC3, 0x2D, 0xFF]);
        let screen = call(0x8000, 0x1B00);
        let got = calls(&header(0xFF26, &m.bytes, 330)).unwrap();
        assert_eq!(got.calls, [screen, screen, screen, call(0x61A8, 0x7601)]);
        // `CP 2`: twice.
        m.put(0xFFFA, &[0xFE, 0x02]);
        assert_eq!(calls(&header(0xFF26, &m.bytes, 330)).unwrap().calls.len(), 3);
    }

    /// Where the synthetic type 3 code puts its pieces.
    const LOOP: u16 = 0xFCC0;
    const AFTER_SCREEN: u16 = 0xFCD0;
    const AFTER_GAME: u16 = 0xFCF8;
    const SHOW_128: u16 = 0xFD06;
    const PRINT: u16 = 0xFD10;
    const ODD: u16 = 0xFD20;
    /// Where block offset 0x130 lands in the image: the text the header prints is its signature.
    const TEXT: u16 = 0xFD31;
    const SHOW_48: u16 = 0xFD70;

    /// How a type 3 header loads: `screens` screens counted at `FFFFh` (`CP screens`), or one by
    /// the plain form where `None`; the game; and whether its 128K path goes elsewhere.
    struct Type3 {
        border: (usize, &'static [u8]),
        screens: Option<u8>,
        game: Call,
        odd_128k: bool,
    }

    /// A header of type 3: `OUT (7FFDh)` and the two ROMs compared, a screen drawn and a text
    /// printed either way, then the loads through BITURBO II at `FE00h`, whose tail goes on to
    /// `AFTER_SCREEN` or `AFTER_GAME`.
    fn type3(t: &Type3) -> Vec<u8> {
        let mut m = Mem::new(0xFC71, 0x38E);
        let [gl, gh] = le(t.game.load);
        let [cl, ch] = le(t.game.len);
        let mut test =
            vec![0xF3, 0x01, 0xFD, 0x7F, 0xAF, 0xED, 0x79, 0x21, 0, 0, 0x11, 0x00, 0x40, 0x01, 0x20, 0];
        test.extend([
            0xED, 0xB0, 0x01, 0xFD, 0x7F, 0x3E, 0x10, 0xED, 0x79, 0x21, 0, 0, 0x01, 0x20, 0, 0xED, 0xB0,
        ]);
        test.extend([0x21, 0x00, 0x40, 0x11, 0x20, 0x40, 0x06, 0x20]);
        m.put(0xFC71, &test);
        let cmp = 0xFC71 + test.len() as u16;
        let first = if t.screens.is_some() { LOOP } else { 0xFCB8 };
        let (l48, l128) = (cmp + 8, cmp + 14);
        m.put(cmp, &[0x1A, 0xBE]);
        m.put(cmp + 2, &jr(0x20, cmp + 2, l128));
        m.put(cmp + 4, &[0x23, 0x13]);
        m.put(cmp + 6, &jr(0x10, cmp + 6, cmp));
        m.put(l48, &[0xCD, le(SHOW_48)[0], le(SHOW_48)[1], 0xC3, le(first)[0], le(first)[1]]);
        let other = if t.odd_128k { ODD } else { first };
        m.put(l128, &[0xCD, le(SHOW_128)[0], le(SHOW_128)[1], 0xC3, le(other)[0], le(other)[1]]);
        let game = [0xDD, 0x21, gl, gh, 0x11, cl, ch, 0xC3, 0x00, 0xFE];
        let screen = [0xDD, 0x21, 0x00, 0x80, 0x11, 0x00, 0x1B, 0xC3, 0x00, 0xFE];
        let copy = [0x21, 0x00, 0x80, 0x11, 0x00, 0x40, 0x01, 0x00, 0x1B, 0xED, 0xB0];
        match t.screens {
            Some(n) => {
                m.put(LOOP, &[0x21, 0xFF, 0xFF, 0x34]);
                m.put(LOOP + 4, &screen);
                m.put(AFTER_SCREEN, &copy);
                m.put(AFTER_SCREEN + 11, &[0x3A, 0xFF, 0xFF, 0xFE, n]);
                m.put(AFTER_SCREEN + 16, &jr(0x28, AFTER_SCREEN + 16, AFTER_SCREEN + 21));
                m.put(AFTER_SCREEN + 18, &[0xC3, le(LOOP)[0], le(LOOP)[1]]);
                m.put(AFTER_SCREEN + 21, &game);
            }
            None => {
                m.put(0xFCB8, &screen);
                m.put(AFTER_SCREEN, &copy);
                m.put(AFTER_SCREEN + 11, &[0x3E, 0x47, 0x32, 0xFD, 0x5A, 0xF3]);
                m.put(AFTER_SCREEN + 17, &game);
            }
        }
        // A second game load where the odd 128K path goes.
        m.put(ODD, &[0xDD, 0x21, gl, gh, 0x11, cl.wrapping_add(1), ch, 0xC3, 0x00, 0xFE]);
        m.put(AFTER_GAME, &[0xAF, 0xD3, 0xFE, 0xED, 0x4F, 0xED, 0x56, 0xFD, 0x21, 0x3A, 0x5C, 0xC3, gl, gh]);
        // The screen filled, then the text printed through the ROM's channel.
        let mut show = vec![0x21, 0x00, 0x40, 0x11, 0x01, 0x40, 0x01, 0xFF, 0x17, 0x75, 0xED, 0xB0];
        show.extend([0x21, 0x00, 0x58, 0x01, 0xE0, 0x02]);
        let fill = SHOW_48 + show.len() as u16;
        show.extend([0x7D, 0xE6, 0x1C, 0x07, 0xEE, 0x38, 0x77, 0x23, 0x0B, 0x78, 0xB1]);
        show.extend(jr(0x20, SHOW_48 + show.len() as u16, fill));
        m.put(SHOW_48, &show);
        let print =
            [0xAF, 0xCD, 0x01, 0x16, 0x21, le(TEXT)[0], le(TEXT)[1], 0xC3, le(PRINT)[0], le(PRINT)[1]];
        m.put(SHOW_48 + show.len() as u16, &print);
        m.put(SHOW_128, &print);
        m.put(PRINT, &[0x7E, 0xFE, 0x0D, 0x28, 0x06, 0xE5, 0xD7, 0xE1, 0x23, 0x18, 0xF5, 0xC9]);
        m.put(TEXT, b"BITURBO II\r");
        m.pieces(BITURBO_II_AT, &BITURBO_II_PIECES);
        m.put(BITURBO_II_AT + 9, &[0xFF]);
        m.put(BITURBO_II_AT + 0x38, &[0x02]);
        m.put(TAIL_SCREEN, &le(AFTER_SCREEN));
        m.put(TAIL_OTHER, &le(AFTER_GAME));
        m.put(BITURBO_II_AT + 0x100, &[0x78, 0x00]);
        m.pieces(BITURBO_II_AT, &[t.border]);
        let mut h = header(0xFC71, &m.bytes, 1025);
        let texts = h.len();
        h[0x130..0x13A].copy_from_slice(b"BITURBO II");
        h[0x160..0x168].copy_from_slice(b"BITURBO ");
        h[texts - 1] = h[..texts - 1].iter().fold(0, |x, &b| x ^ b);
        h
    }

    const GAME: Call = Call { load: 0x61A8, len: 0x3629 };
    const SCREEN: Call = Call { load: 0x8000, len: 0x1B00 };

    #[test]
    fn the_counter_form_of_type_3_loads_three_screens_and_the_game() {
        let t = Type3 { border: BITURBO_II_BORDER, screens: Some(3), game: GAME, odd_128k: false };
        let got = calls(&type3(&t)).unwrap();
        assert_eq!(got.routine, Routine::BiturboII);
        assert_eq!(got.calls, [SCREEN, SCREEN, SCREEN, GAME]);
        assert_eq!(got.routine.scheme(), &BITURBO[1]);
        let t = Type3 { screens: Some(2), ..t };
        assert_eq!(calls(&type3(&t)).unwrap().calls, [SCREEN, SCREEN, GAME]);
    }

    #[test]
    fn the_plain_form_of_type_3_loads_one_screen_and_the_game() {
        let t = Type3 {
            border: BITURBO_II_BORDER,
            screens: None,
            game: Call { load: 0x61A8, len: 0x987D },
            odd_128k: false,
        };
        assert_eq!(calls(&type3(&t)).unwrap().calls, [SCREEN, t.game]);
    }

    #[test]
    fn the_routine_that_prints_biturbo_iii_is_the_third_scheme() {
        let t = Type3 { border: BITURBO_III_BORDER, screens: Some(3), game: GAME, odd_128k: false };
        let got = calls(&type3(&t)).unwrap();
        assert_eq!((got.routine, got.calls.len()), (Routine::BiturboIII, 4));
        assert_eq!(got.routine.scheme(), &BITURBO[2]);
    }

    #[test]
    fn both_ways_of_the_128k_test_must_load_the_same_blocks() {
        let t = Type3 { border: BITURBO_II_BORDER, screens: None, game: GAME, odd_128k: true };
        assert_eq!(calls(&type3(&t)), None);
    }

    #[test]
    fn a_header_whose_code_reaches_no_routine_is_no_part() {
        // The line and its hidden 91, code that copies itself high and returns to BASIC.
        let h = header_at(
            91,
            23636,
            b"H.C. NBY",
            0xF000,
            &[0x21, 0x00, 0x40, 0x11, 0x00, 0x50, 0x01, 0, 1, 0xED, 0xB0, 0xC3, 0x00, 0x13],
            648,
        );
        assert_eq!(calls(&h), None);
        // Another PEEK, or a byte of the routine's loops changed.
        let good = two_slots(slot(0x4000, 0x1B00, true), slot(0x61A8, 0x9A74, true), 0x61A8, &EXIT);
        assert!(calls(&good).is_some());
        let mut m = Mem::new(0xFF30, 0xC2);
        m.put(0xFF30, &slot(0x4000, 0x1B00, true));
        m.put(0xFF3A, &slot(0x61A8, 0x9A74, true));
        m.put(0xFF44, &[0xFB, 0x31, 0x00, 0x00, 0xC3, 0xA8, 0x61]);
        routine(&mut m, 0xFF, &EXIT);
        assert_eq!(calls(&header_at(91, 23637, b"G.B. MAX", 0xFF30, &m.bytes[..0xBC], 300)), None);
        m.put(BITURBO_AT + 0x82, &[0x0E]);
        assert_eq!(calls(&header(0xFF30, &m.bytes[..0xBC], 300)), None);
        // An instruction the reader does not know.
        m.put(BITURBO_AT + 0x82, &[0x0D]);
        m.put(0xFF44, &[0xED, 0x44, 0x00, 0x00, 0xC3, 0xA8, 0x61]);
        assert_eq!(calls(&header(0xFF30, &m.bytes[..0xBC], 300)), None);
    }
}
