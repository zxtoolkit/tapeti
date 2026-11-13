// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! BleepLoad's loader run at every phase (`common::rom`, with its own [`Loop`], counted from the
//! routine's code): the ROM's `LD-BYTES` with a leader of 100 timed pairs and no wait, 58 T a read
//! and 2 T more an edge. Then the signature, and the reader: synthetic tapes in the shape its
//! releases take, decoded whole.

mod common;

use common::bounds::{holds_locking, payload, short_halves, Frame, Nominal, Quantity};
use common::degrade::{hiss, wow};
use common::rom::Loop;
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding};
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature, BLEEPLOAD};
use tapeti_decode::pulses::of_blocks;
use tapeti_decode::waveform::filter::Filter;

/// The saver's half-waves: the ROM's.
const SAVER: Nominal = Nominal { pilot: 2168.0, sync1: 667.0, sync2: 735.0, zero: 855.0, one: 1710.0 };

/// A sub-block as the loader reads one: the flag, 0x109 + 8 bytes, the parity byte.
fn frame() -> Frame {
    let mut bytes = vec![0xFFu8];
    bytes.extend(payload(1, 0x111));
    bytes.push(bytes.iter().fold(0, |x, &b| x ^ b));
    let bits = bytes.iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1)).collect();
    Frame { flag: 0xFF, len: 0x111, bits, bytes }
}

#[test]
fn the_loop_holds_its_bounds() {
    // The ROM's windows less a T a read and 2 T an edge; the 0 pair at a data byte's first bit, the 1 pair
    // at the flag's. The lock takes a first edge, the pair it does not time and 100 timed pairs, whatever
    // `B`; a pilot rising out of a pause has one more half at the pause's level, 203 on tape.
    let mut b = vec![
        (Quantity::Speed, 1439.0, 1440.0),
        (Quantity::Pilot, 3318.0, 3319.0),
        (Quantity::Sync1, 58.0, 57.0),
        (Quantity::Sync1, 1041.0, 1042.0),
        (Quantity::Sync2, 58.0, 57.0),
        (Quantity::Sync2, 3375.0, 3376.0),
        (Quantity::ZeroPair, 979.0, 978.0),
        (Quantity::ZeroPair, 2461.0, 2462.0),
        (Quantity::OnePair, 2532.0, 2531.0),
        (Quantity::OnePair, 5477.0, 5478.0),
    ];
    b.extend(short_halves(58.0));
    holds_locking(Loop::BLEEPLOAD, &frame(), &SAVER, &b, (202.0, 202.0));
}

// ---- the signature ----------------------------------------------------------------------

/// A 514-byte loader block (flag and parity byte included) carrying `first` at `at` and `second`
/// `apart` bytes on, the rest filler.
fn loader_block(first: &[u8], at: usize, second: &[u8], apart: usize) -> Vec<u8> {
    let mut d = vec![0xFFu8];
    d.extend(payload(7, 512));
    d[at..at + first.len()].copy_from_slice(first);
    if !second.is_empty() {
        d[at + apart..at + apart + second.len()].copy_from_slice(second);
    }
    let parity = d.iter().fold(0, |x, &b| x ^ b);
    d.push(parity);
    d
}

#[test]
fn the_loader_blocks_two_texts_name_it() {
    // `Loading` at 0x16F and `Block ?` 0x19 on, as most releases print them; four bytes earlier
    // or seven later on others.
    for at in [0x16F, 0x16B, 0x176] {
        assert_eq!(
            recognise(&loader_block(b"Loading", at, b"Block ?", 0x19)),
            Some(Signature::Bleepload),
            "{at:#x}"
        );
    }
    // One text alone, the two at another distance, or the first past the window name nothing.
    assert_eq!(recognise(&loader_block(b"Loading", 0x16F, b"", 0)), None);
    assert_eq!(recognise(&loader_block(b"Block ?", 0x188, b"", 0)), None);
    assert_eq!(recognise(&loader_block(b"Loading", 0x16F, b"Block ?", 0x1A)), None);
    assert_eq!(recognise(&loader_block(b"Loading", 0x191, b"Block ?", 0x19)), None);
    assert_eq!(recognise(&loader_block(b"Loading", 0x190, b"Block ?", 0x19)), Some(Signature::Bleepload));
    assert_eq!(Signature::Bleepload.loader(), By::Bleepload);
    assert_eq!(Signature::Bleepload.title(), "BleepLoad");
    assert_eq!(By::by_name("bleepload"), Some(By::Bleepload));
    assert_eq!(By::Bleepload.scheme(), &BLEEPLOAD);
    assert!(By::Bleepload.checksum());
    assert_eq!(Loaders::all().iter().position(|l| *l == Loaders::Only(By::Bleepload)), Some(9));
}

