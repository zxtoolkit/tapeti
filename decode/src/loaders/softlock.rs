// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Softlock's walk: the code its first block writes at `5B00`, as data the reader follows a step
//! at a time without running it ([`Walk`]).
//!
//! The loader's copy of `LD-BYTES` ([`crate::loaders::SOFTLOCK`]) loads the first block from
//! `4000h` over `5B00h` and returns into the walk. Each step calls the copy past its lock (`CALL
//! FF70h`, `DE` at 0) for four bytes, a count and an address, runs the tail at `5B1C`, and jumps
//! into the copy for `count + 1` bytes, the first `count` stored from the address; the copy
//! returns to `5B00` again. It shifts bits in with `RR L`, so it stores each byte's mirror. A load
//! may land on the walk: at `5B1C` it writes a tail ([`Tail`]), at `5B00` the head and the first
//! tail back, or the title's code, which the copy returns into ([`Walk::over`]).

use super::{recognise, Loader, Signature, SOFTLOCK};
use crate::entry::{Finding, Reading};
use crate::framing::{next_lock, read_asked, read_from, Read};
use crate::proof;
use crate::pulses::Pulse;
use std::sync::atomic::AtomicBool;
use tapeti_core::types::{Block, Body};

/// The first block's length on tape, flag and check byte included: the copy is called for `1C00h`
/// bytes from `4000h`, by code its BASIC loader decrypts, so the length is the routine's.
pub const FIRST_BLOCK_LEN: usize = 0x1C02;
/// Where the first block's bytes are stored from.
const LOADS_AT: u16 = 0x4000;
/// Where the walk lies, and where the copy returns to.
pub const WALK_AT: u16 = 0x5B00;
/// How much of memory from [`WALK_AT`] the walk keeps: the head and the longest tail, with room.
const IMAGE: usize = 0x40;

/// The head, `5B00` to `5B1B`, which no sub-block writes over while the walk runs.
///
/// `DEC SP; DEC SP`, then four times `CALL FF70h; LD A,L` and `LD IXL,A` or `LD IXH,A`, with `PUSH
/// IX` behind the first two, which puts the count on the stack and leaves the address in `IX`.
pub const HEAD: [u8; 0x1C] = [
    0x3B, 0x3B, 0xCD, 0x70, 0xFF, 0x7D, 0xDD, 0x6F, 0xCD, 0x70, 0xFF, 0x7D, 0xDD, 0x67, 0xDD, 0xE5, 0xCD,
    0x70, 0xFF, 0x7D, 0xDD, 0x6F, 0xCD, 0x70, 0xFF, 0x7D, 0xDD, 0x67,
];

/// Where the tail lies, behind the head.
const TAIL_AT: usize = HEAD.len();

/// The name a part's group is written with, the group's number across the tape behind it.
pub const GROUP: &str = "Softlock group ";

/// The end every tail shares but the stack's: `POP DE`, the count, and `JP FF70h`.
const JUMP: [u8; 4] = [0xD1, 0xC3, 0x70, 0xFF];

/// The code the walk runs at `5B1C` between a step's four bytes and its sub-block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tail {
    /// The first block's: `LD A,IXL; OR IXH; RET Z`, the address as read, and the end test.
    E,
    /// `INC IXH; OR IXH; RET Z`: the address `100h` on.
    Plus,
    /// `DEC IXH; OR IXH; RET Z`: the address `100h` back.
    Minus,
    /// `LD IY,nn; NOP`: the address as read, and `nn` for the title, which the walk never reads.
    Y(u16),
    /// `POP DE; POP IY; LD SP,nn; PUSH IY; JP FF70h`: the address as read, and the stack, with the
    /// return to `5B00` on it, moved to `nn`.
    S(u16),
}

/// What a step does, from its four bytes and the tail at `5B1C`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// `count + 1` bytes behind the four, the first `count` stored from `address`.
    Load { count: u16, address: u16, tail: Tail },
    /// The first block's tail with an address of 0: `RET Z` returns into the count, which `PUSH IX`
    /// left on the stack over the return to `5B00`, and the walk is over.
    Returns { into: u16 },
}

/// The memory at `5B00` to `5B3F` as the stream's loads have left it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Walk {
    image: [u8; IMAGE],
}

impl Walk {
    /// The walk the first block writes, from its bytes as they play, the flag first: where the bytes
    /// behind the flag, stored from `4000h` each as its mirror, open with [`HEAD`] at `5B00`. `None`
    /// where they do not, or the block is too short to reach.
    pub fn new(block: &[u8]) -> Option<Walk> {
        let from = 1 + usize::from(WALK_AT - LOADS_AT);
        let mut image = [0u8; IMAGE];
        for (i, &b) in block.get(from..from + IMAGE)?.iter().enumerate() {
            image[i] = b.reverse_bits();
        }
        let walk = Walk { image };
        (!walk.over()).then_some(walk)
    }

