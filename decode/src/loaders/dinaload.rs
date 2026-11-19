// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Dinaload's and Poliload's loader blocks, Dinamic's: the length their code asks of every
//! sub-block, read off the block as its code leaves it.
//!
//! Both loaders load a game as a stream of short sub-blocks, each by one copy of the ROM's `LD-BYTES`
//! ([`crate::loaders::DINALOAD`]), into a buffer a getter hands out a byte at a time, `buffer[i] XOR
//! i`. The bytes behind it carry a sequence number the loader checks. Nothing in a sub-block says
//! how long it is: the loader's `LD DE,count` does ([`stream`], [`Stream::len`]).
//!
//! Poliload's loader block is plain code. Dinaload's decrypts itself before it runs, in 16 to 32
//! layers of two kinds, each decrypting everything behind it ([`plain`]).

use super::{Signature, DINALOAD};
use crate::entry::bytes_from;
use crate::fallback::TONE_RUN;
use crate::framing::{next_block, RawBlock, BYTE_PULSES};
use crate::proof;
use crate::pulses::Pulse;
use std::sync::atomic::AtomicBool;
use tapeti_core::types::{Block, Body};

/// The bytes on tape round the count the loader's `LD DE,count` asks for: the flag and the ROM's
/// parity byte.
const FRAME: usize = 2;

/// A layer of the first kind, the block's offsets counted from the layer's start, the two bytes at
/// [`R_LAYER_NEXT`] (`LD HL,next`'s operand, the address of the layer behind it) left out: `XOR A`,
/// the text `DINALOAD 0.0 POR PABLO ARIZA` and `COPyRIGHT CREePSOFfT` run as instructions round
/// `LD R,A` and `EXX`, then `LD HL,next` and a loop that XORs every byte from `next` to the top
/// of memory with `R` as `LD A,R` reads it.
///
/// `R` is 0 behind `LD R,A` and counts the opcode fetches since: 25 at the loop's first `LD A,R`
/// (the 23 instructions between, and the read's own two) and 15 more each turn, its top bit
/// left at 0 ([`r_key`]).
const R_LAYER: [u8; 0x48] = [
    0xAF, b'D', b'I', b'N', b'A', b'L', b'O', b'A', b'D', b' ', b'0', b'.', b'0', b' ', b'P', b'O', b'R',
    b' ', b'P', b'A', b'B', b'L', b'O', b' ', b'A', b'R', b'I', b'Z', b'A', 0xED, 0x4F, 0xD9, b'C', b'O',
    b'P', b'y', b'R', b'I', b'G', b'H', b'T', 0xEB, b'C', b'R', b'E', b'e', b'P', b'S', b'O', b'F', b'f',
    b'T', 0xD9, 0x21, 0x00, 0x00, 0xED, 0x5F, 0xAE, 0x41, 0x77, 0x78, 0x23, 0x03, 0x7C, 0x41, 0xB5, 0x7C,
    0x7A, 0x47, 0x20, 0xF0,
];

/// Where `LD HL,next`'s operand lies in an [`R_LAYER`].
const R_LAYER_NEXT: usize = 0x36;

/// The key a layer of the first kind XORs the `k`-th byte behind it with.
fn r_key(k: usize) -> u8 {
    (0x19 + 15 * k as u32) as u8 & 0x7F
}

/// A layer of the second kind, but for `LD HL`'s operand (bytes 1 and 2): `LD HL,top; LD A,(HL);
/// DEC HL; XOR (HL); LD (HL),A; JR` back to its second instruction.
///
/// From `top` down, the loop XORs each byte with the one above it once that one is decrypted,
/// until it decrypts its own `JR`'s displacement, which then jumps to the layer behind. `top` is the
/// block's last byte before the parity byte, so the layer is read from there.
const CHAIN_LAYER: [u8; 9] = [0x21, 0x00, 0x00, 0x7E, 0x2B, 0xAE, 0x77, 0x18, 0xFB];

