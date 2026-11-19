// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Alkatraz's loader run at every phase (`common::rom`, with its own [`Loop`]): the ROM's leader
//! and sync, and the ROM's bit loop with the counter from `0xD7` decided at `CP 0xE4`, so a pair is
//! a 1 from 14 reads and the loop runs out at 41. Each window's edge is a band 59 T wide, as the
//! ROM's are, and the figures a reader takes are its low ends: a 0 pair to 1,655 T, a 1 pair from
//! 1,721 T, and the loop run out past 3,221 T, which are the loader's own bounds. Then the reader:
//! synthetic Alkatraz tapes in the shapes the protection's releases take, decoded whole.

mod common;

use common::degrade::{hiss, spacing_loss, speed as play_at, wow};
use common::rom::{Loader, Loop};
use common::{pulses, same_tape};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding};
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature, ALKATRAZ};
use tapeti_decode::pulses::of_blocks;
use tapeti_decode::waveform::filter::Filter;

/// How many of the 59 phases something holds at.
#[derive(Debug, PartialEq)]
enum At {
    Every,
    Some,
    None,
}

fn at(phases: usize) -> At {
    match phases {
        59 => At::Every,
        0 => At::None,
        _ => At::Some,
    }
}

/// The saver's halves, in whole T-states as a tape carries them: the ROM's pilot and sync, and
/// bits at 3,100 and 1,550 Hz.
const PILOT: u64 = 2168;
const ZERO: u64 = 565;
const ONE: u64 = 1129;

/// An Alkatraz block's pulses: 0.1 s of silence, `pilot` pulses of pilot, the sync pair, the bits
/// of `data` and a second of silence. The silence is pulse 0 and the pilot pulses 1 to `pilot`.
fn block(pilot: usize, data: &[u8]) -> Vec<u64> {
    let mut v = vec![350_000];
    v.extend(std::iter::repeat_n(PILOT, pilot));
    v.extend([667, 735]);
    for &byte in data {
        for k in (0..8).rev() {
            let half = if byte >> k & 1 == 1 { ONE } else { ZERO };
            v.extend([half, half]);
        }
    }
    v.push(3_500_000);
    v
}

/// The pulses `at` and `at + 1` made a pair of `pair` T-states, split as evenly as it goes.
fn probe(mut v: Vec<u64>, at: usize, pair: u64) -> Vec<u64> {
    v[at] = pair / 2;
    v[at + 1] = pair - pair / 2;
    v
}

/// At how many phases bit `bit` of byte `byte` of a block of six 0x00 bytes reads as a 1, and at
/// how many the load stops there, with that bit's pair `pair` T-states long.
fn bit_with(byte: usize, bit: usize, pair: u64) -> (At, At) {
    let data = [0u8; 6];
    let at_pulse = 1 + 2400 + 2 + 16 * byte + 2 * bit;
    let p = pulses(&probe(block(2400, &data), at_pulse, pair));
    let runs: Vec<Vec<u8>> =
        (0..59).map(|phase| Loader::with(Loop::ALKATRAZ, &p, f64::from(phase)).load(0x00, 4).bytes).collect();
    let ones = runs.iter().filter(|b| b.get(byte).is_some_and(|v| v >> (7 - bit) & 1 == 1)).count();
    let stopped = runs.iter().filter(|b| b.len() <= byte).count();
    (at(ones), at(stopped))
}

/// The loop's other work by position, in the terms `framing` states a window: the two delays
/// of a pair less a read each.
const WORK: [(usize, usize, u64); 4] = [(0, 0, 861), (1, 0, 895), (2, 4, 888), (3, 0, 895)];

#[test]
fn a_bit_is_a_one_from_14_reads_and_runs_out_at_41_by_its_position() {
    for (byte, bit, c) in WORK {
        let (one, end) = (c + 59 * 13, c + 59 * 40);
        let ones = |len| bit_with(byte, bit, len).0;
        assert_eq!(
            [ones(one), ones(one + 1), ones(one + 59)],
            [At::None, At::Some, At::Every],
            "byte {byte}"
        );
        let stops = |len| bit_with(byte, bit, len).1;
        assert_eq!(
            [stops(end), stops(end + 1), stops(end + 59)],
            [At::None, At::Some, At::Every],
            "byte {byte}"
        );
    }
}

