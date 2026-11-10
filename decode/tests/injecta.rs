// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Injectaload's and Excelerator's loader run at every phase (`common::rom`, with their own
//! [`Loop`]s, counted from the routine's code): a copy of the ROM's `LD-BYTES` at `FF10` whose
//! edge routine reads every 58 T, a bit pair from `CDh` decided at `CP DDh`, and nine pairs to a
//! byte. Every scheme's windows are its loop's, the ROM's, Alkatraz's, Paul Owens' and Power-Load's
//! included. Then the reader:
//! synthetic tapes in the shapes the two loaders' releases take, decoded whole.

mod common;

use common::bounds::{every, holds, payload, short_halves, Frame, Nominal, Quantity};
use common::degrade::{hiss, spacing_loss, speed as play_at, wow};
use common::rom::Loop;
use common::same_tape;
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding};
use tapeti_decode::framing::{Scheme, ROM};
use tapeti_decode::loaders::{
    recognise, Loader as By, Loaders, Signature, ALKATRAZ, BITURBO, BLEEPLOAD, DINALOAD, EDGE, EXCELERATOR,
    GB_MAX, INJECTALOAD, PAUL_OWENS, POWER_LOAD, SOFTLOCK, ZETA_BODY,
};
use tapeti_decode::pulses::of_blocks;
use tapeti_decode::waveform::filter::Filter;

/// The scheme a loop gives, in `framing`'s terms: a window's other work is the two delays of a pair
/// less a read each, or the one delay of a pulse less a read; a counter that starts higher than
/// the bit loop's mid-byte start has the reads it skips folded into its position's other work.
/// The scheme counts in the lock's reads; a bit loop that reads by another period has its reads
/// to the wrap given in the lock's they last.
fn figures_of(lp: Loop) -> [f64; 12] {
    let read = lp.lock_read();
    let pair = |first: f64| first + lp.second - 2.0 * lp.read;
    let leader_pair = |first: f64| first + lp.leader_second.unwrap_or(lp.second) - 2.0 * read;
    let fold = |c: f64, b: u8| c - lp.read * f64::from(b - lp.bit_b);
    [
        read,
        leader_pair(lp.leader),
        leader_pair(lp.leader_first),
        lp.sync - read,
        lp.sync_from_leader - read,
        lp.sync2,
        pair(lp.bit),
        fold(pair(lp.bit_byte), lp.byte_b),
        fold(pair(lp.bit_first_byte), lp.byte_b),
        pair(lp.bit_flag),
        f64::from(255 - lp.bit_b) * lp.read / read,
        lp.pairs as f64,
    ]
}

/// The same figures of a scheme.
fn figures(s: &Scheme) -> [f64; 12] {
    [
        s.read,
        s.leader_c,
        s.leader_first_c,
        s.sync_c,
        s.sync_from_leader_c,
        s.sync2_c,
        s.bit_c,
        s.bit_c_byte,
        s.bit_c_first_byte,
        s.bit_c_flag,
        s.bit_most,
        s.pairs_per_byte as f64,
    ]
}

