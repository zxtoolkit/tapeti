// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! SpeedLock's composite reader (`loaders::speedlock`): synthetic tapes in the form Taper writes
//! SpeedLock 4 to 7's parts, a lead-in, the pair in front of the tones, the seven or five tones and
//! the marker, then the bytes at either speed, a mid-sync between sub-blocks and one parity byte
//! over them all; decoded whole under the loader named, under the signature their BASIC loader
//! carries and under the lead-in alone. The version named by the speed, by Block 1's table at 4 and
//! 5's and by the stage in front, each program on its own, a part passed over in front naming none;
//! a glitch in the lead-in; a lead-in the ROM locks on, and the ROM's reading of a part that checks
//! out by chance or is longer than a standard block holds; a ROM block between two sub-blocks; the
//! sample tape decoded back; a turbo block behind a part, read by timings measured from it; and a
//! recording at each speed, and what wears it out. The table walk and the keys are `tests/walk.rs`.

mod common;

use common::bounds::payload;
use common::degrade::{hiss, spacing_loss, speed as play_at, wow};
use common::same_tape;
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::parser::parse_tzx;
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding, Loss};
use tapeti_decode::loaders::speedlock::{group_name, Tone, SHORT_TONES, SYNC_HALVES, TONES};
use tapeti_decode::loaders::{Loader as By, Loaders, Signature};
use tapeti_decode::proof::{self, Proof};
use tapeti_decode::pulses::of_blocks;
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

/// A BASIC loader behind its header: one carrying SpeedLock 7's code (`DI` at 0x3C, `XOR A; OUT
/// (FEh),A` at 0x49, counted from the flag), or one with none.
fn basic(signed: bool) -> Vec<Block> {
    let mut d = vec![0xFF];
    d.extend(payload(9, 200));
    if signed {
        d[0x3C] = 0xF3;
        d[0x49..0x4C].copy_from_slice(&[0xAF, 0xD3, 0xFE]);
    }
    let d = checksummed(d);
    vec![header(0, "LOADER", d.len() - 2), standard(d, 1000)]
}

fn tone(pulse_len: u16, count: u16) -> Block {
    Block::new(Body::PureTone { pulse_len, count })
}

fn seq(halves: &[u16]) -> Block {
    Block::new(Body::PulseSeq { pulses: halves.to_vec() })
}

/// The data's two speeds as written: SpeedLock 4 and 5's, 6 and 7's.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Speed {
    Slow,
    Fast,
}

impl Speed {
    fn halves(self) -> (u16, u16) {
        match self {
            Speed::Slow => (564, 1129),
            Speed::Fast => (714, 1428),
        }
    }
}

/// A lead-in of `count` halves, the pair in front of the tones where `sync`, and the seven tones
/// where `long`, else the five, at their written halves.
fn lead_in(count: u16, sync: bool, long: bool) -> Vec<Block> {
    let table: &[Tone] = if long { &TONES } else { &SHORT_TONES };
    let mut halves: Vec<u16> = if sync { SYNC_HALVES.map(|h| h as u16).to_vec() } else { Vec::new() };
    halves.extend(table.iter().flat_map(|t| [t.half as u16; 2]));
    vec![tone(2168, count), seq(&halves)]
}

/// The marker `111010` at `speed`'s halves.
fn marker(speed: Speed) -> Block {
    let (zero, one) = speed.halves();
    let halves: Vec<u16> =
        [1, 1, 1, 0, 1, 0].iter().flat_map(|&b| if b == 1 { [one, one] } else { [zero, zero] }).collect();
    seq(&halves)
}

/// The mid-sync: 00000, eleven 1s, 00000, at 875 and 1,750 T halves.
fn mid_sync() -> Block {
    let bits = [false; 5].iter().chain(&[true; 11]).chain(&[false; 5]);
    let halves: Vec<u16> = bits.flat_map(|&b| if b { [1750, 1750] } else { [875, 875] }).collect();
    seq(&halves)
}

fn pure_data(speed: Speed, data: Vec<u8>, pause: u16) -> Block {
    let (zero, one) = speed.halves();
    Block::new(Body::PureData { zero, one, used_bits: 8, pause, data })
}

/// Sub-blocks of `lens` bytes from `seed`, one parity byte over all of them at the end of the last.
fn chain(seed: u64, lens: &[usize]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = lens.iter().enumerate().map(|(i, &n)| payload(seed + i as u64, n)).collect();
    let parity = out.iter().flatten().fold(0, |x, &d| x ^ d);
    out.last_mut().expect("a sub-block").push(parity);
    out
}

/// What a part is written with: its lead-in, its tones and its data's speed.
#[derive(Clone, Copy, Debug)]
struct Form {
    speed: Speed,
    count: u16,
    sync: bool,
    long: bool,
}

const SEVEN: Form = Form { speed: Speed::Fast, count: 260, sync: true, long: true };