#[test]
fn the_loops_bounds_are_the_loaders() {
    // The loader's bounds at every phase over a block whose positions all carry both bits but the
    // first two bytes': each is one position's band edge, the longest 0 pair at a bit inside a byte,
    // the shortest 1 pair at a byte's first bit, the loop's end at the block's first, the shortest path.
    let both: Vec<u64> = WORK.iter().filter(|w| w.0 >= 2).map(|w| w.2).collect();
    let all: Vec<u64> = WORK.iter().map(|w| w.2).collect();
    assert_eq!(both.iter().map(|c| c + 59 * 13).min(), Some(1655));
    assert_eq!(all.iter().map(|c| c + 59 * 14).max(), Some(1721));
    assert_eq!(all.iter().map(|c| c + 59 * 40).min(), Some(3221));
}

#[test]
fn an_alkatraz_block_loads_at_every_phase() {
    let mut data = vec![0xE1, 0x60];
    data.extend((0..300u32).map(|i| (i * 37 + 11) as u8));
    let p = pulses(&block(2400, &data));
    for phase in 0..59 {
        let got = Loader::with(Loop::ALKATRAZ, &p, f64::from(phase)).load(0xE1, data.len() - 2);
        assert!(got.loaded, "phase {phase}");
        assert_eq!(got.bytes, data, "phase {phase}");
        assert_eq!(got.sync, Some(2401), "phase {phase}");
    }
    // At the ROM's threshold the same pulses read every bit as a 0, a 1 pair of 2,258 T under it.
    let rom =
        Loader::with(Loop { flag: false, parity: false, ..Loop::ROM }, &p, 0.0).load(0xE1, data.len() - 2);
    assert_eq!(rom.bytes, vec![0; data.len()], "the ROM reads Alkatraz's bits as 0s");
}

// ---- the reader -------------------------------------------------------------------------

fn checksummed(mut data: Vec<u8>) -> Vec<u8> {
    data.push(data.iter().fold(0, |x, &d| x ^ d));
    data
}

fn standard(data: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::Standard { pause, data })
}

/// A header of type `kind` (0 a program, 3 code) named `name` asking for `len` bytes.
fn header(kind: u8, name: &str, len: usize) -> Block {
    let mut h = vec![0x00, kind];
    h.extend(format!("{name:<10}").as_bytes());
    h.extend((len as u16).to_le_bytes());
    h.extend([0x00, 0x80, 0x00, 0x80]);
    standard(checksummed(h), 1000)
}

/// A BASIC loader's program block of `len` bytes behind the flag, `signed` with Alkatraz's text
/// at byte 0x13 of the block, a line number, a length and a REM in front of it as the loader's
/// BASIC has them.
fn basic(len: usize, signed: bool) -> Vec<u8> {
    let mut d = vec![0xFF, 0x00, 0x00, (len - 4) as u8, 0x00, 0xEA];
    d.extend((d.len()..0x13).map(|i| b'A' + (i % 26) as u8));
    d.extend(if signed { &b"ALKATRAZ PROTECTION SYSTEM"[..] } else { &b"SOME OTHER TEXT IN A REM  "[..] });
    d.extend((d.len()..=len).map(|i| (i * 7 + 3) as u8));
    d.push(0x0D);
    checksummed(d)
}