#[test]
fn every_scheme_is_its_loop() {
    for (name, scheme, lp) in [
        ("ROM", &ROM, Loop::ROM),
        ("Alkatraz", &ALKATRAZ, Loop::ALKATRAZ),
        ("Paul Owens", &PAUL_OWENS, Loop::PAUL_OWENS),
        ("Power-Load", &POWER_LOAD[0], Loop::POWER_LOAD),
        ("Power-Load, fast", &POWER_LOAD[1], Loop::POWER_LOAD_FAST),
        ("Injectaload", &INJECTALOAD, Loop::INJECTALOAD),
        ("Excelerator", &EXCELERATOR, Loop::EXCELERATOR),
        ("BleepLoad", &BLEEPLOAD, Loop::BLEEPLOAD),
        ("ZetaLoad's body", &ZETA_BODY, Loop::ZETA_BODY),
        ("Softlock", &SOFTLOCK[0], Loop::SOFTLOCK),
        ("Softlock, the ROM's edges in its lock", &SOFTLOCK[1], Loop::SOFTLOCK_ROM_LOCK),
        ("Biturbo", &BITURBO[0], Loop::BITURBO),
        ("BITURBO II", &BITURBO[1], Loop::BITURBO_II),
        ("BITURBO III", &BITURBO[2], Loop::BITURBO_III),
        ("Dinaload", &DINALOAD, Loop::DINALOAD),
        ("Edge", &EDGE, Loop::EDGE),
        ("G.B. Max", &GB_MAX, Loop::GB_MAX),
    ] {
        assert_eq!(figures(scheme), figures_of(lp), "{name}");
        // The counters the scheme's lock is read by are the loop's.
        assert_eq!(scheme.leader_too_few, f64::from(lp.leader_few - lp.leader_b), "{name}");
        assert_eq!(scheme.leader_most, f64::from(255 - lp.leader_b), "{name}");
        assert_eq!(scheme.leader_pairs, lp.leader_pairs, "{name}");
        assert_eq!(scheme.sync_most_reads, f64::from(lp.sync_pilot - lp.sync_b - 1), "{name}");
        assert_eq!(scheme.sync_timeout_reads, f64::from(255 - lp.sync_b), "{name}");
        // The threshold lies inside every position's band: above where each position's pair stops
        // reading as a 0 at some phase, and no later than where each reads as a 1 at every one.
        let tops: Vec<f64> = [scheme.bit_c, scheme.bit_c_byte, scheme.bit_c_first_byte, scheme.bit_c_flag]
            .iter()
            .map(|c| c + lp.read * f64::from(lp.one - lp.bit_b))
            .collect();
        let (lo, hi) =
            (tops.iter().copied().fold(0.0, f64::max), tops.iter().copied().fold(f64::MAX, f64::min));
        assert!(lo < scheme.one_above && scheme.one_above <= hi + lp.read, "{name}: {lo} to {hi}");
    }
    // Injectaload's threshold, 1,712 to 1,732 T, and its timeouts by position.
    assert_eq!(INJECTALOAD.one_above, 1722.0);
    assert_eq!(
        [0, 1, 8, 9, 10, 18].map(|bit| INJECTALOAD.bit_timeout(bit)),
        [3658.0, 3646.0, 3646.0, 3652.0, 3646.0, 3684.0]
    );
    assert_eq!(EXCELERATOR.one_above, 1740.0);
    const { assert!(!INJECTALOAD.headers && !EXCELERATOR.headers) };
}

/// The nominal half-waves of both loaders' saver: the ROM's pilot and sync, bits at 3,006 and
/// 1,503 Hz.
const SAVER: Nominal = Nominal { pilot: 2168.0, sync1: 667.0, sync2: 735.0, zero: 582.0, one: 1164.0 };

/// A block as both loaders' saver writes one: the flag `0xFF`, 62 bytes each with the count still
/// to load folded in by an XOR, the checksum over them all, and every byte with a ninth 0 bit
/// behind it.
fn frame() -> Frame {
    let mut bytes = vec![0xFFu8];
    bytes.extend(payload(1, 62).iter().enumerate().map(|(i, b)| b ^ (62 - i) as u8));
    bytes.push(bytes.iter().fold(0, |x, &b| x ^ b));
    Frame { flag: 0xFF, len: 62, bits: vec![], bytes }.padded(1)
}

#[test]
fn injectaloads_loop_holds_its_bounds() {
    // The ROM's lock at 58 T a read: the first sync pulse to 960 T, the second to 3,213 T; a 0
    // pair to 1,674 T inside a byte, a 1 from 1,770 T at a byte's first, run out past 3,646 T;
    // and a tape to 1.439 slow, where a 0 pair reaches the threshold.
    let mut b = vec![
        (Quantity::Speed, 1439.0, 1440.0),
        (Quantity::Sync1, 58.0, 57.0),
        (Quantity::Sync1, 960.0, 961.0),
        (Quantity::Sync2, 58.0, 57.0),
        (Quantity::Sync2, 3213.0, 3214.0),
        (Quantity::ZeroPair, 836.0, 835.0),
        (Quantity::ZeroPair, 1674.0, 1675.0),
        (Quantity::OnePair, 1770.0, 1769.0),
        (Quantity::OnePair, 3646.0, 3647.0),
    ];
    b.extend(short_halves(58.0));
    holds(Loop::INJECTALOAD, &frame(), &SAVER, &b);
}

#[test]
fn excelerators_loop_holds_injectaloads_bounds_moved_by_its_dearer_edge() {
    // 9 T more behind every edge: a sync pulse's bound 9 T on, a pair's 18.
    let mut b = vec![
        (Quantity::Speed, 1453.0, 1454.0),
        (Quantity::Sync1, 58.0, 57.0),
        (Quantity::Sync1, 969.0, 970.0),
        (Quantity::Sync2, 58.0, 57.0),
        (Quantity::Sync2, 3231.0, 3232.0),
        (Quantity::ZeroPair, 853.0, 852.0),
        (Quantity::ZeroPair, 1692.0, 1693.0),
        (Quantity::OnePair, 1788.0, 1787.0),
        (Quantity::OnePair, 3664.0, 3665.0),
    ];
    b.extend(short_halves(58.0));
    holds(Loop::EXCELERATOR, &frame(), &SAVER, &b);
}