/// The kind of layer that opens at `at` in `d`, if one does.
fn layer_at(d: &[u8], at: usize) -> Option<Layer> {
    let r = d.get(at..at + R_LAYER.len()).is_some_and(|l| {
        l.iter()
            .zip(R_LAYER)
            .enumerate()
            .all(|(i, (&b, r))| b == r || (R_LAYER_NEXT..R_LAYER_NEXT + 2).contains(&i))
    });
    let chain = d
        .get(at..at + CHAIN_LAYER.len())
        .is_some_and(|l| l[0] == CHAIN_LAYER[0] && l[3..] == CHAIN_LAYER[3..]);
    if r {
        Some(Layer::R)
    } else if chain {
        Some(Layer::Chain)
    } else {
        None
    }
}

/// The two kinds of layer ([`R_LAYER`], [`CHAIN_LAYER`]).
#[derive(Clone, Copy)]
enum Layer {
    R,
    Chain,
}

/// Where a loader block's first layer opens, behind its flag and `DI`.
const FIRST_LAYER: usize = 2;

/// The bytes of `data`, a standard block (flag and parity byte included), as its code leaves them
/// before it runs.
///
/// Every layer the block opens with is peeled: `DI`, then layers of either kind in any order. A
/// block that opens otherwise comes back as it is.
pub fn plain(data: &[u8]) -> Vec<u8> {
    let mut d = data.to_vec();
    if d.get(1) != Some(&0xF3) {
        return d;
    }
    // The parity byte is no byte of the code.
    let end = d.len() - 1;
    let mut at = FIRST_LAYER;
    while let Some(layer) = layer_at(&d, at) {
        match layer {
            Layer::R => {
                let next = at + R_LAYER.len();
                for (k, b) in d[next.min(end)..end].iter_mut().enumerate() {
                    *b ^= r_key(k);
                }
                at = next;
            }
            Layer::Chain => {
                // The displacement is decrypted with the rest, so it must lie under the top.
                let jump_at = at + CHAIN_LAYER.len() - 1;
                if jump_at + 1 >= end {
                    break;
                }
                for k in (jump_at..end - 1).rev() {
                    d[k] ^= d[k + 1];
                }
                match (jump_at + 1).checked_add_signed(isize::from(d[jump_at] as i8)) {
                    Some(next) if next > at => at = next,
                    _ => break,
                }
            }
        }
    }
    d
}

/// What a loader block's code asks of its sub-blocks ([`stream`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stream {
    /// Which loader's getter the block carries: [`Signature::Dinaload`] or [`Signature::Poliload`].
    pub signature: Signature,
    /// A sub-block's length on tape, flag and parity byte included.
    pub len: usize,
}

/// The stream a standard block of `data` (flag and parity byte included) loads, once peeled
/// ([`plain`]).
///
/// Its getter, `LD C,A; INC A; AND mask; LD (nn),A; LD HL,buffer; LD B,0; ADD HL,BC; LD A,(HL);
/// XOR C`, the mask `7Fh` Dinaload's and `1Fh` Poliload's, and the copy of `LD-BYTES` that fills
/// its buffer, `LD IX,buffer; LD DE,count; LD A,FFh; SCF; INC D; EX AF,AF'; DEC D`, anywhere in
/// the block. `None` where the block carries neither, or no copy fills the getter's buffer.
pub fn stream(data: &[u8]) -> Option<Stream> {
    let peeled;
    let code = if data.get(1) == Some(&0xF3) && layer_at(data, FIRST_LAYER).is_some() {
        peeled = plain(data);
        &peeled[..]
    } else {
        data
    };
    code.windows(15).find_map(|g| {
        let getter = g[..3] == [0x4F, 0x3C, 0xE6]
            && g[4] == 0x32
            && g[7] == 0x21
            && g[10..] == [0x06, 0x00, 0x09, 0x7E, 0xA9];
        let signature = match g[3] {
            0x7F => Signature::Dinaload,
            0x1F => Signature::Poliload,
            _ => return None,
        };
        if !getter {
            return None;
        }
        let (lo, hi) = (g[8], g[9]);
        let count = code.windows(13).find_map(|h| {
            let head = h[..4] == [0xDD, 0x21, lo, hi]
                && h[4] == 0x11
                && h[7..] == [0x3E, 0xFF, 0x37, 0x14, 0x08, 0x15];
            head.then(|| usize::from(u16::from_le_bytes([h[5], h[6]])))
        })?;
        Some(Stream { signature, len: count + FRAME })
    })
}

