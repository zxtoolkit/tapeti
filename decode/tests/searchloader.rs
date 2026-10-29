// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The Search Loader's reader: synthetic tapes in the shape its releases take, its stream in the
//! loader's own encoding of a byte (eight bits, an inversion bit and a 0 pair for every 0 past
//! five), decoded whole. The loader's bytes are nine to thirteen pairs, which the test oracle
//! (`common::rom`) does not model; its windows are the ROM's within a read.

mod common;

use common::bounds::payload;
use common::degrade::{hiss, spacing_loss, speed as play_at, wow};
use common::same_tape;
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding};
use tapeti_decode::framing::ROM;
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature, SEARCH_LOADER};
use tapeti_decode::pulses::of_blocks;
use tapeti_decode::waveform::filter::Filter;

#[test]
fn its_windows_lie_within_a_read_of_the_roms() {
    // Every pair alike: a 0 pair to 2,444 T at a byte's first (851 T of other work and 27 reads),
    // a 1 from 2,516 T inside the nine (864 T and 28 reads), the threshold between.
    let s = &SEARCH_LOADER;
    assert_eq!(s.after(851.0, 27.0), 2444.0);
    assert_eq!(s.after(s.bit_c, 28.0), 2516.0);
    assert!(s.after(868.0, 27.0) < s.one_above && s.one_above <= s.after(851.0, 28.0));
    for c in [s.bit_c, s.bit_c_byte, s.bit_c_first_byte, s.bit_c_flag] {
        assert!((c - ROM.bit_c).abs() <= ROM.read, "{c}");
    }
    assert_eq!((s.read, s.zero, s.one, s.bit_most), (ROM.read, ROM.zero, ROM.one, ROM.bit_most));
    const { assert!(!SEARCH_LOADER.headers && !SEARCH_LOADER.checksum && !SEARCH_LOADER.whole_bytes) };
}

// ---- the signature ----------------------------------------------------------------------

fn checksummed(mut data: Vec<u8>) -> Vec<u8> {
    data.push(data.iter().fold(0, |x, &d| x ^ d));
    data
}

fn standard(data: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::Standard { pause, data })
}

/// A program header named `name` asking for `len` bytes.
fn header(name: &str, len: usize) -> Block {
    let mut h = vec![0x00, 0x00];
    h.extend(format!("{name:<10}").as_bytes());
    h.extend((len as u16).to_le_bytes());
    h.extend([0x34, 0x00, 0x9B, 0x01]);
    standard(checksummed(h), 1000)
}

/// The two ways its code copies the ROM's character set.
const LDDR: &[u8] = &[0xED, 0xB8, 0x21, 0x00, 0x3D, 0xED, 0x5B];
const OUT: &[u8] = &[0xD3, 0xFE, 0x06, 0x03, 0x21, 0x00, 0x3D];

/// The BASIC program block, 408 bytes behind the flag, carrying `code` at `at`.
fn program(code: &[u8], at: usize) -> Vec<u8> {
    let mut d: Vec<u8> = vec![0xFF, 0x00, 0x00, 0x9B, 0x01];
    d.extend((d.len()..=408).map(|i| (i * 13 + 5) as u8));
    d[at..at + code.len()].copy_from_slice(code);
    checksummed(d)
}

#[test]
fn its_basic_program_names_it() {
    for (code, at) in [(LDDR, 153), (LDDR, 179), (OUT, 91), (OUT, 135)] {
        assert_eq!(recognise(&program(code, at)), Some(Signature::SearchLoader), "{at}");
    }
    assert_eq!(recognise(&program(OUT, 0xC0)), Some(Signature::SearchLoader));
    assert_eq!(recognise(&program(OUT, 0xC1)), None);
    assert_eq!(recognise(&program(&LDDR[..6], 153)), None);
    assert_eq!(Signature::SearchLoader.loader(), By::SearchLoader);
    assert_eq!(Signature::SearchLoader.title(), "Search Loader");
    assert_eq!(By::by_name("search-loader"), Some(By::SearchLoader));
    assert_eq!(By::SearchLoader.scheme(), &SEARCH_LOADER);
}

// ---- the reader -------------------------------------------------------------------------

/// The bits of a stream as the saver writes them: the pair the loader throws away, then each
/// byte its eight bits, inverted where it has fewer than four 0s, the bit that says so, and a 0
/// for every 0 past five.
fn bits_of(bytes: &[u8]) -> Vec<bool> {
    let mut bits = vec![false];
    for &v in bytes {
        let plain = v.count_zeros() >= 4;
        let byte = if plain { v } else { !v };
        bits.extend((0..8).map(|k| byte >> (7 - k) & 1 == 1));
        bits.push(!plain);
        let zeros = byte.count_zeros() + u32::from(plain);
        bits.extend(std::iter::repeat_n(false, (zeros - 5) as usize));
    }
    bits
}