// ---- the reader -------------------------------------------------------------------------

fn standard(data: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::Standard { pause, data })
}

/// A header of type `kind` (0 a program, 3 code) named `name` asking for `len` bytes.
fn header(kind: u8, name: &str, len: usize) -> Block {
    let mut h = vec![0x00, kind];
    h.extend(format!("{name:<10}").as_bytes());
    h.extend((len as u16).to_le_bytes());
    h.extend([0x00, 0x80, 0x00, 0x80]);
    h.push(h.iter().fold(0, |x, &b| x ^ b));
    standard(h, 1000)
}

/// The loader block as a release carries it: 514 bytes, the two texts, and the length code
/// setting `n` at `var` (`LD A,n; LD (var),A`) and reading it (`LD A,(var); LD DE,0109h`).
fn loader(var: [u8; 2], n: u8) -> Vec<u8> {
    let mut d = loader_block(b"Loading", 0x16F, b"Block ?", 0x19);
    d.pop();
    d[0x17..0x1C].copy_from_slice(&[0x3E, n, 0x32, var[0], var[1]]);
    d[0x120..0x126].copy_from_slice(&[0x3A, var[0], var[1], 0x11, 0x09, 0x01]);
    let parity = d.iter().fold(0, |x, &b| x ^ b);
    d.push(parity);
    d
}

/// A sub-block's bytes as the loader stores and checks them.
#[derive(Clone, Copy)]
struct Sub {
    /// The loader's count beyond 0x109: 1 to 8 for a chain's, 0 for a group's.
    n: usize,
    /// `FF01h`, the index within the group.
    index: u8,
    /// `FF02h`, the load address.
    load: u16,
    /// `FF04h`, where the loader walks to; `FF05h + k` holds `code` and `FF08h + k` the next
    /// length's byte, `next` less one, where there is code. The releases walk `k` = `n`; 4 here,
    /// past the groups' check byte at `FF08h`, so that the lengths are chosen.
    k: usize,
    code: Option<[u8; 3]>,
    next: u8,
    /// Whether `FF05h` less one is `FF03h`: a group's last.
    end: bool,
}

const LOOP: [u8; 3] = [0xC3, 0x1B, 0xCD];
const AWAY: [u8; 3] = [0xC3, 0x00, 0x5B];

/// The sub-block `s` on tape, `seed` filling its bytes: flag `0xFF`, the marker `0x64`, the
/// payload, the descriptor, group 1's check byte at `FF08h + n` and the groups' at `FF08h`, and
/// the ROM's parity byte.
fn sub_block(s: Sub, seed: u64) -> Vec<u8> {
    let count = if s.n == 0 { 0 } else { s.n };
    let len = 0x10B + count;
    let mut d = vec![0xFF, 0x64];
    d.extend(payload(seed, len - 3));
    d[0x102] = s.index;
    d[0x103..0x105].copy_from_slice(&s.load.to_le_bytes());
    d[0x105] = s.k as u8;
    if let Some(code) = s.code {
        d[0x106 + s.k..0x109 + s.k].copy_from_slice(&code);
        d[0x109 + s.k] = (s.next - 1) | 0x40;
    }
    d[0x106] = if s.end { d[0x104].wrapping_add(1) } else { d[0x104].wrapping_add(2) };
    // The checks are over bytes the descriptor is part of, so they come last; group 1's check
    // byte lies outside the groups' check and the next length's byte.
    d[0x109] = d[2..0x109].iter().fold(0, |x, &b| x ^ b);
    if s.n != 0 {
        d[0x109 + count] = d[1..0x109 + count].iter().fold(0, |x, &b| x ^ b);
    }
    let parity = d.iter().fold(0, |x, &b| x ^ b);
    d.push(parity);
    assert_eq!(d.len(), len);
    d
}