/// A composite part as Taper writes it: the group named `name`, the lead-in and tones of `form`,
/// the marker, then each of `subs` as pure data, a mid-sync between every two, the pause `pause`
/// on the last.
fn part(name: &str, form: Form, subs: &[Vec<u8>], pause: u16) -> Vec<Block> {
    let mut out = vec![Block::new(Body::GroupStart { name: name.into() })];
    out.extend(lead_in(form.count, form.sync, form.long));
    out.push(marker(form.speed));
    for (i, data) in subs.iter().enumerate() {
        if i > 0 {
            out.push(mid_sync());
        }
        out.push(pure_data(form.speed, data.clone(), if i + 1 == subs.len() { pause } else { 0 }));
    }
    out.push(Block::new(Body::GroupEnd));
    out
}

/// A tape's two parts in `form`: Block 1, then Block 2 of three sub-blocks.
fn parts(version: u8, form: Form) -> Vec<Block> {
    [
        part(&group_name(version, 1), form, &chain(1, &[256]), 1500),
        part(&group_name(version, 2), form, &chain(2, &[768, 256, 64]), 1000),
    ]
    .concat()
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    decode_pulses_as(loaders, &of_blocks(tape).unwrap(), 3_500_000, &mut |_| {}, &AtomicBool::new(false))
        .unwrap()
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

/// The pure data blocks of `blocks`: their bytes.
fn data_of(blocks: &[Block]) -> Vec<Vec<u8>> {
    blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::PureData { data, .. } => Some(data.clone()),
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

fn names(version: u8, n: usize) -> Vec<String> {
    (1..=n).map(|k| group_name(version, k)).collect()
}

fn problems(got: &Decoded) -> Vec<&Finding> {
    got.findings.iter().filter(|f| f.is_problem()).collect()
}

// ---- the two speeds, the two trains ------------------------------------------------------

#[test]
fn a_composite_part_reads_at_either_speed_behind_either_train_with_or_without_the_pair() {
    for speed in [Speed::Slow, Speed::Fast] {
        for long in [true, false] {
            for sync in [true, false] {
                let form = Form { speed, count: 260, sync, long };
                let version = if speed == Speed::Slow { 4 } else { 7 };
                let tape = parts(version, form);
                let got = decode(&tape, Loaders::Only(By::SpeedLock));
                same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{form:?}: {e}"));
                let checked: Vec<Option<bool>> = read_by(&got).0.iter().map(|r| r.1).collect();
                assert_eq!(checked, [Some(true); 4], "{form:?}");
                assert!(problems(&got).is_empty(), "{form:?}: {:?}", got.findings);
            }
        }
    }
}

#[test]
fn a_part_whose_parity_fails_is_read_and_said_to_fail_on_its_last_sub_block() {
    let mut tape = parts(7, SEVEN);
    let sub = tape.iter().rposition(|b| matches!(b.body, Body::PureData { .. })).unwrap() - 2;
    if let Body::PureData { data, .. } = &mut tape[sub].body {
        data[100] ^= 0x04;
    }
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    let (read, _) = read_by(&got);
    assert_eq!(
        read.iter().map(|r| r.1).collect::<Vec<_>>(),
        [Some(true), Some(false), Some(false), Some(false)]
    );
    let last = read.last().unwrap().0;
    assert_eq!(
        got.findings.iter().filter(|f| matches!(f, Finding::BadChecksum { .. })).collect::<Vec<_>>(),
        [&Finding::BadChecksum { block: last }]
    );
}

#[test]
fn bytes_behind_the_ones_the_check_is_clean_at_are_kept_and_the_check_holds_to_two() {
    // The saver writes a byte or two past those its loader loads and checks, and a few bits: the
    // check holds where the XOR comes out clean at most two bytes before the end, and the bytes and
    // bits behind are kept; three bytes behind it fail.
    for (behind, holds) in [(1, true), (2, true), (3, false)] {
        for (version, speed) in [(7, Speed::Fast), (4, Speed::Slow)] {
            let form = Form { speed, count: 3223, ..SEVEN };
            let mut tape: Vec<Block> = [basic(false), parts(version, form)].concat();
            for b in &mut tape {
                if let Body::PureData { data, used_bits, pause, .. } = &mut b.body {
                    if *pause > 0 {
                        data.extend((0..behind).map(|k| 0x5A ^ k as u8));
                        data.push(0xC0);
                        *used_bits = 2;
                    }
                }
            }
            let got = decode(&tape, Loaders::Only(By::SpeedLock));
            same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{behind} {speed:?}: {e}"));
            let checked: Vec<Option<bool>> = read_by(&got).0.iter().map(|r| r.1).collect();
            assert_eq!(checked, [Some(holds); 4], "{behind} {speed:?}");
            // Where nothing names the loader, the parts stand on the check.
            let got = decode(&tape, Loaders::Recognised);
            assert_eq!(!read_by(&got).1.is_empty(), holds, "{behind} {speed:?}: {:?}", got.findings);
        }
    }
}

#[test]
fn the_marker_is_3ah_and_no_other() {
    // The same part behind `110110`, which reads whole at 6 bits but is not 3Ah.
    let mut tape = parts(7, SEVEN);
    let (zero, one) = Speed::Fast.halves();
    for b in &mut tape {
        if let Body::PulseSeq { pulses } = &mut b.body {
            if pulses.len() == 12 {
                *pulses =
                    [1, 1, 0, 1, 1, 0].iter().flat_map(|&b| [if b == 1 { one } else { zero }; 2]).collect();
            }
        }
    }
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    assert!(read_by(&got).0.is_empty(), "{:?}", got.blocks);
}

// ---- the signature, and the lead-in alone -----------------------------------------------

#[test]
fn a_tape_reads_whole_under_its_basic_loader_s_code_and_under_the_lead_in_alone() {
    let tape: Vec<Block> = [basic(true), parts(7, SEVEN)].concat();
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    let (read, named) = read_by(&got);
    assert_eq!(read.len(), 4);
    assert_eq!(named, [(1, Signature::SpeedLock)]);
    assert!(problems(&got).is_empty(), "{:?}", got.findings);
    // No code in front: the lead-in, its tones, the marker and a parity that holds name the loader.
    let tape: Vec<Block> = [basic(false), parts(7, SEVEN)].concat();
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got).1, [(2, Signature::SpeedLockTrain)], "{:?}", got.findings);
    assert!(got.findings[1].text().starts_with("A SpeedLock train"), "{}", got.findings[1].text());
    // The ROM alone keeps the parts raw.
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert!(read_by(&rom).0.is_empty() && groups(&rom.blocks).is_empty(), "{:?}", rom.blocks);
}

