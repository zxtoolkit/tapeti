// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! G.B. Max's plain routine run at every phase (`common::rom`, with its own [`Loop`], counted
//! from the code its BASIC loader's REM copies to `FF4D`): the ROM's `LD-BYTES` with an edge
//! routine 87 T quicker behind every edge and a bit pair from `D2h` against `CP E1h`. Then the
//! scheme against the ROM's, and the signature its BASIC loader carries.

mod common;

use common::bounds::{every, holds_locking, payload, short_halves, Frame, Nominal, Quantity};
use common::rom::Loop;
use tapeti_decode::framing::ROM;
use tapeti_decode::loaders::{
    gb_max_routine, recognise, Loader as By, Loaders, Signature, GB_MAX, GB_MAX_COMPARE, GB_MAX_COMPARE_AT,
    GB_MAX_EDGE, GB_MAX_EDGE_AT,
};

/// The saver's half-waves: the ROM's pilot at 2,165 T, both sync pulses at 714 T, bits at 566 and
/// 1,133 T.
const SAVER: Nominal = Nominal { pilot: 2165.0, sync1: 714.0, sync2: 714.0, zero: 566.0, one: 1133.0 };

/// A block as the routine reads one: the flag `0x00` the releases' calls ask for, 64 bytes and
/// the ROM's checksum.
fn block() -> Frame {
    let mut bytes = vec![0x00];
    bytes.extend(payload(1, 64));
    bytes.push(bytes.iter().fold(0, |x, &b| x ^ b));
    let bits = bytes.iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1)).collect();
    Frame { flag: 0x00, len: 64, bits, bytes }
}

#[test]
fn the_routine_holds_its_bounds() {
    // The lock is the ROM's, a second's wait and 256 pairs: 2,128 half-waves called with `B` at 0, 2,130
    // where the caller's `B` leaves the wait its longest.
    let mut b = vec![
        (Quantity::Speed, 1346.0, 1347.0),
        (Quantity::Sync1, 59.0, 58.0),
        (Quantity::Sync1, 961.0, 962.0),
        (Quantity::Sync2, 59.0, 58.0),
        (Quantity::Sync2, 3202.0, 3203.0),
        (Quantity::ZeroPair, 811.0, 810.0),
        (Quantity::ZeroPair, 1596.0, 1597.0),
        (Quantity::OnePair, 1658.0, 1657.0),
        (Quantity::OnePair, 3366.0, 3367.0),
        (Quantity::Pilot, 3268.0, 3269.0),
    ];
    b.extend(short_halves(59.0));
    holds_locking(Loop::GB_MAX, &block(), &SAVER, &b, (2128.0, 2130.0));
    // 1 bits stretched up to 1,421 T a half read as 1s.
    assert!(every(Loop::GB_MAX, &block(), &SAVER, Quantity::OnePair, 2842.0));
}

#[test]
fn the_scheme_is_the_roms_but_for_the_edge_routine_and_the_bit_loop() {
    // Every edge 87 T quicker than the ROM's, a search 112 T; the counters of the lock the ROM's.
    let (g, r) = (Loop::GB_MAX, Loop::ROM);
    let edges = |l: Loop| {
        [
            l.second,
            l.leader,
            l.leader_first,
            l.sync_from_leader,
            l.sync,
            l.sync2,
            l.wait,
            l.bit_flag,
            l.bit_first_byte,
            l.bit_byte,
            l.bit,
        ]
    };
    assert!(edges(r).iter().zip(edges(g)).all(|(r, g)| r - g == 87.0), "{:?}", edges(g));
    assert_eq!(r.start - g.start, 112.0);
    assert_eq!((g.read, g.leader_b, g.leader_few, g.sync_b, g.sync_pilot), (59.0, 0x9C, 0xC6, 0xC9, 0xD4));
    assert_eq!((g.bit_b, g.byte_b, g.one), (0xD2, 0xD4, 0xE1));
    assert_eq!((g.flag, g.parity, g.pairs, g.leader_pairs), (true, false, 8, 256));
    // The threshold, in the middle of the mid-byte bits' band, 1,599 to 1,658 T, and inside every
    // position's (`every_scheme_is_its_loop` in `tests/injecta.rs`); the ROM's 2,510 T would read
    // every bit of the saver's as a 0.
    assert_eq!(GB_MAX.one_above, 1628.0);
    const { assert!(2.0 * SAVER.one < ROM.one_above) };
    assert_eq!(
        (GB_MAX.zero, GB_MAX.one, GB_MAX.pilot, GB_MAX.sync1, GB_MAX.sync2),
        (566.0, 1133.0, 2165.0, 714.0, 714.0)
    );
    const { assert!(!GB_MAX.headers && GB_MAX.checksum && GB_MAX.whole_bytes) };
}