#[test]
fn the_ninth_pair_is_read_and_thrown_away() {
    // Whatever it reads, and where the last byte's runs out: the loader returns the same bytes.
    let f = frame();
    let mut ones = f.clone();
    for k in (8..ones.bits.len()).step_by(9) {
        ones.bits[k] = true;
    }
    assert!(every(Loop::INJECTALOAD, &ones, &SAVER, Quantity::Speed, 1000.0));
    let mut cut = f.clone();
    cut.bits.pop();
    assert!(every(Loop::INJECTALOAD, &cut, &SAVER, Quantity::Speed, 1000.0));
    // One more pair cut and the checksum's last bit is gone.
    cut.bits.pop();
    assert!(!every(Loop::INJECTALOAD, &cut, &SAVER, Quantity::Speed, 1000.0));
}

// ---- the signatures ---------------------------------------------------------------------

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

/// A BASIC program block of `len` bytes behind the flag, carrying `text` at byte `at` of the
/// block, inside a REM.
fn program(len: usize, text: &[u8], at: usize) -> Vec<u8> {
    let mut d = vec![0xFF, 0x00, 0x00, (len - 4) as u8, 0x00, 0xEA];
    d.extend((d.len()..at).map(|i| b' ' + (i % 64) as u8));
    d.extend(text);
    d.extend((d.len()..=len).map(|i| (i * 7 + 3) as u8));
    d.push(0x0D);
    checksummed(d)
}

const INJECTALOAD_TEXT: &[u8] = b"Injectaload Loading System";
const EXCELERATOR_LOADER: &[u8] = b"The Excelerator Loader";
const EXCELERATOR_SYSTEM: &[u8] = b"The Excelerator System";

#[test]
fn each_loaders_basic_programs_name_it() {
    // Injectaload's two programs carry the text at 0x10; Excelerator's first "The Excelerator
    // Loader" at 0x82, its second "The Excelerator System" at 0x7A.
    assert_eq!(recognise(&program(444, INJECTALOAD_TEXT, 0x10)), Some(Signature::Injectaload));
    assert_eq!(recognise(&program(1107, INJECTALOAD_TEXT, 0x10)), Some(Signature::Injectaload));
    assert_eq!(recognise(&program(434, EXCELERATOR_LOADER, 0x82)), Some(Signature::Excelerator));
    assert_eq!(recognise(&program(1561, EXCELERATOR_SYSTEM, 0x7A)), Some(Signature::Excelerator));
    // Not far into a block: Injectaload's text no further than 0x40, Excelerator's than 0x90.
    assert_eq!(recognise(&program(444, INJECTALOAD_TEXT, 0x40)), Some(Signature::Injectaload));
    assert_eq!(recognise(&program(444, INJECTALOAD_TEXT, 0x41)), None);
    assert_eq!(recognise(&program(434, EXCELERATOR_LOADER, 0x90)), Some(Signature::Excelerator));
    assert_eq!(recognise(&program(434, EXCELERATOR_LOADER, 0x91)), None);
    assert_eq!(recognise(&program(434, b"The Excelerator", 0x82)), None);
    for (signature, loader, title) in [
        (Signature::Injectaload, By::Injectaload, "Injectaload loader"),
        (Signature::Excelerator, By::Excelerator, "The Excelerator Loader"),
    ] {
        assert_eq!(signature.loader(), loader);
        assert_eq!(signature.title(), title);
        assert_eq!(loader.title(), title);
        assert_eq!(By::by_name(loader.name()), Some(loader));
    }
    assert_eq!(By::Injectaload.scheme(), &INJECTALOAD);
    assert_eq!(By::Excelerator.scheme(), &EXCELERATOR);
}

// ---- the reader -------------------------------------------------------------------------

/// The bytes of a block as its saver writes it, each with a ninth 0 bit behind it, packed eight
/// bits to a byte as they play, and how many bits of the last byte there are.
fn stream(bytes: &[u8]) -> (Vec<u8>, u8) {
    let bits: Vec<bool> =
        bytes.iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1).chain([false])).collect();
    let packed = bits
        .chunks(8)
        .map(|c| c.iter().enumerate().fold(0u8, |a, (k, &b)| a | u8::from(b) << (7 - k)))
        .collect();
    let used = match bits.len() % 8 {
        0 => 8,
        n => n as u8,
    };
    (packed, used)
}