/// A sub-block as the files in circulation write one: a turbo block at the ROM's timings behind
/// `pilot` pulses of pilot.
fn turbo(data: Vec<u8>, pilot: u16, pause: u16) -> Block {
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero: 855,
        one: 1710,
        pilot_len: pilot,
        used_bits: 8,
        pause,
        data,
    })
}

fn group(n: usize) -> Block {
    Block::new(Body::GroupStart { name: format!("BleepLoad group {n}") })
}

fn group_end() -> Block {
    Block::new(Body::GroupEnd)
}

/// The BASIC and the loader block in front of a part, the loader's variable at `var`.
fn front(var: [u8; 2]) -> Vec<Block> {
    let basic = {
        let mut d = vec![0xFF, 0x00, 0x0A, 0x02, 0x00, 0xEF, 0x22, 0x22, 0xAF, 0x0D];
        d.push(d.iter().fold(0, |x, &b| x ^ b));
        d
    };
    vec![
        header(0, "bleep", basic.len() - 2),
        standard(basic, 1000),
        header(3, "bleep1", 512),
        standard(loader(var, 8), 500),
    ]
}

/// Group 1 as a chain of three sub-blocks, each setting the next's length, the third jumping
/// away, and the one more the code it jumps to reads; the chain's lengths 0x113, 0x112, 0x110,
/// 0x111.
fn group_1() -> Vec<Block> {
    let chain = [
        Sub { n: 8, index: 0, load: 0xC900, k: 4, code: Some(LOOP), next: 7, end: false },
        Sub { n: 7, index: 1, load: 0xCF00, k: 4, code: Some(LOOP), next: 5, end: false },
        Sub { n: 5, index: 2, load: 0xD000, k: 4, code: Some(AWAY), next: 6, end: false },
        Sub { n: 6, index: 3, load: 0x5B00, k: 0, code: None, next: 1, end: false },
    ];
    let mut blocks = vec![group(1)];
    blocks.extend(chain.iter().enumerate().map(|(i, &s)| turbo(sub_block(s, 10 + i as u64), 250, 0)));
    blocks.push(group_end());
    blocks
}

/// A group behind the first, numbered `n`, of `count` sub-blocks at the reader's length, the
/// last ending it; `pause` behind the last.
fn group_n(n: usize, count: u8, pause: u16) -> Vec<Block> {
    let mut blocks = vec![group(n)];
    for i in 0..count {
        let s = Sub {
            n: 0,
            index: i,
            load: 0x8000 + 0x100 * u16::from(i),
            k: 0,
            code: None,
            next: 1,
            end: i + 1 == count,
        };
        blocks.push(turbo(
            sub_block(s, 100 * n as u64 + u64::from(i)),
            250,
            if i + 1 == count { pause } else { 0 },
        ));
    }
    blocks.push(group_end());
    blocks
}