/// A 354-byte BASIC block, flag and checksum included, with `pieces` at their offsets and every
/// other byte 0.
fn basic(pieces: &[(usize, &[u8])]) -> Vec<u8> {
    let mut b = vec![0x00; 354];
    b[..6].copy_from_slice(&[0xFF, 0x00, 0x00, 0x2F, 0x01, 0xEA]);
    for &(at, piece) in pieces {
        b[at..at + piece.len()].copy_from_slice(piece);
    }
    b[353] = b[..353].iter().fold(0, |x, &v| x ^ v);
    b
}

#[test]
fn the_signature_is_the_routines_edge_routine_and_its_bit_loops_compare() {
    // The routine at 0x81 of the block, 0x80 into its program, where the REM's code copies it
    // from; anywhere else in the block too, the compare at its distance in front of the edge
    // routine.
    let at = 0x81;
    let named = basic(&[(at + GB_MAX_EDGE_AT, &GB_MAX_EDGE), (at + GB_MAX_COMPARE_AT, &GB_MAX_COMPARE)]);
    assert_eq!((recognise(&named), gb_max_routine(&named)), (Some(Signature::GbMax), Some(at)));
    let moved = basic(&[(0x20 + GB_MAX_EDGE_AT, &GB_MAX_EDGE), (0x20 + GB_MAX_COMPARE_AT, &GB_MAX_COMPARE)]);
    assert_eq!(gb_max_routine(&moved), Some(0x20));
    // Either piece alone names nothing; nor does the edge routine with the ROM's compare in front,
    // the compare a byte off, or the ROM's own edge routine, `LD A,16h` and no `PUSH AF`.
    assert_eq!(recognise(&basic(&[(at + GB_MAX_EDGE_AT, &GB_MAX_EDGE)])), None);
    assert_eq!(recognise(&basic(&[(at + GB_MAX_COMPARE_AT, &GB_MAX_COMPARE)])), None);
    let mut rom_bits = GB_MAX_COMPARE;
    rom_bits[1] = 0xCB;
    assert_eq!(
        recognise(&basic(&[(at + GB_MAX_EDGE_AT, &GB_MAX_EDGE), (at + GB_MAX_COMPARE_AT, &rom_bits)])),
        None
    );
    let off = at + GB_MAX_COMPARE_AT + 1;
    assert_eq!(recognise(&basic(&[(at + GB_MAX_EDGE_AT, &GB_MAX_EDGE), (off, &GB_MAX_COMPARE)])), None);
    let mut rom_edge = GB_MAX_EDGE;
    rom_edge[1] = 0x16;
    assert_eq!(
        recognise(&basic(&[(at + GB_MAX_EDGE_AT, &rom_edge), (at + GB_MAX_COMPARE_AT, &GB_MAX_COMPARE)])),
        None
    );
    assert_eq!(Signature::GbMax.loader(), By::GbMax);
    assert_eq!(Signature::GbMax.title(), "G.B. Max");
    assert_eq!(By::by_name("gbmax"), Some(By::GbMax));
    assert_eq!(By::GbMax.schemes(), std::slice::from_ref(&GB_MAX));
    assert!(By::GbMax.checksum());
    assert_eq!(Loaders::all().last(), Some(&Loaders::Only(By::GbMax)));
}

#[test]
fn a_block_carrying_the_routine_and_biturbo_s_text_is_named_by_the_routine() {
    // `G.B. MAX` at 0x49, where Biturbo's part headers carry it, names Biturbo alone; with the
    // routine behind it, 40 bytes Biturbo's routines do not hold, the block is G.B. Max's.
    let text: (usize, &[u8]) = (0x49, b"G.B. MAX");
    assert_eq!(recognise(&basic(&[text])), Some(Signature::Biturbo));
    let at = 0x81;
    let both = basic(&[text, (at + GB_MAX_EDGE_AT, &GB_MAX_EDGE), (at + GB_MAX_COMPARE_AT, &GB_MAX_COMPARE)]);
    assert_eq!((recognise(&both), gb_max_routine(&both)), (Some(Signature::GbMax), Some(at)));
}

// ---- the reading -------------------------------------------------------------------------

use std::sync::atomic::AtomicBool;
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_pulses_as, Decoded, Finding};
use tapeti_decode::pulses::of_blocks;

/// The BASIC loader's block, the routine's pieces at 0x81: what names the loader.
fn loader() -> Vec<u8> {
    let at = 0x81;
    basic(&[(at + GB_MAX_EDGE_AT, &GB_MAX_EDGE), (at + GB_MAX_COMPARE_AT, &GB_MAX_COMPARE)])
}