/// A turbo block of `n` bytes behind the flag, as both loaders' saver writes it.
fn turbo(n: usize, seed: u64) -> Block {
    let mut bytes = vec![0xFF];
    bytes.extend(payload(seed, n));
    let (data, used_bits) = stream(&checksummed(bytes));
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero: 582,
        one: 1164,
        pilot_len: 8063,
        used_bits,
        pause: 1000,
        data,
    })
}

/// The 1,002-byte standard block both loaders' tapes carry in front of the turbo part, under
/// flag `0x07`.
fn stage() -> Block {
    let mut d = vec![0x07];
    d.extend(payload(99, 1000));
    standard(checksummed(d), 3000)
}

/// Injectaload's BASIC: two programs, each behind its header, both carrying the text.
fn injectaload_basic() -> Vec<Block> {
    let (a, b) = (program(444, INJECTALOAD_TEXT, 0x10), program(1107, INJECTALOAD_TEXT, 0x10));
    vec![
        header(0, "Game", a.len() - 2),
        standard(a, 1000),
        header(0, "Designer", b.len() - 2),
        standard(b, 1000),
    ]
}

/// Excelerator's BASIC: the first program carrying "The Excelerator Loader", behind a header
/// whose name is control codes round "No1", as the releases have it; the second, which it loads,
/// "The Excelerator System".
fn excelerator_basic() -> Vec<Block> {
    let (a, b) = (program(434, EXCELERATOR_LOADER, 0x82), program(1561, EXCELERATOR_SYSTEM, 0x7A));
    vec![
        header(0, "\u{16}\0\0No1\r\u{6}\u{6} ", a.len() - 2),
        standard(a, 1000),
        header(0, "The Game", b.len() - 2),
        standard(b, 1000),
    ]
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    let p = of_blocks(tape).unwrap();
    decode_pulses_as(loaders, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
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

/// `got` reads `tape` whole: every block with its bytes and every pause as long within `speed`,
/// the turbo blocks' pilots counted within 2%.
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

/// The blocks `got` says `loader` read, and those whose signature named it.
fn read_by(got: &Decoded, loader: By) -> (Vec<usize>, Vec<usize>) {
    let mut read = Vec::new();
    let mut named = Vec::new();
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: l, .. } if l == loader => read.push(block),
            Finding::Loader { block, loader: l, .. } if l == loader => named.push(block),
            _ => {}
        }
    }
    (read, named)
}

#[test]
fn injectaloads_basic_puts_it_in_force_and_its_turbo_block_reads_whole() {
    let tape: Vec<Block> = [injectaload_basic(), vec![stage(), turbo(6000, 1)]].concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    // The second header ends the loader for a moment; the program behind it names it again.
    assert_eq!(read_by(&got, By::Injectaload), (vec![5], vec![1, 3]), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    // The ROM alone reads the turbo block's every pair under its threshold: bytes of 0x00.
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert!(matches!(&rom.blocks[5].body, Body::Standard { data, .. } if data.iter().all(|&v| v == 0)));
}

#[test]
fn excelerators_two_programs_put_it_in_force() {
    let tape: Vec<Block> = [excelerator_basic(), vec![stage(), turbo(6000, 2)]].concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got, By::Excelerator), (vec![5], vec![1, 3]), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

#[test]
fn a_part_in_stages_and_a_second_program_on_the_side_read_whole() {
    // Injectaload's other shape: five turbo blocks behind the stage; then a second program's
    // BASIC on the same side, named again.
    let mut tape: Vec<Block> = [injectaload_basic(), vec![stage()]].concat();
    tape.extend((1..=5).map(|k| turbo(800 * k, k as u64)));
    tape.extend([injectaload_basic(), vec![stage(), turbo(3000, 9)]].concat());
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(
        read_by(&got, By::Injectaload),
        (vec![5, 6, 7, 8, 9, 15], vec![1, 3, 11, 13]),
        "{:?}",
        got.findings
    );
}

#[test]
fn a_side_with_no_basic_reads_when_the_loader_is_named() {
    let tape = vec![turbo(4000, 3), turbo(1500, 4)];
    for loader in [By::Injectaload, By::Excelerator] {
        let got = decode(&tape, Loaders::Only(loader));
        whole(&got, &tape, 1.0..=1.0).unwrap();
        assert_eq!(read_by(&got, loader), (vec![0, 1], vec![]), "{loader:?}: {:?}", got.findings);
    }
}

#[test]
fn a_short_rom_block_between_turbo_blocks_stays_the_roms() {
    // A ROM block's pairs, 1,710 and 3,420 T, lie inside Injectaload's windows, so the loader
    // reads its bits alike; where the ROM's checksum holds over the same bytes, the block is the
    // ROM's, however little its length proves.
    let tape: Vec<Block> = [
        injectaload_basic(),
        vec![
            stage(),
            turbo(3000, 1),
            standard(checksummed(vec![0x42, 1, 2, 3, 4, 5, 6, 7, 8]), 1000),
            turbo(2000, 2),
        ],
    ]
    .concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got, By::Injectaload), (vec![5, 7], vec![1, 3]), "{:?}", got.findings);
}