    /// The tail at `5B1C`, or `None` where its bytes are none of the five ([`Tail`]).
    pub fn tail(&self) -> Option<Tail> {
        let t = &self.image[TAIL_AT..];
        let word = |at: usize| u16::from_le_bytes([t[at], t[at + 1]]);
        let ends = |first: [u8; 2]| t[..2] == first && t[2..5] == [0xDD, 0xB4, 0xC8] && t[5..9] == JUMP;
        if ends([0xDD, 0x7D]) {
            Some(Tail::E)
        } else if ends([0xDD, 0x24]) {
            Some(Tail::Plus)
        } else if ends([0xDD, 0x25]) {
            Some(Tail::Minus)
        } else if t[..2] == [0xFD, 0x21] && t[4] == 0x00 && t[5..9] == JUMP {
            Some(Tail::Y(word(2)))
        } else if t[..3] == [0xD1, 0xFD, 0xE1] && t[3] == 0x31 && t[6..11] == [0xFD, 0xE5, 0xC3, 0x70, 0xFF] {
            Some(Tail::S(word(4)))
        } else {
            None
        }
    }

    /// What the step behind `descriptor`, its four bytes as they play, does under the tail at
    /// `5B1C`: `None` where that tail is none the walk knows.
    ///
    /// `RET Z` tests `A` with `IXH` OR-ed in, and `A` is the address's high byte as the head left
    /// it: under the first block's tail `LD A,IXL` first makes it the whole address, so an address
    /// of 0 returns; under `INC IXH` and `DEC IXH` it is the high byte before the step OR-ed with
    /// the one after, which is never 0, so those two never return.
    pub fn step(&self, descriptor: [u8; 4]) -> Option<Step> {
        let [c0, c1, a0, a1] = descriptor.map(u8::reverse_bits);
        let count = u16::from_le_bytes([c0, c1]);
        let read = u16::from_le_bytes([a0, a1]);
        let tail = self.tail()?;
        let address = match tail {
            Tail::E if read == 0 => return Some(Step::Returns { into: count }),
            Tail::Plus => read.wrapping_add(0x100),
            Tail::Minus => read.wrapping_sub(0x100),
            _ => read,
        };
        Some(Step::Load { count, address, tail })
    }

    /// A load of `bytes`, as they play, from `address`: each stored as its mirror, the address
    /// wrapping past `FFFFh`, and the walk's memory kept where they land on it.
    pub fn store(&mut self, address: u16, bytes: &[u8]) {
        for (i, &b) in bytes.iter().enumerate() {
            let at = usize::from(address.wrapping_add(i as u16).wrapping_sub(WALK_AT));
            if let Some(m) = self.image.get_mut(at) {
                *m = b.reverse_bits();
            }
        }
    }

    /// Whether a load has written other code than [`HEAD`] at `5B00`: the title's, which the copy
    /// returns into, so the walk is over.
    pub fn over(&self) -> bool {
        self.image[..TAIL_AT] != HEAD
    }
}

/// What the loader's code asks of the next pilot ([`asks`]): the first block, whose stream opens
/// the tape's group `group`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ask {
    pub group: usize,
}

/// What the loader's code asks of the next pilot, by the blocks read since its BASIC loader, the
/// last standard block among `blocks` carrying the signature (or since the start where
/// `from_start`, for a recording that begins past that block): the first block,
/// [`FIRST_BLOCK_LEN`] bytes, while no part has begun since; behind a part, nothing, since the copy
/// returns into the title's code and what that loads is its own.
pub(crate) fn asks(blocks: &[Block], from_start: bool) -> Option<Ask> {
    let named = |b: &Block| proof::standard(b).is_some_and(|d| recognise(d) == Some(Signature::Softlock));
    let start = match blocks.iter().rposition(named) {
        Some(i) => i + 1,
        None if from_start => 0,
        None => return None,
    };
    if blocks[start..].iter().any(opens_group) {
        return None;
    }
    Some(Ask { group: blocks.iter().filter(|b| opens_group(b)).count() + 1 })
}

/// Whether `b` opens a part's group ([`GROUP`]).
fn opens_group(b: &Block) -> bool {
    matches!(&b.body, Body::GroupStart { name } if name.starts_with(GROUP))
}

