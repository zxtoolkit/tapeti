// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! SpeedLock's clicking reader (`loaders::speedlock`): synthetic tapes in the form Taper writes
//! SpeedLock 1 to 3's parts, decoded whole under the signature their BASIC loader carries, under
//! the train alone and under the loader named; the marker at each width with the block's check
//! deciding, and the train where it holds at two; one check over a part's blocks of data; the count
//! and the marker a part hands the next, only where its check held; false starts in front of a
//! train, and a part behind them that did not read; a part passed over, which is no stage; the
//! train's end on a damaged recording; and the three traps, a ROM block whose 1 bits run as pilot,
//! a ROM pilot parted by a pair of a click's length and tone runs in front of a ROM block, which
//! must read no part, as must every sample tape with no SpeedLock; and a recording of a SpeedLock 2
//! tape, and what wears it out.

mod common;

use common::bounds::payload;
use common::degrade::{hiss, spacing_loss, speed as play_at, wow};
use common::{lengths, pulses, same_tape};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::parser::parse_tzx;
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding, Loss};
use tapeti_decode::framing::ROM;
use tapeti_decode::loaders::speedlock::{group_name, parse_group_name, Marker, FIRST_CALL_CODE, MARKERS};
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature};
use tapeti_decode::pulses::{from_runs, of_blocks};
use tapeti_decode::waveform::filter::Filter;

// ---- tapes in Taper's form ---------------------------------------------------------------

fn checksummed(mut data: Vec<u8>) -> Vec<u8> {
    data.push(data.iter().fold(0, |x, &d| x ^ d));
    data
}

fn standard(data: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::Standard { pause, data })
}

/// A ROM header of `kind` for `len` bytes behind it, checksum aside.
fn header(kind: u8, name: &str, len: usize) -> Block {
    let mut h = vec![0x00, kind];
    h.extend(format!("{name:<10}").bytes().take(10));
    h.extend((len as u16).to_le_bytes());
    h.extend([0x00, 0x80, 0x00, 0x80]);
    standard(checksummed(h), 1000)
}

/// A program block of `len` bytes behind its flag, holding each of `texts` at its offset from
/// the flag.
fn program(len: usize, texts: &[(usize, &[u8])]) -> Vec<u8> {
    let mut d = vec![0xFF];
    d.extend(payload(9, len));
    for &(at, text) in texts {
        d[at..at + text.len()].copy_from_slice(text);
    }
    checksummed(d)
}

/// The texts SpeedLock 1's and 2's BASIC loaders print, at `at` and 0x1B behind it.
fn texts(at: usize) -> Vec<(usize, &'static [u8])> {
    vec![(at, b"Protected by SPEEDLOCK"), (at + 0x1B, b"SPEEDLOCK Protection System")]
}

/// A BASIC loader behind its header: SpeedLock 2's, 0x6EC bytes with the texts at 0x6A, or one
/// with no text at all.
fn basic(signed: bool) -> Vec<Block> {
    let p = program(0x6EC - 2, &if signed { texts(0x6A) } else { Vec::new() });
    vec![header(0, "LOADER", p.len() - 2), standard(p, 1000)]
}

/// `body` with the byte behind it that makes the whole XOR to 0, the loader's check.
fn with_parity(body: &[u8]) -> Vec<u8> {
    checksummed(body.to_vec())
}

fn tone(count: u16) -> Block {
    Block::new(Body::PureTone { pulse_len: 2168, count })
}

fn seq(halves: &[u16]) -> Block {
    Block::new(Body::PulseSeq { pulses: halves.to_vec() })
}

/// A clicking train of bursts of `counts` halves, a click between every two and the end pair.
fn train(counts: &[u16]) -> Vec<Block> {
    let mut out = Vec::new();
    for (i, &c) in counts.iter().enumerate() {
        if i > 0 {
            out.push(seq(&[715, 715]));
        }
        out.push(tone(c));
    }
    out.push(seq(&[3153, 3153]));
    out
}

/// The marker's bits at the data's halves.
fn marker(m: Marker) -> Block {
    let halves: Vec<u16> = (0..m.width())
        .rev()
        .flat_map(|k| if m.value >> k & 1 == 1 { [1129, 1129] } else { [564, 564] })
        .collect();
    seq(&halves)
}

/// The mid-sync: 00000, eleven 1s, 00000, at 875 and 1,750 T halves.
fn mid_sync() -> Block {
    let bits = [false; 5].iter().chain(&[true; 11]).chain(&[false; 5]);
    let halves: Vec<u16> = bits.flat_map(|&b| if b { [1750, 1750] } else { [875, 875] }).collect();
    seq(&halves)
}

fn pure_data(data: Vec<u8>, used_bits: u8, pause: u16) -> Block {
    Block::new(Body::PureData { zero: 564, one: 1129, used_bits, pause, data })
}

/// A part as Taper writes a clicking block: the group named `name`, a train of three bursts,
/// marker `m`, then each of `chunks` (its bytes, the bits of its last, its pause) as pure data,
/// a mid-sync between every two.
fn part(name: &str, m: Marker, chunks: &[(Vec<u8>, u8, u16)]) -> Vec<Block> {
    let mut out = vec![Block::new(Body::GroupStart { name: name.into() })];
    out.extend(train(&[212, 220, 212]));
    out.push(marker(m));
    for (i, (data, used_bits, pause)) in chunks.iter().enumerate() {
        if i > 0 {
            out.push(mid_sync());
        }
        out.push(pure_data(data.clone(), *used_bits, *pause));
    }
    out.push(Block::new(Body::GroupEnd));
    out
}

/// The 6-bit marker most releases compare.
const USUAL: Marker = MARKERS[1];

/// A block of `len` bytes from `seed` with its parity byte.
fn block(seed: u64, len: usize) -> Vec<u8> {
    with_parity(&payload(seed, len))
}

/// A SpeedLock 1 tape's two parts: the bootstrap, then the game's bytes, which begin 0x00.
fn sl1_parts(version: u8) -> Vec<Block> {
    let mut game = payload(2, 1000);
    game[0] = 0x00;
    [
        part(&group_name(version, 1), USUAL, &[(block(1, 256), 8, 1500)]),
        part(&group_name(version, 2), USUAL, &[(with_parity(&game), 8, 1000)]),
    ]
    .concat()
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    decode_on(&of_blocks(tape).unwrap(), loaders)
}

fn decode_on(p: &[tapeti_decode::pulses::Pulse], loaders: Loaders) -> Decoded {
    decode_pulses_as(loaders, p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

/// The blocks a decode says SpeedLock read, with what its check said of each, and the blocks a
/// signature named it on, with the signature.
type ReadBy = (Vec<(usize, Option<bool>)>, Vec<(usize, Signature)>);

fn read_by(got: &Decoded) -> ReadBy {
    let mut read = Vec::new();
    let mut named = Vec::new();
    for f in &got.findings {
        match f {
            Finding::ReadBy { block, loader: By::SpeedLock, checked } => read.push((*block, *checked)),
            Finding::Loader { block, loader: By::SpeedLock, signature } => named.push((*block, *signature)),
            _ => {}
        }
    }
    (read, named)
}

/// The pure data blocks of `blocks`: their bytes and the bits of their last.
fn data_of(blocks: &[Block]) -> Vec<(Vec<u8>, u8)> {
    blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::PureData { data, used_bits, .. } => Some((data.clone(), *used_bits)),
            _ => None,
        })
        .collect()
}