/// A stream of `n` bytes behind one pilot, at the scheme's timings, its bits packed as they play.
fn stream(n: usize, seed: u64, pause: u16) -> Block {
    let bits = bits_of(&payload(seed, n));
    let data =
        bits.chunks(8).map(|c| c.iter().enumerate().fold(0u8, |a, (k, &b)| a | u8::from(b) << (7 - k)));
    let used = match bits.len() % 8 {
        0 => 8,
        r => r as u8,
    };
    let mut b = By::SearchLoader.block(data.collect(), 4800, used);
    if let Body::Turbo { pause: p, .. } = &mut b {
        *p = pause;
    }
    Block::new(b)
}

/// The BASIC pair in front of every release's stream.
fn basic() -> Vec<Block> {
    let p = program(LDDR, 153);
    vec![header("GAME", p.len() - 2), standard(p, 1000)]
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    let p = of_blocks(tape).unwrap();
    decode_pulses_as(loaders, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

/// `blocks` with every turbo block's pilot count set to 0.
fn without_pilot_count(blocks: &[Block]) -> Vec<Block> {
    blocks
        .iter()
        .map(|b| {
            let mut b = b.clone();
            if let Body::Turbo { pilot_len, .. } = &mut b.body {
                *pilot_len = 0;
            }
            b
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

/// The blocks `got` says the Search Loader read, and those whose signature named it.
fn read_by(got: &Decoded) -> (Vec<usize>, Vec<usize>) {
    let mut read = Vec::new();
    let mut named = Vec::new();
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: By::SearchLoader, .. } => read.push(block),
            Finding::Loader { block, loader: By::SearchLoader, .. } => named.push(block),
            _ => {}
        }
    }
    (read, named)
}

/// A release's side: its BASIC, its stream, then a game's level files as the ROM saves them.
fn tape() -> Vec<Block> {
    let mut level = vec![0xFF];
    level.extend(payload(9, 3000));
    let level_header = {
        let mut h = vec![0x00, 0x03];
        h.extend(b"level 1   ");
        h.extend(3000u16.to_le_bytes());
        h.extend([0x00, 0x80, 0x00, 0x80]);
        standard(checksummed(h), 1000)
    };
    [basic(), vec![stream(9000, 1, 3000), level_header, standard(checksummed(level), 2000)]].concat()
}

#[test]
fn its_basic_puts_it_in_force_and_its_stream_reads_whole() {
    let tape = tape();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    // The stream ends inside a byte, and the ROM header behind it ends the loader in force.
    assert!(matches!(got.blocks[2].body, Body::Turbo { used_bits, .. } if used_bits < 8));
    assert_eq!(read_by(&got), (vec![2], vec![1]), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    // The ROM alone reads the same bits, under a checksum that fails.
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert!(rom.findings.contains(&Finding::BadChecksum { block: 2 }), "{:?}", rom.findings);
}

#[test]
fn a_side_with_no_basic_reads_when_the_loader_is_named() {
    let tape = vec![stream(5000, 2, 2000), stream(3000, 3, 2000)];
    let got = decode(&tape, Loaders::Only(By::SearchLoader));
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![0, 1], vec![]), "{:?}", got.findings);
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
fn a_recording_reads_whole() {
    let tape = tape();
    let x = render(&tape);
    let got = decode_wav(&x);
    whole(&got, &tape, 0.97..=1.03).unwrap();
    assert_eq!(read_by(&got), (vec![2], vec![1]), "{:?}", got.findings);
    // Worn as a cassette wears, inside what `where_the_search_loader_reader_gives_out` measures: hiss
    // to 18 dB but for a burst of it behind the stream's last edge, which at 26 dB pairs into two
    // more bits that nothing tells from the stream's own.
    for (what, worn) in [
        ("hiss", hiss(&x, 22, 7)),
        ("treble", spacing_loss(&x, 44100, 3.0)),
        ("wow", wow(&x, 44100, 0.05, 1.0)),
        ("slow", play_at(&x, 1.3)),
        ("fast", play_at(&x, 0.85)),
    ] {
        let got = decode_wav(&worn);
        whole(&got, &tape, 0.8..=1.35).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
    }
}

/// The last step of each defect the reader reads the tape whole through, printed; run with
/// `cargo test --release -p tapeti-decode --test searchloader -- --ignored --nocapture`.
#[test]
#[ignore]
fn where_the_search_loader_reader_gives_out() {
    let tape = tape();
    let x = render(&tape);
    let reads = |worn: &[f32]| whole(&decode_wav(worn), &tape, 0.7..=1.6).is_ok();
    let last = |what: &str, steps: &[f64], at: &dyn Fn(f64) -> Vec<f32>| {
        let tolerance = steps.iter().take_while(|&&s| reads(&at(s))).last();
        println!("Search Loader {what}: whole through {tolerance:?} of {steps:?}");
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