/// A pilot with no sync between groups, as the releases have one, and the pause behind it.
fn tone() -> Vec<Block> {
    vec![Block::new(Body::PureTone { pulse_len: 2168, count: 1500 }), Block::new(Body::Pause { pause: 400 })]
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    let p = of_blocks(tape).unwrap();
    decode_pulses_as(loaders, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

/// The blocks of `d` with their raw signal left out: what a tone between groups comes back as.
fn without_signal(d: &Decoded) -> Vec<Block> {
    d.blocks.iter().filter(|b| !matches!(b.body, Body::Csw { .. } | Body::Pause { .. })).cloned().collect()
}

/// `got` holds `want`'s blocks in order, each with its bytes, its pilot count within 2 pulses,
/// and its pause within 2 ms and 1%; a tone between groups, a pilot with no sync, plays as the pause of
/// the sub-block in front of it, with the pause behind it.
fn same(got: &Decoded, want: &[Block]) -> Result<(), String> {
    let got = without_signal(got);
    let mut want: Vec<Block> = want.to_vec();
    let mut i = 0;
    while i < want.len() {
        let ms = match &want[i].body {
            Body::PureTone { pulse_len, count } => {
                (f64::from(*pulse_len) * f64::from(*count) / 3500.0).round() as u16
            }
            Body::Pause { pause } => *pause,
            _ => {
                i += 1;
                continue;
            }
        };
        want.remove(i);
        if let Some(Body::Turbo { pause, .. }) =
            want[..i].iter_mut().rev().map(|b| &mut b.body).find(|b| matches!(b, Body::Turbo { .. }))
        {
            *pause += ms;
        }
    }
    if got.len() != want.len() {
        let kinds = |b: &[Block]| b.iter().map(|b| format!("{:02x}", b.id())).collect::<Vec<_>>().join(" ");
        return Err(format!(
            "{} blocks [{}] where the tape has {} [{}]",
            got.len(),
            kinds(&got),
            want.len(),
            kinds(&want)
        ));
    }
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        match (&g.body, &w.body) {
            (
                Body::Turbo { data: a, pilot_len: pa, pause: qa, .. },
                Body::Turbo { data: b, pilot_len: pb, pause: qb, .. },
            ) => {
                if a != b {
                    return Err(format!("block {i}: {} bytes, the tape's {}", a.len(), b.len()));
                }
                if pa.abs_diff(*pb) > 2 || qa.abs_diff(*qb) > 2 + qb / 100 {
                    return Err(format!("block {i}: pilot {pa}, pause {qa}; the tape's {pb}, {qb}"));
                }
            }
            (a, b) if a == b => {}
            (Body::Standard { data: a, .. }, Body::Standard { data: b, .. }) if a == b => {}
            (a, b) => return Err(format!("block {i} is {a:?}, not {b:?}")),
        }
    }
    Ok(())
}

/// The blocks `got` says BleepLoad read, with its check, and those whose signature named it.
fn read_by(got: &Decoded) -> (Vec<(usize, Option<bool>)>, Vec<usize>) {
    let mut read = Vec::new();
    let mut named = Vec::new();
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: By::Bleepload, checked } => read.push((block, checked)),
            Finding::Loader { block, loader: By::Bleepload, .. } => named.push(block),
            _ => {}
        }
    }
    (read, named)
}

#[test]
fn a_chain_its_hand_over_and_the_groups_behind_read_whole() {
    // Group 1's chain and the one more sub-block, a tone, group 2 of two sub-blocks, group 3 of
    // one, then a ROM block behind a whole leader, which stays the ROM's. The same with the
    // loader's variable moved, as a relocated routine keeps it.
    for var in [[0x15, 0xFF], [0x15, 0x6E]] {
        let mut tape = front(var);
        tape.extend(group_1());
        tape.extend(tone());
        tape.extend(group_n(2, 2, 0));
        tape.extend(tone());
        tape.extend(group_n(3, 1, 1000));
        let mut rom = vec![0xFF];
        rom.extend(payload(77, 1000));
        rom.push(rom.iter().fold(0, |x, &b| x ^ b));
        tape.push(standard(rom, 1000));
        let got = decode(&tape, Loaders::Recognised);
        same(&got, &tape).unwrap_or_else(|e| panic!("{var:02x?}: {e}\n{:?}", got.findings));
        let (read, named) = read_by(&got);
        let subs: Vec<usize> = without_signal(&got)
            .iter()
            .enumerate()
            .filter(|(_, b)| matches!(b.body, Body::Turbo { .. }))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(subs.len(), 7);
        let read_blocks: Vec<usize> = read.iter().map(|&(b, _)| b).collect();
        let turbo_blocks: Vec<usize> =
            (0..got.blocks.len()).filter(|&i| matches!(got.blocks[i].body, Body::Turbo { .. })).collect();
        assert_eq!(read_blocks, turbo_blocks, "{:?}", got.findings);
        assert!(read.iter().all(|&(_, c)| c == Some(true)));
        assert_eq!(named, vec![3]);
        assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    }
}