/// The names of the groups among `blocks`.
fn groups(blocks: &[Block]) -> Vec<String> {
    blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::GroupStart { name } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

fn no_part(got: &Decoded) -> bool {
    groups(&got.blocks).is_empty() && read_by(got) == (vec![], vec![])
}

/// What SpeedLock's check said of each block it read, in order.
fn checks(got: &Decoded) -> Vec<Option<bool>> {
    read_by(got).0.iter().map(|r| r.1).collect()
}

fn lost_train(got: &Decoded) -> bool {
    got.findings.iter().any(|f| matches!(f, Finding::Lost { what: Loss::Train, .. }))
}

/// `data` with one bit flipped well inside it.
fn flipped(mut data: Vec<u8>) -> Vec<u8> {
    data[100] ^= 0x10;
    data
}

/// A part as `part` writes one, in the group `name`, behind a train of bursts of `counts` halves.
fn clicking(name: &str, counts: &[u16], m: Marker, chunks: &[(Vec<u8>, u8, u16)]) -> Vec<Block> {
    let mut out = part(name, m, chunks);
    out.splice(1..1 + 2 * 3, train(counts));
    out
}

// ---- the signature -----------------------------------------------------------------------

#[test]
fn the_basic_loaders_texts_and_code_name_speedlock() {
    assert_eq!(recognise(&program(0x6EA, &texts(0x6A))), Some(Signature::SpeedLock));
    assert_eq!(
        recognise(&program(0x6EA, &texts(0x300))),
        Some(Signature::SpeedLock),
        "the first text elsewhere"
    );
    assert_eq!(recognise(&program(0x6EA, &texts(0x6A)[..1])), None, "the first text alone");
    assert_eq!(
        recognise(&program(0x6EA, &[texts(0x6A)[0], (0x6A + 0x1C, texts(0)[1].1)])),
        None,
        "a byte apart"
    );
    assert_eq!(recognise(&program(0x1400, &texts(0x1001))), None, "the texts past a BASIC program's length");
    assert_eq!(recognise(&program(0x1400, &texts(0x1000))), Some(Signature::SpeedLock));
    let code: Vec<(usize, &[u8])> = vec![(0x3C, &[0xF3]), (0x49, &[0xAF, 0xD3, 0xFE])];
    assert_eq!(recognise(&program(100, &code)), Some(Signature::SpeedLock), "SpeedLock 7's code");
    assert_eq!(recognise(&program(100, &code[..1])), None);
    assert_eq!(recognise(&program(100, &[code[0], (0x4A, code[1].1)])), None, "the code a byte on");
    assert_eq!(Signature::SpeedLock.loader(), By::SpeedLock);
    assert_eq!(Signature::SpeedLockTrain.loader(), By::SpeedLock);
    assert_eq!(By::by_name("speedlock"), Some(By::SpeedLock));
    assert!(By::SpeedLock.about().contains("clicking train"));
    assert!(Loaders::all().contains(&Loaders::Only(By::SpeedLock)));
}

// ---- SpeedLock 1 --------------------------------------------------------------------------

#[test]
fn a_speedlock_1_tape_reads_whole_under_its_signature_and_under_the_loader_named() {
    let tape: Vec<Block> = [basic(true), sl1_parts(1)].concat();
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    let (read, named) = read_by(&got);
    assert_eq!(read, [(10, Some(true)), (20, Some(true))], "{:?}", got.findings);
    assert_eq!(named, [(1, Signature::SpeedLock)]);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    // The loader named reads a side with no BASIC loader; the ROM alone keeps the parts raw.
    let side = sl1_parts(1);
    let got = decode(&side, Loaders::Only(By::SpeedLock));
    same_tape(&got.blocks, &side, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got).0, [(8, Some(true)), (18, Some(true))]);
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert!(no_part(&rom), "{:?}", rom.blocks);
    assert!(rom.findings.iter().any(|f| matches!(f, Finding::RawSignal { .. })), "{:?}", rom.findings);
}

#[test]
fn a_train_with_no_signature_in_front_names_the_loader_by_itself() {
    let tape: Vec<Block> = [basic(false), sl1_parts(1)].concat();
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    let (read, named) = read_by(&got);
    assert_eq!(read, [(10, Some(true)), (20, Some(true))]);
    assert_eq!(named, [(2, Signature::SpeedLockTrain)], "{:?}", got.findings);
    assert!(got.findings[1].text().starts_with("A SpeedLock train"), "{}", got.findings[1].text());
    // Found by its train, a part stands only on a block whose check holds; the loader named
    // reads it either way, saying the check failed.
    let mut broken = tape.clone();
    if let Body::PureData { data, .. } = &mut broken[10].body {
        data[100] ^= 0x10;
    }
    let got = decode(&broken, Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [group_name(1, 1)], "{:?}", got.findings);
    assert_eq!(read_by(&got).0, [(11, Some(true))], "behind the first part as raw signal");
    let lost = |f: &Finding| matches!(f, Finding::Lost { block: Some(2), what: Loss::Train, .. });
    assert!(got.findings.iter().any(lost), "the train heard and not read is said: {:?}", got.findings);
    let got = decode(&broken, Loaders::Only(By::SpeedLock));
    same_tape(&got.blocks, &broken, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got).0, [(10, Some(false)), (20, Some(true))]);
    assert!(got.findings.contains(&Finding::BadChecksum { block: 10 }));
}

#[test]
fn bits_behind_the_checked_bytes_are_kept_and_the_check_still_holds() {
    for (used, extra) in [(1, 0x80), (2, 0xC0), (2, 0x40)] {
        let mut data = block(3, 300);
        data.push(extra);
        let tape = part(&group_name(1, 1), USUAL, &[(data, used, 1500)]);
        let got = decode(&tape, Loaders::Only(By::SpeedLock));
        same_tape(&got.blocks, &tape, 1.0..=1.0)
            .unwrap_or_else(|e| panic!("{used} bits of {extra:02x}: {e}"));
        assert_eq!(read_by(&got).0, [(8, Some(true))]);
    }
}

#[test]
fn the_first_call_ends_the_first_part_and_the_bytes_behind_it_are_no_check_s() {
    // SpeedLock 1's first call loads 20 bytes of its own code and the check byte; releases carry 7
    // and 32 bytes more behind them, under a 6-bit and a 5-bit marker, which no check covers.
    let first = with_parity(&FIRST_CALL_CODE);
    assert_eq!(first[20], 0x9C);
    for (m, behind, used) in [(USUAL, 7, 3u8), (MARKERS[0], 32, 2)] {
        let mut trailing = payload(5, behind);
        *trailing.last_mut().unwrap() &= 0xFFu8 << (8 - used);
        let data: Vec<u8> = first.iter().chain(&trailing).copied().collect();
        assert_ne!(data.iter().fold(0, |x, &d| x ^ d), 0, "the check fails over them all");
        let game = block(6, 500);
        let tape = [
            part(&group_name(1, 1), m, &[(data, used, 1500)]),
            part(&group_name(1, 2), m, &[(game.clone(), 8, 1000)]),
        ]
        .concat();
        for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
            let got = decode(&tape, loaders);
            let want = vec![(first.clone(), 8), (trailing.clone(), used), (game.clone(), 8)];
            assert_eq!(data_of(&got.blocks), want, "{behind} behind, {loaders:?}: {:?}", got.findings);
            let checked: Vec<Option<bool>> = read_by(&got).0.into_iter().map(|(_, c)| c).collect();
            assert_eq!(checked, [Some(true), None, Some(true)], "{:?}", got.findings);
            assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
            assert_eq!(groups(&got.blocks), [group_name(1, 1), group_name(1, 2)]);
            // Written as two blocks of data with no pause between, it plays as it did.
            let back = decode(&got.blocks, loaders);
            assert_eq!(data_of(&back.blocks), data_of(&got.blocks));
        }
    }
    // A first part whose check byte is damaged is read as one block whose check fails.
    let mut damaged = first.clone();
    damaged[20] = 0x88;
    damaged.extend(payload(5, 7));
    let tape = part(&group_name(1, 1), USUAL, &[(damaged.clone(), 8, 1500)]);
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), [(damaged, 8)]);
    assert_eq!(read_by(&got).0, [(8, Some(false))]);
    // A block that opens with 21 bytes whose check holds, 0x00 every one, is no first call: read
    // whole under its own check.
    let mut zeros = vec![0x00; 21];
    zeros.extend(payload(7, 300));
    let zeros = with_parity(&zeros);
    let tape = part(&group_name(1, 1), USUAL, &[(zeros.clone(), 8, 1500)]);
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), [(zeros, 8)]);
    assert_eq!(read_by(&got).0, [(8, Some(true))]);
}

#[test]
fn the_marker_reads_whole_at_each_width_and_the_block_s_check_decides_between_them() {
    // The data's first bit is 0 and its parity byte is odd and not 1, so the 6-bit marker also
    // reads whole on a 5-bit tape, one data bit late, and the 6-bit marker's 7-bit reading of a
    // 7-bit tape's bytes is one early; under either the shifted bytes' XOR fails.
    for m in MARKERS {
        let mut body = payload(4, 400);
        body[0] &= 0x7F;
        let xor = body.iter().fold(0u8, |x, &b| x ^ b);
        body[399] ^= xor ^ 0x55;
        let tape = part(&group_name(1, 1), m, &[(with_parity(&body), 8, 1000)]);
        let got = decode(&tape, Loaders::Only(By::SpeedLock));
        same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{m:?}: {e}"));
        assert_eq!(read_by(&got).0, [(8, Some(true))], "{m:?}");
    }
}

