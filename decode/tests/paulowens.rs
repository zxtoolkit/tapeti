// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The Paul Owens Protection System's loader run at every phase (`common::rom`, with its own
//! [`Loop`], counted from the routine's code): the ROM's `LD-BYTES` with its bit threshold three reads
//! lower. Then the reader: synthetic tapes in the shape its releases take, decoded whole.

mod common;

use common::bounds::{holds, payload, short_halves, Frame, Nominal, Quantity};
use common::degrade::{hiss, spacing_loss, speed as play_at, wow};
use common::rom::Loop;
use common::{same_tape, span, stereo_wav, trash};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding};
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature, PAUL_OWENS};
use tapeti_decode::pulses::of_blocks;
use tapeti_decode::readers::Channel;
use tapeti_decode::waveform::filter::Filter;

/// The saver's half-waves: the ROM's pilot and sync, bits at 2,380 and 1,100 Hz.
const SAVER: Nominal = Nominal { pilot: 2168.0, sync1: 667.0, sync2: 735.0, zero: 735.0, one: 1591.0 };

/// A block as the loader is asked for one: the flag `0x98`, 64 bytes, the checksum.
fn frame() -> Frame {
    let mut bytes = vec![0x98u8];
    bytes.extend(payload(1, 64));
    bytes.push(bytes.iter().fold(0, |x, &b| x ^ b));
    let bits = bytes.iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1)).collect();
    Frame { flag: 0x98, len: 64, bits, bytes }
}

#[test]
fn the_loop_holds_its_bounds() {
    // The ROM's lock; a 0 pair to 2,301 T at a byte's first bit and a 1 from 2,375 T, each 177 T
    // under the ROM's; run out past 5,546 T, as the ROM's.
    let mut b = vec![
        (Quantity::Sync1, 59.0, 58.0),
        (Quantity::Sync1, 1048.0, 1049.0),
        (Quantity::Sync2, 59.0, 58.0),
        (Quantity::Sync2, 3423.0, 3424.0),
        (Quantity::ZeroPair, 970.0, 969.0),
        (Quantity::ZeroPair, 2301.0, 2302.0),
        (Quantity::OnePair, 2375.0, 2374.0),
        (Quantity::OnePair, 5546.0, 5547.0),
    ];
    b.extend(short_halves(59.0));
    holds(Loop::PAUL_OWENS, &frame(), &SAVER, &b);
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
    h.extend([0x1E, 0x0F, 0xA5, 0x02]);
    standard(checksummed(h), 1000)
}

/// A BASIC program block of `len` bytes behind the flag, carrying `text` at byte `at` of the
/// block.
fn program(len: usize, text: &[u8], at: usize) -> Vec<u8> {
    let mut d = vec![0xFF, 0x00, 0x00, 0x7C, 0x00, 0xEA];
    d.extend((d.len()..at).map(|i| (i * 13 + 5) as u8));
    d.extend(text);
    d.extend((d.len()..=len).map(|i| (i * 7 + 3) as u8));
    checksummed(d)
}

const TEXT: &[u8] = b"PAUL OWENS\x80PROTECTION SYSTEM";

#[test]
fn its_basic_program_names_it() {
    // At 0x527 of the 3,872-byte program, the space between the words the block graphic 0x80.
    assert_eq!(recognise(&program(3870, TEXT, 0x527)), Some(Signature::PaulOwens));
    assert_eq!(recognise(&program(3870, TEXT, 0x540)), Some(Signature::PaulOwens));
    assert_eq!(recognise(&program(3870, TEXT, 0x541)), None);
    assert_eq!(recognise(&program(3870, b"PAUL OWENS PROTECTION SYSTEM", 0x527)), None);
    assert_eq!(Signature::PaulOwens.loader(), By::PaulOwens);
    assert_eq!(Signature::PaulOwens.title(), "Paul Owens Protection System");
    assert_eq!(By::by_name("paul-owens"), Some(By::PaulOwens));
    assert_eq!(By::PaulOwens.scheme(), &PAUL_OWENS);
    assert!(By::PaulOwens.checksum());
}

// ---- the reader -------------------------------------------------------------------------

/// A turbo block of `n` bytes behind the flag `0x98`, as the saver writes it, the payload from
/// `bytes`.
fn turbo(bytes: Vec<u8>, pause: u16) -> Block {
    let mut d = vec![0x98];
    d.extend(bytes);
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero: 735,
        one: 1591,
        pilot_len: 2222,
        used_bits: 8,
        pause,
        data: checksummed(d),
    })
}

/// The BASIC pair in front of every release's turbo part.
fn basic() -> Vec<Block> {
    let p = program(3870, TEXT, 0x527);
    vec![header("GAME", p.len() - 2), standard(p, 5000)]
}

