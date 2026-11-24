// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! A turbo block no loader in front named, read by timings measured from its own pulses
//! (`framing::measure`): sides of such blocks read whole under the default, what shuts the
//! route (the ROM's alone, a header asking for the block, a loader in force, a short leader, a
//! ROM block with a bad checksum), the shapes of a joint with no pause, a recording of the sample
//! tape, and what wears the reading out. Not covered: a sync pair the ROM's sync loop takes for
//! pilot, read a bit late and left so, since no rule refuses it without refusing a loader's whose
//! sync lies inside its 0 bit's, and nothing short of trying each loader's sync loop finds it.

mod common;

use common::degrade::{hiss, spacing_loss, speed as play_at, wow};
use common::rom::{Loader as RomLoader, Loop};
use common::{same_tape, span, speed, stereo_wav, trash, wobble};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::parser::parse_tzx;
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, tape_band, Channels, Decoded, Finding, Loss};
use tapeti_decode::framing::{measure, next_block, ROM};
use tapeti_decode::loaders::{Loader as By, Loaders};
use tapeti_decode::pulses::{from_tstates, of_blocks, Pulse};
use tapeti_decode::waveform::filter::Filter;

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

fn bytes(n: usize, seed: u32) -> Vec<u8> {
    (0..n as u32).map(|i| (i.wrapping_mul(37).wrapping_add(11 + seed * 101) >> (seed % 3)) as u8).collect()
}

/// A turbo block behind the ROM's pilot and sync with bits at `zero` and `one` T, as the
/// measured reading writes one back: `pilot` pulses of pilot, `used_bits` of its last byte.
fn turbo_at(zero: u16, one: u16, pilot: u16, used_bits: u8, pause: u16, data: Vec<u8>) -> Block {
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero,
        one,
        pilot_len: pilot,
        used_bits,
        pause,
        data,
    })
}

/// An Alkatraz-timed turbo block of `data`, a pilot of 2,500 pulses and a second's pause.
fn turbo(data: Vec<u8>) -> Block {
    turbo_at(564, 1129, 2500, 8, 1000, data)
}

/// A BASIC program with no loader's text in it, behind its header.
fn plain_pair() -> Vec<Block> {
    let mut d = vec![0xFF, 0x00, 0x00, 76, 0x00, 0xEA];
    d.extend((d.len()..=80).map(|i| (i * 7 + 3) as u8));
    d.push(0x0D);
    let program = checksummed(d);
    vec![header(0, "PLAIN", program.len() - 2), standard(program, 1000)]
}

/// The program block of the Alkatraz BASIC loader behind its header: its text at byte 0x13.
fn signed_pair() -> Vec<Block> {
    let mut d = vec![0xFF, 0x00, 0x00, 116, 0x00, 0xEA];
    d.extend((d.len()..0x13).map(|i| b'A' + (i % 26) as u8));
    d.extend(b"ALKATRAZ PROTECTION SYSTEM");
    d.extend((d.len()..=120).map(|i| (i * 7 + 3) as u8));
    d.push(0x0D);
    let program = checksummed(d);
    vec![header(0, "ALKATRAZ", program.len() - 2), standard(program, 1000)]
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    decode_on(&of_blocks(tape).unwrap(), loaders)
}

fn decode_on(p: &[Pulse], loaders: Loaders) -> Decoded {
    decode_pulses_as(loaders, p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

/// `blocks` with every turbo block's pilot count set to 0: a reader's count of a pilot is within
/// a pulse or two of the saver's, and is checked apart.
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

/// `got` reads `tape` whole: every block with its bytes and timings, every pause as long within
/// `speed`, and the turbo blocks' pilots counted within 2%.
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

/// The bytes of every block of `blocks` that carries any, in order, each last byte as it plays.
fn bytes_of(blocks: &[Block]) -> Vec<Vec<u8>> {
    blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::Standard { data, .. } => Some(data.clone()),
            Body::Turbo { data, used_bits, .. } | Body::PureData { data, used_bits, .. } => {
                let mut d = data.clone();
                if let Some(last) = d.last_mut() {
                    *last &= 0xFFu8 << (8 - (*used_bits).clamp(1, 8));
                }
                Some(d)
            }
            _ => None,
        })
        .collect()
}

/// The blocks `got` says were measured, with what loader reads each alike; and those a turbo
/// loader read.
fn measured(got: &Decoded) -> (Vec<(usize, Option<By>)>, Vec<usize>) {
    let mut measured = Vec::new();
    let mut read = Vec::new();
    for f in &got.findings {
        match f {
            Finding::Measured { block, matches } => measured.push((*block, *matches)),
            Finding::ReadBy { block, .. } => read.push(*block),
            _ => {}
        }
    }
    (measured, read)
}

/// Whether `b` is a standard block of nothing but 0x00: the ROM's reading of a loader's bits.
fn zeros(b: &Block) -> bool {
    matches!(&b.body, Body::Standard { data, .. } if data.iter().all(|&v| v == 0))
}