#[test]
fn a_marker_reads_where_a_loader_compares_it_and_not_one_bit_off() {
    // `78h`, `7Ah` and `7Bh` at 7 bits and `CBh` at 8, each a release's loader's compare, read.
    let body = with_parity(&payload(4, 400));
    for m in [
        Marker { seed: 0x02, value: 0x78 },
        Marker { seed: 0x02, value: 0x7A },
        Marker { seed: 0x02, value: 0x7B },
        Marker { seed: 0x01, value: 0xCB },
    ] {
        let tape = part(&group_name(1, 1), m, &[(body.clone(), 8, 1000)]);
        let got = decode(&tape, Loaders::Only(By::SpeedLock));
        same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{m:?}: {e}"));
        assert_eq!(read_by(&got).0, [(8, Some(true))], "{m:?}");
    }
    // `3Dh` at 6 bits is `1Dh` behind one 1 bit more, which the loader that compares `1Dh` reads as
    // `1Eh` and resets on. Its bits with the first data bit read as `7Ah` or `7Bh`, framing the
    // bytes a bit late.
    let late = |data: &[u8]| data.windows(2).fold(0u8, |x, w| x ^ (w[0] << 1 | w[1] >> 7));
    let body = (5..).map(|seed| with_parity(&payload(seed, 400))).find(|d| late(d) != 0).unwrap();
    let tape = part(&group_name(1, 1), Marker { seed: 0x04, value: 0x3D }, &[(body, 8, 1000)]);
    let got = decode(&tape, Loaders::Recognised);
    assert!(read_by(&got).0.is_empty(), "{:?}", got.blocks);
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    assert_eq!(read_by(&got).0, [(8, Some(false))], "{:?}", got.blocks);
}

#[test]
fn a_76h_marker_reads_at_seven_bits_and_a_1dh_part_behind_10_keeps_its_five() {
    // `76h` at 7 bits, a SpeedLock 1 loader's compare, is `1Dh`'s five bits and `10`: each reads
    // whole where the other's tape puts `10` behind `11101`, the bytes two bits off, and the check
    // decides.
    let seventy_six = Marker { seed: 0x02, value: 0x76 };
    assert!(MARKERS.contains(&seventy_six));
    let two_late = |d: &[u8]| d.windows(2).fold(0u8, |x, w| x ^ (w[0] << 2 | w[1] >> 6));
    let two_early = |d: &[u8]| {
        let mut x = d[0] >> 2;
        for w in d.windows(2) {
            x ^= w[0] << 6 | w[1] >> 2;
        }
        x
    };
    let opening = |first: u8, holds: &dyn Fn(&[u8]) -> bool| {
        (40..)
            .map(|seed| {
                let mut b = payload(seed, 300);
                b[0] = first | (b[0] & 0x3F);
                with_parity(&b)
            })
            .find(|d| holds(d))
            .unwrap()
    };
    // A `76h` tape whose bytes open `10`: at 5 bits the bytes read two bits early, their check
    // failing.
    let data = opening(0x80, &|d| two_early(d) != 0);
    let tape = [
        part(&group_name(1, 1), seventy_six, &[(data.clone(), 8, 1500)]),
        part(&group_name(1, 2), seventy_six, &[(block(41, 200), 8, 1000)]),
    ]
    .concat();
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&tape, loaders);
        same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{loaders:?}: {e}"));
        assert_eq!(read_by(&got).0, [(8, Some(true)), (18, Some(true))], "{loaders:?}");
    }
    // A `1Dh` tape whose bytes open `10`: `76h` reads whole behind it, the bytes two bits late, their
    // check failing.
    let data = opening(0x80, &|d| two_late(d) != 0);
    let tape = part(&group_name(1, 1), MARKERS[0], &[(data, 8, 1500)]);
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got).0, [(8, Some(true))]);
}

/// A part as `part` writes one, behind a train of bursts of `counts` halves.
fn part_behind(counts: &[u16], m: Marker, chunks: &[(Vec<u8>, u8, u16)]) -> Vec<Block> {
    clicking(&group_name(1, 1), counts, m, chunks)
}

#[test]
fn the_train_says_which_marker_where_the_check_holds_at_two_widths() {
    // A loader that times every burst by one count compares a marker of 7 bits, one that walks a
    // table of counts one of 6. `1110100` opens with `111010`, so each marker also reads whole at the
    // other's width: the 7-bit one at 6 bits, the 6-bit one at 7 where the first data bit is 0.
    let early = |d: &[u8]| {
        let mut x = d[0] >> 1;
        for w in d.windows(2) {
            x ^= w[0] << 7 | w[1] >> 1;
        }
        x
    };
    let late = |d: &[u8]| d.windows(2).fold(0u8, |x, w| x ^ (w[0] << 1 | w[1] >> 7));
    let body = |seed_from: u64, holds: &dyn Fn(&[u8]) -> bool| {
        (seed_from..)
            .map(|seed| {
                let mut b = payload(seed, 300);
                b[0] &= 0x7F;
                with_parity(&b)
            })
            .find(|d| holds(d))
            .unwrap()
    };
    let seven = body(10, &|d| early(d) == 0);
    let six = body(10, &|d| late(d) == 0);
    for (counts, m, data) in
        [(&[244u16; 4][..], MARKERS[2], seven), (&[228, 218, 216, 220][..], MARKERS[1], six)]
    {
        let tape = part_behind(counts, m, &[(data, 8, 1000)]);
        let got = decode(&tape, Loaders::Only(By::SpeedLock));
        // The bursts of one count are written as a loop: the marker and the bytes are what count.
        let marker_and_data = |blocks: &[Block]| {
            let k = blocks.iter().position(|b| matches!(b.body, Body::PureData { .. })).unwrap();
            (blocks[k - 1].body.clone(), data_of(blocks))
        };
        assert_eq!(marker_and_data(&got.blocks), marker_and_data(&tape), "{m:?}");
        assert_eq!(read_by(&got).0.iter().map(|r| r.1).collect::<Vec<_>>(), [Some(true)], "{m:?}");
    }
}

#[test]
fn a_part_s_check_is_one_parity_over_all_its_blocks_of_data() {
    // A release whose sub-blocks carry no parity of their own: the loader keeps one over the whole
    // chain, and every block of data is checked by it, as one with a parity byte each is.
    let mut chain: Vec<Vec<u8>> = (0..3).map(|k| payload(20 + k, [700, 300, 200][k as usize])).collect();
    let parity = chain.iter().flatten().fold(0u8, |x, &b| x ^ b);
    chain[2].push(parity);
    assert!(chain[..2].iter().all(|c| c.iter().fold(0u8, |x, &b| x ^ b) != 0));
    let chunks: Vec<(Vec<u8>, u8, u16)> =
        chain.iter().enumerate().map(|(k, c)| (c.clone(), 8, if k == 2 { 1000 } else { 0 })).collect();
    let tape: Vec<Block> = [basic(true), part(&group_name(2, 1), USUAL, &chunks)].concat();
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got).0.iter().map(|r| r.1).collect::<Vec<_>>(), [Some(true); 3]);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

#[test]
fn false_starts_in_front_of_a_train_stay_signal() {
    // Bursts each behind an end pair, the next burst straight behind it: at each end pair the
    // loader reads a marker, runs out on the burst behind and searches again. They stay raw signal
    // in front of the part rather than playing as a pause.
    let mut tape = part(&group_name(1, 1), USUAL, &[(block(1, 300), 8, 1000)]);
    let starts: Vec<Block> = [232u16, 232, 232].iter().flat_map(|&c| [tone(c), seq(&[3153, 3153])]).collect();
    tape.splice(1..1, starts);
    let got = decode(&[basic(true), tape].concat(), Loaders::Recognised);
    assert_eq!(read_by(&got).0.iter().map(|r| r.1).collect::<Vec<_>>(), [Some(true)], "{:?}", got.findings);
    let raw = got.blocks.iter().position(|b| matches!(b.body, Body::Csw { .. }));
    let group = got.blocks.iter().position(|b| matches!(b.body, Body::GroupStart { .. }));
    assert!(raw.is_some_and(|r| Some(r + 1) == group), "{:?}", got.blocks);
    assert!(
        !got.findings.iter().any(|f| matches!(f, Finding::Collapsed { pilot: true, .. })),
        "{:?}",
        got.findings
    );
}