fn standard(data: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::Standard { pause, data })
}

/// `flag`, `bytes` and the checksum that XORs them to 0.
fn framed(flag: u8, bytes: &[u8]) -> Vec<u8> {
    let mut d = vec![flag];
    d.extend(bytes);
    d.push(d.iter().fold(0, |x, &b| x ^ b));
    d
}

/// A Program header named `name` asking for `len` bytes, its pause 1 ms.
fn rom_header(name: &str, len: usize) -> Block {
    let mut h = vec![0x00];
    h.extend(format!("{name:<10}").as_bytes());
    h.extend((len as u16).to_le_bytes());
    h.extend(0u16.to_le_bytes());
    h.extend((len as u16).to_le_bytes());
    standard(framed(0x00, &h), 1)
}

/// A block as the files write one: a turbo block behind the ROM's pilot and both sync pulses at
/// 714 T, its bits at `bits`.
fn turbo(bits: (u16, u16), data: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::Turbo {
        pilot: 2165,
        sync1: 714,
        sync2: 714,
        zero: bits.0,
        one: bits.1,
        pilot_len: 8100,
        used_bits: 8,
        pause,
        data,
    })
}

const BITS: (u16, u16) = (566, 1133);

/// A part: the Program header and the BASIC loader behind it with no pause, a screen of 0x300 bytes
/// at pause 0 and a game of 0x900, each under flag `0x00` and the ROM's checksum, at `bits`, the
/// bytes from `seed`.
fn part(name: &str, bits: (u16, u16), seed: u64) -> Vec<Block> {
    let basic = loader();
    vec![
        rom_header(name, basic.len() - 2),
        standard(basic, 0),
        turbo(bits, framed(0x00, &payload(seed, 0x300)), 0),
        turbo(bits, framed(0x00, &payload(seed + 1, 0x900)), 1000),
    ]
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    let p = of_blocks(tape).unwrap();
    decode_pulses_as(loaders, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

fn carrying(blocks: &[Block]) -> Vec<&Block> {
    blocks.iter().filter(|b| matches!(b.body, Body::Standard { .. } | Body::Turbo { .. })).collect()
}

fn bytes_of(b: &Block) -> &[u8] {
    match &b.body {
        Body::Standard { data, .. } | Body::Turbo { data, .. } => data,
        _ => &[],
    }
}

/// The blocks a decode says G.B. Max read, with the checksum's verdict, and those whose signature
/// named it.
fn read_by(got: &Decoded) -> (Vec<(usize, Option<bool>)>, Vec<usize>) {
    let (mut read, mut named) = (Vec::new(), Vec::new());
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: By::GbMax, checked } => read.push((block, checked)),
            Finding::Loader { block, loader: By::GbMax, .. } => named.push(block),
            _ => {}
        }
    }
    (read, named)
}