/// The stream the loader in force loads: what the last standard block among `blocks` that
/// carries one asks ([`stream`]); `None` where a ROM header stands behind it, or where none does.
pub(crate) fn in_force(blocks: &[Block]) -> Option<Stream> {
    blocks
        .iter()
        .rev()
        .filter_map(proof::standard)
        .find_map(|data| match stream(data) {
            Some(s) => Some(Some(s)),
            None => proof::asks(data).map(|_| None),
        })
        .flatten()
}

/// The length the loader asks of the next sub-block, flag and parity byte included
/// (`in_force`).
pub fn asks(blocks: &[Block]) -> Option<usize> {
    in_force(blocks).map(|s| s.len)
}

/// The next sub-block in `pulses` from `from` on, `len` bytes long on tape, and whether it is
/// whole; `None` where there is none or `cancel` is set.
pub(crate) fn next_sub_block(
    pulses: &[Pulse],
    from: usize,
    len: usize,
    cancel: &AtomicBool,
) -> Option<(RawBlock, bool)> {
    let mut start = from;
    // A whole reading whose parity fails, kept while the locks inside its pulses are tried.
    let mut failed: Option<RawBlock> = None;
    loop {
        // The routine's lock is a search, an unchecked pair and one leader pair, the ROM's sync loop and
        // the ROM's bits ([`DINALOAD`]), found by `next_block`.
        let Some(b) = next_block(pulses, start, Some(len), &DINALOAD, cancel) else {
            return failed.map(|f| (f, true));
        };
        if let Some(f) = failed.take_if(|f| b.tone >= f.end) {
            return Some((f, true));
        }
        // In bytes nobody read a 1 bit is a leader pair to it and the next 0 a sync, so a lock counts only
        // by what it reads behind it, as the routine takes it: the flag `FFh`, which its head compares
        // (`LD A,FFh`), and the bytes to the length.
        let flag = b.data.first() == Some(&0xFF);
        // The length its `LD DE,count` asks, which noise does not supply and the pause behind a
        // sub-block cuts short.
        if flag && b.data.len() == len && !b.short && b.used_bits == 8 {
            // Four pulses of noise at a pilot's length and a pair at a sync's in front of a sub-block's
            // pilot are a whole lock too, and its pilot's pairs read as 1s supply the flag: where the
            // parity fails, a lock inside the reading's pulses whose parity holds is the sub-block's.
            if proof::of(&b.data) != proof::Proof::None {
                return Some((b, true));
            }
            start = bytes_from(&b).max(start + 1);
            failed.get_or_insert(b);
            continue;
        }
        // A sub-block cut by the recording's end is the tape's last, as far as it goes.
        if flag && failed.is_none() && b.end + BYTE_PULSES > pulses.len() {
            return Some((b, false));
        }
        // No `FFh` first byte: the lock fails as the routine fails, at the flag, and the search goes on
        // behind its sync, where a short pilot of 11 to 15 half-waves and its sync fit inside the flag's
        // sixteen pulses; behind bits that stop short of the length before the recording's end, from there.
        let behind = if flag { b.end } else { bytes_from(&b) };
        // A genuine sub-block read whole lies in neither run of pairs, since its own pairs would have been
        // read to the length.
        start = behind.max(start + 1);
    }
}

/// The stem of a group's name, `Dinaload group N` or `Poliload group N` by which loader the
/// stream block named, N counted across the tape over both.
pub const GROUPS: [&str; 2] = ["Dinaload group ", "Poliload group "];

/// The stem a group of `signature`'s sub-blocks is named with ([`GROUPS`]).
pub fn group_stem(signature: Signature) -> &'static str {
    if signature == Signature::Poliload {
        GROUPS[1]
    } else {
        GROUPS[0]
    }
}