#[test]
fn a_part_heard_behind_false_starts_and_not_read_is_said_to_be_lost() {
    // False starts of `n` halves each. At 80 the ROM's leader, which runs from the first through the
    // end pairs to the part's first click, is never whole; from 100 it is, and the ROM reads the clicks,
    // the end pairs and the marker's 1 bits as its pilot and the bytes behind as a block that proves nothing.
    const WRITTEN: [u16; 2] = [3153, 3153];
    let tape = |end: [u16; 2], starts: Option<u16>, data: Vec<u8>| -> Vec<Block> {
        let mut p = part(&group_name(1, 1), USUAL, &[(data, 8, 1000)]);
        let at = p.iter().position(|b| matches!(&b.body, Body::PulseSeq { pulses } if *pulses == WRITTEN));
        p[at.expect("the end pair")] = seq(&end);
        if let Some(n) = starts {
            let s: Vec<Block> = [n; 3].iter().flat_map(|&c| [tone(c), seq(&WRITTEN)]).collect();
            p.splice(1..1, s);
        }
        [basic(false), p].concat()
    };
    // Broken with none in front, it is passed over, as no signature names the loader, and said to be
    // lost.
    let got = decode(&tape(WRITTEN, None, flipped(block(1, 300))), Loaders::Recognised);
    assert!(checks(&got).is_empty(), "{:?}", got.findings);
    assert!(lost_train(&got), "{:?}", got.findings);
    // Either way the part is the same, and so is what is said of it; so too where the recording
    // shortened the part's own end pair (`end`) to a click's length.
    for (n, end) in [80, 100, 160, 232, 300].into_iter().flat_map(|n| [(n, WRITTEN), (n, [3132, 966])]) {
        let what = format!("{n} halves, the end pair {end:?}");
        // The part whole behind the false starts is read.
        let got = decode(&tape(end, Some(n), block(1, 300)), Loaders::Recognised);
        assert_eq!(checks(&got), [Some(true)], "{what}: {:?}", got.findings);
        // Broken behind them, it is passed over and kept as raw signal, and no reading of its pulses
        // by the ROM or by timings measured from them is written in its place.
        let got = decode(&tape(end, Some(n), flipped(block(1, 300))), Loaders::Recognised);
        assert!(checks(&got).is_empty() && groups(&got.blocks).is_empty(), "{what}: {:?}", got.findings);
        assert!(
            got.findings.iter().any(|f| matches!(f, Finding::RawSignal { .. })),
            "{what}: {:?}",
            got.findings
        );
        assert!(lost_train(&got), "{what}: the train heard and not read is said: {:?}", got.findings);
        assert!(
            !got.findings.iter().any(|f| matches!(f, Finding::Measured { .. })),
            "{what}: {:?}",
            got.findings
        );
        let read = |b: &&Block| matches!(b.body, Body::Standard { .. } | Body::Turbo { .. });
        assert_eq!(
            got.blocks.iter().filter(read).count(),
            2,
            "{what}: the BASIC loader alone: {:?}",
            got.blocks
        );
    }
}

// ---- SpeedLock 2 --------------------------------------------------------------------------

/// A SpeedLock 2 tape: the bootstrap, then a block of a loading screen and two sub-blocks
/// chained behind mid-syncs.
fn sl2_tape() -> Vec<Block> {
    let chain = [(block(5, 6912), 8, 0), (block(6, 512), 8, 0), (block(7, 256), 8, 1000)];
    [
        basic(true),
        part(&group_name(2, 1), USUAL, &[(block(1, 256), 8, 1500)]),
        part(&group_name(2, 2), USUAL, &chain),
    ]
    .concat()
}

#[test]
fn a_speedlock_2_part_chains_sub_blocks_behind_mid_syncs() {
    let tape = sl2_tape();
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    let (read, named) = read_by(&got);
    assert_eq!(read, [(10, Some(true)), (20, Some(true)), (22, Some(true)), (24, Some(true))]);
    assert_eq!(named, [(1, Signature::SpeedLock)]);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    // A sub-block whose check fails is written as read, and the chain goes on behind it.
    let mut broken = tape.clone();
    if let Body::PureData { data, .. } = &mut broken[22].body {
        data[7] ^= 0x01;
    }
    let got = decode(&broken, Loaders::Recognised);
    same_tape(&got.blocks, &broken, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got).0, [(10, Some(true)), (20, Some(true)), (22, Some(false)), (24, Some(true))]);
    assert!(got.findings.contains(&Finding::BadChecksum { block: 22 }), "{:?}", got.findings);
}

#[test]
fn the_sample_tape_decodes_back_whole() {
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (SpeedLock 2).tzx").unwrap();
    let tape = parse_tzx(&bytes).unwrap().blocks;
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&tape, loaders);
        assert_eq!(data_of(&got.blocks), data_of(&tape), "{loaders:?}");
        assert_eq!(groups(&got.blocks), groups(&tape));
        assert_eq!(read_by(&got).0.len(), 4);
        assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    }
}

#[test]
fn a_train_whose_bursts_repeat_is_written_in_a_loop() {
    // Seven bursts, 212 and 220 halves turn about: the first outside the loop, three cycles of
    // the two behind their clicks inside it.
    let (tape, want) = seven_bursts();
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    assert_eq!(&got.blocks[..want.len()], &want[..]);
    assert_eq!(data_of(&got.blocks), data_of(&tape));
}

// ---- the train's end on a damaged recording ---------------------------------------------

/// The pulses of `tape`, with the first pulse of `t` T-states and the ones behind it changed by
/// `by`.
fn moved(tape: &[Block], t: u64, by: &[i64]) -> Vec<tapeti_decode::pulses::Pulse> {
    let mut l = lengths(&of_blocks(tape).unwrap());
    let at = l.iter().position(|&x| x == t).expect("the pulse");
    for (k, d) in by.iter().enumerate() {
        l[at + k] = (l[at + k] as i64 + d) as u64;
    }
    pulses(&l)
}

#[test]
fn a_closing_pair_measuring_click_length_is_the_end_behind_two_bursts_and_no_train_behind_one() {
    let tape = part(&group_name(1, 1), USUAL, &[(block(1, 300), 8, 1000)]);
    // The end pair's second half shortened to 966 T: the pair sums inside the click's bound.
    let got = decode_on(&moved(&tape, 3153, &[-21, -2187]), Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), data_of(&tape), "{:?}", got.findings);
    assert_eq!(read_by(&got).0, [(8, Some(true))]);
    // One burst, then such a pair: a ROM block's pilot and sync, which no marker follows.
    let lone: Vec<Block> = [vec![Block::new(Body::GroupStart { name: group_name(1, 1) })], train(&[220])]
        .concat()
        .into_iter()
        .chain([marker(USUAL), pure_data(block(1, 300), 8, 1000), Block::new(Body::GroupEnd)])
        .collect();
    let got = decode_on(&moved(&lone, 3153, &[-21, -2187]), Loaders::Only(By::SpeedLock));
    assert!(no_part(&got), "{:?}", got.blocks);
    // Left whole, a lone burst's train reads: a recording that starts inside the train.
    let got = decode(&lone, Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), data_of(&lone), "{:?}", got.findings);
}

#[test]
fn a_click_pair_of_590_t_is_a_click_as_the_loop_sees_both_its_edges_at_every_phase() {
    // The first click's halves shortened to 295 T: the loop's first read for the pair comes 518
    // to 571 T behind the burst's last edge, before the second edge at 590 T, so it is a click:
    // the train holds all three bursts, the click written as every click is.
    let tape = part(&group_name(1, 1), USUAL, &[(block(1, 300), 8, 1000)]);
    let got = decode_on(&moved(&tape, 715, &[-420, -420]), Loaders::Only(By::SpeedLock));
    let want =
        [Block::new(Body::GroupStart { name: group_name(1, 1) }), tone(212), seq(&[715, 715]), tone(220)];
    assert_eq!(&got.blocks[..want.len()], &want[..], "{:?}", got.findings);
    assert_eq!(data_of(&got.blocks), data_of(&tape));
}

/// A part whose train is seven bursts, 212 and 220 halves turn about, and what a decode writes
/// of its train.
fn seven_bursts() -> (Vec<Block>, [Block; 9]) {
    let mut tape = vec![Block::new(Body::GroupStart { name: group_name(1, 1) })];
    tape.extend(train(&[212, 220, 212, 220, 212, 220, 212]));
    tape.extend([marker(USUAL), pure_data(block(1, 100), 8, 1000), Block::new(Body::GroupEnd)]);
    let want = [
        Block::new(Body::GroupStart { name: group_name(1, 1) }),
        tone(212),
        Block::new(Body::LoopStart { count: 3 }),
        seq(&[715, 715]),
        tone(220),
        seq(&[715, 715]),
        tone(212),
        Block::new(Body::LoopEnd),
        seq(&[3153, 3153]),
    ];
    (tape, want)
}

#[test]
fn a_train_holds_every_click_where_the_pilot_pair_in_front_shortens_and_the_half_behind_lengthens() {
    // As a tape's low-frequency loss leaves them: the pilot pair in front of each click 650 T
    // short (15%, its second half under the pace), the click's second half 320 T long, and the
    // pilot half behind 340 T long (over the pace). The burst loop counts every one of them.
    let (tape, want) = seven_bursts();
    let mut l = lengths(&of_blocks(&tape).unwrap());
    for k in 2..l.len() - 3 {
        if l[k] == 715 && l[k + 1] == 715 && l[k - 1] == 2168 {
            l[k - 2] -= 300;
            l[k - 1] -= 350;
            l[k + 1] += 320;
            l[k + 2] += 340;
        }
    }
    let got = decode_on(&pulses(&l), Loaders::Only(By::SpeedLock));
    assert_eq!(&got.blocks[..want.len()], &want[..], "{:?}", got.findings);
    assert_eq!(data_of(&got.blocks), data_of(&tape));
}

#[test]
fn a_train_holds_every_click_where_its_first_half_lengthens_and_its_second_shortens() {
    // The other shape the loss leaves: each click's first half 380 T long, past what the burst
    // loop counts as too short, and its second 220 T short.
    let (tape, want) = seven_bursts();
    let mut l = lengths(&of_blocks(&tape).unwrap());
    for k in 1..l.len() - 1 {
        if l[k] == 715 && l[k + 1] == 715 && l[k - 1] == 2168 {
            l[k] += 380;
            l[k + 1] -= 220;
        }
    }
    let got = decode_on(&pulses(&l), Loaders::Only(By::SpeedLock));
    assert_eq!(&got.blocks[..want.len()], &want[..], "{:?}", got.findings);
    assert_eq!(data_of(&got.blocks), data_of(&tape));
}