#[test]
fn a_part_found_by_its_lead_in_alone_stands_only_where_its_parity_holds() {
    let mut tape: Vec<Block> = [basic(false), parts(7, SEVEN)].concat();
    let first = tape.iter().position(|b| matches!(b.body, Body::PureData { .. })).unwrap();
    if let Body::PureData { data, .. } = &mut tape[first].body {
        data[10] ^= 0x80;
    }
    let got = decode(&tape, Loaders::Recognised);
    // Block 1 stays raw signal; Block 2, found by its own lead-in and holding, names the loader.
    assert_eq!(groups(&got.blocks), [group_name(7, 1)], "{:?}", got.findings);
    assert_eq!(read_by(&got).0.iter().map(|r| r.1).collect::<Vec<_>>(), [Some(true); 3]);
    let lost = |f: &Finding| matches!(f, Finding::Lost { block: Some(2), what: Loss::Train, .. });
    assert!(got.findings.iter().any(lost), "the lead-in heard and not read is said: {:?}", got.findings);
}

#[test]
fn a_part_whose_lead_in_the_rom_locks_on_is_found_where_nothing_names_the_loader() {
    // A lead-in as long as a ROM pilot: the ROM's leader loop locks on it where the part's does, and
    // reads the tones, marker and bytes behind its pair as one block that proves nothing.
    for (version, speed) in [(7, Speed::Fast), (4, Speed::Slow)] {
        let form = Form { speed, count: 3223, ..SEVEN };
        let tape: Vec<Block> = [basic(false), parts(version, form)].concat();
        let got = decode(&tape, Loaders::Recognised);
        same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{speed:?}: {e}"));
        assert_eq!(read_by(&got).1, [(2, Signature::SpeedLockTrain)], "{speed:?}: {:?}", got.findings);
        assert_eq!(groups(&got.blocks), names(version, 2), "{speed:?}");
        assert!(problems(&got).is_empty(), "{speed:?}: {:?}", got.findings);
    }
}

#[test]
fn a_damaged_part_whose_lead_in_the_rom_locks_on_is_said_to_be_lost_where_nothing_names_the_loader() {
    // The ROM's reading of the lead-in, the tones, the marker and the bytes proves nothing, and the
    // part's check fails: the part is passed over, as with a lead-in the ROM does not lock on, and no
    // reading of its pulses by the ROM or by timings measured from them is written in its place.
    for speed in [Speed::Fast, Speed::Slow] {
        let form = Form { speed, count: 3223, ..SEVEN };
        let mut p = part(&group_name(7, 1), form, &chain(1, &[256]), 1500);
        let at = p.iter().position(|b| matches!(b.body, Body::PureData { .. })).unwrap();
        if let Body::PureData { data, .. } = &mut p[at].body {
            data[100] ^= 0x10;
        }
        // So too where it is the first thing on the tape.
        for (front, tape) in [(2, [basic(false), p.clone()].concat()), (0, p.clone())] {
            let got = decode(&tape, Loaders::Recognised);
            let what = format!("{speed:?}, {front} blocks in front");
            assert!(
                read_by(&got).0.is_empty() && groups(&got.blocks).is_empty(),
                "{what}: {:?}",
                got.findings
            );
            assert!(
                got.findings.iter().any(|f| matches!(f, Finding::RawSignal { .. })),
                "{what}: {:?}",
                got.findings
            );
            let lost = |f: &Finding| matches!(f, Finding::Lost { what: Loss::Train, .. });
            assert!(got.findings.iter().any(lost), "{what}: the lead-in heard is said: {:?}", got.findings);
            assert!(
                !got.findings.iter().any(|f| matches!(f, Finding::Measured { .. })),
                "{what}: {:?}",
                got.findings
            );
            let read = |b: &&Block| matches!(b.body, Body::Standard { .. } | Body::Turbo { .. });
            assert_eq!(got.blocks.iter().filter(read).count(), front, "{what}: {:?}", got.blocks);
        }
    }
}