#[test]
fn a_first_length_of_0_walks_256_and_the_walk_ends_there() {
    // The first sub-block is 0x20B bytes; k = 0 puts its code at the walk's end and the next
    // length's byte outside the block, so the walk cannot go on: the next block reads as a
    // block of its own.
    let mut tape = front([0x15, 0xFF]);
    let Body::Standard { data, .. } = &mut tape[3].body else { unreachable!() };
    *data = loader([0x15, 0xFF], 0);
    let mut first = vec![0xFF, 0x64];
    first.extend(payload(5, 0x20B - 3));
    first[0x105] = 0;
    first[0x206..0x209].copy_from_slice(&LOOP);
    let parity = first.iter().fold(0, |x, &b| x ^ b);
    first.push(parity);
    let next =
        sub_block(Sub { n: 5, index: 1, load: 0xCF00, k: 4, code: Some(LOOP), next: 5, end: false }, 6);
    tape.extend([group(1), turbo(first.clone(), 250, 0), group_end(), turbo(next.clone(), 250, 1000)]);
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert_eq!(read_by(&got).0, vec![(5, Some(true)), (7, Some(true))], "{:?}", got.findings);
}

#[test]
fn the_loaders_lock_takes_101_leader_pairs_whole_and_99_as_a_short_leader() {
    for (pulses, short) in [(202, false), (198, true)] {
        let mut tape = front([0x15, 0xFF]);
        let s = Sub { n: 8, index: 0, load: 0xC900, k: 4, code: Some(AWAY), next: 5, end: false };
        tape.extend([group(1), turbo(sub_block(s, 1), pulses, 1000)]);
        let got = decode(&tape, Loaders::Recognised);
        assert!(
            matches!(&got.blocks[5].body, Body::Turbo { data, .. } if data.len() == 0x113),
            "{pulses}: {:?}",
            got.blocks.get(5)
        );
        let said = got.findings.iter().any(|f| matches!(f, Finding::ShortLeader { block: 5 }));
        assert_eq!(said, short, "{pulses}: {:?}", got.findings);
    }
}

#[test]
fn the_roms_short_leader_reading_of_a_block_loses_to_the_loaders_whole_lock() {
    // Behind the groups, a block of 300 bytes under flag 0xFF that no walk asked for, behind 240
    // pilot pulses: a short leader to the ROM, a whole one to the loader, whose reading it is.
    let mut tape = front([0x15, 0xFF]);
    tape.extend(group_1());
    let mut rom = vec![0xFF];
    rom.extend(payload(88, 298));
    rom.push(rom.iter().fold(0, |x, &b| x ^ b));
    tape.push(turbo(rom, 240, 1000));
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert!(read_by(&got).0.contains(&(10, Some(true))), "{:?}", got.findings);
}

#[test]
fn a_sub_block_followed_by_1_bits_stops_at_its_length() {
    let mut tape = front([0x15, 0xFF]);
    let s = Sub { n: 8, index: 0, load: 0xC900, k: 4, code: Some(AWAY), next: 5, end: false };
    tape.extend([group(1), turbo(sub_block(s, 1), 250, 0)]);
    tape.push(Block::new(Body::PureData {
        zero: 855,
        one: 1710,
        used_bits: 8,
        pause: 1000,
        data: vec![0xFF; 24],
    }));
    let got = decode(&tape, Loaders::Recognised);
    let Body::Turbo { data, .. } = &tape[5].body else { unreachable!() };
    assert!(
        matches!(&got.blocks[5].body, Body::Turbo { data: d, .. } if d == data),
        "{:?}",
        got.blocks.get(5)
    );
    // The 1 bits behind it are raw signal, its overrun; the group, cut off there, is closed.
    assert!(matches!(got.blocks.get(6).map(|b| &b.body), Some(Body::Csw { .. })), "{:?}", got.blocks.get(6));
    assert!(got.findings.contains(&Finding::Overrun { block: 6 }), "{:?}", got.findings);
    assert!(matches!(got.blocks.last().map(|b| &b.body), Some(Body::GroupEnd)), "{:?}", got.blocks.last());
}