/// The first part of a release: the loader's next stage, a loading screen, then the game's code
/// in two blocks.
fn part() -> Vec<Block> {
    vec![
        turbo(payload(1, 512), 5000),
        turbo(payload(2, 6912), 5000),
        turbo(payload(3, 9000), 5000),
        turbo(payload(4, 4000), 9000),
    ]
}

/// A level as the releases carry them: a 4-byte block naming it, then 6,896 bytes, most of them
/// `0xFF`.
fn level(k: u8) -> Vec<Block> {
    let mut data = vec![0xFF; 6896];
    for (i, b) in payload(u64::from(k), 300).into_iter().enumerate() {
        data[i * 23] = b;
    }
    vec![turbo(vec![k, k], 500), turbo(data, 8000)]
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    let p = of_blocks(tape).unwrap();
    decode_pulses_as(loaders, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

/// `blocks` with every turbo block's pilot count set to 0 and its bits to the scheme's written
/// timings: the count a reader makes of a pilot is within a pulse or two of the saver's, and is
/// checked apart.
fn as_written(blocks: &[Block]) -> Vec<Block> {
    blocks
        .iter()
        .map(|b| match &b.body {
            Body::Turbo { used_bits, pause, data, .. } => {
                let mut w = By::PaulOwens.block(data.clone(), 0, *used_bits);
                if let Body::Turbo { pause: p, .. } = &mut w {
                    *p = *pause;
                }
                Block::new(w)
            }
            _ => b.clone(),
        })
        .collect()
}

/// `got` reads `tape` whole: every block with its bytes and every pause as long within `speed`,
/// the turbo blocks' pilots counted within 2%.
fn whole(got: &Decoded, tape: &[Block], speed: std::ops::RangeInclusive<f64>) -> Result<(), String> {
    let no_count = |b: &[Block]| {
        b.iter()
            .map(|b| match &b.body {
                Body::Turbo { .. } => {
                    let mut b = b.clone();
                    if let Body::Turbo { pilot_len, .. } = &mut b.body {
                        *pilot_len = 0;
                    }
                    b
                }
                _ => b.clone(),
            })
            .collect::<Vec<_>>()
    };
    same_tape(&no_count(&got.blocks), &as_written(tape), speed)?;
    for (i, (g, w)) in got.blocks.iter().zip(tape).enumerate() {
        if let (Body::Turbo { pilot_len: a, .. }, Body::Turbo { pilot_len: b, .. }) = (&g.body, &w.body) {
            if a.abs_diff(*b) > b / 50 {
                return Err(format!("block {i} has a pilot of {a} pulses, not {b}"));
            }
        }
    }
    Ok(())
}

/// The blocks `got` says Paul Owens' loader read, and those whose signature named it.
fn read_by(got: &Decoded) -> (Vec<usize>, Vec<usize>) {
    let mut read = Vec::new();
    let mut named = Vec::new();
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: By::PaulOwens, .. } => read.push(block),
            Finding::Loader { block, loader: By::PaulOwens, .. } => named.push(block),
            _ => {}
        }
    }
    (read, named)
}

#[test]
fn its_basic_puts_it_in_force_and_its_turbo_blocks_read_whole() {
    let tape: Vec<Block> = [basic(), part(), level(1), level(2)].concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), ((2..10).collect(), vec![1]), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    // The ROM alone reads the same bytes, as standard blocks: its windows hold both bits.
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert!(rom.blocks.iter().all(|b| matches!(b.body, Body::Standard { .. })));
    assert_eq!(rom.blocks.len(), tape.len());
}

#[test]
fn a_block_at_the_roms_speed_stays_the_roms() {
    // Some releases end their part with a block under the loader's flag at the ROM's timings,
    // which the loader reads as well: the bits' length says whose saver wrote it.
    let mut d = vec![0x98];
    d.extend(payload(9, 5000));
    let tape: Vec<Block> = [basic(), part(), vec![standard(checksummed(d), 3000)]].concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert!(matches!(got.blocks[6].body, Body::Standard { .. }), "{:?}", got.blocks[6]);
    assert_eq!(read_by(&got).0, vec![2, 3, 4, 5]);
}

#[test]
fn a_bad_checksum_is_a_problem() {
    let mut tape: Vec<Block> = [basic(), part()].concat();
    if let Body::Turbo { data, .. } = &mut tape[3].body {
        let n = data.len();
        data[n - 1] ^= 0x01;
    }
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(read_by(&got).0, vec![2, 3, 4, 5]);
    assert!(got.findings.contains(&Finding::BadChecksum { block: 3 }), "{:?}", got.findings);
}

