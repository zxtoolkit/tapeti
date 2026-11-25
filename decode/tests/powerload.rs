// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Power-Load's loader run at every phase (`common::rom`, with its own [`Loop`]s, counted from the
//! routine's code): a copy of the ROM's `LD-BYTES` reading every 58 T, at the ROM's speed with the
//! ROM's counters, or at twice it with a shorter delay and its own. Then the reader: synthetic
//! tapes in the shape its releases take, decoded whole at either speed.

mod common;

use common::bounds::{holds, payload, short_halves, Frame, Nominal, Quantity};
use common::degrade::{hiss, spacing_loss, speed as play_at, wow};
use common::rom::Loop;
use common::{lengths, pulses, same_tape};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding};
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature, POWER_LOAD};
use tapeti_decode::pulses::of_blocks;
use tapeti_decode::waveform::filter::Filter;

/// The saver's half-waves at the ROM's speed: the ROM's pilot and bits, both sync pulses at
/// 2,450 Hz.
const SLOW: Nominal = Nominal { pilot: 2168.0, sync1: 714.0, sync2: 714.0, zero: 855.0, one: 1710.0 };
/// At twice it: bits at 4,100 and 2,050 Hz, a little under half the ROM's.
const FAST: Nominal = Nominal { zero: 427.0, one: 854.0, ..SLOW };

/// A part as the loader reads one: the flag `0x84` and 65 bytes, none of them checked.
fn frame() -> Frame {
    let mut bytes = vec![0x84u8];
    bytes.extend(payload(1, 65));
    let bits = bytes.iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1)).collect();
    Frame { flag: 0x84, len: 64, bits, bytes }
}

#[test]
fn the_fast_loop_holds_its_bounds() {
    // At 58 T a read and 176 T less behind every edge: the first sync pulse to 862 T, the second
    // to 2,970 T; a 0 pair to 1,224 T at a byte's first bit, a 1 from 1,302 T, run out past
    // 2,268 T; a tape 1.207 slow or 0.804 fast, where a bit reads as the other.
    let mut b = vec![
        (Quantity::Speed, 1207.0, 1208.0),
        (Quantity::Speed, 804.0, 803.0),
        (Quantity::Sync1, 58.0, 57.0),
        (Quantity::Sync1, 862.0, 863.0),
        (Quantity::Sync2, 58.0, 57.0),
        (Quantity::Sync2, 2970.0, 2971.0),
        (Quantity::ZeroPair, 637.0, 636.0),
        (Quantity::ZeroPair, 1224.0, 1225.0),
        (Quantity::OnePair, 1302.0, 1301.0),
        (Quantity::OnePair, 2268.0, 2269.0),
    ];
    b.extend(short_halves(58.0));
    holds(Loop::POWER_LOAD_FAST, &frame(), &FAST, &b);
}

#[test]
fn the_slow_loop_holds_the_roms_bounds_at_58_t_a_read() {
    // The ROM's windows less what a read 1 T shorter and the shorter exits take: the first sync
    // pulse to 1,038 T, the second to 3,322 T; a 0 pair to 2,446 T, a 1 from 2,524 T, run out past
    // 5,462 T; a tape 1.430 slow, where a 0 pair reaches the threshold.
    let mut b = vec![
        (Quantity::Speed, 1430.0, 1431.0),
        (Quantity::Sync1, 58.0, 57.0),
        (Quantity::Sync1, 1038.0, 1039.0),
        (Quantity::Sync2, 58.0, 57.0),
        (Quantity::Sync2, 3322.0, 3323.0),
        (Quantity::ZeroPair, 967.0, 966.0),
        (Quantity::ZeroPair, 2446.0, 2447.0),
        (Quantity::OnePair, 2524.0, 2523.0),
        (Quantity::OnePair, 5462.0, 5463.0),
    ];
    b.extend(short_halves(58.0));
    holds(Loop::POWER_LOAD, &frame(), &SLOW, &b);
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
    h.extend([0x00, 0x00, 0xE6, 0x01]);
    standard(checksummed(h), 1000)
}

const HEY: &[u8] = b"(HEY! LOOK BILL, ANOTHER PIRATE)";
const NAME: &[u8] = b"POWER-LOAD48";