#[test]
fn a_rom_reading_of_a_damaged_part_that_proves_itself_past_chance_stands() {
    // At 6 and 7's speed the ROM reads the part's bits a few bits out, so its checksum is the part's
    // parity shifted, which the damage decides: one damage in 256 makes it check out, here under a flag
    // no header has and over more than 64 bytes. At 4 and 5's it reads every bit as 0, and never does.
    let tape_of = |damage: u8| {
        let mut p = part(&group_name(7, 1), Form { count: 3223, ..SEVEN }, &chain(1, &[256]), 1500);
        let at = p.iter().position(|b| matches!(b.body, Body::PureData { .. })).unwrap();
        if let Body::PureData { data, .. } = &mut p[at].body {
            data[100] ^= damage;
        }
        [basic(false), p].concat()
    };
    let by_chance = |tape: &[Block]| {
        let rom = decode(tape, Loaders::Only(By::Rom));
        rom.blocks.iter().enumerate().find_map(|(i, b)| match &b.body {
            Body::Standard { data, .. }
                if data.len() > 250 && rom.proof_of(i, proof::of(data)) >= Proof::Verified =>
            {
                Some(data.clone())
            }
            _ => None,
        })
    };
    let (tape, data) = (1..=255)
        .find_map(|damage| {
            let tape = tape_of(damage);
            by_chance(&tape).map(|data| (tape, data))
        })
        .expect("a reading that checks out by chance");
    let got = decode(&tape, Loaders::Recognised);
    assert!(read_by(&got).0.is_empty() && groups(&got.blocks).is_empty(), "{:?}", got.findings);
    let standard = |b: &Block| matches!(&b.body, Body::Standard { data: d, .. } if *d == data);
    assert!(got.blocks.iter().any(standard), "{:?}", got.findings);
}

#[test]
fn a_part_whose_check_holds_prevails_over_a_rom_reading_of_it_that_checks_out_by_chance() {
    // At SpeedLock 6 and 7's speed the ROM's loop reads the data's pairs and the mid-sync's as 0s and
    // 1s, so the part is one block to it. One such reading in 256 checks out, here under a flag no
    // header has and over 64 bytes, which a ROM block would prove itself past chance by.
    let form = Form { count: 3223, ..SEVEN };
    let tape_of = |seed: u64| {
        let mut p = part(&group_name(7, 2), form, &chain(seed, &[300, 200, 100]), 1000);
        // One bit behind the parity, so that the ROM's reading ends in a whole byte.
        let last = p.iter().rposition(|b| matches!(b.body, Body::PureData { .. })).unwrap();
        if let Body::PureData { data, used_bits, .. } = &mut p[last].body {
            data.push(0x80);
            *used_bits = 1;
        }
        [basic(true), part(&group_name(7, 1), form, &chain(1, &[256]), 1500), p].concat()
    };
    let by_chance = |tape: &[Block]| {
        let rom = decode(tape, Loaders::Only(By::Rom));
        rom.blocks.iter().enumerate().any(|(i, b)| match &b.body {
            Body::Standard { data, .. } => {
                data.len() > 600 && rom.proof_of(i, proof::of(data)) >= Proof::Verified
            }
            _ => false,
        })
    };
    let tape = (0..2000).map(tape_of).find(|t| by_chance(t)).expect("a reading that checks out by chance");
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&tape, loaders);
        assert_eq!(data_of(&got.blocks), data_of(&tape), "{loaders:?}: {:?}", got.findings);
        assert_eq!(groups(&got.blocks), names(7, 2), "{loaders:?}");
        assert!(problems(&got).is_empty(), "{loaders:?}: {:?}", got.findings);
    }
}

#[test]
fn a_rom_reading_longer_than_a_standard_block_holds_stays_raw_signal() {
    // The ROM's loop reads SpeedLock 6 and 7's bits and a mid-sync's alike, so with the ROM alone
    // in force it reads both sub-blocks and the mid-sync between as one block of 70,000 bytes and
    // more, which no standard block holds; the decode keeps that signal raw and reads on behind it.
    let form = Form { count: 3223, ..SEVEN };
    let tail = standard(checksummed([vec![0xFF], payload(5, 100)].concat()), 1000);
    let tape: Vec<Block> =
        [part(&group_name(7, 1), form, &chain(3, &[40_000, 30_000]), 1000), vec![tail.clone()]].concat();
    let got = decode(&tape, Loaders::Only(By::Rom));
    assert!(
        got.blocks.iter().all(|b| !matches!(&b.body, Body::Standard { data, .. } if data.len() > 0xFFFF)),
        "{:?}",
        got.findings
    );
    assert!(got.findings.iter().any(|f| matches!(f, Finding::RawSignal { .. })), "{:?}", got.findings);
    assert_eq!(got.blocks.iter().rev().find(|b| matches!(b.body, Body::Standard { .. })), Some(&tail));
    tapeti_core::writer::serialize_tzx(&got.blocks, None).expect("the decode is written");
}