fn no_problem(got: &Decoded) {
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

// ---- sides with no loader named -------------------------------------------------------------

#[test]
fn a_side_of_a_loaders_blocks_reads_whole_by_measured_timings_under_the_default() {
    // Alkatraz's own timings; Alkatraz 2's shape, a 13-byte block with a 1 ms pause in front of
    // each block of data; and a saver's 550 / 1,100 T, which Alkatraz's loop reads alike too.
    let alkatraz = vec![turbo(bytes(5000, 1)), turbo(bytes(2000, 2))];
    let mut alkatraz_2 = Vec::new();
    for (n, len) in [(1, 3000), (2, 1200)] {
        let mut head = vec![0xE9, 0xCB];
        head.extend(bytes(11, n));
        alkatraz_2.extend([turbo_at(564, 1129, 2500, 8, 1, head), turbo(bytes(len, n + 10))]);
    }
    let other = vec![
        turbo_at(550, 1100, 3200, 8, 1000, bytes(4000, 3)),
        turbo_at(550, 1100, 3200, 8, 1000, bytes(900, 4)),
    ];
    for tape in [alkatraz, alkatraz_2, other] {
        let got = decode(&tape, Loaders::Recognised);
        whole(&got, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
        let want: Vec<(usize, Option<By>)> = (0..tape.len()).map(|i| (i, Some(By::Alkatraz))).collect();
        assert_eq!(measured(&got), (want, vec![]), "{:?}", got.findings);
        no_problem(&got);
        // The ROM alone reads the blocks as it would, as 0x00 bytes whose checksum holds.
        let rom = decode(&tape, Loaders::Only(By::Rom));
        assert!(rom.blocks.iter().all(zeros), "{:?}", rom.blocks);
        assert_eq!(measured(&rom), (vec![], vec![]));
        // The loader named reads the same bytes.
        assert_eq!(bytes_of(&decode(&tape, Loaders::Only(By::Alkatraz)).blocks), bytes_of(&got.blocks));
    }
}

#[test]
fn the_measured_block_s_timings_are_the_tape_s_and_its_bytes_as_read() {
    // Timings a little off any loader's, no pause behind the first block and a last byte of 5
    // bits: the written lengths are the measurement to the whole T-state, the pilot as counted.
    let at = |pilot: u16, used_bits: u8, pause: u16, data: Vec<u8>| {
        Block::new(Body::Turbo {
            pilot: 2147,
            sync1: 630,
            sync2: 945,
            zero: 602,
            one: 1093,
            pilot_len: pilot,
            used_bits,
            pause,
            data,
        })
    };
    let mut last = bytes(1500, 23);
    *last.last_mut().unwrap() &= 0xF8;
    let tape =
        vec![at(4100, 8, 0, bytes(3000, 21)), at(3300, 8, 1000, bytes(2000, 22)), at(2700, 5, 1000, last)];
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert_eq!(measured(&got).0.len(), 3, "{:?}", got.findings);
    no_problem(&got);
    let text = Finding::Measured { block: 0, matches: Some(By::Alkatraz) }.text();
    assert!(text.starts_with("Read with timings measured from its own pulses"), "{text}");
    assert!(text.ends_with("Alkatraz loader reads it alike."), "{text}");
    assert!(!Finding::Measured { block: 0, matches: None }.text().contains("alike"));
}

#[test]
fn the_reading_holds_off_speed_and_under_wobble() {
    let tape = vec![turbo(bytes(3000, 1)), turbo_at(564, 1129, 2500, 3, 1000, bytes(700, 2))];
    let p = of_blocks(&tape).unwrap();
    for f in [0.9, 0.95, 1.05, 1.1] {
        let got = decode_on(&speed(&p, f), Loaders::Recognised);
        assert_eq!(bytes_of(&got.blocks), bytes_of(&tape), "speed {f}: {:?}", got.findings);
        assert_eq!(measured(&got).0.len(), 2, "speed {f}");
        no_problem(&got);
        // The timings written are the tape's at that speed.
        let Body::Turbo { zero, one, pilot, .. } = &got.blocks[0].body else { panic!("{:?}", got.blocks[0]) };
        assert!((f64::from(*zero) - 564.0 * f).abs() <= 1.0 && (f64::from(*one) - 1129.0 * f).abs() <= 1.0);
        assert!((f64::from(*pilot) - 2168.0 * f).abs() <= 1.0, "pilot {pilot} at {f}");
    }
    for depth in [0.03, 0.06] {
        let got = decode_on(&wobble(&p, depth, 700_000.0), Loaders::Recognised);
        assert_eq!(bytes_of(&got.blocks), bytes_of(&tape), "wobble {depth}: {:?}", got.findings);
        no_problem(&got);
    }
}

// ---- a sync and bits the ROM's loops frame wrongly ---------------------------------------

/// A turbo block of `n` bytes behind the pilot of `pilot` T-states, a sync of `sync` and bits
/// at `zero` and `one`, its flag 0x88 and bytes 40 to 42 and 500 and 501 0xFF where it holds
/// them.
fn framed_wrongly(pilot: u16, sync: [u16; 2], zero: u16, one: u16, n: usize) -> Block {
    let mut data = vec![0x88];
    data.extend(bytes(n - 1, 3));
    for k in [40, 41, 42, 500, 501].into_iter().filter(|&k| k < n) {
        data[k] = 0xFF;
    }
    Block::new(Body::Turbo {
        pilot,
        sync1: sync[0],
        sync2: sync[1],
        zero,
        one,
        pilot_len: 3219,
        used_bits: 8,
        pause: 1000,
        data,
    })
}

#[test]
fn a_first_sync_pulse_the_rom_takes_for_pilot_is_measured_as_the_saver_s() {
    // A first sync pulse past the ROM's 1,048 T and a short second: the ROM's loop takes the first for
    // pilot, the second for its first sync pulse and the first data half for its second, and reads every
    // bit half a bit out, as 0x00 bytes whose checksum holds. The block is written the other way round.
    for (pilot, [first, second], zero, one, n) in [
        (2083, [1050, 403], 571, 1144, 3000),
        (2179, [1368, 241], 625, 1250, 3000),
        (2066, [1050, 420], 575, 1123, 13),
    ] {
        let tape = vec![framed_wrongly(pilot, [first, second], zero, one, n)];
        let got = decode(&tape, Loaders::Recognised);
        let written = [framed_wrongly(pilot, [second, first], zero, one, n)];
        whole(&got, &written, 1.0..=1.0).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
        assert_eq!(measured(&got).0.len(), 1, "{:?}", got.findings);
        no_problem(&got);
        let rom = decode(&tape, Loaders::Only(By::Rom));
        assert!(rom.blocks.iter().all(zeros), "{:?}", rom.blocks);
    }
}

/// `pulses` played slower by `1 / k`: a block whose bits sum to `k` times the ROM's 855 + 1,710 T
/// then has the ROM's.
fn slowed(pulses: &[Pulse], k: f64) -> Vec<Pulse> {
    pulses.iter().map(|p| Pulse { tstates: p.tstates / k, start: p.start / k, ..*p }).collect()
}

/// Whether the loader of `lp` loads `data` (its flag and checksum included) at every phase over
/// `pulses`, with those bytes.
fn loads_by(lp: Loop, pulses: &[Pulse], data: &[u8]) -> bool {
    (0..59).all(|phase| {
        let load = RomLoader::with(lp, pulses, f64::from(phase)).load(data[0], data.len() - 2);
        load.loaded && load.bytes == data
    })
}

#[test]
fn a_measured_first_sync_pulse_the_rom_takes_for_pilot_is_written_behind_the_second() {
    // The saver's pair, a first pulse past the ROM's sync window and a short second: the ROM's loop reads
    // it half a bit out in the saver's order and in step with the shorter first (`Measured::written_sync`).
    // A loop of its shape whose window holds the longer pulse, as these pairs' loaders have, reads both.
    let mut wide = Loop::ROM;
    wide.sync_pilot = 0xEC;
    for (pilot, sync, zero, one) in
        [(2083, [1050, 403], 571, 1144), (2179, [1368, 241], 625, 1250), (2250, [1500, 650], 630, 1250)]
    {
        let mut data = vec![0xFF];
        data.extend(bytes(299, 5));
        let data = checksummed(data);
        let saved = Body::Turbo {
            pilot,
            sync1: sync[0],
            sync2: sync[1],
            zero,
            one,
            pilot_len: 3219,
            used_bits: 8,
            pause: 1000,
            data: data.clone(),
        };
        let k = f64::from(zero + one) / (855.0 + 1710.0);
        let tape = vec![Block::new(saved)];
        assert!(loads_by(wide, &slowed(&of_blocks(&tape).unwrap(), k), &data), "{sync:?} as saved");
        let got = decode(&tape, Loaders::Recognised);
        assert_eq!(measured(&got).0.len(), 1, "{sync:?}: {:?}", got.findings);
        let Some(Body::Turbo { sync1, sync2, zero, one, data: read, .. }) =
            got.blocks.first().map(|b| &b.body)
        else {
            panic!("{sync:?}: {:?}", got.blocks)
        };
        assert_eq!(read, &data, "{sync:?}");
        let written = slowed(&of_blocks(&got.blocks[..1]).unwrap(), f64::from(zero + one) / (855.0 + 1710.0));
        for lp in [Loop::ROM, wide] {
            assert!(
                loads_by(lp, &written, &data),
                "{sync:?} as written, sync window to {:#X}",
                lp.sync_pilot
            );
        }
        assert_eq!([*sync1, *sync2], [sync[1], sync[0]], "{sync:?}");
    }
}

#[test]
fn a_short_last_pilot_pulse_in_front_of_the_rom_s_own_sync_is_not_taken_for_the_sync() {
    // The pilot's last pulse 1,900 T, under its half by more than hiss moves one, in front of the
    // ROM's own sync pair: read from behind it as a sync pair's first, the bits would be half a
    // bit out, and 0x0F's runs would still pair into two classes.
    let data = vec![0x0F; 300];
    let mut v = vec![350_000];
    v.extend(std::iter::repeat_n(2168, 2400));
    v.extend([667, 735]);
    for &byte in &data {
        for k in (0..8).rev() {
            let half = if byte >> k & 1 == 1 { 1129 } else { 564 };
            v.extend([half, half]);
        }
    }
    v.push(3_500_000);
    for (what, last) in [("clean", 2168), ("last pilot pulse 1,900 T", 1900)] {
        v[2400] = last;
        let got = decode_on(&from_tstates(&v), Loaders::Recognised);
        let Some(Body::Turbo { sync1, sync2, zero, one, data: read, .. }) =
            got.blocks.first().map(|b| &b.body)
        else {
            panic!("{what}: {:?}", got.blocks)
        };
        assert_eq!((*sync1, *sync2, *zero, *one), (667, 735, 564, 1129), "{what}");
        assert_eq!(read, &data, "{what}");
        assert_eq!(got.blocks.len(), 1, "{what}: {:?}", got.blocks);
        assert_eq!(measured(&got).0.len(), 1, "{what}: {:?}", got.findings);
        no_problem(&got);
    }
}

#[test]
fn a_trailing_pair_behind_a_measured_block_the_rom_reads_too_leaves_it_measured() {
    // A second-frame block whose check byte does not fold it to 0, then two pulses of 2,300 T and
    // silence: the ROM's loop, whose timeout is longer than the measured scheme's below the ROM's
    // speed, reads one pair more, and that says nothing of whose block it is.
    let mut data = vec![0x88];
    data.extend(bytes(299, 3));
    assert!(data.windows(2).all(|w| w != [0xFF, 0xFF]) && data.iter().fold(0, |x, &d| x ^ d) != 0);
    for tail in [&[][..], &[2300, 2300][..]] {
        let mut v = vec![350_000];
        v.extend(std::iter::repeat_n(2165, 3219));
        v.extend([714, 714]);
        for &byte in &data {
            for k in (0..8).rev() {
                let half = if byte >> k & 1 == 1 { 1459 } else { 615 };
                v.extend([half, half]);
            }
        }
        v.extend(tail);
        v.push(3_500_000);
        let got = decode_on(&from_tstates(&v), Loaders::Recognised);
        assert_eq!(got.blocks.len(), 1, "{tail:?}: {:?}", got.blocks);
        assert_eq!(measured(&got).0.len(), 1, "{tail:?}: {:?}", got.findings);
        let read = bytes_of(&got.blocks);
        assert!(read[0].starts_with(&data) && read[0].len() <= data.len() + 1, "{tail:?}: {:?}", got.blocks);
    }
}

/// A measured block whose bits a hole stops: two 1 bits and the half-wave behind them run into
/// one pulse inside a run of 0xFF bytes, more than any pair with a lost lobe lasts. The block is
/// read to the hole and no further, since nothing asks its length; its own bits run on behind it
/// with no gap, the rest of the run of 1 bits and then 0x00 bytes, a tone and a payload in shape.
/// They are the rest of the block, which did not read, kept as raw signal and said to be.
#[test]
fn the_bits_behind_a_hole_in_a_measured_block_are_said_to_be_a_block_that_did_not_read() {
    let mut data = bytes(400, 5);
    data.extend([0xFF; 8]);
    data.extend([0x00; 8]);
    data.extend(bytes(400, 6));
    let mut v: Vec<u64> = vec![350_000];
    v.extend(std::iter::repeat_n(2168, 3223));
    v.extend([667, 735]);
    for &byte in &data {
        for k in (0..8).rev() {
            let half = if byte >> k & 1 == 1 { 1129 } else { 564 };
            v.extend([half, half]);
        }
    }
    v.push(3_500_000);
    let at = 1 + 3223 + 2 + 2 * 8 * 402;
    let hole = v[at..at + 5].iter().sum();
    v.splice(at..at + 5, [hole]);
    let got = decode_on(&from_tstates(&v), Loaders::Recognised);
    let read = bytes_of(&got.blocks);
    assert!(read[0].len() >= 400 && data.starts_with(&read[0][..read[0].len() - 1]), "{:?}", got.findings);
    assert_eq!(measured(&got).0.len(), 1, "{:?}", got.findings);
    assert!(matches!(got.blocks[1].body, Body::Csw { .. }), "{:?}", got.blocks);
    let lost = |f: &Finding| matches!(f, Finding::Lost { block: Some(1), what: Loss::Bits { .. }, .. });
    assert!(got.findings.iter().any(lost), "{:?}", got.findings);
}

#[test]
fn a_1_bit_more_than_twice_the_0_reads_on_past_two_0xff_bytes() {
    // A 1 bit 2.26 to 2.37 times the 0: under the ROM's bit loop, which takes its 1 for twice its
    // 0, two 0xFF bytes sum to a pilot at the speed the bits seem to run at, and the ROM's
    // reading ends at the first of them. The 1 pairs lie past the bottom of the ROM's band.
    for (zero, one) in [(615, 1459), (617, 1392)] {
        let tape = vec![framed_wrongly(2165, [714, 714], zero, one, 3000)];
        let got = decode(&tape, Loaders::Recognised);
        whole(&got, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
        assert_eq!(measured(&got).0.len(), 1, "{:?}", got.findings);
        no_problem(&got);
        // The ROM's reading of the first ends at the first 0xFF byte of the run.
        if one == 1459 {
            let rom = decode(&tape, Loaders::Only(By::Rom));
            let Body::Standard { data, .. } = &rom.blocks[0].body else { panic!("{:?}", rom.blocks[0]) };
            assert_eq!(data.len(), 40);
        }
    }
}

#[test]
fn a_recording_of_blocks_the_rom_frames_wrongly_reads_whole() {
    let tape = vec![
        framed_wrongly(2179, [1368, 241], 625, 1250, 3000),
        framed_wrongly(2165, [714, 714], 615, 1459, 3000),
    ];
    let x = render(&tape);
    for (what, worn) in [("clean", x.clone()), ("hiss", hiss(&x, 20, 7)), ("wow", wow(&x, 44100, 0.10, 1.0))]
    {
        let got = decode_wav(&worn);
        assert_eq!(measured(&got).0.len(), 2, "{what}: {:?}", got.findings);
        // Every byte, and at most a few bits more where the pause's first half-wave was read.
        let (read, want) = (bytes_of(&got.blocks), bytes_of(&tape));
        assert_eq!(read.len(), want.len(), "{what}: {:?}", got.findings);
        for (k, (r, w)) in read.iter().zip(&want).enumerate() {
            let more = match &got.blocks[k].body {
                Body::Turbo { used_bits, .. } if *used_bits < 8 => 1,
                _ => 0,
            };
            assert!(r.starts_with(w) && r.len() == w.len() + more, "{what}, block {k}: {:?}", got.findings);
        }
        // The bits as the tape has them, within a sample, where it runs at one speed.
        for (g, w) in got.blocks.iter().zip(&tape).filter(|_| what != "wow") {
            let (Body::Turbo { zero, one, .. }, Body::Turbo { zero: z, one: o, .. }) = (&g.body, &w.body)
            else {
                panic!("{:?}", g.body)
            };
            assert!(zero.abs_diff(*z) <= 80 && one.abs_diff(*o) <= 80, "{what}: {:?}", g.body);
        }
    }
}

#[test]
fn a_1_pair_about_the_band_s_bottom_is_measured_however_the_samples_part_it() {
    // A 1 bit of 1,262 T against a 0 of 631: its pair, 2,524 T, lies just over the band's bottom,
    // and at 44.1 kHz a whole number of samples puts one or two of a short block's 1 pairs under
    // it, among the 0s.
    let at = |zero: u16, one: u16, pause: u16, data: Vec<u8>| {
        Block::new(Body::Turbo {
            pilot: 2165,
            sync1: 714,
            sync2: 714,
            zero,
            one,
            pilot_len: 3251,
            used_bits: 8,
            pause,
            data,
        })
    };
    let long = checksummed([vec![0x88], bytes(600, 4)].concat());
    let tape = vec![
        at(631, 1262, 1, checksummed(vec![0x88, 0xB1])),
        at(617, 1234, 1, long.clone()),
        at(631, 1262, 1, checksummed(vec![0x88, 0xB2])),
        at(617, 1234, 1000, long),
    ];
    for got in [decode_wav(&render(&tape)), decode(&tape, Loaders::Recognised)] {
        assert_eq!(bytes_of(&got.blocks), bytes_of(&tape), "{:?}", got.findings);
        assert_eq!(measured(&got).0.len(), 4, "{:?}", got.findings);
        no_problem(&got);
    }
}

/// The data of every turbo block of `got`, in order.
fn turbo_data(got: &Decoded) -> Vec<Vec<u8>> {
    got.blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::Turbo { data, .. } => Some(data.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_measured_block_whose_bytes_up_to_two_0xff_check_out_reads_whole() {
    // The ROM's reading ends at the first of two 0xFF bytes; where the bytes in front of them
    // fold to 0, its checksum holds, and it is still the first bytes of the measured block.
    let block = framed_wrongly(2165, [714, 714], 615, 1459, 3000);
    let with = |data: &[u8]| {
        let mut b = block.clone();
        if let Body::Turbo { data: d, .. } = &mut b.body {
            *d = data.to_vec();
        }
        b
    };
    let Body::Turbo { data, .. } = &block.body else { unreachable!() };
    let mut data = data.clone();
    let got = decode(&[with(&data)], Loaders::Recognised);
    assert_eq!(turbo_data(&got), [data.clone()], "{:?}", got.findings);
    assert_eq!(measured(&got).0.len(), 1, "{:?}", got.findings);
    let rom = decode(&[with(&data)], Loaders::Only(By::Rom));
    let Body::Standard { data: cut, .. } = &rom.blocks[0].body else { panic!("{:?}", rom.blocks[0]) };
    let n = cut.len();
    assert_eq!(&cut[..], &data[..n], "the ROM reads the block's first {n} bytes");

    data[20] ^= data[..n].iter().fold(0, |x, &d| x ^ d);
    assert_eq!(data[..n].iter().fold(0, |x, &d| x ^ d), 0);
    let got = decode(&[with(&data)], Loaders::Recognised);
    assert_eq!(turbo_data(&got), [data], "{:?}", got.findings);
    assert_eq!(measured(&got).0.len(), 1, "{:?}", got.findings);
}

#[test]
fn a_click_among_bits_whose_1_pair_lies_over_the_rom_s_band_is_still_measured() {
    // A 0 half of 615 T split into 50, 500 and 65 T among bits whose 1 pair lies over the ROM's
    // band: pairs of 550 and 680 T lie beside the 0s', and the classes are still the saver's two.
    let Body::Turbo { data, .. } = framed_wrongly(2165, [714, 714], 615, 1459, 3000).body else {
        unreachable!()
    };
    let mut clean = vec![350_000];
    clean.extend(std::iter::repeat_n(2165, 3219));
    clean.extend([714, 714]);
    for &byte in &data {
        for k in (0..8).rev() {
            let half = if byte >> k & 1 == 1 { 1459 } else { 615 };
            clean.extend([half, half]);
        }
    }
    clean.push(3_500_000);
    // The first half of byte 1's first bit, a 0.
    let at = 1 + 3219 + 2 + 16;
    assert_eq!((data[1] >> 7, clean[at], clean[at + 1]), (0, 615, 615));
    let mut click = clean.clone();
    click.splice(at..at + 1, [50, 500, 65]);
    for (what, v) in [("clean", clean), ("a click", click)] {
        let p = from_tstates(&v);
        let b = next_block(&p, 0, None, &ROM, &AtomicBool::new(false)).expect("the ROM locks");
        let m = measure(&p, &b).unwrap_or_else(|| panic!("{what}: nothing measured"));
        assert!((m.zero - 615.0).abs() <= 10.0 && (m.one - 1459.0).abs() <= 10.0, "{what}: {m:?}");
        let got = decode_on(&p, Loaders::Recognised);
        assert_eq!(measured(&got).0.len(), 1, "{what}: {:?}", got.findings);
        // The click adds a pair, a 0 bit, so the bytes in front of it are all that read as saved.
        let read = turbo_data(&got);
        assert!(read.len() == 1 && read[0][0] == data[0], "{what}: {:?}", got.blocks);
        let Body::Turbo { zero, one, .. } = &got.blocks[0].body else { unreachable!() };
        assert!(zero.abs_diff(615) <= 10 && one.abs_diff(1459) <= 10, "{what}: {:?}", got.blocks[0]);
    }
}

// ---- what shuts the route ---------------------------------------------------------------------

#[test]
fn a_rom_block_with_a_bad_checksum_stays_the_rom_s() {
    let mut d = vec![0xFF];
    d.extend(bytes(300, 5));
    d.push(0x00);
    let tape = vec![standard(d.clone(), 1000)];
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(got.blocks.len(), 1);
    assert_eq!(got.blocks[0].body, Body::Standard { pause: 1000, data: d });
    assert!(got.findings.contains(&Finding::BadChecksum { block: 0 }), "{:?}", got.findings);
    assert_eq!(measured(&got), (vec![], vec![]), "{:?}", got.findings);
}

#[test]
fn a_pilot_whose_halves_hiss_splits_is_no_block() {
    // A ROM block, and behind its pause a pilot tone of 2,194 T half-waves the recording ends in, among
    // which hiss splits a half now and then into 410, 525 and 1,259 T. The ROM's sync loop takes the first
    // two pieces for its sync pair, and the bits behind pair as a 1 over three times its 0, a lost lobe's.
    let d = checksummed([vec![0xFF], bytes(300, 5)].concat());
    let mut tone = vec![2194u16; 3000];
    for whole in [11, 1, 9, 5, 1, 1, 1, 1, 300] {
        tone.extend([410, 525, 1259]);
        tone.extend(std::iter::repeat_n(2194, whole));
    }
    let tape = vec![standard(d.clone(), 1000), Block::new(Body::PulseSeq { pulses: tone })];
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(bytes_of(&got.blocks)[0], d, "{:?}", got.blocks);
    assert!(got.blocks.iter().all(|b| matches!(b.body, Body::Standard { .. })), "{:?}", got.blocks);
    assert_eq!(measured(&got), (vec![], vec![]), "{:?}", got.findings);
}

#[test]
fn a_header_asking_for_the_block_shuts_the_route() {
    // The header asks for 1,002 bytes and a loader's block follows: the ROM's reading answers it
    // or fails it, and either stands.
    let tape = vec![header(3, "CODE", 1000), turbo(bytes(1000, 1))];
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(measured(&got), (vec![], vec![]), "{:?}", got.findings);
    assert!(got.blocks[1..].iter().any(zeros), "{:?}", got.blocks);
}

#[test]
fn a_loader_in_force_shuts_the_route_and_a_rom_program_opens_it_again() {
    let tape: Vec<Block> =
        [signed_pair(), vec![turbo(bytes(3000, 1))], plain_pair(), vec![turbo(bytes(2000, 2))]].concat();
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert_eq!(measured(&got), (vec![(5, Some(By::Alkatraz))], vec![2]), "{:?}", got.findings);
}

#[test]
fn a_short_leader_shuts_the_route() {
    // 137 pilot pulses, far short of the ROM's lock: with no loader named, nothing proves the
    // block, and it stays raw signal.
    let tape = vec![turbo(bytes(3000, 1)), turbo_at(564, 1129, 137, 8, 1000, bytes(2000, 2))];
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(measured(&got), (vec![(0, Some(By::Alkatraz))], vec![]), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::RawSignal { block: 1 }), "{:?}", got.findings);
}

#[test]
fn a_short_leader_between_two_measured_blocks_stays_raw_signal() {
    // The measured scheme's lock from behind the first block finds the short leader before the
    // ROM's lock on the third block's pilot: that is not the pilot measured, and is not read at
    // its timings.
    let (a, c) = (bytes(3000, 1), bytes(1500, 3));
    let tape = vec![turbo(a.clone()), turbo_at(564, 1129, 137, 8, 1000, bytes(2000, 2)), turbo(c.clone())];
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(bytes_of(&got.blocks), [a, c], "{:?}", got.blocks);
    assert_eq!(measured(&got).0.iter().map(|m| m.0).collect::<Vec<_>>(), [0, 2], "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::RawSignal { block: 1 }), "{:?}", got.findings);
}

#[test]
fn a_rom_block_behind_a_short_leader_between_two_measured_blocks_is_no_turbo_block() {
    // A ROM-timed block whose checksum fails, behind 137 pilot pulses, between two measured
    // blocks: it is not written at the third block's timings.
    let (a, c) = (bytes(3000, 1), bytes(1500, 3));
    let mut rom = vec![0xFF];
    rom.extend(bytes(300, 5));
    rom.push(rom.iter().fold(0x5A, |x, &d| x ^ d));
    let tape = vec![turbo(a.clone()), turbo_at(855, 1710, 137, 8, 1000, rom), turbo(c.clone())];
    let got = decode(&tape, Loaders::Recognised);
    let turbo_data: Vec<_> = got
        .blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::Turbo { data, .. } => Some(data.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(turbo_data, [a, c], "{:?}", got.blocks);
    assert_eq!(measured(&got).0.len(), 2, "{:?}", got.findings);
}

// ---- the shapes of a joint with no pause --------------------------------------------------

#[test]
fn pulses_at_the_block_s_own_speed_behind_it_with_no_pause_are_read_on() {
    // Two bytes of the block's own 0 pairs behind it at pause 0: nothing says where the block
    // ends, so they are read as two more bytes, and the written block plays the same pulses.
    let data = bytes(1000, 1);
    let tape = vec![
        turbo_at(564, 1129, 2500, 8, 0, data.clone()),
        Block::new(Body::PulseSeq { pulses: vec![564; 32] }),
        Block::new(Body::Pause { pause: 1000 }),
    ];
    let got = decode(&tape, Loaders::Recognised);
    let mut want = data;
    want.extend([0x00, 0x00]);
    assert_eq!(bytes_of(&got.blocks), vec![want], "{:?}", got.findings);
    assert_eq!(measured(&got).0, [(0, Some(By::Alkatraz))], "{:?}", got.findings);
    no_problem(&got);
}

#[test]
fn a_sync_inside_the_rom_s_pilot_range_reads_the_block_a_bit_late() {
    // A saver whose sync pair, 2,068 / 2,386 T, the ROM's sync loop takes for pilot: it takes the
    // first bit's halves for the sync, and every bit is read one place late, the last byte 7 bits.
    let data = bytes(1000, 7);
    let tape = vec![Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 2068,
        sync2: 2386,
        zero: 582,
        one: 1164,
        pilot_len: 3000,
        used_bits: 8,
        pause: 1000,
        data: data.clone(),
    })];
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(measured(&got).0.len(), 1, "{:?}", got.findings);
    let Body::Turbo { data: read, used_bits, .. } = &got.blocks[0].body else {
        panic!("{:?}", got.blocks[0])
    };
    assert_eq!(*used_bits, 7);
    let late: Vec<u8> =
        (0..data.len()).map(|i| data[i] << 1 | data.get(i + 1).map_or(0, |d| d >> 7)).collect();
    assert_eq!(read, &late);
}

#[test]
fn two_blocks_joined_with_no_pause_read_whole() {
    // The next block's pilot ends the first's bits, and is where the second is read from.
    let mut last = bytes(500, 3);
    *last.last_mut().unwrap() &= 0xE0;
    let tape = vec![
        turbo_at(564, 1129, 2500, 8, 0, bytes(2000, 1)),
        turbo_at(564, 1129, 2500, 8, 0, bytes(1500, 2)),
        turbo_at(564, 1129, 2500, 3, 1000, last),
    ];
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert_eq!(measured(&got).0.len(), 3, "{:?}", got.findings);
    no_problem(&got);
}

// ---- recordings ---------------------------------------------------------------------------

fn sample() -> Vec<Block> {
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (second side).tzx").unwrap();
    parse_tzx(&bytes).unwrap().blocks
}

/// `blocks` as the Spectrum plays them, a square wave of ±0.5 at 44.1 kHz.
fn render(blocks: &[Block]) -> Vec<f32> {
    let order = playback_order(blocks, FlowOptions::default());
    render_tape(blocks, RenderOptions { sample_rate: 44100, mic: false, amplitude: 0.5 }, &order)
}

fn decode_bytes(wav: &[u8], channels: Channels, filter: Filter) -> Decoded {
    let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("none".into()) };
    decode_file(
        "t.wav",
        wav,
        channels,
        Loaders::Recognised,
        filter,
        None,
        &no_zlib,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap()
}

fn decode_wav(samples: &[f32]) -> Decoded {
    decode_bytes(&encode_wav(samples, 44100, 16), Channels::Best, Filter::None)
}

/// `got` reads the sample tape: its three blocks' bytes, each measured, the pilot and bit
/// lengths within a sample of the tape's and the sync pair, two single pulses the slicer places
/// on their lobes, within three.
fn sample_whole(got: &Decoded, tape: &[Block]) {
    assert_eq!(bytes_of(&got.blocks), bytes_of(tape), "{:?}", got.findings);
    assert_eq!(measured(got).0.len(), 3, "{:?}", got.findings);
    no_problem(got);
    for (g, w) in got.blocks.iter().zip(tape.iter().filter(|b| matches!(b.body, Body::Turbo { .. }))) {
        let (
            Body::Turbo { pilot, sync1, sync2, zero, one, .. },
            Body::Turbo { pilot: p, sync1: s1, sync2: s2, zero: z, one: o, .. },
        ) = (&g.body, &w.body)
        else {
            panic!("{:?} for {:?}", g.body, w.body)
        };
        for (got, want, within) in
            [(pilot, p, 80), (sync1, s1, 240), (sync2, s2, 240), (zero, z, 80), (one, o, 80)]
        {
            assert!(got.abs_diff(*want) <= within, "{got} for {want}: {:?}", g.body);
        }
    }
}

#[test]
fn a_recording_of_the_sample_tape_reads_whole() {
    let tape = sample();
    let x = render(&tape);
    sample_whole(&decode_wav(&x), &tape);
    // Through the band-pass the apps offer.
    sample_whole(&decode_bytes(&encode_wav(&x, 44100, 16), Channels::Best, tape_band(44100)), &tape);
    // A stereo recording with the first block trashed on the left and the third on the right:
    // the channels make up for each other. The second block is left alone on both, since the
    // first runs into it with no pause, and a block with nothing to end it reads on into noise.
    let (mut left, mut right) = (x.clone(), x.clone());
    trash(&mut left, span(&tape, 1, render), 1);
    trash(&mut right, span(&tape, 3, render), 2);
    let got = decode_bytes(&stereo_wav(&left, &right), Channels::Best, Filter::None);
    sample_whole(&got, &tape);
    assert!(got.findings.iter().any(|f| matches!(f, Finding::FromChannel { .. })), "{:?}", got.findings);
}

#[test]
fn a_worn_recording_of_a_loaderless_side_reads_whole() {
    let tape = vec![turbo(bytes(3000, 1)), turbo(bytes(1500, 2))];
    let x = render(&tape);
    for (what, worn) in [
        ("hiss", hiss(&x, 20, 7)),
        ("treble", spacing_loss(&x, 44100, 3.0)),
        ("wow", wow(&x, 44100, 0.10, 1.0)),
        ("slow", play_at(&x, 1.3)),
        ("fast", play_at(&x, 0.85)),
    ] {
        let got = decode_wav(&worn);
        assert_eq!(bytes_of(&got.blocks), bytes_of(&tape), "{what}: {:?}", got.findings);
        assert_eq!(measured(&got).0.len(), 2, "{what}: {:?}", got.findings);
    }
}

/// The last step of each defect the measured reading reads the side through, printed; run with
/// `cargo test --release -p tapeti-decode --test measured -- --ignored --nocapture`.
#[test]
#[ignore]
fn where_the_measured_reader_gives_out() {
    let tape = vec![turbo(bytes(3000, 1)), turbo(bytes(1500, 2))];
    let x = render(&tape);
    let reads = |worn: &[f32]| {
        let got = decode_wav(worn);
        bytes_of(&got.blocks) == bytes_of(&tape) && measured(&got).0.len() == 2
    };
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