#[test]
fn a_block_with_no_pause_behind_it_ends_at_its_checksum() {
    // The next block's pilot follows straight on, its first pulses pairing into a bit past the
    // checksum: the checksum says where the block ended.
    let mut tape: Vec<Block> = [basic(), part(), level(1)].concat();
    if let Body::Turbo { pause, .. } = &mut tape[5].body {
        *pause = 0;
    }
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap();
}

#[test]
fn a_side_with_no_basic_reads_when_the_loader_is_named() {
    let tape: Vec<Block> = [level(1), level(2)].concat();
    let got = decode(&tape, Loaders::Only(By::PaulOwens));
    whole(&got, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got), (vec![0, 1, 2, 3], vec![]), "{:?}", got.findings);
}

/// `blocks` as the Spectrum plays them, a square wave of ±0.5 at 44.1 kHz.
fn render(blocks: &[Block]) -> Vec<f32> {
    let order = playback_order(blocks, FlowOptions::default());
    render_tape(blocks, RenderOptions { sample_rate: 44100, mic: false, amplitude: 0.5 }, &order)
}

fn decode_wav(samples: &[f32]) -> Decoded {
    decode_bytes(&encode_wav(samples, 44100, 16))
}

/// The decode of a WAV file's bytes, the best of its channels kept.
fn decode_bytes(wav: &[u8]) -> Decoded {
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

fn tape() -> Vec<Block> {
    [basic(), part(), level(1)].concat()
}

#[test]
fn a_recording_reads_whole() {
    let tape = tape();
    let x = render(&tape);
    let got = decode_wav(&x);
    whole(&got, &tape, 0.97..=1.03).unwrap();
    assert_eq!(read_by(&got), ((2..8).collect(), vec![1]), "{:?}", got.findings);
    // Worn as a cassette wears, inside what `where_the_paul_owens_reader_gives_out` measures.
    for (what, worn) in [
        ("hiss", hiss(&x, 22, 7)),
        ("treble", spacing_loss(&x, 44100, 3.0)),
        ("wow", wow(&x, 44100, 0.10, 1.0)),
        ("slow", play_at(&x, 1.3)),
        ("fast", play_at(&x, 0.85)),
    ] {
        let got = decode_wav(&worn);
        whole(&got, &tape, 0.8..=1.35).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
    }
}

#[test]
fn a_channel_that_never_saw_the_loader_named_gives_its_blocks_up_to_the_one_that_did() {
    // The left channel loses the BASIC program, so the ROM stays in force there and reads every turbo
    // block as standard blocks that check out; the right loses two blocks.
    let tape = tape();
    let x = render(&tape);
    let mut left = x.clone();
    let mut right = x.clone();
    trash(&mut left, span(&tape, 1, render), 3);
    trash(&mut right, span(&tape, 4, render), 5);
    trash(&mut right, span(&tape, 7, render), 7);
    let got = decode_bytes(&stereo_wav(&left, &right));
    assert_eq!(got.findings.first(), Some(&Finding::Channel { kept: Channel::Left }), "{:?}", got.findings);
    let image = |b: &Block| match &b.body {
        Body::Standard { data, .. } | Body::Turbo { data, .. } => Some(data.clone()),
        _ => None,
    };
    let images: Vec<Option<Vec<u8>>> = got.blocks.iter().map(image).collect();
    assert_eq!(images, tape.iter().map(image).collect::<Vec<_>>(), "{:?}", got.findings);
    let turbo: Vec<usize> =
        (0..got.blocks.len()).filter(|&i| matches!(got.blocks[i].body, Body::Turbo { .. })).collect();
    assert_eq!(turbo, [2, 3, 5, 6], "{:?}", got.findings);
    assert_eq!(read_by(&got), (vec![2, 3, 5, 6], vec![1]), "{:?}", got.findings);
    for i in [2, 3, 5, 6] {
        assert!(
            got.findings.contains(&Finding::FromChannel { block: i, channel: Channel::Right }),
            "{:?}",
            got.findings
        );
    }
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

/// The last step of each defect the reader reads the tape whole through, printed; run with
/// `cargo test --release -p tapeti-decode --test paulowens -- --ignored --nocapture`.
#[test]
#[ignore]
fn where_the_paul_owens_reader_gives_out() {
    let tape = tape();
    let x = render(&tape);
    let reads = |worn: &[f32]| whole(&decode_wav(worn), &tape, 0.7..=1.6).is_ok();
    let last = |what: &str, steps: &[f64], at: &dyn Fn(f64) -> Vec<f32>| {
        let tolerance = steps.iter().take_while(|&&s| reads(&at(s))).last();
        println!("Paul Owens {what}: whole through {tolerance:?} of {steps:?}");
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