/// Whether a sub-block behind `pilot_pulses` pulses of pilot opens a group, `blocks` being the
/// decode so far.
///
/// A group closes before the next such sub-block, or before a standard block or a ROM header. The
/// groups are only how the blocks are written: the reading does not depend on them.
pub(crate) fn opens_group(pilot_pulses: usize, blocks: &[Block]) -> bool {
    // The loader's code loads a group in one call, its sequence number reset between calls, and nothing
    // on tape says where one ends; but the saver writes a data block's pilot, the ROM's 3,223 half-waves
    // or a tone of its own, in front of each call's first sub-block and 11 to 23 in front of every other.
    let last = blocks.iter().rev().find(|b| proof::image(b).is_some());
    // So a group opens at a sub-block behind a tone longer than [`TONE_RUN`] half-waves, or at the first
    // sub-block behind a standard block, where the group's first was read as the standard block the ROM
    // reads behind such a tone.
    pilot_pulses > TONE_RUN || last.is_some_and(|b| proof::standard(b).is_some())
}

/// How many of the loader's groups `blocks` hold so far, which numbers the next.
pub(crate) fn groups(blocks: &[Block]) -> usize {
    blocks
        .iter()
        .filter(
            |b| matches!(&b.body, Body::GroupStart { name } if GROUPS.iter().any(|g| name.starts_with(g))),
        )
        .count()
}