/// The reading of the stream the loader's code asks for (`ask`) at the next pilot from `from`,
/// and whether it read whole: the first block at its length, every step's four bytes and
/// sub-block at theirs, and the walk ended by the title's load or a `RET Z` taken.
pub(crate) fn part(pulses: &[Pulse], from: usize, ask: &Ask, cancel: &AtomicBool) -> Option<(Reading, bool)> {
    let scheme = &SOFTLOCK[0];
    // Both schemes lock alike on what a saver writes and read the stream alike, so the first's lock serves.
    let lock = next_lock(pulses, from, scheme, cancel)?;
    // The first block is read at the copy's length. Behind it and behind each piece the code asks
    // for, the stream goes on with no gap (the next four bytes, a sub-block, or the bits behind the
    // title's load), so each piece's last bit is read as any other ([`read_asked`]'s `runs_on`).
    let mut first =
        Bytes::of(read_asked(pulses, lock.bits, FIRST_BLOCK_LEN, true, lock.pilot_half, scheme), lock.bits);
    // Where its bytes at `5B00` are not the walk's head the copy loads no stream there: nothing is read.
    let mut walk = Walk::new(&first.data)?;
    first.checked = Some(!first.short && proof::xor_ok(&first.data));
    let (mut at, mut cut) = (first.end, first.short);
    let mut pieces = vec![first];
    let mut complete = false;
    // Then, with no lock and no sync between, each step's four bytes and its `count + 1` bytes. Bytes
    // short of their length end the reading where it stands (`Reading::cut`).
    while !cut {
        // Other code than the head at 5B00 is the title's: the copy returns into it.
        if walk.over() {
            complete = true;
            break;
        }
        let d = Bytes::of(read_asked(pulses, at, 4, true, lock.pilot_half, scheme), at);
        at = d.end;
        cut = d.short;
        let descriptor = d.data.first_chunk::<4>().copied().filter(|_| !d.short);
        if !d.data.is_empty() {
            pieces.push(d);
        }
        let Some(descriptor) = descriptor else { break };
        match walk.step(descriptor) {
            // A tail the walk does not know ends the reading where it stands.
            None => {
                cut = true;
                break;
            }
            // `RET Z` would be taken.
            Some(Step::Returns { .. }) => {
                complete = true;
                break;
            }
            Some(Step::Load { count, address, .. }) => {
                let n = usize::from(count) + 1;
                let mut sub = Bytes::of(read_asked(pulses, at, n, true, lock.pilot_half, scheme), at);
                at = sub.end;
                cut = sub.short;
                sub.checked =
                    Some(!sub.short && descriptor.iter().chain(&sub.data).fold(0, |x, &b| x ^ b) == 0);
                // The first `count` bytes are stored on the walk's memory where they land.
                if !sub.short {
                    walk.store(address, &sub.data[..usize::from(count)]);
                }
                pieces.push(sub);
            }
        }
    }
    // The bits behind that, to where the bit loop stops or the next pilot begins, are the stream's last
    // block.
    if complete {
        let rest = Bytes::of(read_from(pulses, at, None, lock.pilot_half, scheme), at);
        if !rest.data.is_empty() {
            at = rest.end;
            pieces.push(rest);
        }
    }
    let t = |x: f64| x as u16;
    // Written as the files in circulation are: a group, the first block a Turbo Speed block at the
    // saver's timings, each descriptor and sub-block Pure Data, the last block Pure Data with the
    // pause, the bytes as they play. The group starts where the pilot does, whose pulses the first block
    // counts from `tone`: at `lock`, behind a break, the pulses in front would be the pause's as well.
    let mut blocks = vec![(Body::GroupStart { name: format!("{GROUP}{}", ask.group) }, lock.tone..lock.tone)];
    let mut findings = Vec::new();
    for (k, b) in pieces.into_iter().enumerate() {
        let block = blocks.len();
        // `ReadBy` says what the saver's fold says, the copy acting on none: the first block's over its own
        // bytes, a sub-block's with its descriptor, none on a descriptor or the last block.
        findings.push(Finding::ReadBy { block, loader: Loader::Softlock, checked: b.checked });
        if b.checked == Some(false) {
            findings.push(Finding::BadChecksum { block });
        }
        if b.asymmetric > 0 {
            findings.push(Finding::Asymmetric { block, bits: b.asymmetric });
        }
        if !b.near.is_empty() {
            findings.push(Finding::NearThreshold { block, bits: b.near });
        }
        if b.drag {
            findings.push(Finding::Drag { block });
        }
        if k == 0 {
            let body = Loader::Softlock.block_at(scheme, b.data, lock.pilot_pulses, b.used_bits);
            blocks.push((body, lock.tone..b.end));
        } else {
            let body = Body::PureData {
                zero: t(scheme.zero),
                one: t(scheme.one),
                used_bits: b.used_bits,
                pause: 0,
                data: b.data,
            };
            blocks.push((body, b.start..b.end));
        }
    }
    blocks.push((Body::GroupEnd, at..at));
    let reading = Reading {
        scheme: *scheme,
        blocks,
        findings,
        lock: lock.lock,
        bits_from: lock.lock,
        end: at,
        bits_end: at,
        pilot_half: lock.pilot_half,
        cut,
        asks: None,
        stage: None,
    };
    Some((reading, complete))
}