#[test]
fn a_train_whose_pilot_has_one_kind_of_edge_late_reads_whole() {
    // Every pilot half 330 T long and short in turn, 15% either way: each pair holds its sum.
    let (tape, want) = seven_bursts();
    let mut l = lengths(&of_blocks(&tape).unwrap());
    let mut late = true;
    for x in l.iter_mut().filter(|x| **x == 2168) {
        *x = if late { 2498 } else { 1838 };
        late = !late;
    }
    let got = decode_on(&pulses(&l), Loaders::Only(By::SpeedLock));
    assert_eq!(&got.blocks[..want.len()], &want[..], "{:?}", got.findings);
    assert_eq!(data_of(&got.blocks), data_of(&tape));
}

#[test]
fn an_edge_moved_into_the_end_pair_leaves_the_bytes_as_written() {
    // The last pilot half lengthened and the end's first half shortened by the same edge, then
    // the second a little short and the marker's first half with it: the block read one bit
    // late would still XOR to 0, so the bytes are what is asserted.
    let tape = part(&group_name(1, 1), USUAL, &[(block(8, 300), 8, 1000)]);
    for by in [[405, -163, -5, -189], [300, -300, 0, 0], [-200, 200, 0, 0], [660, -660, 0, 0]] {
        let mut l = lengths(&of_blocks(&tape).unwrap());
        let at = l.iter().position(|&x| x == 3153).expect("the end pair");
        for (k, d) in by.iter().enumerate() {
            let i = at - 1 + k;
            l[i] = (l[i] as i64 + d) as u64;
        }
        let got = decode_on(&pulses(&l), Loaders::Only(By::SpeedLock));
        assert_eq!(data_of(&got.blocks), data_of(&tape), "moved by {by:?}: {:?}", got.findings);
        assert_eq!(read_by(&got).0, [(8, Some(true))], "moved by {by:?}");
    }
}

/// The pulses of `tape` with a lobe lost in its first block of data: three half-waves merged into
/// one where a 0 bit meets a 1, the 1's second half and the 0 bit behind it where `behind`, else
/// the 0 bit and the 1's first half behind it.
fn lobe_lost(tape: &[Block], behind: bool) -> Vec<tapeti_decode::pulses::Pulse> {
    let mut l = lengths(&of_blocks(tape).unwrap());
    // The data begin behind the end pair and the marker's twelve halves.
    let data = l.iter().position(|&x| x == 3153).expect("the end pair") + 2 + 12;
    let want: [u64; 4] = if behind { [1129, 1129, 564, 564] } else { [564, 564, 1129, 1129] };
    // Some way into the block, on a bit boundary.
    let k = (data + 400..l.len() - 4).step_by(2).find(|&k| l[k..k + 4] == want).expect("such bits");
    let at = if behind { k + 1 } else { k };
    let merged = l[at] + l[at + 1] + l[at + 2];
    l.splice(at..at + 3, [merged]);
    pulses(&l)
}

#[test]
fn a_0_bit_merged_by_a_lost_lobe_into_the_1_beside_it_is_read_split_where_the_check_then_holds() {
    let tape = part(&group_name(1, 1), USUAL, &[(block(3, 300), 8, 1000)]);
    for behind in [true, false] {
        let got = decode_on(&lobe_lost(&tape, behind), Loaders::Only(By::SpeedLock));
        assert_eq!(data_of(&got.blocks), data_of(&tape), "behind {behind}: {:?}", got.findings);
        assert_eq!(read_by(&got).0, [(8, Some(true))], "behind {behind}");
        assert!(
            got.findings.contains(&Finding::LostLobe { block: 8, checksum: true, disputed: false }),
            "{:?}",
            got.findings
        );
    }
}

#[test]
fn every_half_too_long_for_one_is_read_split_at_once_where_more_lobes_are_lost_than_are_tried_alone() {
    // Five lobes lost in one part, more than are tried one at a time, each merging a 0 bit into
    // the half of the 1 beside it, behind it and in front by turns. Each merged half comes out 15%
    // short, as a recording that runs short over the gap leaves it.
    let tape = part(&group_name(1, 1), USUAL, &[(block(3, 600), 8, 1000)]);
    let mut l = lengths(&of_blocks(&tape).unwrap());
    let data = l.iter().position(|&x| x == 3153).expect("the end pair") + 2 + 12;
    for n in 0..5 {
        let behind = n % 2 == 0;
        let want: [u64; 4] = if behind { [1129, 1129, 564, 564] } else { [564, 564, 1129, 1129] };
        // Some way apart, each on a bit boundary: a merge takes two halves, which keeps them so.
        let from = data + 400 + 1800 * n;
        let k = (from..l.len() - 4).step_by(2).find(|&k| l[k..k + 4] == want).expect("such bits");
        let at = if behind { k + 1 } else { k };
        let merged = (l[at] + l[at + 1] + l[at + 2]) * 85 / 100;
        l.splice(at..at + 3, [merged]);
    }
    let got = decode_on(&pulses(&l), Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), data_of(&tape), "{:?}", got.findings);
    assert_eq!(read_by(&got).0, [(8, Some(true))]);
    assert!(
        got.findings.contains(&Finding::LostLobe { block: 8, checksum: true, disputed: false }),
        "{:?}",
        got.findings
    );
}

/// A SpeedLock 2 part of three sub-blocks chained behind mid-syncs, each with its own parity byte:
/// blocks of data 8, 10 and 12.
fn chained() -> Vec<Block> {
    let chain = [(block(5, 6912), 8, 0), (block(6, 512), 8, 0), (block(7, 256), 8, 1000)];
    part(&group_name(2, 1), USUAL, &chain)
}

/// The mid-sync's halves, as lengths.
fn mid_sync_lengths() -> Vec<u64> {
    lengths(&of_blocks(&[mid_sync()]).unwrap())
}

#[test]
fn a_lobe_lost_in_the_first_sub_block_of_a_chained_part_is_read_split_and_the_chain_goes_on() {
    let tape = chained();
    let whole = decode(&tape, Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&whole.blocks), data_of(&tape), "{:?}", whole.findings);
    assert_eq!(read_by(&whole).0, [(8, Some(true)), (10, Some(true)), (12, Some(true))]);
    // Three half-waves merged into one where a 0 bit meets a 1, as `lobe_lost` merges them, some
    // way into the first sub-block.
    let l = lengths(&of_blocks(&tape).unwrap());
    let data = l.iter().position(|&x| x == 3153).expect("the end pair") + 2 + 2 * USUAL.width() as usize;
    let mid = mid_sync_lengths();
    let first_mid =
        (data..l.len() - mid.len()).find(|&k| l[k..k + mid.len()] == mid[..]).expect("a mid-sync");
    for behind in [true, false] {
        let want: [u64; 4] = if behind { [1129, 1129, 564, 564] } else { [564, 564, 1129, 1129] };
        let k = (data + 400..l.len() - 4).step_by(2).find(|&k| l[k..k + 4] == want).expect("such bits");
        let at = if behind { k + 1 } else { k };
        assert!(at + 3 < first_mid, "the lobe lies in the first sub-block");
        let mut lost = l.clone();
        let merged = lost[at] + lost[at + 1] + lost[at + 2];
        lost.splice(at..at + 3, [merged]);
        let got = decode_on(&pulses(&lost), Loaders::Only(By::SpeedLock));
        assert_eq!(data_of(&got.blocks), data_of(&tape), "behind {behind}: {:?}", got.findings);
        assert_eq!(read_by(&got).0, [(8, Some(true)), (10, Some(true)), (12, Some(true))], "behind {behind}");
        assert!(
            got.findings.contains(&Finding::LostLobe { block: 8, checksum: true, disputed: false }),
            "behind {behind}: {:?}",
            got.findings
        );
    }
}

#[test]
fn a_chained_part_cut_two_bytes_into_its_last_sub_block_is_not_read_as_whole() {
    let tape = chained();
    let l = lengths(&of_blocks(&tape).unwrap());
    let whole = decode_on(&pulses(&l), Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&whole.blocks), data_of(&tape), "{:?}", whole.findings);
    assert_eq!(read_by(&whole).0, [(8, Some(true)), (10, Some(true)), (12, Some(true))]);
    assert!(!whole.findings.iter().any(Finding::is_problem), "{:?}", whole.findings);
    // The recording ends 38 pulses behind the last mid-sync, two bytes and three bits into the last
    // sub-block's 257; the bytes behind a mid-sync are a sub-block the loader asked for, not bytes
    // its saver wrote past those it checks.
    let mid = mid_sync_lengths();
    let last_mid =
        (0..l.len() - mid.len()).rev().find(|&k| l[k..k + mid.len()] == mid[..]).expect("a mid-sync");
    for behind in [16, 32, 38] {
        let got = decode_on(&pulses(&l[..last_mid + mid.len() + behind]), Loaders::Only(By::SpeedLock));
        let last = read_by(&got).0.last().copied();
        assert!(
            got.findings.iter().any(Finding::is_problem) && last.is_some_and(|(_, c)| c == Some(false)),
            "{behind} pulses of the last sub-block: {:?}",
            got.findings
        );
    }
}