#[test]
fn a_headerless_rom_block_behind_group_1_whose_first_bytes_are_0_is_the_roms() {
    // Behind the group's end the walk probes for group 2 at 0x10B bytes. A standard block of 1,000
    // bytes of filler, and one of 1,000 0x00 bytes, whose bytes 2 to 0x109 a group's first sub-block's
    // check holds over: the ROM's reading runs on past the ask and proves itself.
    for body in [payload(77, 1000), vec![0x00; 1000]] {
        let mut d = vec![0xFF];
        d.extend(&body);
        d.push(d.iter().fold(0, |x, &b| x ^ b));
        let mut t = front([0x15, 0xFF]);
        t.extend(group_1());
        t.push(standard(d.clone(), 1000));
        let got = decode(&t, Loaders::Recognised);
        same(&got, &t).unwrap_or_else(|e| panic!("{:02x?}: {e}\n{:?}", &body[..4], got.findings));
    }
}

#[test]
fn a_rom_header_behind_a_chain_broken_off_follows_the_groups_end() {
    // Group 1 whole, then broken off behind its second sub-block: a ROM header and its block behind
    // either, the header's pause 1 s, and 3 s. The header is the ROM's, honoured, and stands behind
    // the group's end with no false `Short`.
    for (count, pause) in [(4, 1000), (2, 1000), (2, 3000)] {
        let mut t = front([0x15, 0xFF]);
        let mut chain: Vec<Block> = group_1().into_iter().take(1 + count).collect();
        if let Some(Body::Turbo { pause: p, .. }) = chain.last_mut().map(|b| &mut b.body) {
            *p = 1000;
        }
        t.extend(chain);
        let header = header(3, "next", 0x200);
        t.push(Block::new(match header.body {
            Body::Standard { data, .. } => Body::Standard { data, pause },
            _ => unreachable!(),
        }));
        let mut d = vec![0xFF];
        d.extend(payload(30, 0x200));
        d.push(d.iter().fold(0, |x, &b| x ^ b));
        t.push(standard(d, 1000));
        let got = decode(&t, Loaders::Recognised);
        let blocks = without_signal(&got);
        let at = blocks
            .iter()
            .rposition(|b| matches!(b.body, Body::Standard { ref data, .. } if data.len() == 19));
        let at = at.unwrap_or_else(|| panic!("{count}, {pause}: {:?}", got.blocks));
        assert!(matches!(blocks[at - 1].body, Body::GroupEnd), "{count}, {pause}: {:?}", blocks);
        assert!(!got.findings.iter().any(Finding::is_problem), "{count}, {pause}: {:?}", got.findings);
    }
}

/// Where a sub-block of [`with_a_run`] holds two `FF` bytes in a row.
const RUN: usize = 0x80;

/// [`group_1`] with two `FF` bytes in a row at [`RUN`] of its second sub-block (0x112 bytes,
/// the count 7 the first asks), its two checks and the parity made again over them.
fn with_a_run() -> Vec<Block> {
    let mut blocks = group_1();
    let Body::Turbo { data: d, .. } = &mut blocks[2].body else { unreachable!() };
    assert_eq!(d.len(), 0x112);
    d[RUN..RUN + 2].copy_from_slice(&[0xFF, 0xFF]);
    d[0x109] = d[2..0x109].iter().fold(0, |x, &b| x ^ b);
    d[0x109 + 7] = d[1..0x109 + 7].iter().fold(0, |x, &b| x ^ b);
    let last = d.len() - 1;
    d[last] = d[..last].iter().fold(0, |x, &b| x ^ b);
    blocks
}

fn decode_lengths(l: &[u64]) -> Decoded {
    decode_pulses_as(Loaders::Recognised, &common::pulses(l), 3_500_000, &mut |_| {}, &AtomicBool::new(false))
        .unwrap()
}

fn turbo_blocks(got: &Decoded) -> Vec<usize> {
    (0..got.blocks.len()).filter(|&i| matches!(got.blocks[i].body, Body::Turbo { .. })).collect()
}