/// The program block of Alkatraz 2's BASIC loader, `len` bytes behind the flag: its
/// first line's code with the XOR `key`, then bytes standing for the encrypted rest.
fn opening(key: u8, len: usize) -> Vec<u8> {
    let mut d = vec![0xFF, 0x00, 0x0A, 0x00, 0x08, 0xF9, 0xC0];
    d.extend(b"35345");
    d.extend([0x0E, 0x00, 0x00, 0xDF, 0x5C, 0x00, 0x3A, 0xEA, 0x2A]);
    d.extend([0xF3, 0x31, 0xCB, 0x5C, 0x0E, key, 0x21, 0xF3, 0x5C, 0x11, 0x80, 0x04]);
    d.extend([0x79, 0xAE, 0x77, 0x23, 0x1B, 0x7A, 0xB3, 0x20]);
    d.extend((d.len()..=len).map(|i| (i * 13 + usize::from(key)) as u8));
    checksummed(d)
}

/// The header and program of the Alkatraz BASIC loader.
fn signed_pair() -> Vec<Block> {
    let program = basic(120, true);
    vec![header(0, "ALKATRAZ", program.len() - 2), standard(program, 1000)]
}

/// A BASIC program with no loader's text in it.
fn plain_pair() -> Vec<Block> {
    let program = basic(80, false);
    vec![header(0, "PLAIN", program.len() - 2), standard(program, 1000)]
}

fn turbo_bytes(n: usize, seed: u32) -> Vec<u8> {
    (0..n as u32).map(|i| (i.wrapping_mul(37).wrapping_add(11 + seed * 101) >> (seed % 3)) as u8).collect()
}

/// An Alkatraz turbo block of `data`, as a tape of the protection carries one and as the reader
/// writes it back: the ROM's pilot and sync, bits at 564 and 1,129 T, a pilot of 2,500 pulses.
fn turbo(data: Vec<u8>) -> Block {
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero: 564,
        one: 1129,
        pilot_len: 2500,
        used_bits: 8,
        pause: 1000,
        data,
    })
}

/// [`turbo`] behind a pilot of `pilot` pulses.
fn turbo_behind(pilot: u16, data: Vec<u8>) -> Block {
    let mut b = turbo(data);
    if let Body::Turbo { pilot_len, .. } = &mut b.body {
        *pilot_len = pilot;
    }
    b
}

/// The 9-byte standard block a multi-load release puts in front of each level's turbo block.
fn stub() -> Block {
    standard(checksummed(vec![0xFF, 0x3E, 0x00, 0x32, 0x5C, 0x5B, 0xC3, 0x00]), 500)
}

/// A 128K release's headerless bank under `flag`.
fn bank(flag: u8) -> Block {
    let mut d = vec![flag];
    d.extend(turbo_bytes(300, u32::from(flag)));
    standard(checksummed(d), 1000)
}