#[test]
fn a_rom_header_the_loader_misreads_stays_the_roms() {
    // A ROM 0 bit's pair, 1,710 T, lies close under the loader's threshold, and a 44.1 kHz recording puts
    // some a sample longer: here every 0 bit plays at 873 T a half, a 1 to Excelerator's loop and a 0
    // to the ROM's.
    let h = header(0, "\u{16}\0\0No1\r\u{6}\u{6} ", 434);
    let Body::Standard { data, .. } = &h.body else { unreachable!() };
    let long = Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero: 873,
        one: 1710,
        pilot_len: 8063,
        used_bits: 8,
        pause: 1000,
        data: data.clone(),
    });
    let got = decode(&[long, turbo(2000, 1)], Loaders::Only(By::Excelerator));
    assert!(
        matches!(&got.blocks[0].body, Body::Standard { data: d, .. } if d == data),
        "{:?}",
        got.blocks[0]
    );
    assert_eq!(read_by(&got, By::Excelerator), (vec![1], vec![]), "{:?}", got.findings);
}

#[test]
fn a_turbo_blocks_last_bits_stay_whatever_its_bytes_add_up_to() {
    // A turbo block holds no ROM checksum, so bits past its last whole byte are its own even
    // where the whole bytes XOR to 0.
    let mut seed = 1;
    let block = loop {
        let b = turbo(100, seed);
        if let Body::Turbo { data, used_bits, .. } = &b.body {
            if *used_bits < 8 && data[..data.len() - 1].iter().fold(0, |x, &d| x ^ d) == 0 {
                break b;
            }
        }
        seed += 1;
    };
    let tape = vec![block];
    let got = decode(&tape, Loaders::Only(By::Injectaload));
    whole(&got, &tape, 1.0..=1.0).unwrap();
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

fn tape_of(basic: Vec<Block>) -> Vec<Block> {
    [basic, vec![stage(), turbo(3000, 1), turbo(1500, 2)]].concat()
}

#[test]
fn a_recording_of_either_tape_reads_whole() {
    for (basic, loader) in [(injectaload_basic(), By::Injectaload), (excelerator_basic(), By::Excelerator)] {
        let tape = tape_of(basic);
        let x = render(&tape);
        let got = decode_wav(&x);
        whole(&got, &tape, 0.97..=1.03).unwrap();
        assert_eq!(read_by(&got, loader), (vec![5, 6], vec![1, 3]), "{:?}", got.findings);
        // Worn as a cassette wears, inside what `where_the_injecta_reader_gives_out` measures.
        for (what, worn) in [
            ("hiss", hiss(&x, 22, 7)),
            ("treble", spacing_loss(&x, 44100, 3.0)),
            ("wow", wow(&x, 44100, 0.10, 1.0)),
            ("slow", play_at(&x, 1.3)),
            ("fast", play_at(&x, 0.85)),
        ] {
            let got = decode_wav(&worn);
            whole(&got, &tape, 0.8..=1.35)
                .unwrap_or_else(|e| panic!("{loader:?} {what}: {e}\n{:?}", got.findings));
        }
    }
}

/// The last step of each defect the reader reads each tape whole through, printed; run with
/// `cargo test --release -p tapeti-decode --test injecta -- --ignored --nocapture`.
#[test]
#[ignore]
fn where_the_injecta_reader_gives_out() {
    for (name, basic) in [("Injectaload", injectaload_basic()), ("Excelerator", excelerator_basic())] {
        let tape = tape_of(basic);
        let x = render(&tape);
        let reads = |worn: &[f32]| whole(&decode_wav(worn), &tape, 0.7..=1.6).is_ok();
        let last = |what: &str, steps: &[f64], at: &dyn Fn(f64) -> Vec<f32>| {
            let tolerance = steps.iter().take_while(|&&s| reads(&at(s))).last();
            println!("{name} {what}: whole through {tolerance:?} of {steps:?}");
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
}