/// `got` holds `tape`'s bytes block for block, its standard blocks standard and its turbo blocks
/// G.B. Max's at the scheme's timings with the checksum holding, the blocks at `named` naming it,
/// and nothing a problem.
fn whole(got: &Decoded, tape: &[Block], named: &[usize]) {
    let (g, w) = (carrying(&got.blocks), carrying(tape));
    assert_eq!(g.len(), w.len(), "{:?}", got.findings);
    let mut turbo = Vec::new();
    for (k, (g, w)) in g.iter().zip(&w).enumerate() {
        assert_eq!(bytes_of(g), bytes_of(w), "block {k}");
        match (&g.body, &w.body) {
            (Body::Standard { .. }, Body::Standard { .. }) => {}
            (Body::Turbo { pilot, sync1, sync2, zero, one, .. }, Body::Turbo { .. }) => {
                assert_eq!((*pilot, *sync1, *sync2, *zero, *one), (2165, 714, 714, 566, 1133));
                turbo.push(());
            }
            (a, b) => panic!("block {k} is {a:?}, not {b:?}"),
        }
    }
    let (read, by) = read_by(got);
    assert_eq!(read.len(), turbo.len(), "{:?}", got.findings);
    assert!(read.iter().all(|&(_, c)| c == Some(true)), "{:?}", got.findings);
    assert_eq!(by, named, "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

#[test]
fn a_part_reads_whole_and_the_rom_alone_reads_its_bits_as_0s() {
    let t = part("part", BITS, 1);
    whole(&decode(&t, Loaders::Recognised), &t, &[1]);
    // A 1 pair, 2,266 T, lies under the ROM's band: the ROM reads bytes of 0x00, never the saver's.
    let rom = decode(&t, Loaders::Only(By::Rom));
    assert!(read_by(&rom).0.is_empty(), "{:?}", rom.findings);
    assert!(carrying(&rom.blocks).iter().all(|b| bytes_of(b) != bytes_of(&t[3])), "{:?}", rom.blocks);
}

#[test]
fn ones_a_recording_stretched_past_twice_a_0_read_whole() {
    // 0 bits at 583 to 603 T and 1 bits at 1,246 to 1,421 T, 2.3 times the 0s: the ROM's reader takes
    // every 1 for a merged pair at the 0 bits' speed and a run of 0xFF for a pilot. The scheme's
    // 1,628 T reads them all.
    for bits in [(590, 1368), (603, 1421), (583, 1246)] {
        let mut t = part("stretched", bits, 10);
        // 0xFF runs, which the ROM's reader stopped at.
        let Body::Turbo { data, .. } = &mut t[3].body else { unreachable!() };
        data[100..140].fill(0xFF);
        let last = data.len() - 1;
        data[last] = data[..last].iter().fold(0, |x, &b| x ^ b);
        whole(&decode(&t, Loaders::Recognised), &t, &[1]);
    }
}

#[test]
fn a_rom_header_ends_a_part_and_the_next_basic_loader_names_it_again() {
    let mut t = part("one", BITS, 20);
    t.extend(part("two", BITS, 30));
    whole(&decode(&t, Loaders::Recognised), &t, &[1, 5]);
    // A standard block behind a part, under the loader still in force, is the ROM's.
    let mut t = part("three", BITS, 40);
    t.push(standard(framed(0xFF, &payload(41, 0x200)), 1000));
    whole(&decode(&t, Loaders::Recognised), &t, &[1]);
}

#[test]
fn only_gb_max_reads_a_side_with_no_basic_loader() {
    let t = part("side", BITS, 50);
    let side = &t[2..];
    whole(&decode(side, Loaders::Only(By::GbMax)), side, &[]);
    // Under the default the ROM reads a side that names no loader, and the blocks are measured.
    let got = decode(side, Loaders::Recognised);
    assert!(read_by(&got).0.is_empty(), "{:?}", got.findings);
    let measured = got.findings.iter().filter(|f| matches!(f, Finding::Measured { .. })).count();
    assert_eq!(measured, 2, "{:?}", got.findings);
}

// ---- the sample -------------------------------------------------------------------------

use common::degrade::{hiss, wow};
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::parser::parse_tzx;
use tapeti_decode::entry::{decode_file, Channels};
use tapeti_decode::waveform::filter::Filter;

fn sample() -> Vec<Block> {
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (G.B. Max).tzx").unwrap();
    parse_tzx(&bytes).unwrap().blocks
}

/// `blocks` as the Spectrum plays them, a square wave of ±0.5 at 44.1 kHz.
fn render(blocks: &[Block]) -> Vec<f32> {
    let order = playback_order(blocks, FlowOptions::default());
    render_tape(blocks, RenderOptions { sample_rate: 44100, mic: false, amplitude: 0.5 }, &order)
}

fn decode_wav(wav: &[u8]) -> Decoded {
    let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("none".into()) };
    decode_file(
        "t.wav",
        wav,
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
fn the_sample_tape_reads_whole() {
    // The BASIC loader whose REM carries the routine 0x80 into its program, a screen and a game at
    // its speed, and a block the ROM reads behind them.
    let t = sample();
    assert_eq!(gb_max_routine(bytes_of(&t[2])), Some(0x81));
    // The decode has no archive info in front: the BASIC loader is its block 1.
    whole(&decode(&t, Loaders::Recognised), &t, &[1]);
}

#[test]
fn a_recording_of_the_sample_reads_whole_through_hiss_and_wow() {
    let t = sample();
    let x = render(&t);
    for (what, worn) in [("clean", x.clone()), ("hiss", hiss(&x, 24, 7)), ("wow", wow(&x, 44100, 0.05, 1.0))]
    {
        let got = decode_wav(&encode_wav(&worn, 44100, 16));
        let (g, w) = (carrying(&got.blocks), carrying(&t));
        assert_eq!(g.len(), w.len(), "{what}: {:?}", got.findings);
        assert!(g.iter().zip(&w).all(|(g, w)| bytes_of(g) == bytes_of(w)), "{what}");
        let (read, named) = read_by(&got);
        assert_eq!((read.len(), named.len()), (2, 1), "{what}: {:?}", got.findings);
        assert!(read.iter().all(|&(_, c)| c == Some(true)), "{what}: {:?}", got.findings);
        assert!(!got.findings.iter().any(Finding::is_problem), "{what}: {:?}", got.findings);
    }
}