/// `blocks` with every turbo block's pilot count set to 0: the count a reader makes of a pilot
/// is within a pulse or two of the saver's, and is checked apart.
fn without_pilot_count(blocks: &[Block]) -> Vec<Block> {
    blocks
        .iter()
        .map(|b| match &b.body {
            Body::Turbo { pilot, sync1, sync2, zero, one, used_bits, pause, data, .. } => {
                Block::new(Body::Turbo {
                    pilot: *pilot,
                    sync1: *sync1,
                    sync2: *sync2,
                    zero: *zero,
                    one: *one,
                    pilot_len: 0,
                    used_bits: *used_bits,
                    pause: *pause,
                    data: data.clone(),
                })
            }
            _ => b.clone(),
        })
        .collect()
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    let p = of_blocks(tape).unwrap();
    decode_pulses_as(loaders, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

/// `got` reads `tape` whole: every block with its bytes, every pause as long within `speed`,
/// and the turbo blocks' pilots counted within 2%: a pilot rising out of silence through worn
/// treble or hiss shows its first pulses late, a few dozen of them at most.
fn whole(got: &Decoded, tape: &[Block], speed: std::ops::RangeInclusive<f64>) -> Result<(), String> {
    same_tape(&without_pilot_count(&got.blocks), &without_pilot_count(tape), speed)?;
    for (i, (g, w)) in got.blocks.iter().zip(tape).enumerate() {
        if let (Body::Turbo { pilot_len: a, .. }, Body::Turbo { pilot_len: b, .. }) = (&g.body, &w.body) {
            if a.abs_diff(*b) > b / 50 {
                return Err(format!("block {i} has a pilot of {a} pulses, not {b}"));
            }
        }
    }
    Ok(())
}

/// The blocks `got` says were read by a turbo loader, and those carrying a signature.
fn read_by(got: &Decoded) -> (Vec<usize>, Vec<usize>) {
    let mut read = Vec::new();
    let mut named = Vec::new();
    for f in &got.findings {
        match f {
            Finding::ReadBy { block, loader: By::Alkatraz, .. } => read.push(*block),
            Finding::Loader { block, loader: By::Alkatraz, .. } => named.push(*block),
            _ => {}
        }
    }
    (read, named)
}

#[test]
fn the_rows_split_and_timeouts_are_the_loops() {
    // The threshold lies inside every position's band: the block's first bit, 1,628 to 1,687 T, a
    // byte's first, 1,662 to 1,721, and a bit inside a byte, 1,655 to 1,714.
    assert!((1662.0..=1687.0).contains(&ALKATRAZ.one_above));
    assert_eq!(
        [
            ALKATRAZ.bit_timeout(0),
            ALKATRAZ.bit_timeout(8),
            ALKATRAZ.bit_timeout(16),
            ALKATRAZ.bit_timeout(20)
        ],
        [3221.0, 3255.0, 3255.0, 3248.0]
    );
    assert_eq!(By::Alkatraz.scheme(), &ALKATRAZ);
    assert_eq!((ALKATRAZ.zero, ALKATRAZ.one), (564.5, 1129.0));
    const { assert!(!ALKATRAZ.headers) };
    // The signature: the text in the first BASIC line of the loader's program block, at byte
    // 0x13 as most releases have it or eight bytes on as the first year's do, never deep inside
    // a block.
    assert_eq!(recognise(&basic(120, true)), Some(Signature::Alkatraz));
    assert_eq!(recognise(&basic(120, false)), None);
    let on = |n: usize| {
        let mut shifted = vec![0xFF; n];
        shifted.extend(&basic(120, true)[..]);
        recognise(&shifted)
    };
    assert_eq!(on(8), Some(Signature::Alkatraz), "the text at 0x1B");
    assert_eq!(on(0x2D), Some(Signature::Alkatraz), "the text at 0x40");
    assert_eq!(on(0x2E), None, "the text at 0x41");
    let mut short = basic(120, true);
    short.truncate(0x2C);
    assert_eq!(recognise(&short), None, "a block the text runs past the end of");
    assert_eq!(By::by_name("alkatraz"), Some(By::Alkatraz));
    assert_eq!(By::by_name("ROM"), None);
}

#[test]
fn a_signed_basic_loader_puts_alkatraz_in_force_and_its_turbo_blocks_read_whole() {
    let tape: Vec<Block> =
        [signed_pair(), vec![turbo(turbo_bytes(6000, 1)), turbo(turbo_bytes(2000, 2))]].concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![2, 3], vec![1]), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    // With the ROM's loader alone nothing is named, and the ROM reads the turbo blocks as it
    // would: every pair under its threshold, so bytes of 0x00 whose checksum holds.
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert_eq!(read_by(&rom), (vec![], vec![]));
    assert!(rom.blocks[2..].iter().all(zeros), "{:?}", rom.blocks);
}

/// Whether `b` is a standard block of nothing but 0x00: the ROM's reading of a turbo loader's
/// bits, every pair under its threshold.
fn zeros(b: &Block) -> bool {
    matches!(&b.body, Body::Standard { data, .. } if data.iter().all(|&v| v == 0))
}

#[test]
fn alkatraz_2s_basic_loader_is_named_by_the_code_it_opens_with() {
    // Any key; not with one byte of the code changed, either side of the key, nor with the code
    // anywhere but at the block's start.
    for key in [0x00, 0x4B, 0xFF] {
        assert_eq!(recognise(&opening(key, 1078)), Some(Signature::Alkatraz2), "key {key:02x}");
    }
    for at in [0x0F, 0x19, 0x1B, 0x28] {
        let mut d = opening(0x4B, 1078);
        d[at] ^= 0x01;
        assert_eq!(recognise(&d), None, "byte {at:02x} changed");
    }
    let mut shifted = vec![0xFF, 0x00];
    shifted.extend(&opening(0x4B, 1078)[1..]);
    assert_eq!(recognise(&shifted), None, "a byte further in");

    // Its tape: the program behind a header, then pairs of a 13-byte block with a 1 ms pause and
    // the data block it goes with, read by the loader it names.
    let program = opening(0x4B, 1078);
    let mut tape = vec![header(0, "ANY NAME", program.len() - 2), standard(program, 1000)];
    for (n, len) in [(1, 3000), (2, 1200)] {
        let mut head = vec![0xE9, 0xCB];
        head.extend(turbo_bytes(11, n));
        let mut short = turbo(head);
        if let Body::Turbo { pause, .. } = &mut short.body {
            *pause = 1;
        }
        tape.extend([short, turbo(turbo_bytes(len, n + 10))]);
    }
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![2, 3, 4, 5], vec![1]), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    let named = Finding::Loader { block: 1, loader: By::Alkatraz, signature: Signature::Alkatraz2 };
    assert!(got.findings.contains(&named), "{:?}", got.findings);
    assert!(named.text().starts_with("Alkatraz 2 loader:"), "{}", named.text());
    assert_eq!(Signature::Alkatraz2.loader(), By::Alkatraz);
}