// ---- the lead-in --------------------------------------------------------------------------

#[test]
fn a_lead_in_is_65_halves_out_of_a_pause() {
    // Behind a pause the first half has no edge of its own; the loader's count is the pairs behind
    // it, and the reader's the same.
    for (count, reads) in [(65, true), (64, false)] {
        let form = Form { count, ..SEVEN };
        let tape: Vec<Block> =
            [basic(false), part(&group_name(7, 1), form, &chain(1, &[256]), 1000)].concat();
        let got = decode(&tape, Loaders::Only(By::SpeedLock));
        assert_eq!(!read_by(&got).0.is_empty(), reads, "{count}: {:?}", got.blocks);
        if reads {
            same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
        }
    }
}

#[test]
fn a_glitch_in_the_lead_in_is_written_as_measured_between_its_runs() {
    let subs = chain(1, &[256]);
    let glitched = |glitch: &[u16]| -> Vec<Block> {
        let mut p = part(&group_name(7, 1), SEVEN, &subs, 1000);
        p.splice(1..2, [tone(2168, 100), seq(glitch), tone(2168, 160)]);
        [basic(false), p].concat()
    };
    // Three pulses where an edge went astray: one lead-in of two runs, the glitch between.
    let tape = glitched(&[700, 300, 1168]);
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    // Two, a click's length: the runs either side frame as a clicking train of two bursts, which
    // reads no part, and the lead-in that starts where the train does is still read.
    let tape = glitched(&[700, 300]);
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    // Thirty-four pulses still join the runs; thirty-five are as many as a ROM block of no data
    // puts between a pilot and the next, and the run in front is left out as raw signal.
    let mut long: Vec<u16> = [700, 300].repeat(17);
    let tape = glitched(&long);
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    long.push(700);
    let tape = glitched(&long);
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), [subs[0].clone()]);
    let start = got.blocks.iter().position(|b| matches!(b.body, Body::GroupStart { .. })).unwrap();
    assert_eq!(got.blocks[start + 1].body, Body::PureTone { pulse_len: 2168, count: 160 });
    assert!(matches!(got.blocks[start - 1].body, Body::Csw { .. }), "{:?}", got.blocks);
}