/// A small deterministic generator for the cases.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[test]
fn a_lost_lobe_repair_holds_by_chance_on_a_failing_part_once_in_256_for_each_marker() {
    // Parts whose parity byte is wrong, with one half-wave too long for one half put somewhere in their
    // bytes: no split of it can make the check hold but by chance. The part is read again under each
    // marker that reads whole, three widths here as the data's first bits allow.
    const CASES: usize = 2000;
    let mut rng = Rng(0x5EED_1234);
    let (mut hits, mut repaired) = (0, 0);
    for case in 0..CASES {
        let len = 24 + rng.below(40) as usize;
        let mut data = block(1000 + case as u64, len);
        *data.last_mut().unwrap() ^= 1 + rng.below(255) as u8;
        let tape = part(&group_name(1, 1), USUAL, &[(data, 8, 1000)]);
        let mut l = lengths(&of_blocks(&tape).unwrap());
        let start = l.iter().position(|&x| x == 3153).expect("the end pair") + 2 + 2 * USUAL.width() as usize;
        l.insert(start + 16 + rng.below(16 * (len as u64 - 1)) as usize, 2250 + rng.below(101));
        let got = decode_on(&pulses(&l), Loaders::Only(By::SpeedLock));
        let lobe = got.findings.iter().any(|f| matches!(f, Finding::LostLobe { .. }));
        repaired += usize::from(lobe);
        let checks = checks(&got);
        if lobe
            && !checks.is_empty()
            && checks.iter().all(|&c| c == Some(true))
            && data_of(&got.blocks) != data_of(&tape)
        {
            hits += 1;
        }
    }
    println!("chance repairs: {hits} of {CASES}; LostLobe said on {repaired}");
    // The check must come out clean at the end of the bytes under the marker: taking the two bytes
    // behind as well, as an unsplit reading does, lets more than twice as many through.
    assert!(hits <= 3 * CASES / 256, "{hits} of {CASES} failing parts read as repaired");
}

#[test]
fn a_pair_the_data_loop_reads_as_a_1_past_the_saved_1_is_one() {
    // A 1 bit's pair stretched to 3,600 T, as a dropout does: the loop reads a 1 there, since it
    // runs out only past 3,801 T, and the block on behind it.
    let tape = part(&group_name(1, 1), USUAL, &[(block(3, 300), 8, 1000)]);
    let mut l = lengths(&of_blocks(&tape).unwrap());
    let at = l.iter().position(|&x| x == 3153).expect("the end pair") + 2 + 2 * USUAL.width() as usize;
    let one = (at + 200..).step_by(2).find(|&i| l[i] == 1129 && l[i + 1] == 1129).expect("a 1 bit");
    l[one..one + 2].copy_from_slice(&[1800, 1800]);
    let got = decode_on(&pulses(&l), Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), data_of(&tape), "{:?}", got.findings);
    assert_eq!(read_by(&got).0, [(8, Some(true))]);
}

#[test]
fn a_part_s_end_is_framed_behind_the_count_the_part_in_front_was_read_at() {
    // Two parts of one program behind one-count trains of 220 halves. The second's marker as
    // written is no loader's, but framed one half early, behind a last burst of 219 halves, its
    // pairs read `74h`.
    let one_count = MARKERS[2];
    let off: [u16; 13] = [564, 1129, 1129, 1129, 1129, 564, 564, 1129, 1129, 564, 564, 564, 564];
    let mut bytes = payload(4, 300);
    bytes[0] = 0xFF;
    let mut second = vec![Block::new(Body::GroupStart { name: group_name(1, 2) })];
    second.extend(train(&[220, 220, 220]));
    second.extend([seq(&off), pure_data(with_parity(&bytes), 8, 1000), Block::new(Body::GroupEnd)]);
    let first = part_behind(&[220, 220, 220], one_count, &[(block(3, 200), 8, 1500)]);
    let tape = [first.clone(), second].concat();
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    assert_eq!(groups(&got.blocks), groups(&first), "{:?}", got.findings);
    assert_eq!(data_of(&got.blocks), data_of(&first));
    // Alone, with no part in front to give the count, the framing one half early is read.
    let alone = decode(&tape[first.len()..], Loaders::Only(By::SpeedLock));
    assert_eq!(groups(&alone.blocks).len(), 1, "{:?}", alone.findings);
    assert_eq!(read_by(&alone).0.len(), 1);
}

#[test]
fn a_part_s_marker_is_the_one_the_part_in_front_was_read_with() {
    // Two parts of one program behind trains of a table's counts, both behind `1Dh` at 5 bits. The
    // second's bytes open with a 0 bit, so `111010`, `3Ah` at 6, reads whole there too, the bytes a
    // bit late, and its check fails at both widths, as a part through lost lobes does.
    let counts = [228u16, 218, 216, 220];
    let five = MARKERS[0];
    let late = |d: &[u8]| d.windows(2).fold(0u8, |x, w| x ^ (w[0] << 1 | w[1] >> 7));
    let failing = (30..)
        .map(|seed| {
            let mut b = payload(seed, 300);
            b[0] &= 0x7F;
            b
        })
        .find(|d| d.iter().fold(0u8, |x, &b| x ^ b) != 0 && late(d) != 0)
        .unwrap();
    let mut first_bytes = block(3, 200);
    first_bytes[0] = 0xFF;
    let first_bytes = with_parity(&first_bytes[..199]);
    let first = part_behind(&counts, five, &[(first_bytes, 8, 1500)]);
    let second = part_behind(&counts, five, &[(failing, 8, 1000)]);
    let tape = [first, second.clone()].concat();
    let markers = |blocks: &[Block]| -> Vec<Body> {
        (1..blocks.len())
            .filter(|&k| matches!(blocks[k].body, Body::PureData { .. }))
            .map(|k| blocks[k - 1].body.clone())
            .collect()
    };
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    assert_eq!(markers(&got.blocks), markers(&tape), "{:?}", got.findings);
    assert_eq!(data_of(&got.blocks), data_of(&tape));
    // Alone, with no part in front to give the marker, the train's order reads 6 bits.
    let alone = decode(&second, Loaders::Only(By::SpeedLock));
    assert_eq!(markers(&alone.blocks), [marker(USUAL).body], "{:?}", alone.findings);
}

#[test]
fn a_part_behind_a_last_burst_of_an_odd_count_is_read_and_proves_nothing() {
    // No loader's count is odd: a last burst of 211 halves is a burst that lost one, or an end
    // pair framed a half off, under which a check over bytes a bit off holds half the time. The
    // part is still read, every byte, and its check is said to fail.
    let tape = part_behind(&[212, 220, 211], USUAL, &[(block(3, 300), 8, 1000)]);
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), data_of(&tape), "{:?}", got.findings);
    assert_eq!(read_by(&got).0, [(8, Some(false))], "{:?}", got.findings);
    // At an even count it proves itself.
    let tape = part_behind(&[212, 220, 212], USUAL, &[(block(3, 300), 8, 1000)]);
    assert_eq!(read_by(&decode(&tape, Loaders::Only(By::SpeedLock))).0, [(8, Some(true))]);
}

#[test]
fn a_part_behind_one_whose_last_burst_was_odd_is_read_at_its_own_count() {
    let tape = |first: &[u16]| -> Vec<Block> {
        [
            clicking(&group_name(1, 1), first, USUAL, &[(block(3, 300), 8, 1500)]),
            clicking(&group_name(1, 2), &[212, 220, 212], USUAL, &[(block(4, 300), 8, 1000)]),
        ]
        .concat()
    };
    // Both parts behind an even last burst.
    let even = tape(&[212, 220, 212]);
    let got = decode(&even, Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), data_of(&even));
    assert_eq!(checks(&got), [Some(true), Some(true)], "{:?}", got.findings);
    // The first part's last burst 211 halves: its count is no loader's, and says nothing of the next.
    let odd = tape(&[212, 220, 211]);
    let got = decode(&odd, Loaders::Only(By::SpeedLock));
    assert_eq!(groups(&got.blocks), [group_name(1, 1), group_name(1, 2)], "{:?}", got.findings);
    assert_eq!(data_of(&got.blocks).last(), data_of(&odd).last());
    assert_eq!(checks(&got).last(), Some(&Some(true)), "{:?}", got.findings);
}