#[test]
fn standard_blocks_inside_the_part_stay_standard_blocks() {
    // A multi-load release: a stub before each level's block; then a 128K release's banks.
    let tape: Vec<Block> = [
        signed_pair(),
        vec![
            turbo(turbo_bytes(4000, 1)),
            stub(),
            turbo(turbo_bytes(3000, 2)),
            stub(),
            turbo(turbo_bytes(3000, 3)),
        ],
        vec![bank(0xF9), bank(0xF8)],
    ]
    .concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![2, 4, 6], vec![1]), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

#[test]
fn a_second_game_is_recognised_again_and_a_rom_program_ends_the_loader() {
    let tape: Vec<Block> = [
        signed_pair(),
        vec![turbo(turbo_bytes(3000, 1))],
        plain_pair(),
        vec![header(3, "CODE", 302), bank(0xFF)],
        signed_pair(),
        vec![turbo(turbo_bytes(2500, 4))],
    ]
    .concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![2, 9], vec![1, 8]), "{:?}", got.findings);
}

#[test]
fn a_side_with_no_basic_loader_reads_by_measured_timings_and_as_the_rom_reads_it_under_the_rom_alone() {
    // Nothing names the loader: the ROM reads the blocks as it would, as 0x00 bytes whose checksum
    // holds, and under the default each is read again by timings measured from its own pulses,
    // which here are the loader's own.
    let tape = vec![turbo(turbo_bytes(5000, 1)), turbo(turbo_bytes(2000, 2))];
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert!(rom.blocks.iter().all(zeros), "{:?}", rom.blocks);
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![], vec![]), "{:?}", got.findings);
    for block in 0..2 {
        let measured = Finding::Measured { block, matches: Some(By::Alkatraz) };
        assert!(got.findings.contains(&measured), "{:?}", got.findings);
    }
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    let got = decode(&tape, Loaders::Only(By::Alkatraz));
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![0, 1], vec![]), "{:?}", got.findings);
    // Named, the loader still leaves a standard block that checks out to the ROM.
    let mixed: Vec<Block> = [plain_pair(), tape.clone()].concat();
    let got = decode(&mixed, Loaders::Only(By::Alkatraz));
    whole(&got, &mixed, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![2, 3], vec![]), "{:?}", got.findings);
}