#[test]
fn an_edge_moved_out_of_the_last_pilot_half_leaves_the_part_as_written() {
    // The last pilot half 470 T short and the pair's first half as much longer: the half falls
    // outside the run's pace and is counted back into the lead-in.
    let tape: Vec<Block> = [basic(false), part(&group_name(7, 1), SEVEN, &chain(1, &[256]), 1000)].concat();
    let mut l = common::lengths(&of_blocks(&tape).unwrap());
    let at = l.iter().position(|&x| x == 667).unwrap();
    l[at - 1] -= 470;
    l[at] += 470;
    let got = decode_pulses_as(
        Loaders::Only(By::SpeedLock),
        &common::pulses(&l),
        3_500_000,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
}

// ---- the version's name -------------------------------------------------------------------

/// A decryption stage of one tone, stopping and starting: ten bursts of 1,000 T halves.
fn one_tone() -> Vec<Block> {
    (0..10).flat_map(|_| [tone(1000, 200), seq(&[300, 300])]).collect()
}

/// A decryption stage of beeps that change pitch.
fn beeps() -> Vec<Block> {
    [3000, 1500, 2500, 800, 3000].into_iter().map(|t| tone(t, 60)).collect()
}

/// Beeps as a recording gives them back: each beep's halves 3% apart by turns, its last half
/// longer by just under the tones' spread, and a pause behind it.
fn beeps_ending_long() -> Vec<Block> {
    [3000u16, 1500, 2500, 1200, 2000]
        .into_iter()
        .flat_map(|t| {
            let (a, b) = (f64::from(t), f64::from(t) * 1.03);
            let mut halves: Vec<u16> = (0..60).map(|k| if k % 2 == 0 { a } else { b } as u16).collect();
            halves.push((b * 1.218) as u16);
            [seq(&halves), Block::new(Body::Pause { pause: 45 })]
        })
        .collect()
}

/// A decryption stage of waves: sweeps of 243 halves from 3,125 T down to a tenth of that.
fn waves() -> Vec<Block> {
    let sweep: Vec<u16> = (0..243).map(|k| (3125.0 - k as f64 * 2812.5 / 243.0) as u16).collect();
    (0..6).map(|_| seq(&sweep)).collect()
}

/// A tape whose Block 2 lies behind `stage` in `form`.
fn staged(form: Form, stage: Vec<Block>) -> Vec<Block> {
    let p = parts(0, form);
    let split = p.iter().position(|b| matches!(b.body, Body::GroupEnd)).unwrap() + 1;
    [basic(true), p[..split].to_vec(), stage, p[split..].to_vec()].concat()
}

#[test]
fn a_part_at_6_and_7_s_speed_is_named_by_the_stage_in_front_of_any_part_of_the_program() {
    for (stage, stage_name, version) in
        [(Vec::new(), "none", 7), (one_tone(), "one tone", 6), (beeps(), "beeps", 6), (waves(), "waves", 6)]
    {
        let staged_tape = !stage.is_empty();
        let tape = staged(SEVEN, stage);
        let got = decode(&tape, Loaders::Recognised);
        assert_eq!(groups(&got.blocks), names(version, 2), "behind {stage_name}");
        assert_eq!(data_of(&got.blocks), data_of(&tape), "behind {stage_name}");
        assert_eq!(read_by(&got).0.len(), 4);
        // The stage is no block: it stays raw signal, played as recorded.
        let raw = got.blocks.iter().any(|b| matches!(b.body, Body::Csw { .. }));
        assert_eq!(raw, staged_tape, "behind {stage_name}: {:?}", got.blocks);
    }
}

#[test]
fn a_part_at_4_and_5_s_speed_whose_block_1_carries_no_table_is_4_whatever_the_stage() {
    // Block 1 here is bytes no key fits: SpeedLock 4's.
    let slow = Form { speed: Speed::Slow, ..SEVEN };
    for (stage, stage_name) in
        [(Vec::new(), "none"), (one_tone(), "one tone"), (beeps(), "beeps"), (waves(), "waves")]
    {
        let tape = staged(slow, stage);
        let got = decode(&tape, Loaders::Recognised);
        assert_eq!(groups(&got.blocks), names(4, 2), "behind {stage_name}");
        assert_eq!(data_of(&got.blocks), data_of(&tape), "behind {stage_name}");
    }
}

#[test]
fn a_later_part_at_4_and_5_s_speed_with_no_block_1_read_is_named_by_the_stage_in_front() {
    // Block 2 alone: nothing says whether its loader walks a table, and the stage its loader plays
    // tells: one tone or waves are 5's, beeps 4's, the beeps as a recording ends them too.
    let slow = Form { speed: Speed::Slow, ..SEVEN };
    for (stage, stage_name, version) in [
        (Vec::new(), "none", 4),
        (one_tone(), "one tone", 5),
        (waves(), "waves", 5),
        (beeps(), "beeps", 4),
        (beeps_ending_long(), "beeps ending long", 4),
    ] {
        let block_2 = part(&group_name(0, 0), slow, &chain(2, &[768, 256, 64]), 1000);
        let tape: Vec<Block> = [basic(true), stage, block_2].concat();
        let got = decode(&tape, Loaders::Recognised);
        assert_eq!(groups(&got.blocks), names(version, 1), "behind {stage_name}");
        assert_eq!(data_of(&got.blocks), data_of(&tape), "behind {stage_name}");
    }
}

#[test]
fn a_part_whose_stage_runs_straight_into_its_pilot_is_read_by_speedlock_and_not_the_rom() {
    // The ROM's loop locks on the stage tone first, Taper's stand-in for a long stage or SpeedLock 5's,
    // and reads on through the pilot into the tones and bytes; the part's lead-in lies inside that
    // leader, so the two readings are of one pilot.
    let slow = Form { speed: Speed::Slow, ..SEVEN };
    for (stage, stage_name) in [(tone(3000, 4000), "3,000 T"), (tone(1712, 2000), "1,712 T")] {
        let tape: Vec<Block> = [basic(true), vec![stage], parts(4, slow)].concat();
        for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
            let got = decode(&tape, loaders);
            assert_eq!(groups(&got.blocks), names(4, 2), "{stage_name}, {loaders:?}");
            assert_eq!(data_of(&got.blocks), data_of(&tape), "{stage_name}, {loaders:?}");
        }
    }
}

#[test]
fn each_program_on_a_tape_is_named_by_its_own_parts() {
    // Two programs, each behind its own BASIC loader: the first's Block 2 behind one tone, the
    // second's behind beeps. Named apart, 5 and 4; under one name, both would be 5.
    let slow = Form { speed: Speed::Slow, ..SEVEN };
    let block_2 = |seed| part(&group_name(0, 0), slow, &chain(seed, &[768, 256, 64]), 1000);
    let tape: Vec<Block> = [basic(true), one_tone(), block_2(2), basic(true), beeps(), block_2(5)].concat();
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [group_name(5, 1), group_name(4, 2)], "{:?}", got.findings);
}