#[test]
fn a_part_behind_one_whose_check_failed_is_read_under_its_own_marker() {
    let counts = [228u16, 218, 216, 220];
    let five = MARKERS[0];
    let late = |d: &[u8]| d.windows(2).fold(0u8, |x, w| x ^ (w[0] << 1 | w[1] >> 7));
    // Blocks opening with a 0 bit, so that `3Ah` at 6 bits reads whole behind `1Dh` too, the bytes a
    // bit late and their check failing there.
    let opening_0 = |from: u64| {
        (from..)
            .map(|seed| {
                let mut b = payload(seed, 300);
                b[0] &= 0x7F;
                with_parity(&b)
            })
            .find(|d| late(d) != 0 && late(&flipped(d.clone())) != 0)
            .unwrap()
    };
    let first = opening_0(30);
    let second = opening_0(60);
    let tape = |first: Vec<u8>| -> Vec<Block> {
        [
            clicking(&group_name(1, 1), &counts, five, &[(first, 8, 1500)]),
            clicking(&group_name(1, 2), &counts, five, &[(second.clone(), 8, 1000)]),
        ]
        .concat()
    };
    // Both parts whole.
    let whole = tape(first.clone());
    let got = decode(&whole, Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), data_of(&whole), "{:?}", got.findings);
    assert_eq!(checks(&got), [Some(true), Some(true)]);
    // The first part damaged: the marker it was read with proved nothing, and the second is read
    // under the one its own check holds behind.
    let damaged = tape(flipped(first));
    let got = decode(&damaged, Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks).last(), Some(&(second.clone(), 8)), "{:?}", got.findings);
    assert_eq!(checks(&got).last(), Some(&Some(true)), "{:?}", got.findings);
}

// ---- the traps ----------------------------------------------------------------------------

#[test]
fn a_rom_block_of_ff_runs_with_zeros_between_is_no_train() {
    // Its 1 bits run as pilot at 0.79 of the speed and each 0 bit's pair is click-length.
    let mut data = vec![0xFF];
    for _ in 0..40 {
        data.extend([0xFF; 40]);
        data.push(0x00);
        data.extend([0xFF; 40]);
        data.push(0x7F);
    }
    let data = checksummed(data);
    let tape = vec![header(3, "FILL", data.len() - 2), standard(data, 1000)];
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&tape, loaders);
        same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{loaders:?}: {e}"));
        assert!(no_part(&got), "{loaders:?}: {:?}", got.findings);
    }
}

/// `len` bytes under `flag`, the ROM's checksum last.
fn rom_data(flag: u8, seed: u64, len: usize) -> Vec<u8> {
    let mut d = vec![flag];
    d.extend(payload(seed, len - 2));
    checksummed(d)
}

/// `data` as the ROM's saver writes it behind a pilot of `pilot` half-waves, with 200 more in
/// front of that and, where `parted`, a pair of a click's length between the two: a dropout's two
/// short halves, with a whole pilot behind them.
fn rom_block(data: &[u8], pilot: u16, parted: bool) -> Vec<Block> {
    let mut out = vec![tone(200)];
    if parted {
        out.push(seq(&[715, 715]));
    }
    out.extend([tone(pilot), seq(&[667, 735])]);
    out.push(Block::new(Body::PureData {
        zero: 855,
        one: 1710,
        used_bits: 8,
        pause: 1000,
        data: data.to_vec(),
    }));
    out
}

/// The decode of `tape` as a recording at 44.1 kHz holds it, each edge on the nearest sample.
fn decode_sampled(tape: &[Block]) -> Decoded {
    let q = 3_500_000.0 / 44_100.0;
    let (mut t, mut last, mut runs) = (0.0, 0i64, Vec::new());
    for p in of_blocks(tape).unwrap() {
        t += p.tstates;
        let edge = (t / q).round() as i64;
        if edge > last {
            runs.push((edge - last) as u32);
            last = edge;
        }
    }
    decode_pulses_as(
        Loaders::Recognised,
        &from_runs(&runs, 44_100),
        44_100,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap()
}

/// Whether `got` holds `data` as a standard block.
fn standard_read(got: &Decoded, data: &[u8]) -> bool {
    got.blocks.iter().any(|b| matches!(&b.body, Body::Standard { data: d, .. } if d == data))
}

#[test]
fn a_rom_pilot_parted_by_a_pair_of_a_click_s_length_is_no_train_on_a_44_1_khz_grid() {
    // A Spectrum loads the block, a whole pilot behind the pair: 40 bytes under flag C0h, whose checksum
    // holds and proves no more. The two pieces of pilot are bursts either side of a click and the sync
    // pair is of a click's length with no burst behind it, but the second holds more halves than a burst.
    let data = rom_data(0xC0, 7, 40);
    // The clicking loop's threshold lies 2.5% under the ROM's 0 pair, so wherever the grid shortens a 0
    // bit's pair the block's first bits read as a marker: forty places of the block against the grid, a
    // first pilot half 13 T longer each time.
    for k in 0..40 {
        let tape = [basic(false), vec![seq(&[2168 + 13 * k])], rom_block(&data, 3223, true)].concat();
        let got = decode_sampled(&tape);
        assert!(standard_read(&got, &data), "{k}: {:?}", got.findings);
        assert!(no_part(&got) && !lost_train(&got), "{k}: {:?}", got.findings);
    }
}

#[test]
fn a_rom_pilot_parted_by_a_pair_of_a_click_s_length_is_no_train_under_jitter() {
    // The same with every edge up to 30 T off: 100 bytes under flag 00h that are no header.
    for seed in 0..60 {
        let data = rom_data(0x00, seed, 100);
        let tape = [basic(false), rom_block(&data, 3223, true)].concat();
        let got = decode_on(&common::jitter(&of_blocks(&tape).unwrap(), 30.0, seed), Loaders::Recognised);
        assert!(standard_read(&got, &data), "{seed}: {:?}", got.findings);
        assert!(no_part(&got) && !lost_train(&got), "{seed}: {:?}", got.findings);
    }
}

#[test]
fn a_rom_block_whose_checksum_holds_reads_behind_a_pair_its_sync_loop_takes_as_pilot_late_in_its_pilot() {
    // 3,000 halves of pilot, a pair of 1,300 T halves, a burst's count more, the sync, 40 bytes under
    // flag C0h. The ROM's leader has counted its pairs by then and its sync loop takes each of the two
    // halves as more pilot, so a Spectrum loads the block.
    assert!(ROM.pilot_pulse(1300.0) && !ROM.pilot_pulse(715.0));
    let data = rom_data(0xC0, 7, 40);
    // The pair lies inside a click's bounds and the piece behind it holds a count a loader's burst may,
    // so the pulses do not tell this from a train whose end pair the recording shortened to a click's
    // length, and wherever the grid shortens a 0 bit's pair the part is heard.
    for behind in [40, 100, 150, 200, 210, 222, 223, 232, 256] {
        for k in 0..40 {
            let block = [
                vec![seq(&[2168 + 13 * k]), tone(3000), seq(&[1300, 1300]), tone(behind), seq(&[667, 735])],
                vec![Block::new(Body::PureData {
                    zero: 855,
                    one: 1710,
                    used_bits: 8,
                    pause: 1000,
                    data: data.clone(),
                })],
            ]
            .concat();
            let got = decode_sampled(&[basic(false), block].concat());
            // The part's check fails, or at a place in fifty holds by chance, clean at one of its last
            // bytes under one of the markers; the ROM's reading stands over such a part either way.
            assert!(standard_read(&got, &data), "{behind} halves, {k}: {:?}", got.findings);
            assert!(no_part(&got) && !lost_train(&got), "{behind} halves, {k}: {:?}", got.findings);
        }
    }
}

#[test]
fn a_rom_block_reads_behind_a_whole_pilot_and_one_that_proves_itself_past_chance_behind_a_parted_one() {
    // What the two tests above turn on: the pair in the pilot, and a checksum that proves no more
    // than itself. With the pilot whole the same blocks read, and behind the pair so do 100 bytes
    // under flag C0h and 40 under FFh.
    let data = rom_data(0xC0, 7, 40);
    for k in 0..40 {
        let tape = [basic(false), vec![seq(&[2168 + 13 * k])], rom_block(&data, 3223, false)].concat();
        let got = decode_sampled(&tape);
        assert!(standard_read(&got, &data), "the pilot whole, {k}: {:?}", got.findings);
        for long in [rom_data(0xC0, 7, 100), rom_data(0xFF, 7, 40)] {
            let tape = [basic(false), vec![seq(&[2168 + 13 * k])], rom_block(&long, 3223, true)].concat();
            let got = decode_sampled(&tape);
            assert!(standard_read(&got, &long), "flag {:02X}, {k}: {:?}", long[0], got.findings);
        }
    }
    for seed in 0..60 {
        let data = rom_data(0x00, seed, 100);
        let tape = [basic(false), rom_block(&data, 3223, false)].concat();
        let got = decode_on(&common::jitter(&of_blocks(&tape).unwrap(), 30.0, seed), Loaders::Recognised);
        assert!(standard_read(&got, &data), "the pilot whole, {seed}: {:?}", got.findings);
    }
}

/// A decryption stage as raw signal: tone runs of five pitches, 40 halves each.
fn stage() -> Vec<Block> {
    [3000, 1500, 2500, 800, 3000]
        .into_iter()
        .map(|t| Block::new(Body::PureTone { pulse_len: t, count: 40 }))
        .collect()
}

#[test]
fn tone_runs_in_front_of_a_rom_block_make_no_train_and_in_front_of_a_part_name_version_3() {
    let rom: Vec<Block> =
        [stage(), vec![header(3, "CODE", 500), standard(checksummed(payload(3, 501)), 1000)]].concat();
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&rom, loaders);
        assert!(no_part(&got), "{loaders:?}: {:?}", got.findings);
        assert_eq!(data_of(&got.blocks), []);
        assert!(matches!(&got.blocks.last().unwrap().body, Body::Standard { .. }), "{:?}", got.blocks);
    }
    // The stage in front of a part names it SpeedLock 3, every part of the tape with it; the
    // stage itself stays raw signal, written as it was heard.
    let tape: Vec<Block> =
        [basic(true), sl1_parts(3)[..11].to_vec(), stage(), sl1_parts(3)[11..].to_vec()].concat();
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [group_name(3, 1), group_name(3, 2)], "{:?}", got.findings);
    assert_eq!(data_of(&got.blocks), data_of(&tape));
    assert!(got.blocks.iter().any(|b| matches!(b.body, Body::Csw { .. })), "{:?}", got.blocks);
}