#[test]
fn a_dropout_inside_a_sub_block_the_walk_asked_for_is_said_and_its_parity_does_not_hold() {
    let mut tape = front([0x15, 0xFF]);
    tape.extend(with_a_run());
    let l = common::lengths(&of_blocks(&tape).unwrap());
    // Undamaged, the chain reads whole, each sub-block's parity holding, and nothing is a problem.
    let got = decode_lengths(&l);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert!(read_by(&got).0.iter().all(|&(_, c)| c == Some(true)), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);

    // The second sub-block's bits begin behind the sixth sync pair, the four ROM blocks' and the
    // first sub-block's in front, the flag first. The 32 pulses of the two `FF` bytes' 16 bits
    // become one gap as long as all of them, past the pair the bit loop times out at.
    let sync = (0..l.len() - 1).filter(|&i| l[i] == 667 && l[i + 1] == 735).nth(5).unwrap();
    let at = sync + 2 + 16 * RUN;
    assert_eq!(&l[at..at + 32], &[1710; 32], "{:?}", &l[at - 4..at + 36]);
    let gap: u64 = l[at..at + 32].iter().sum();
    let mut cut = l.clone();
    cut.splice(at..at + 32, [gap]);
    let got = decode_lengths(&cut);
    let sub = turbo_blocks(&got)[1];
    assert!(
        matches!(&got.blocks[sub].body, Body::Turbo { data, .. } if data.len() == 0x112),
        "{:?}",
        got.findings
    );
    // The two bytes were never read: the gap is said, and the parity cannot hold over them.
    assert!(
        got.findings.iter().any(|f| matches!(f, Finding::Dropout { block, .. } if *block == sub)),
        "no Dropout on block {sub}: {:?}",
        got.findings
    );
    let checked = read_by(&got).0.iter().find(|&&(b, _)| b == sub).map(|&(_, c)| c);
    assert_ne!(checked, Some(Some(true)), "{:?}", got.findings);
}

#[test]
fn a_walk_that_cannot_go_on_reads_the_next_block_as_a_block_of_its_own() {
    // The chain's second sub-block holds no `JP` where the loader jumps: the group closes behind
    // it, and the block behind reads to where its bits stop, with no length asked.
    let mut tape = front([0x15, 0xFF]);
    let a = Sub { n: 8, index: 0, load: 0xC900, k: 4, code: Some(LOOP), next: 7, end: false };
    let b = Sub { n: 7, index: 1, load: 0xCF00, k: 4, code: Some([0, 0, 0]), next: 5, end: false };
    let c = Sub { n: 5, index: 2, load: 0xD000, k: 4, code: Some(LOOP), next: 6, end: false };
    tape.extend([
        group(1),
        turbo(sub_block(a, 1), 250, 0),
        turbo(sub_block(b, 2), 250, 0),
        group_end(),
        turbo(sub_block(c, 3), 250, 1000),
    ]);
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
}

/// `blocks` as the Spectrum plays them, a square wave of ±0.5 at 44.1 kHz.
fn render(blocks: &[Block]) -> Vec<f32> {
    let order = playback_order(blocks, FlowOptions::default());
    render_tape(blocks, RenderOptions { sample_rate: 44100, mic: false, amplitude: 0.5 }, &order)
}

fn decode_wav(samples: &[f32]) -> Decoded {
    let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("none".into()) };
    decode_file(
        "t.wav",
        &encode_wav(samples, 44100, 16),
        Channels::Best,
        Loaders::Recognised,
        Filter::None,
        None,
        &no_zlib,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap()
}

#[test]
fn a_recording_of_the_tape_reads_whole() {
    let mut tape = front([0x15, 0xFF]);
    tape.extend(group_1());
    tape.extend(tone());
    tape.extend(group_n(2, 3, 1000));
    let x = render(&tape);
    for (what, worn) in [("clean", x.clone()), ("hiss", hiss(&x, 24, 7)), ("wow", wow(&x, 44100, 0.05, 1.0))]
    {
        let got = decode_wav(&worn);
        same(&got, &tape).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
    }
}