#[test]
fn a_turbo_block_behind_a_short_pilot_reads_on_the_loaders_word() {
    // The protection's second block comes behind some 140 pilot pulses, far short of the ROM's 256
    // pairs: the loader in force reads it and says the leader was short, while the ROM alone, with
    // nothing to prove such a block by, keeps the signal raw.
    let tape: Vec<Block> =
        [signed_pair(), vec![turbo(turbo_bytes(3000, 1)), turbo_behind(137, turbo_bytes(2000, 2))]].concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![2, 3], vec![1]), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::ShortLeader { block: 3, checksum: false }), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert!(rom.findings.contains(&Finding::RawSignal { block: 3 }), "{:?}", rom.findings);
}

#[test]
fn a_clean_recording_gives_back_every_pilot_count_the_saver_wrote() {
    // A pilot rising out of a pause has no edge in front of its first half; the count written
    // is the saver's all the same.
    let tape: Vec<Block> =
        [signed_pair(), vec![turbo(turbo_bytes(3000, 1)), stub(), turbo_behind(137, turbo_bytes(1500, 2))]]
            .concat();
    let got = decode_wav(&render(&tape));
    same_tape(&got.blocks, &tape, 0.97..=1.03).unwrap();
    assert!(got.findings.contains(&Finding::ShortLeader { block: 4, checksum: false }), "{:?}", got.findings);
}

#[test]
fn a_rom_block_that_proves_little_still_reads_as_the_roms_under_the_loader() {
    // The protection's program headers, named with control codes, prove nothing as headers, and a
    // 128K bank comes under flag 0x00 behind a 19-byte stub; the loader's loop runs out at a 1 bit a
    // few bytes into either, the ROM reads on, and both stand as the ROM's without ending the loader.
    let mut h = vec![
        0x00, 0x00, 0x16, 0x01, 0x00, 0x20, b'C', b'O', b'L', b' ', b' ', 0x06, 0x7F, 0x05, 0x00, 0x00, 0x7F,
        0x05,
    ];
    h = checksummed(h);
    let mut bank = vec![0x00];
    bank.extend(turbo_bytes(2000, 5));
    let tape: Vec<Block> = [
        signed_pair(),
        vec![turbo(turbo_bytes(3000, 1)), standard(h, 1000), standard(basic(80, false), 1000)],
        vec![
            turbo(turbo_bytes(1500, 2)),
            stub(),
            standard(checksummed(bank), 1000),
            turbo(turbo_bytes(1200, 3)),
        ],
    ]
    .concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![2, 5, 8], vec![1]), "{:?}", got.findings);
}

/// An Alkatraz block at timings a little off the loader's and with no pause behind it, so the next
/// block's pilot starts at its last bit.
fn measured(data: Vec<u8>) -> Block {
    Block::new(Body::Turbo {
        pilot: 2147,
        sync1: 630,
        sync2: 945,
        zero: 602,
        one: 1093,
        pilot_len: 3000,
        used_bits: 8,
        pause: 0,
        data,
    })
}