#[test]
fn a_clicking_part_passed_over_in_front_names_no_stage() {
    let game = |first: u8| {
        let mut g = payload(2, 1000);
        g[0] = first;
        with_parity(&g)
    };
    let block_1 = |ff: bool| {
        let mut b = payload(1, 256);
        if ff {
            b[..4].fill(0xFF);
        }
        with_parity(&b)
    };
    let tape = |b1: Vec<u8>| -> Vec<Block> {
        [
            basic(false),
            part(&group_name(1, 1), USUAL, &[(b1, 8, 1500)]),
            part(&group_name(1, 2), USUAL, &[(game(0x00), 8, 1000)]),
        ]
        .concat()
    };
    // Both parts whole, Block 1 opening `FF FF FF FF`; Block 1 broken, opening otherwise.
    let got = decode(&tape(block_1(true)), Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [group_name(1, 1), group_name(1, 2)], "{:?}", got.findings);
    let got = decode(&tape(flipped(block_1(false))), Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [group_name(1, 1)], "{:?}", got.findings);
    assert_eq!(checks(&got), [Some(true)]);
    // Block 1 broken, opening `FF FF FF FF`: 32 bits of 1,129 T halves in front of the part read,
    // which are its train's, marker's and bytes', no stage.
    let got = decode(&tape(flipped(block_1(true))), Loaders::Recognised);
    assert_eq!(checks(&got), [Some(true)], "the part behind is read: {:?}", got.findings);
    assert_eq!(groups(&got.blocks), [group_name(1, 1)], "{:?}", got.findings);
}

#[test]
fn the_sample_tapes_with_no_speedlock_read_no_part() {
    for name in ["Tapeti demo.tzx", "Tapeti demo (variant).tzx"] {
        let bytes = std::fs::read(format!("../core/tests/samples/{name}")).unwrap();
        let tape = parse_tzx(&bytes).unwrap().blocks;
        for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
            let got = decode(&tape, loaders);
            assert!(read_by(&got).0.is_empty(), "{name} under {loaders:?}: {:?}", got.findings);
            assert!(
                groups(&got.blocks).iter().all(|g| parse_group_name(g).is_none()),
                "{name}: {:?}",
                got.blocks
            );
        }
    }
}

#[test]
fn a_headerless_rom_block_behind_a_part_stays_the_rom_s() {
    // Its pilot is one burst and its sync pair click-length; its flag 0xFF behind them opens the
    // 7-bit marker's bits but is no whole marker.
    let rom = standard(checksummed([vec![0xFF], payload(6, 600)].concat()), 1000);
    let turbo = Block::new(By::Alkatraz.block(payload(7, 800), 3000, 8));
    let tape: Vec<Block> = [basic(true), sl1_parts(1), vec![rom, turbo]].concat();
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(got.blocks[..23], tape[..23], "{:?}", got.findings);
    assert_eq!(read_by(&got).0, [(10, Some(true)), (20, Some(true))]);
}

#[test]
fn a_tape_s_parts_are_named_by_the_highest_version_read_and_numbered_in_order() {
    assert_eq!(parse_group_name(&group_name(2, 7)), Some((2, 7)));
    assert_eq!(parse_group_name("SpeedLock 2.5 block 1"), None);
    assert_eq!(parse_group_name("Level 1"), None);
    // The first part chains nothing; the second does, and both are SpeedLock 2.
    let tape = sl2_tape();
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [group_name(2, 1), group_name(2, 2)]);
}

// ---- a recording --------------------------------------------------------------------------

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

/// The standard blocks of `blocks`: their bytes.
fn standards(blocks: &[Block]) -> Vec<Vec<u8>> {
    blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::Standard { data, .. } => Some(data.clone()),
            _ => None,
        })
        .collect()
}

/// `got` reads `tape` whole: every standard block and every block of data with its bytes, the
/// groups as named, each block of data checked and no problem. The train's counts are left out:
/// a burst rising out of a pause through worn treble or hiss shows its first halves late.
fn whole(got: &Decoded, tape: &[Block]) -> Result<(), String> {
    let first = |what: &str, g: &dyn std::fmt::Debug, w: &dyn std::fmt::Debug| {
        Err(format!("{what}: {g:?}, not {w:?}"))
    };
    if standards(&got.blocks) != standards(tape) {
        return first("standard blocks", &standards(&got.blocks).len(), &standards(tape).len());
    }
    if data_of(&got.blocks) != data_of(tape) {
        let lens = |b: &[Block]| data_of(b).iter().map(|d| (d.0.len(), d.1)).collect::<Vec<_>>();
        return first("blocks of data", &lens(&got.blocks), &lens(tape));
    }
    if groups(&got.blocks) != groups(tape) {
        return first("groups", &groups(&got.blocks), &groups(tape));
    }
    let checked: Vec<Option<bool>> = read_by(got).0.iter().map(|r| r.1).collect();
    if checked != vec![Some(true); data_of(tape).len()] {
        return first("checks", &checked, &data_of(tape).len());
    }
    match got.findings.iter().find(|f| f.is_problem()) {
        Some(f) => first("a problem", f, &"none"),
        None => Ok(()),
    }
}

#[test]
fn a_recording_of_a_speedlock_2_tape_reads_whole() {
    let tape = sl2_tape();
    let x = render(&tape);
    whole(&decode_wav(&x), &tape).unwrap();
    // Worn as a cassette wears, inside what `where_the_clicking_reader_gives_out` measures.
    for (what, worn) in [
        ("hiss", hiss(&x, 16, 7)),
        ("treble", spacing_loss(&x, 44100, 3.0)),
        ("wow", wow(&x, 44100, 0.08, 1.0)),
        ("slow", play_at(&x, 1.3)),
        ("fast", play_at(&x, 0.85)),
    ] {
        let got = decode_wav(&worn);
        whole(&got, &tape).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
    }
}

/// The last step of each defect the reader reads the tape whole through, printed; run with
/// `cargo test --release -p tapeti-decode --test clicking -- --ignored --nocapture`.
#[test]
#[ignore]
fn where_the_clicking_reader_gives_out() {
    let tape = sl2_tape();
    let x = render(&tape);
    let reads = |worn: &[f32]| whole(&decode_wav(worn), &tape).is_ok();
    let last = |what: &str, steps: &[f64], at: &dyn Fn(f64) -> Vec<f32>| {
        let tolerance = steps.iter().take_while(|&&s| reads(&at(s))).last();
        println!("clicking {what}: whole through {tolerance:?} of {steps:?}");
    };
    last("hiss, dB SNR down to", &[30.0, 26.0, 22.0, 20.0, 18.0, 16.0, 14.0, 12.0, 10.0], &|s| {
        hiss(&x, s as u32, 7)
    });
    last("treble, gap microns up to", &[2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 12.0], &|s| {
        spacing_loss(&x, 44100, s)
    });
    last("wow at 1 Hz, depth up to", &[0.01, 0.03, 0.05, 0.08, 0.1, 0.12, 0.15, 0.2], &|s| {
        wow(&x, 44100, s, 1.0)
    });
    last("slow, factor up to", &[1.05, 1.1, 1.15, 1.2, 1.25, 1.3, 1.35, 1.4, 1.45], &|s| play_at(&x, s));
    last("fast, factor down to", &[0.95, 0.9, 0.87, 0.85, 0.83, 0.8], &|s| play_at(&x, s));
}