#[test]
fn a_composite_part_passed_over_in_front_names_no_stage() {
    let block_1 = |zeros: bool| {
        let mut b = payload(1, 256);
        if zeros {
            b[..4].fill(0x00);
        }
        checksummed(b)
    };
    let tape = |b1: Vec<u8>| -> Vec<Block> {
        [
            basic(false),
            part(&group_name(7, 1), SEVEN, &[b1], 1500),
            part(&group_name(7, 2), SEVEN, &chain(2, &[768, 256, 64]), 1000),
        ]
        .concat()
    };
    let flipped = |mut d: Vec<u8>| {
        d[100] ^= 0x10;
        d
    };
    let checks = |got: &Decoded| read_by(got).0.iter().map(|r| r.1).collect::<Vec<_>>();
    // Both parts whole, Block 1 opening `00 00 00 00`; Block 1 broken, opening otherwise.
    let got = decode(&tape(block_1(true)), Loaders::Recognised);
    assert_eq!(groups(&got.blocks), names(7, 2), "{:?}", got.findings);
    let got = decode(&tape(flipped(block_1(false))), Loaders::Recognised);
    assert_eq!(groups(&got.blocks), names(7, 1), "{:?}", got.findings);
    // Block 1 broken, opening `00 00 00 00`: 32 bits of 714 T halves in front of Block 2, which are
    // Block 1's lead-in's, tones', marker's and bytes', no stage.
    let got = decode(&tape(flipped(block_1(true))), Loaders::Recognised);
    assert_eq!(checks(&got), [Some(true); 3], "Block 2 is read: {:?}", got.findings);
    assert_eq!(groups(&got.blocks), names(7, 1), "{:?}", got.findings);
}

#[test]
fn a_tape_of_both_kinds_names_each_by_its_own() {
    // A clicking part read as SpeedLock 1, then a composite part behind a stage at 6 and 7's
    // speed: the composite's stage names the composite part 6 and leaves the clicking part 1.
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (SpeedLock 2).tzx").unwrap();
    let clicking: Vec<Block> = parse_tzx(&bytes).unwrap().blocks;
    let end = clicking.iter().position(|b| matches!(b.body, Body::GroupEnd)).unwrap() + 1;
    let tape: Vec<Block> =
        [clicking[..end].to_vec(), beeps(), part(&group_name(0, 0), SEVEN, &chain(1, &[256]), 1000)].concat();
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [group_name(1, 1), group_name(6, 2)], "{:?}", got.findings);
}

// ---- a ROM block inside a part, and a short turbo block behind one ---------------------------

#[test]
fn a_rom_block_between_two_sub_blocks_is_read_by_the_rom_and_the_sub_blocks_go_on_behind_it() {
    let subs = chain(3, &[512, 256, 128]);
    let rom = standard(checksummed([vec![0xFF], payload(8, 1322)].concat()), 7300);
    let (zero, one) = Speed::Fast.halves();
    let pd = |data: &Vec<u8>, pause| {
        Block::new(Body::PureData { zero, one, used_bits: 8, pause, data: data.clone() })
    };
    // The shape of a SpeedLock 6 release's part; with no stage in front it is named 7.
    let mut p = vec![Block::new(Body::GroupStart { name: group_name(7, 1) })];
    p.extend(lead_in(260, true, true));
    p.extend([marker(Speed::Fast), pd(&subs[0], 500), rom, mid_sync(), pd(&subs[1], 0), mid_sync()]);
    p.extend([pd(&subs[2], 1000), Block::new(Body::GroupEnd)]);
    let tape: Vec<Block> = [basic(true), p].concat();
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got).0.iter().map(|r| r.1).collect::<Vec<_>>(), [Some(true); 3]);
    assert!(problems(&got).is_empty(), "{:?}", got.findings);
}

/// A turbo block at SpeedLock 7's plain turbo lengths: a 2,165 T pilot, a 714 / 714 T sync and bits
/// at 583 / 1,166 T, both pairs under the ROM's threshold.
fn plain_turbo(data: Vec<u8>) -> Block {
    Block::new(Body::Turbo {
        pilot: 2165,
        sync1: 714,
        sync2: 714,
        zero: 583,
        one: 1166,
        pilot_len: 3250,
        used_bits: 8,
        pause: 1000,
        data,
    })
}