fn bytes_of(blocks: &[Block]) -> Vec<Vec<u8>> {
    blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::Standard { data, .. } | Body::Turbo { data, .. } => Some(data.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_turbo_block_running_straight_into_the_next_pilot_ends_there() {
    // With no pause and timings a little off the loader's, the ROM's reading takes a byte of the next
    // pilot's first pairs for bits, which must not count as reading further than the loader's, which
    // stopped where the block did.
    let mut bank = vec![0xFF];
    bank.extend(turbo_bytes(2000, 5));
    let tape: Vec<Block> = [
        signed_pair(),
        vec![measured(turbo_bytes(3000, 1)), standard(checksummed(bank), 1000), turbo(turbo_bytes(1000, 3))],
    ]
    .concat();
    for got in [decode(&tape, Loaders::Recognised), decode_wav(&render(&tape))] {
        assert_eq!(bytes_of(&got.blocks), bytes_of(&tape), "{:?}", got.findings);
        assert_eq!(read_by(&got), (vec![2, 4], vec![1]), "{:?}", got.findings);
    }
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
fn a_recording_of_an_alkatraz_tape_reads_whole() {
    let tape: Vec<Block> =
        [signed_pair(), vec![turbo(turbo_bytes(3000, 1)), stub(), turbo(turbo_bytes(1500, 2))]].concat();
    let x = render(&tape);
    let got = decode_wav(&x);
    whole(&got, &tape, 0.97..=1.03).unwrap();
    assert_eq!(read_by(&got), (vec![2, 4], vec![1]), "{:?}", got.findings);
    // Worn as a cassette wears, inside what `where_the_alkatraz_reader_gives_out` measures.
    for (what, worn) in [
        ("hiss", hiss(&x, 20, 7)),
        ("treble", spacing_loss(&x, 44100, 3.0)),
        ("wow", wow(&x, 44100, 0.10, 1.0)),
        ("slow", play_at(&x, 1.3)),
        ("fast", play_at(&x, 0.85)),
    ] {
        let got = decode_wav(&worn);
        whole(&got, &tape, 0.8..=1.35).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
    }
}

/// The last step of each defect the reader reads the tape whole through, printed; run with
/// `cargo test --release -p tapeti-decode --test alkatraz -- --ignored --nocapture`.
#[test]
#[ignore]
fn where_the_alkatraz_reader_gives_out() {
    let tape: Vec<Block> =
        [signed_pair(), vec![turbo(turbo_bytes(3000, 1)), stub(), turbo(turbo_bytes(1500, 2))]].concat();
    let x = render(&tape);
    let reads = |worn: &[f32]| whole(&decode_wav(worn), &tape, 0.7..=1.6).is_ok();
    let last = |name: &str, steps: &[f64], at: &dyn Fn(f64) -> Vec<f32>| {
        let tolerance = steps.iter().take_while(|&&s| reads(&at(s))).last();
        println!("{name}: whole through {tolerance:?} of {steps:?}");
    };
    last("hiss, dB SNR down to", &[30.0, 26.0, 22.0, 20.0, 18.0, 16.0, 14.0, 12.0, 10.0], &|s| {
        hiss(&x, s as u32, 7)
    });
    last("treble, gap microns up to", &[2.0, 4.0, 6.0, 8.0, 10.0, 12.0, 14.0, 16.0], &|s| {
        spacing_loss(&x, 44100, s)
    });
    last("wow at 1 Hz, depth up to", &[0.01, 0.03, 0.05, 0.08, 0.1, 0.12, 0.15, 0.2], &|s| {
        wow(&x, 44100, s, 1.0)
    });
    last("slow, factor up to", &[1.05, 1.1, 1.15, 1.2, 1.25, 1.3, 1.35, 1.4, 1.45], &|s| play_at(&x, s));
    last("fast, factor down to", &[0.95, 0.9, 0.87, 0.85, 0.83, 0.8], &|s| play_at(&x, s));
}

#[test]
#[ignore]
fn why_treble_fails() {
    let tape: Vec<Block> =
        [signed_pair(), vec![turbo(turbo_bytes(3000, 1)), stub(), turbo(turbo_bytes(1500, 2))]].concat();
    let x = render(&tape);
    for microns in [0.0, 1.0, 2.0] {
        let got = decode_wav(&spacing_loss(&x, 44100, microns));
        println!("== {microns} um: {:?}", got.findings);
        for (i, b) in got.blocks.iter().enumerate() {
            match &b.body {
                Body::Turbo { data, used_bits, pilot_len, pause, .. } => {
                    println!(
                        "{i}: turbo {} bytes, used {used_bits}, pilot {pilot_len}, pause {pause}, {:?}",
                        data.len(),
                        &data[..data.len().min(8)]
                    )
                }
                Body::Standard { data, pause } => println!(
                    "{i}: standard {} bytes, pause {pause}, {:?}",
                    data.len(),
                    &data[..data.len().min(4)]
                ),
                other => println!("{i}: {:?}", std::mem::discriminant(other)),
            }
        }
    }
}
