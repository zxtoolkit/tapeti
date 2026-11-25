// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! A dropout inside a block: the peak slicer, a share of the loudest sample within 10 ms, is
//! held up by the signal either side and cuts no edge across it, and the block ends there; the
//! fade slicer follows the level down, and the block a header asks for is read again by it.

mod common;

use common::Rng;
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::types::{Block, Body};
use tapeti_decode::combine::{merge, Source};
use tapeti_decode::entry::{decode_file, decode_pulses, Channels, Decoded, Extent, Finding};
use tapeti_decode::loaders::Loaders;
use tapeti_decode::readers::Channel;
use tapeti_decode::waveform::edges::{detect_pulses_sliced, Baseline, Slicer};
use tapeti_decode::waveform::filter::Filter;

const RATE: u32 = 44_100;
/// The bytes the header asks for, flag and checksum aside: 1.76 s of bits.
const ASKED: usize = 300;

fn with_checksum(mut data: Vec<u8>) -> Vec<u8> {
    data.push(data.iter().fold(0, |x, &d| x ^ d));
    data
}

fn render(blocks: &[Block]) -> Vec<f32> {
    let order = playback_order(blocks, FlowOptions::default());
    render_tape(blocks, RenderOptions { sample_rate: RATE, mic: true, amplitude: 0.5 }, &order)
}

/// Gaussian, the sum of twelve uniforms less six.
fn gauss(rng: &mut Rng) -> f32 {
    ((0..12).map(|_| rng.unit()).sum::<f64>() - 6.0) as f32
}

/// A program whose header asks for [`ASKED`] bytes, behind 2 s of silence, its data block
/// faded for 12.4 ms to `depth` of its level 0.8 s into its bits, under hiss of 0.0008.
fn faded(depth: f32) -> (Vec<f32>, Vec<u8>) {
    let (x, _, data) = faded_twice(depth, 1.0);
    (x, data)
}

/// [`faded`], with the header faded too, to `header_depth` for 12.4 ms 25 ms into its bits; and
/// the header's bytes.
fn faded_twice(depth: f32, header_depth: f32) -> (Vec<f32>, Vec<u8>, Vec<u8>) {
    let mut header = vec![0x00, 0x03];
    header.extend(b"fade      ");
    header.extend((ASKED as u16).to_le_bytes());
    header.extend([0x00, 0x80, 0x00, 0x80]);
    let mut data = vec![0xFF];
    data.extend((0..ASKED).map(|i| (i as u8).wrapping_mul(37).wrapping_add(11)));
    let (header, data) = (with_checksum(header), with_checksum(data));
    let head = vec![Block::new(Body::Standard { pause: 1000, data: header.clone() })];
    let data_at = render(&head).len();
    let tape = render(&[head[0].clone(), Block::new(Body::Standard { pause: 2000, data: data.clone() })]);
    let lead = 2 * RATE as usize;
    let mut x = vec![0.0f32; lead];
    x.extend(tape);
    // The header's bits start 5.245 s into the tape.
    let from = lead + (5.27 * f64::from(RATE)) as usize;
    for s in &mut x[from..from + (0.0124 * f64::from(RATE)) as usize] {
        *s *= header_depth;
    }
    // The data block's pilot is 3,223 half-waves of 2,168 T, 2.0 s; the dropout is 0.8 s behind.
    let from = lead + data_at + (2.8 * f64::from(RATE)) as usize;
    for s in &mut x[from..from + (0.0124 * f64::from(RATE)) as usize] {
        *s *= depth;
    }
    let mut rng = Rng::new(0xFADE);
    for s in &mut x {
        *s += 0.0008 * gauss(&mut rng);
    }
    (x, header, data)
}

fn decode(x: &[f32]) -> Decoded {
    let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("none".into()) };
    let wav = encode_wav(x, RATE, 16);
    let mix = Channels::Only(Channel::Mix);
    decode_file(
        "t.wav",
        &wav,
        mix,
        Loaders::Recognised,
        Filter::None,
        None,
        &no_zlib,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap()
}

fn datas(d: &Decoded) -> Vec<Vec<u8>> {
    d.blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::Standard { data, .. } => Some(data.clone()),
            _ => None,
        })
        .collect()
}

/// What the peak slicer alone reads of `x`.
fn peak_slicer(x: &[f32]) -> Vec<Vec<u8>> {
    let pulses =
        detect_pulses_sliced(|| x.iter().copied(), RATE, Filter::None, Baseline::Zero, Slicer::Peak).unwrap();
    datas(&decode_pulses(&pulses, RATE, &mut |_| {}, &AtomicBool::new(false)).unwrap())
}