#[test]
fn a_turbo_block_behind_a_speedlock_part_is_read_by_timings_measured_from_it() {
    // The ROM reads such a block as 0x00 bytes whose checksum holds, and nothing of SpeedLock reads
    // it; with SpeedLock named, by the train or by its loader's code, or the only loader, the route
    // stays open for a block whose lock comes before any part's.
    let blocks = std::fs::read("../core/tests/samples/Tapeti demo (SpeedLock 2).tzx").unwrap();
    let mut clicking: Vec<Block> = parse_tzx(&blocks).unwrap().blocks;
    clicking.pop();
    clicking.push(plain_turbo(vec![0x5A, 0xC3, 0x81, 0x18]));
    let turbo =
        || vec![plain_turbo(checksummed(vec![0x56, 0x01])), plain_turbo(checksummed(payload(7, 3000)))];
    let composite: Vec<Block> = [basic(true), parts(7, SEVEN), turbo()].concat();
    let unnamed: Vec<Block> = [basic(false), parts(7, SEVEN), turbo()].concat();
    for tape in [&clicking, &composite, &unnamed] {
        for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
            let got = decode(tape, loaders);
            let turbo_of = |blocks: &[Block]| -> Vec<Vec<u8>> {
                blocks
                    .iter()
                    .filter_map(|b| match &b.body {
                        Body::Turbo { data, .. } => Some(data.clone()),
                        _ => None,
                    })
                    .collect()
            };
            assert_eq!(turbo_of(&got.blocks), turbo_of(tape), "{loaders:?}: {:?}", got.findings);
            let measured = got.findings.iter().filter(|f| matches!(f, Finding::Measured { .. })).count();
            assert_eq!(measured, turbo_of(tape).len(), "{loaders:?}");
            assert_eq!(read_by(&got).0.len(), 4, "{loaders:?}: the parts' blocks of data");
            assert!(problems(&got).is_empty(), "{loaders:?}: {:?}", got.findings);
        }
    }
}

// ---- the sample ---------------------------------------------------------------------------

#[test]
fn the_sample_tape_decodes_back_whole() {
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (SpeedLock 7).tzx").unwrap();
    let tape = parse_tzx(&bytes).unwrap().blocks;
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&tape, loaders);
        assert_eq!(data_of(&got.blocks), data_of(&tape), "{loaders:?}");
        assert_eq!(groups(&got.blocks), groups(&tape), "{loaders:?}");
        assert_eq!(read_by(&got).0.iter().map(|r| r.1).collect::<Vec<_>>(), [Some(true); 7]);
        assert!(problems(&got).is_empty(), "{:?}", got.findings);
    }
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
/// groups as named, each block of data checked and no problem. The lead-in's count is left out:
/// one rising out of a pause through worn treble or hiss shows its first halves late.
fn whole(got: &Decoded, tape: &[Block]) -> Result<(), String> {
    let first = |what: &str, g: &dyn std::fmt::Debug, w: &dyn std::fmt::Debug| {
        Err(format!("{what}: {g:?}, not {w:?}"))
    };
    if standards(&got.blocks) != standards(tape) {
        return first("standard blocks", &standards(&got.blocks).len(), &standards(tape).len());
    }
    if data_of(&got.blocks) != data_of(tape) {
        let lens = |b: &[Block]| data_of(b).iter().map(Vec::len).collect::<Vec<_>>();
        return first("blocks of data", &lens(&got.blocks), &lens(tape));
    }
    if groups(&got.blocks) != groups(tape) {
        return first("groups", &groups(&got.blocks), &groups(tape));
    }
    let checked: Vec<Option<bool>> = read_by(got).0.iter().map(|r| r.1).collect();
    if checked != vec![Some(true); data_of(tape).len()] {
        return first("checks", &checked, &data_of(tape).len());
    }
    match problems(got).first() {
        Some(f) => first("a problem", f, &"none"),
        None => Ok(()),
    }
}

/// A tape of a BASIC loader carrying SpeedLock 7's code and two parts at `speed`, named as a
/// part with nothing in front is.
fn recorded(speed: Speed) -> Vec<Block> {
    let version = if speed == Speed::Slow { 4 } else { 7 };
    [basic(true), parts(version, Form { speed, ..SEVEN })].concat()
}

#[test]
fn a_recording_at_either_speed_reads_whole() {
    for speed in [Speed::Slow, Speed::Fast] {
        let tape = recorded(speed);
        let x = render(&tape);
        whole(&decode_wav(&x), &tape).unwrap_or_else(|e| panic!("{speed:?}: {e}"));
        // Worn as a cassette wears, inside what `where_the_composite_reader_gives_out` measures.
        for (what, worn) in [
            ("hiss", hiss(&x, 16, 7)),
            ("treble", spacing_loss(&x, 44100, 3.0)),
            ("wow", wow(&x, 44100, 0.08, 1.0)),
            ("slow", play_at(&x, 1.3)),
            ("fast", play_at(&x, 0.85)),
        ] {
            let got = decode_wav(&worn);
            whole(&got, &tape).unwrap_or_else(|e| panic!("{speed:?}, {what}: {e}\n{:?}", got.findings));
        }
    }
}

/// The last step of each defect the reader reads the tape whole through at each speed, printed;
/// run with `cargo test --release -p tapeti-decode --test composite -- --ignored --nocapture`.
#[test]
#[ignore]
fn where_the_composite_reader_gives_out() {
    for speed in [Speed::Slow, Speed::Fast] {
        let tape = recorded(speed);
        let x = render(&tape);
        let reads = |worn: &[f32]| whole(&decode_wav(worn), &tape).is_ok();
        let last = |what: &str, steps: &[f64], at: &dyn Fn(f64) -> Vec<f32>| {
            let tolerance = steps.iter().take_while(|&&s| reads(&at(s))).last();
            println!("composite {speed:?} {what}: whole through {tolerance:?} of {steps:?}");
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