/// The BASIC program block, 498 bytes behind the flag, carrying `texts` each at its offset.
fn program(texts: &[(&[u8], usize)]) -> Vec<u8> {
    let mut d: Vec<u8> = vec![0xFF, 0x00, 0x00, 0x70, 0x00];
    d.extend((d.len()..=498).map(|i| (i * 13 + 5) as u8));
    for &(text, at) in texts {
        d[at..at + text.len()].copy_from_slice(text);
    }
    checksummed(d)
}

#[test]
fn its_basic_program_names_it() {
    assert_eq!(recognise(&program(&[(HEY, 0x0F), (NAME, 0x3F)])), Some(Signature::PowerLoad));
    assert_eq!(recognise(&program(&[(HEY, 0x0F)])), Some(Signature::PowerLoad));
    assert_eq!(recognise(&program(&[(NAME, 0x3F)])), Some(Signature::PowerLoad));
    assert_eq!(recognise(&program(&[(NAME, 0x41)])), None);
    assert_eq!(recognise(&program(&[])), None);
    assert_eq!(Signature::PowerLoad.loader(), By::PowerLoad);
    assert_eq!(Signature::PowerLoad.title(), "Power-Load");
    assert_eq!(By::by_name("power-load"), Some(By::PowerLoad));
    assert_eq!(By::PowerLoad.schemes(), &POWER_LOAD);
    assert!(!By::PowerLoad.checksum());
}

// ---- the reader -------------------------------------------------------------------------

/// The BASIC pair and the decryptor's block in front of every release's stream.
fn basic() -> Vec<Block> {
    let p = program(&[(HEY, 0x0F), (NAME, 0x3F)]);
    let mut decryptor = vec![0x07];
    decryptor.extend(payload(7, 400));
    vec![header("GAME", p.len() - 2), standard(p, 1200), standard(checksummed(decryptor), 2000)]
}

/// The stream behind one pilot, as a release's saver writes it at the scheme's timings: the first
/// part's flag `0x84`, then `n` bytes of every part behind it, no checksum anywhere.
fn stream(scheme: usize, n: usize, seed: u64, pause: u16) -> Block {
    let mut data = vec![0x84];
    data.extend(payload(seed, n));
    let mut b = By::PowerLoad.block_at(&POWER_LOAD[scheme], data, 3200, 8);
    if let Body::Turbo { pause: p, .. } = &mut b {
        *p = pause;
    }
    Block::new(b)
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

/// `got` reads `tape` whole: every block with its bytes, timings and every pause as long within
/// `speed`, the turbo blocks' pilots counted within 2%.
fn whole(got: &Decoded, tape: &[Block], speed: std::ops::RangeInclusive<f64>) -> Result<(), String> {
    same_tape(&without_pilot_count(&got.blocks), &without_pilot_count(tape), speed)?;
    for (i, (g, w)) in got.blocks.iter().zip(tape).enumerate() {
        if let (Body::Turbo { pilot_len: a, zero: z, .. }, Body::Turbo { pilot_len: b, zero: y, .. }) =
            (&g.body, &w.body)
        {
            if a.abs_diff(*b) > b / 50 {
                return Err(format!("block {i} has a pilot of {a} pulses, not {b}"));
            }
            if z != y {
                return Err(format!("block {i} is written at {z} T a 0 bit, not {y}"));
            }
        }
    }
    Ok(())
}

/// The blocks `got` says Power-Load read, and those whose signature named it.
fn read_by(got: &Decoded) -> (Vec<usize>, Vec<usize>) {
    let mut read = Vec::new();
    let mut named = Vec::new();
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: By::PowerLoad, .. } => read.push(block),
            Finding::Loader { block, loader: By::PowerLoad, .. } => named.push(block),
            _ => {}
        }
    }
    (read, named)
}