#[test]
fn a_block_a_dropout_ended_is_read_again_by_the_fade_slicer() {
    let (x, data) = faded(1.0);
    let got = decode(&x);
    assert!(datas(&got).contains(&data), "test construction: it reads without the dropout");
    assert!(!got.findings.iter().any(|f| matches!(f, Finding::FadeSlicer { .. })));
    let (x, data) = faded(0.06);
    assert!(!peak_slicer(&x).contains(&data), "test construction: the dropout ends the peak slicer's read");
    let got = decode(&x);
    assert!(datas(&got).contains(&data), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::FadeSlicer { block: 1 }), "{:?}", got.findings);
}

#[test]
fn a_block_whose_level_sinks_to_a_hundredth_is_read_again_by_the_fade_slicer() {
    // The fade slicer's median follows the dropout down, so inside it the minimum level is the
    // level in force; from 0.35 of the peak slicer's share it stands over these lobes.
    let (x, data) = faded(0.012);
    assert!(!peak_slicer(&x).contains(&data), "test construction: the dropout ends the peak slicer's read");
    let got = decode(&x);
    assert!(datas(&got).contains(&data), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::FadeSlicer { block: 1 }), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

#[test]
fn a_header_read_by_the_fade_slicer_asks_for_its_block_there_too() {
    let (x, header, data) = faded_twice(0.06, 0.06);
    let read = peak_slicer(&x);
    assert!(
        !read.contains(&header) && !read.contains(&data),
        "test construction: the peak slicer reads neither"
    );
    let got = decode(&x);
    assert_eq!(datas(&got), [header, data], "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::FadeSlicer { block: 0 }), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::FadeSlicer { block: 1 }), "{:?}", got.findings);
}

/// 800 half-sine lobes of a ROM pilot at 0.5, behind and before silence, with uniform noise of
/// `noise` on them.
fn pilot(noise: f32) -> Vec<f32> {
    let half = 2168.0 * f64::from(RATE) / 3_500_000.0;
    let mut rng = Rng::new(0xFADE + 1);
    let mut x = vec![0.0f32; 2205];
    for i in 0..(800.0 * half) as usize {
        let phase = i as f64 / half;
        let a = if (phase.floor() as usize).is_multiple_of(2) { 0.5 } else { -0.5 };
        x.push(
            (a * (std::f64::consts::PI * phase.fract()).sin()) as f32
                + noise * (2.0 * rng.unit() as f32 - 1.0),
        );
    }
    x.extend(vec![0.0f32; 2205]);
    x
}

/// How many edges the fade slicer cuts in `x`: one fewer than its pulses, which run from the start
/// to the end.
fn fade_edges(x: &[f32]) -> usize {
    detect_pulses_sliced(|| x.iter().copied(), RATE, Filter::None, Baseline::Zero, Slicer::Fade)
        .unwrap()
        .len()
        - 1
}

#[test]
fn the_fade_block_holds_a_lobes_peak() {
    // A block under half a pilot half-wave lets the median sink to the lobes' flanks, and the
    // noise on the lobes cuts edges; at half a millisecond each block holds a lobe's peak.
    assert_eq!(fade_edges(&pilot(0.1)), 800);
}

#[test]
fn the_fade_floor_lies_over_a_blocks_residue() {
    // The DC blocker leaves a residue behind the pilot's last lobe that a minimum level under a quarter
    // of the peak slicer's cuts into an edge (from 0.24); at 0.3 it is none.
    assert_eq!(fade_edges(&pilot(0.0)), 800);
}

#[test]
fn a_fade_slicer_read_gives_way_to_another_channels_peak_slicer_read() {
    let block = |data: &[u8]| Block::new(Body::Standard { pause: 1000, data: data.to_vec() });
    let decoded = |data: &[u8], findings: Vec<Finding>| Decoded {
        blocks: vec![block(data)],
        extents: vec![Extent { start: 0.0, end: 100.0, signal_end: 100.0 }],
        findings,
        rate_hz: RATE,
        collapsed_ends: [0; 2],
    };
    // Two bytes wrong in the same bit: the checksum holds.
    let right = with_checksum(vec![0xFF, 0x20, 0x20, 0x41]);
    let wrong = with_checksum(vec![0xFF, 0x60, 0x60, 0x41]);
    let mut base = decoded(&wrong, vec![Finding::FadeSlicer { block: 0 }]);
    merge(&mut base, &[(Source::Channel(Channel::Left), &decoded(&right, Vec::new()))]);
    assert_eq!(datas(&base), vec![right.clone()]);
    assert_eq!(base.findings, [Finding::FromChannel { block: 0, channel: Channel::Left }]);
    // Not to another fade slicer read, nor where the block is the peak slicer's own.
    let mut base = decoded(&wrong, vec![Finding::FadeSlicer { block: 0 }]);
    merge(
        &mut base,
        &[(Source::Channel(Channel::Left), &decoded(&right, vec![Finding::FadeSlicer { block: 0 }]))],
    );
    assert_eq!(datas(&base), vec![wrong.clone()]);
    let mut base = decoded(&wrong, Vec::new());
    merge(&mut base, &[(Source::Channel(Channel::Left), &decoded(&right, Vec::new()))]);
    assert_eq!(datas(&base), [wrong]);
}