/// Whether the last of the loader's groups among `blocks` is still open: its start has no end
/// behind it.
pub(crate) fn open_group(blocks: &[Block]) -> bool {
    blocks
        .iter()
        .rev()
        .find_map(|b| match &b.body {
            Body::GroupStart { name } => Some(GROUPS.iter().any(|g| name.starts_with(g))),
            Body::GroupEnd => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tapeti_core::types::Body;

    /// The routine's head and the getter, at `buffer` and `count`, with `mask`.
    fn stream_code(buffer: u16, count: u16, mask: u8) -> Vec<u8> {
        let [bl, bh] = buffer.to_le_bytes();
        let [cl, ch] = count.to_le_bytes();
        let mut code =
            vec![0x4F, 0x3C, 0xE6, mask, 0x32, 0xCF, 0xFC, 0x21, bl, bh, 0x06, 0x00, 0x09, 0x7E, 0xA9, 0xC9];
        code.extend([0x00; 0x20]);
        code.extend([0xDD, 0x21, bl, bh, 0x11, cl, ch, 0x3E, 0xFF, 0x37, 0x14, 0x08, 0x15, 0x3A, 0xEE, 0xFB]);
        code
    }

    /// A standard block: flag `0xFF`, `code`, the parity byte.
    fn block(code: &[u8]) -> Vec<u8> {
        let mut b = vec![0xFF];
        b.extend(code);
        b.push(b.iter().fold(0, |x, &v| x ^ v));
        b
    }

    /// `code` behind `DI` and layers of each kind, `kinds` in order, as a saver encrypts it: each
    /// layer encrypting what lies behind it, the last layer first.
    fn layered(code: &[u8], kinds: &[bool]) -> Vec<u8> {
        let mut layers: Vec<Vec<u8>> =
            kinds.iter().map(|&r| if r { R_LAYER.to_vec() } else { CHAIN_LAYER.to_vec() }).collect();
        let mut tail = code.to_vec();
        for (layer, &r) in layers.iter_mut().zip(kinds).rev() {
            if r {
                for (k, b) in tail.iter_mut().enumerate() {
                    *b ^= r_key(k);
                }
                let mut l = layer.clone();
                l.extend(tail);
                tail = l;
            } else {
                // Decrypted, byte i is cipher[i] XOR plain[i + 1] from the top down, the top as
                // it is. As the releases have it, the displacement decrypts to 1 over a byte
                // `FAh` it jumps past, which leaves it `FBh` on tape.
                let mut plain = layer.clone();
                plain[CHAIN_LAYER.len() - 1] = 0x01;
                plain.push(0xFA);
                plain.extend(tail);
                let mut cipher = plain.clone();
                for i in CHAIN_LAYER.len() - 1..plain.len() - 1 {
                    cipher[i] = plain[i] ^ plain[i + 1];
                }
                assert_eq!(cipher[..CHAIN_LAYER.len()], CHAIN_LAYER);
                tail = cipher;
            }
        }
        let mut b = vec![0xF3];
        b.extend(tail);
        block(&b)
    }

    #[test]
    fn a_plain_block_asks_its_count_and_names_its_getter() {
        let b = block(&stream_code(0x6306, 0x22, 0x1F));
        assert_eq!(stream(&b), Some(Stream { signature: Signature::Poliload, len: 36 }));
        let b = block(&stream_code(0x60D7, 0x23, 0x1F));
        assert_eq!(stream(&b), Some(Stream { signature: Signature::Poliload, len: 37 }));
        let b = block(&stream_code(0xFC4E, 0x81, 0x7F));
        assert_eq!(stream(&b), Some(Stream { signature: Signature::Dinaload, len: 131 }));
    }

    #[test]
    fn every_layer_is_peeled_whichever_kind_and_order() {
        let code = stream_code(0xFC4E, 0x81, 0x7F);
        for kinds in
            [vec![true; 16], vec![false; 32], [vec![true; 28], vec![false, false, true, false]].concat()]
        {
            let b = layered(&code, &kinds);
            assert_eq!(stream(&b), Some(Stream { signature: Signature::Dinaload, len: 131 }), "{kinds:?}");
            assert!(plain(&b).windows(code.len()).any(|w| w == code), "{kinds:?}");
        }
        // Encrypted, the stream is not there to be read, and the signature is read through it.
        let b = layered(&code, &[true]);
        assert!(!b.windows(code.len()).any(|w| w == code));
        assert_eq!(crate::loaders::recognise(&b), Some(Signature::Dinaload));
    }

    #[test]
    fn no_stream_where_the_getter_or_the_copy_filling_it_is_missing() {
        let code = stream_code(0xFC4E, 0x81, 0x7F);
        // Another mask, a copy filling another buffer, or either alone.
        let mut other = code.clone();
        other[3] = 0x3F;
        assert_eq!(stream(&block(&other)), None);
        let mut elsewhere = code.clone();
        elsewhere[0x32] = 0x4F;
        assert_eq!(stream(&block(&elsewhere)), None);
        assert_eq!(stream(&block(&code[..16])), None);
        assert_eq!(stream(&block(&code[16..])), None);
        assert_eq!(stream(&[]), None);
        assert_eq!(plain(&[0xFF, 0xF3]), vec![0xFF, 0xF3]);
    }

    #[test]
    fn the_ask_is_the_last_loader_blocks_until_a_rom_header() {
        let standard = |data: Vec<u8>| Block { uid: 0, body: Body::Standard { pause: 0, data } };
        let turbo = || Block {
            uid: 0,
            body: Body::Turbo {
                pilot: 2168,
                sync1: 667,
                sync2: 735,
                zero: 855,
                one: 1710,
                pilot_len: 13,
                used_bits: 8,
                pause: 0,
                data: vec![0xFF; 131],
            },
        };
        let mut header = vec![0x00, 0x03];
        header.extend(b"cargador  ");
        header.extend([0x17, 0x0B, 0xB9, 0xF1, 0x00, 0x80]);
        header.push(header.iter().fold(0, |x, &v| x ^ v));
        let dina = standard(block(&stream_code(0xFC4E, 0x81, 0x7F)));
        let poli = standard(block(&stream_code(0x60D7, 0x23, 0x1F)));
        let mut blocks = vec![standard(header.clone()), dina.clone(), turbo(), turbo()];
        assert_eq!(asks(&blocks), Some(131));
        // A standard block that carries no stream, between groups, leaves the ask; a loader block
        // between them asks its own.
        blocks.extend([standard(block(&[1, 2, 3])), turbo()]);
        assert_eq!(asks(&blocks), Some(131));
        blocks.extend([poli, turbo()]);
        assert_eq!(asks(&blocks), Some(37));
        blocks.push(standard(header));
        assert_eq!(asks(&blocks), None);
        assert_eq!(asks(&[turbo()]), None);
    }
}