#[test]
fn its_basic_puts_it_in_force_and_its_stream_reads_whole_at_either_speed() {
    for scheme in [0, 1] {
        let tape: Vec<Block> = [basic(), vec![stream(scheme, 20_000, 1, 3000)]].concat();
        let got = decode(&tape, Loaders::Recognised);
        whole(&got, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("scheme {scheme}: {e}"));
        assert_eq!(read_by(&got), (vec![3], vec![1]), "scheme {scheme}: {:?}", got.findings);
        assert!(!got.findings.iter().any(Finding::is_problem), "scheme {scheme}: {:?}", got.findings);
    }
    // The ROM alone reads the slow stream's bits as its own, under a checksum that fails, and the
    // fast one's as 0s.
    let rom = decode(&[basic(), vec![stream(0, 20_000, 1, 3000)]].concat(), Loaders::Only(By::Rom));
    assert!(rom.findings.contains(&Finding::BadChecksum { block: 3 }), "{:?}", rom.findings);
    let rom = decode(&[basic(), vec![stream(1, 20_000, 1, 3000)]].concat(), Loaders::Only(By::Rom));
    assert!(matches!(&rom.blocks[3].body, Body::Standard { data, .. } if data.iter().all(|&v| v == 0)));
}

#[test]
fn a_compilation_side_reads_each_game() {
    // Two games on a side, the first at the ROM's speed, the second at twice it.
    let tape: Vec<Block> =
        [basic(), vec![stream(0, 9000, 1, 3000)], basic(), vec![stream(1, 12_000, 2, 3000)]].concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![3, 7], vec![1, 5]), "{:?}", got.findings);
}

#[test]
fn a_stream_that_lost_lobes_reads_whole_with_no_checksum_to_ask() {
    // A lobe that never crosses runs three half-waves into one pulse, and the pair that holds it is two
    // bits. The routine reads it as one, every byte behind it a bit early, and checks nothing; so does no
    // reading here, and the pair is read as its two bits at once. Four lobes lost, at either speed.
    for scheme in [0, 1] {
        let tape = vec![stream(scheme, 8000, 3, 2000)];
        let mut lens = lengths(&of_blocks(&tape).unwrap());
        let bits = lens.iter().position(|&t| t != 2168).unwrap() + 2;
        for i in [60_003, 20_002, 5000, 1001] {
            let merged = lens[bits + i - 1..bits + i + 2].iter().sum();
            lens.splice(bits + i - 1..bits + i + 2, [merged]);
        }
        let got = decode_pulses_as(
            Loaders::Only(By::PowerLoad),
            &pulses(&lens),
            3_500_000,
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .unwrap();
        whole(&got, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("scheme {scheme}: {e}\n{:?}", got.findings));
        assert!(
            got.findings.contains(&Finding::LostLobe { block: 0, checksum: false, disputed: false }),
            "scheme {scheme}: {:?}",
            got.findings
        );
    }
}

#[test]
fn a_side_with_no_basic_reads_when_the_loader_is_named() {
    let tape = vec![stream(1, 8000, 3, 2000), stream(0, 4000, 4, 2000)];
    let got = decode(&tape, Loaders::Only(By::PowerLoad));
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

fn tape_of(scheme: usize) -> Vec<Block> {
    [basic(), vec![stream(scheme, 6000, 1, 3000)]].concat()
}

#[test]
fn a_recording_at_either_speed_reads_whole() {
    for scheme in [0, 1] {
        let tape = tape_of(scheme);
        let x = render(&tape);
        let got = decode_wav(&x);
        whole(&got, &tape, 0.97..=1.03).unwrap_or_else(|e| panic!("scheme {scheme}: {e}"));
        assert_eq!(read_by(&got), (vec![3], vec![1]), "scheme {scheme}: {:?}", got.findings);
        // Worn as a cassette wears, inside what `where_the_power_load_reader_gives_out` measures.
        for (what, worn) in [
            ("hiss", hiss(&x, 22, 7)),
            ("treble", spacing_loss(&x, 44100, 3.0)),
            ("wow", wow(&x, 44100, 0.05, 1.0)),
            ("slow", play_at(&x, 1.15)),
            ("fast", play_at(&x, 0.9)),
        ] {
            let got = decode_wav(&worn);
            whole(&got, &tape, 0.8..=1.35)
                .unwrap_or_else(|e| panic!("scheme {scheme} {what}: {e}\n{:?}", got.findings));
        }
    }
}

/// The last step of each defect the reader reads each tape whole through, printed; run with
/// `cargo test --release -p tapeti-decode --test powerload -- --ignored --nocapture`.
#[test]
#[ignore]
fn where_the_power_load_reader_gives_out() {
    for (name, scheme) in [("Power-Load", 0), ("Power-Load, fast", 1)] {
        let tape = tape_of(scheme);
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