/// A block of bytes as read ([`part`]), the bits past its last whole byte kept as a byte filled
/// out with 0s, and what the saver's fold says of it.
struct Bytes {
    start: usize,
    end: usize,
    data: Vec<u8>,
    used_bits: u8,
    short: bool,
    asymmetric: usize,
    /// Its bits read near the threshold ([`Finding::NearThreshold`]).
    near: Vec<u32>,
    drag: bool,
    /// Whether the fold holds, on a block that has one.
    checked: Option<bool>,
}

impl Bytes {
    /// `read`, from pulse `start`.
    fn of(read: Read, start: usize) -> Bytes {
        let mut data = read.bytes;
        let (mut used_bits, mut end) = (8, read.end);
        if let Some((last, bits, after)) = read.remainder {
            data.push(last);
            used_bits = bits;
            end = after;
        }
        Bytes {
            start,
            end,
            data,
            used_bits,
            short: read.short,
            asymmetric: read.asymmetric.len(),
            near: read.near,
            drag: read.drag,
            checked: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first block's tail.
    const TAIL_E: [u8; 9] = [0xDD, 0x7D, 0xDD, 0xB4, 0xC8, 0xD1, 0xC3, 0x70, 0xFF];

    /// Bytes as they play, from the bytes the copy stores.
    fn played(stored: &[u8]) -> Vec<u8> {
        stored.iter().map(|b| b.reverse_bits()).collect()
    }

    /// A first block as it plays: the flag, `1C00h` bytes stored from `4000h` with `walk` at
    /// `5B00`, and the check byte.
    fn first_block(walk: &[u8]) -> Vec<u8> {
        let mut stored: Vec<u8> = (0..0x1C00u32).map(|i| (i * 7 + 3) as u8).collect();
        stored[0x1B00..0x1B00 + walk.len()].copy_from_slice(walk);
        let mut block = vec![0xFF];
        block.extend(played(&stored));
        block.push(block.iter().fold(0, |x, &b| x ^ b));
        block
    }

    /// The four bytes of a step as they play.
    fn descriptor(count: u16, address: u16) -> [u8; 4] {
        let [c0, c1] = count.to_le_bytes();
        let [a0, a1] = address.to_le_bytes();
        [c0, c1, a0, a1].map(u8::reverse_bits)
    }

    fn walk() -> Walk {
        Walk::new(&first_block(&[&HEAD[..], &TAIL_E[..], &[0x00]].concat())).unwrap()
    }

    #[test]
    fn the_first_block_writes_the_head_and_its_tail() {
        assert_eq!(first_block(&HEAD).len(), FIRST_BLOCK_LEN);
        let w = walk();
        assert!(!w.over());
        assert_eq!(w.tail(), Some(Tail::E));
        assert_eq!(
            w.step(descriptor(0x1E00, 0xDC00)),
            Some(Step::Load { count: 0x1E00, address: 0xDC00, tail: Tail::E })
        );
        // A block whose bytes at 5B00 are not the head, or one too short to reach it, carries none.
        let mut other = [&HEAD[..], &TAIL_E[..]].concat();
        other[2] = 0xC3;
        assert_eq!(Walk::new(&first_block(&other)), None);
        assert_eq!(Walk::new(&first_block(&[&HEAD[..], &TAIL_E[..]].concat())[..0x1B20]), None);
    }

    #[test]
    fn each_tail_is_read_from_the_load_that_writes_it() {
        let mut w = walk();
        // INC IXH: the address 100h on, from a load of two bytes at 5B1C.
        w.store(0x5B1C, &played(&[0xDD, 0x24]));
        assert_eq!(w.tail(), Some(Tail::Plus));
        assert_eq!(
            w.step(descriptor(0x4000, 0x9B00)),
            Some(Step::Load { count: 0x4000, address: 0x9C00, tail: Tail::Plus })
        );
        assert_eq!(
            w.step(descriptor(5, 0xFF1C)),
            Some(Step::Load { count: 5, address: 0x001C, tail: Tail::Plus })
        );
        // DEC IXH: 100h back.
        w.store(0x5B1C, &played(&[0xDD, 0x25]));
        assert_eq!(w.tail(), Some(Tail::Minus));
        assert_eq!(
            w.step(descriptor(0x5C, 0x5C00)),
            Some(Step::Load { count: 0x5C, address: 0x5B00, tail: Tail::Minus })
        );
        // LD IY,nn; NOP, from five bytes: the operand any value, the address as read.
        w.store(0x5B1C, &played(&[0xFD, 0x21, 0xD4, 0x23, 0x00]));
        assert_eq!(w.tail(), Some(Tail::Y(0x23D4)));
        assert_eq!(
            w.step(descriptor(0x100, 0x5B00)),
            Some(Step::Load { count: 0x100, address: 0x5B00, tail: Tail::Y(0x23D4) })
        );
        // The stack moved, from eleven bytes.
        w.store(0x5B1C, &played(&[0xD1, 0xFD, 0xE1, 0x31, 0xC0, 0xFF, 0xFD, 0xE5, 0xC3, 0x70, 0xFF]));
        assert_eq!(w.tail(), Some(Tail::S(0xFFC0)));
        assert_eq!(
            w.step(descriptor(0x100, 0x5B00)),
            Some(Step::Load { count: 0x100, address: 0x5B00, tail: Tail::S(0xFFC0) })
        );
        assert!(!w.over());
    }

    #[test]
    fn a_load_at_5b00_writes_the_walk_back_or_is_the_titles() {
        let mut w = walk();
        w.store(0x5B1C, &played(&[0xFD, 0x21, 0xD4, 0x23, 0x00]));
        // 100h bytes at 5B00 carrying the head and the first block's tail: the walk goes on.
        let mut reload = [&HEAD[..], &TAIL_E[..]].concat();
        reload.resize(0x100, 0xC9);
        w.store(0x5B00, &played(&reload));
        assert!(!w.over());
        assert_eq!(w.tail(), Some(Tail::E));
        // Other code at 5B00: the title's, and the walk is over.
        w.store(0x5B00, &played(&[0xAF, 0xD3, 0xFE, 0x21, 0x00, 0xAC]));
        assert!(w.over());
    }

    #[test]
    fn a_load_lands_on_the_walk_only_where_it_reaches_it() {
        let mut w = walk();
        // Ending at 5AFF, or wrapping from FFFFh to 0000h, it leaves the walk as it was.
        w.store(0x5A00, &played(&[0x00; 0x100]));
        w.store(0xFFC2, &played(&[0x00; 0x46]));
        assert_eq!(w, walk());
        // Running over 5B1C from below, it writes the tail.
        w.store(0x5B00 - 4, &played(&[&[0u8; 4][..], &HEAD[..], &[0xDD, 0x24]].concat()));
        assert_eq!(w.tail(), Some(Tail::Plus));
        assert!(!w.over());
    }

    #[test]
    fn an_address_of_0_returns_under_the_first_blocks_tail_alone() {
        let mut w = walk();
        assert_eq!(w.step(descriptor(0x1234, 0)), Some(Step::Returns { into: 0x1234 }));
        // INC IXH and DEC IXH test the high byte before and after the step: never both 0.
        w.store(0x5B1C, &played(&[0xDD, 0x24]));
        assert_eq!(w.step(descriptor(1, 0)), Some(Step::Load { count: 1, address: 0x100, tail: Tail::Plus }));
        w.store(0x5B1C, &played(&[0xDD, 0x25]));
        assert_eq!(
            w.step(descriptor(1, 0x0100)),
            Some(Step::Load { count: 1, address: 0, tail: Tail::Minus })
        );
    }

    #[test]
    fn a_tail_the_walk_does_not_know_stops_it() {
        let mut w = walk();
        w.store(0x5B1C, &played(&[0xDD, 0x23]));
        assert_eq!(w.tail(), None);
        assert_eq!(w.step(descriptor(1, 0x8000)), None);
        // Y's and S's shapes with another byte where theirs are fixed are none either.
        w.store(0x5B1C, &played(&[0xFD, 0x21, 0xD4, 0x23, 0x01, 0xD1, 0xC3, 0x70, 0xFF]));
        assert_eq!(w.tail(), None);
        w.store(0x5B1C, &played(&[0xD1, 0xFD, 0xE1, 0x31, 0xC0, 0xFF, 0xFD, 0xE5, 0xC3, 0x70, 0xFE]));
        assert_eq!(w.tail(), None);
    }
}
