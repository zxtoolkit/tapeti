// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Standard blocks read from pulses: tapes played by `tapeti-core` and decoded back, clean and
//! distorted inside the ROM's windows, with the segments no reader takes kept as raw signal or
//! played as pauses.

mod common;

use common::{clicks, jitter, lengths, pulses, same_tape, speed, wobble};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{block_duration, TSTATES_PER_SEC};
use tapeti_core::types::{Block, Body, RomTimings};
use tapeti_decode::entry::{
    decode_file, decode_pulses, decode_pulses_as, Channels, DecodeError, Decoded, Finding, Loss, PilotHeard,
};
use tapeti_decode::fallback::{sort, Part, TONE_RUN};
use tapeti_decode::framing::{pilot_run_at, Scheme, GLITCH_MOST, LOADER_LEADER_PAIRS, ONE_ABOVE, ROM};
use tapeti_decode::loaders::{Loader as By, Loaders};
use tapeti_decode::pulses::{of_blocks, Pulse};
use tapeti_decode::readers::Channel;
use tapeti_decode::waveform::filter::Filter;

fn decode(p: &[Pulse]) -> Decoded {
    decode_pulses(p, TSTATES_PER_SEC, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

fn standard(pause: u16, data: Vec<u8>) -> Block {
    Block::new(Body::Standard { pause, data })
}

/// A flag, the bytes and their checksum.
fn with_checksum(flag: u8, bytes: &[u8]) -> Vec<u8> {
    let mut data = vec![flag];
    data.extend(bytes);
    data.push(data.iter().fold(0, |x, &d| x ^ d));
    data
}

/// A CODE header for `len` bytes and the data block after it.
fn code_pair(name: &[u8; 10], len: usize, seed: u8) -> [Block; 2] {
    let mut h = vec![3];
    h.extend(name);
    h.extend((len as u16).to_le_bytes());
    h.extend([0x00, 0x80, 0x00, 0x80]);
    let body: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(37).wrapping_add(seed)).collect();
    [standard(1000, with_checksum(0x00, &h)), standard(2000, with_checksum(0xFF, &body))]
}

fn tape() -> Vec<Block> {
    let mut blocks = Vec::new();
    blocks.extend(code_pair(b"first     ", 300, 1));
    blocks.extend(code_pair(b"second    ", 1, 0xFF));
    blocks.push(standard(1500, with_checksum(0xFF, &[0x00; 40])));
    blocks.push(standard(1000, with_checksum(0xFF, &[0xFF; 40])));
    blocks
}

fn datas(blocks: &[Block]) -> Vec<Vec<u8>> {
    blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::Standard { data, .. } => Some(data.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_tape_played_to_pulses_decodes_to_the_same_blocks() {
    let blocks = tape();
    let got = decode(&of_blocks(&blocks).unwrap());
    assert_eq!(got.blocks, blocks);
    assert!(got.findings.is_empty(), "{:?}", got.findings);
    assert_eq!(got.extents.len(), blocks.len());
    assert!(got.extents.windows(2).all(|w| w[0].end <= w[1].start + 1e-9));
}

#[test]
fn every_byte_value_comes_back() {
    let blocks = vec![standard(1000, with_checksum(0xFF, &(0..=255).collect::<Vec<u8>>()))];
    assert_eq!(decode(&of_blocks(&blocks).unwrap()).blocks, blocks);
}

#[test]
fn a_tape_off_speed_inside_the_windows_still_reads_in_full() {
    let blocks = tape();
    let clean = of_blocks(&blocks).unwrap();
    for factor in [0.82, 0.9, 1.1, 1.3, 1.4] {
        let got = decode(&speed(&clean, factor));
        assert_eq!(same_tape(&got.blocks, &blocks, factor..=factor), Ok(()), "speed {factor}");
    }
}

/// Blocks saved with no pause run straight into the next block's pilot, which the bit loop reads
/// as 1 bits. With no header, nothing but that pilot marks where the first block ends, at any
/// speed the windows take; a block of all 1 bits is not cut short by its own data.
#[test]
fn a_block_with_no_pause_behind_it_ends_at_the_next_blocks_pilot() {
    let blocks = vec![
        standard(0, with_checksum(0xFF, &[0xFF; 60])),
        standard(0, with_checksum(0x00, &[0x5A; 30])),
        standard(1000, with_checksum(0xFF, &(0..=255).collect::<Vec<u8>>())),
    ];
    let clean = of_blocks(&blocks).unwrap();
    for factor in [0.82, 0.88, 1.0, 1.15, 1.4] {
        let got = decode(&speed(&clean, factor));
        assert_eq!(same_tape(&got.blocks, &blocks, factor..=factor), Ok(()), "speed {factor}");
        let broken = |f: &&Finding| matches!(f, Finding::BadChecksum { .. } | Finding::Short { .. });
        assert!(!got.findings.iter().any(|f| broken(&f)), "speed {factor}: {:?}", got.findings);
    }
    // Behind a header the length is known as well, and the run ends the block at the same place.
    let [header, data] = code_pair(b"nopause   ", 100, 3);
    let mut header_first = vec![header, data];
    if let Body::Standard { pause, .. } = &mut header_first[1].body {
        *pause = 0;
    }
    header_first.push(standard(1000, with_checksum(0xFF, &[1, 2, 3])));
    let got = decode(&of_blocks(&header_first).unwrap());
    assert_eq!(same_tape(&got.blocks, &header_first, 1.0..=1.0), Ok(()));
}

/// A headerless block with no pause abuts a pilot the bit loop would read as 1 bits. The pilot is
/// told from the speed of the block's own last-read bits, not only from its earlier pilot: wow
/// playing the bits and the pilot behind them 12% fast puts the next pilot's pairs outside the
/// 10% run window, and hum clipping its crests shifts crossings two at a time every 16
/// half-waves, leaving one half of each crest unpaired with either neighbour. A byte is as long
/// as a pilot's 16 half-waves. A header saved with no pause ends the same way.
#[test]
fn a_block_with_no_pause_ends_at_a_pilot_by_the_speed_of_its_bits() {
    let mut first = vec![0xFF];
    first.extend((0..100u32).map(|i| (i * 53 + 7) as u8));
    let [header, data] = code_pair(b"behind    ", 100, 3);
    let blocks = vec![standard(0, with_checksum(first[0], &first[1..])), header, data];
    let clean = of_blocks(&blocks).unwrap();
    let mut t: Vec<f64> = clean.iter().map(|p| p.tstates).collect();
    // Block 0's pilot and sync, then its bits; the next pilot from there.
    let (bits, next) = (3223 + 2, 3223 + 2 + 16 * 102);
    assert!((t[next] - 2168.0).abs() < 1.0 && (t[next - 1] - 2168.0).abs() > 400.0);
    let fast: Vec<f64> = t.iter().enumerate().map(|(i, &x)| if i >= bits { 0.88 * x } else { x }).collect();
    let got = decode(&pulses(&fast.iter().map(|x| x.round() as u64).collect::<Vec<_>>()));
    assert_eq!(same_tape(&got.blocks, &blocks, 0.88..=1.0), Ok(()), "fast: {:?}", got.findings);
    for i in (next + 4..next + 2000).step_by(16) {
        t[i] -= 473.0;
        t[i + 1] += 473.0 - 916.0;
        t[i + 2] += 916.0;
    }
    let got = decode(&pulses(&t.iter().map(|x| x.round() as u64).collect::<Vec<_>>()));
    assert_eq!(same_tape(&got.blocks, &blocks, 1.0..=1.0), Ok(()), "crests: {:?}", got.findings);
    // A header, whose length is known, runs into its block's pilot too: where its bits stop is
    // found at the speed of its last bits, and no overrun is left between.
    let [mut header, data] = code_pair(b"no pause  ", 100, 3);
    if let Body::Standard { pause, .. } = &mut header.body {
        *pause = 0;
    }
    let blocks = vec![header, data];
    let bits = 8063 + 2;
    let fast: Vec<u64> = of_blocks(&blocks)
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, p)| (if i >= bits { 0.88 * p.tstates } else { p.tstates }).round() as u64)
        .collect();
    let got = decode(&pulses(&fast));
    assert_eq!(same_tape(&got.blocks, &blocks, 0.88..=1.0), Ok(()), "header: {:?}", got.findings);
}

/// A headerless block saved with no pause, whose next block's pilot plays 12% slower than its
/// own leader, as wow can. Against the leader, and against the speed of the block's bits, that
/// pilot is outside the 10% run window; but each of its halves is longer than any 1 bit's, a
/// tone no bit of this saver's makes, so the block ends where it starts.
#[test]
fn a_lead_in_slower_than_any_bit_ends_a_block_with_no_pause() {
    let mut first = vec![0xFF];
    first.extend((0..100u32).map(|i| (i * 53 + 7) as u8));
    let [header, data] = code_pair(b"slow pilot", 100, 3);
    let blocks = vec![standard(0, with_checksum(first[0], &first[1..])), header, data];
    let next = 3223 + 2 + 16 * 102;
    let slow: Vec<u64> = of_blocks(&blocks)
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, p)| (if i >= next { 1.12 * p.tstates } else { p.tstates }).round() as u64)
        .collect();
    let got = decode(&pulses(&slow));
    assert_eq!(same_tape(&got.blocks, &blocks, 1.0..=1.12), Ok(()), "{:?}", got.findings);
}

/// The run's bounds: `TONE_RUN` (32) pulses, each one the sync loop takes for pilot and pairing
/// with a neighbour within 10% of a pair of the block's pilot halves. A 1 bit's pair, 3,420 T,
/// lies 21% under a 4,336 T pilot pair.
#[test]
fn a_pilot_run_is_32_pulses_within_a_tenth_of_the_pilot() {
    let run = |t: f64, n: usize| pulses(&vec![t as u64; n]);
    assert!(pilot_run_at(&run(2168.0, 32), 0, 2168.0, &ROM));
    assert!(!pilot_run_at(&run(2168.0, 31), 0, 2168.0, &ROM), "31 are too few");
    assert!(pilot_run_at(&run(1952.0, 32), 0, 2168.0, &ROM));
    assert!(!pilot_run_at(&run(1950.0, 32), 0, 2168.0, &ROM), "under 0.9 of the pilot");
    assert!(pilot_run_at(&run(2384.0, 32), 0, 2168.0, &ROM));
    assert!(!pilot_run_at(&run(2386.0, 32), 0, 2168.0, &ROM), "over 1.1 of the pilot");
    assert!(!pilot_run_at(&run(1710.0, 64), 0, 2168.0, &ROM), "a run of 1 bits");
    // Measured against the block's own pilot: on a tape playing 15% slow, so is the next pilot.
    assert!(pilot_run_at(&run(2493.0, 32), 0, 2493.0, &ROM));
    assert!(!pilot_run_at(&run(1967.0, 32), 0, 2493.0, &ROM));
    // A pilot whose halves a skew between the two kinds of edge moves 17% either way holds its
    // pairs, and so does one whose skew changes sides, two long halves and later two short.
    let skewed: Vec<u64> = (0..33).map(|k| if k % 2 == 0 { 2540 } else { 1796 }).collect();
    assert!(pilot_run_at(&pulses(&skewed), 0, 2168.0, &ROM));
    assert!(pilot_run_at(&pulses(&skewed), 1, 2168.0, &ROM));
    let flips: Vec<u64> = (0..40).map(|k| if (k + k / 12) % 2 == 0 { 2540 } else { 1796 }).collect();
    assert!(pilot_run_at(&pulses(&flips), 0, 2168.0, &ROM));
    // Falls slow by 1.5 ms move them 42% either way, and the sync loop still takes every half
    // for pilot: over 1,048 T and to 3,644 T. Past that window a pulse is no pilot, whatever
    // it pairs into.
    let alternate = |long: u64, short: u64| {
        pulses(&(0..32).map(|k| if k % 2 == 0 { long } else { short }).collect::<Vec<u64>>())
    };
    assert!(pilot_run_at(&alternate(3100, 1250), 0, 2168.0, &ROM));
    assert!(pilot_run_at(&alternate(3288, 1049), 0, 2168.0, &ROM));
    assert!(!pilot_run_at(&alternate(3290, 1048), 0, 2168.0, &ROM), "a first sync pulse");
    assert!(pilot_run_at(&alternate(3644, 1100), 0, 2168.0, &ROM));
    assert!(!pilot_run_at(&alternate(3645, 1100), 0, 2168.0, &ROM), "the sync loop's counter runs out");
    // Nor does a run start a pulse early, on the last 1 bit's half in front of a pilot.
    let behind_ones: Vec<u64> = [1710].into_iter().chain([2168; 32]).collect();
    assert!(!pilot_run_at(&pulses(&behind_ones), 0, 2168.0, &ROM));
    assert!(pilot_run_at(&pulses(&behind_ones), 1, 2168.0, &ROM));
}

#[test]
fn wobble_and_jitter_inside_the_windows_still_read_in_full() {
    let blocks = tape();
    let clean = of_blocks(&blocks).unwrap();
    // The ROM takes a swing of 15% too, but a run of 1 bits 14% slower than the block's own pilot
    // is in the band of the next block's pilot ([`pilot_run_at`]), and the block ends there.
    let got = decode(&wobble(&clean, 0.12, 700_000.0));
    assert_eq!(same_tape(&got.blocks, &blocks, 0.88..=1.12), Ok(()));
    // A zero's pair can grow by 400 T and a one's shrink by as much before they meet the threshold.
    let got = decode(&jitter(&clean, 190.0, 7));
    assert_eq!(same_tape(&got.blocks, &blocks, 1.0..=1.0), Ok(()));
}

#[test]
fn a_tape_too_fast_for_the_rom_is_kept_as_raw_signal_of_the_same_length() {
    // At 70% speed a pilot pair (3,035 T) is too short for the leader loop. Each block is still a
    // tone with a payload, kept as raw signal, and the silence between two is its pause.
    let blocks = tape();
    let fast = speed(&of_blocks(&blocks).unwrap(), 0.7);
    let got = decode(&fast);
    assert!(datas(&got.blocks).is_empty());
    assert_eq!(got.blocks.len(), blocks.len());
    assert!(got.blocks.iter().all(|b| matches!(b.body, Body::Csw { pause: 1.., .. })));
    let total: f64 = fast.iter().map(|p| p.tstates).sum();
    // On a T-state grid each pulse is rounded to a whole T-state, each pause to a millisecond.
    let kept: u64 = got.blocks.iter().map(block_duration).sum();
    let most = 0.5 * fast.len() as f64 + 1750.0 * blocks.len() as f64;
    assert!((kept as f64 - total).abs() <= most, "{kept} against {total}");
    assert_eq!(got.findings, (0..blocks.len()).map(|block| Finding::RawSignal { block }).collect::<Vec<_>>());
}

#[test]
fn a_pilot_whose_block_did_not_read_is_kept_as_raw_signal_and_said_lost() {
    // A pilot with its sync gone, and behind it pairs as long as bits whose halves are all too long for
    // a sync pulse, as treble loss leaves a block, loads nothing and is no block-shaped burst. Behind a
    // block the pilot and the bits are kept as raw signal, and the pause in front stays the pause.
    let [h, d] = code_pair(b"again     ", 20, 9);
    let pilot = Block::new(Body::PureTone { pulse_len: 2168, count: 1200 });
    let merged = Block::new(Body::PulseSeq { pulses: [1100, 2200, 1400, 1300].repeat(16) });
    let gap = Block::new(Body::Pause { pause: 500 });
    let lost = |got: &Decoded, at: Option<usize>| {
        got.findings
            .iter()
            .any(|f| matches!(*f, Finding::Lost { block, pulses: 1263.., what: Loss::Pilot } if block == at))
    };
    let silence = |got: &Decoded| got.findings.iter().any(|f| matches!(f, Finding::Collapsed { .. }));
    let got =
        decode(&of_blocks(&[h.clone(), pilot.clone(), merged.clone(), gap.clone(), d.clone()]).unwrap());
    assert_eq!(datas(&got.blocks), datas(&[h.clone(), d.clone()]));
    assert_eq!(got.blocks.len(), 3, "{:?}", got.findings);
    // The pilot's first half-wave rises out of the pause with no edge of its own, and is the pause's.
    assert!(matches!(got.blocks[0].body, Body::Standard { pause: 1000..=1001, .. }), "{:?}", got.blocks[0]);
    assert!(
        matches!(got.blocks[1].body, Body::Csw { pause: 499..=501, pulse_count: 1263.., .. }),
        "{:?}",
        got.blocks[1].body
    );
    assert!(got.findings.contains(&Finding::RawSignal { block: 1 }), "{:?}", got.findings);
    assert!(lost(&got, Some(1)), "{:?}", got.findings);
    assert!(!silence(&got), "{:?}", got.findings);
    // Before the first block they are left out with the lead-in.
    let got = decode(&of_blocks(&[pilot.clone(), merged, gap.clone(), h.clone(), d.clone()]).unwrap());
    assert_eq!(got.blocks, [h.clone(), d.clone()], "{:?}", got.findings);
    assert!(lost(&got, None), "{:?}", got.findings);
    // A pilot fragment that a gap ends, with the block saved again behind it, loses nothing.
    let got = decode(&of_blocks(&[pilot.clone(), gap.clone(), h.clone(), d.clone()]).unwrap());
    assert_eq!(datas(&got.blocks), datas(&[h.clone(), d.clone()]));
    assert!(!got.findings.iter().any(|f| matches!(f, Finding::Lost { .. })), "{:?}", got.findings);
    // A pilot with nothing behind it plays as the pause that holds it.
    let got = decode(&of_blocks(&[h.clone(), pilot, gap, d.clone()]).unwrap());
    assert_eq!(got.blocks.len(), 2, "{:?}", got.findings);
    let pilot_in_pause = |f: &Finding| matches!(f, Finding::Collapsed { block: 0, pilot: true, .. });
    assert!(got.findings.iter().any(pilot_in_pause), "{:?}", got.findings);
    assert!(!got.findings.iter().any(|f| matches!(f, Finding::Lost { .. })), "{:?}", got.findings);
}

#[test]
fn the_bits_of_a_block_that_did_not_read_are_kept_as_raw_signal_with_or_without_its_front() {
    // A headerless block of 800 bytes, some 4.7 s, cut at byte 100 by a hole, two 1 bits and the
    // half-wave behind them run into one pulse, more than any pair with a lost lobe lasts: the ROM
    // stops there, and the block behind is its rest, raw signal said to be bits of a block that did not read.
    let body: Vec<u8> = (0..800usize).map(|i| (i as u8).wrapping_mul(37).wrapping_add(9)).collect();
    let data = with_checksum(0xFF, &body);
    let one_one =
        |lens: &[u64], from: usize| (from..).step_by(2).find(|&i| lens[i..i + 4] == [1710; 4]).unwrap();
    let raw = |got: &Decoded, k: usize| matches!(got.blocks.get(k).map(|b| &b.body), Some(Body::Csw { .. }));
    let silence = |got: &Decoded| {
        got.findings.iter().any(|f| {
            matches!(f, Finding::Collapsed { .. } | Finding::Lost { what: Loss::Rest | Loss::Pilot, .. })
        })
    };

    let mut lens = lengths(&of_blocks(&[standard(1000, data.clone())]).unwrap());
    let at = one_one(&lens, sync_of(&lens, 0) + 2 + 2 * 8 * 100);
    let merged = lens[at..at + 5].iter().sum();
    lens.splice(at..at + 5, [merged]);
    let got = decode(&pulses(&lens));
    assert_eq!(datas(&got.blocks)[0][..100], data[..100], "{:?}", got.findings);
    assert!(raw(&got, 1), "{:?}", got.findings);
    let pulses_behind = lens.len() - at - 2;
    assert!(
        got.findings.iter().any(|f| matches!(
            *f,
            Finding::Lost { block: Some(1), pulses, what: Loss::Bits { rest: true } } if pulses + 64 >= pulses_behind
        )),
        "{:?}",
        got.findings
    );
    assert!(!silence(&got), "{:?}", got.findings);

    // And a block whose pilot, sync and first bytes are gone, its 700 bytes of bits alone behind a block
    // read whole and its pause: raw signal as well, and the pause in front stays the pause.
    let [header, whole] = code_pair(b"in front  ", 20, 9);
    let mut lens = lengths(&of_blocks(&[header.clone(), whole.clone()]).unwrap());
    let other = lengths(&of_blocks(&[standard(1000, with_checksum(0xFF, &body[..700]))]).unwrap());
    lens.extend(&other[sync_of(&other, 0) + 2 + 2 * 8 * 4..]);
    let got = decode(&pulses(&lens));
    assert_eq!(got.blocks[..2], [header, whole], "{:?}", got.findings);
    assert!(raw(&got, 2), "{:?}", got.findings);
    assert!(
        got.findings
            .iter()
            .any(|f| matches!(f, Finding::Lost { block: Some(2), what: Loss::Bits { rest: false }, .. })),
        "{:?}",
        got.findings
    );
    assert!(!silence(&got), "{:?}", got.findings);
}

#[test]
fn a_segment_between_blocks_with_no_blocks_shape_is_part_of_the_pause() {
    let junk = [300u16, 5000, 777, 12000, 50];
    let [h, d] = code_pair(b"between   ", 20, 9);
    let mut blocks = vec![h, Block::new(Body::PulseSeq { pulses: junk.to_vec() }), d];
    let got = decode(&of_blocks(&blocks).unwrap());
    // The header's second and the junk's 18,127 T (5 ms).
    if let Body::Standard { pause, .. } = &mut blocks[0].body {
        *pause += 5;
    }
    blocks.remove(1);
    assert_eq!(got.blocks, blocks);
    assert!(
        matches!(got.findings[..], [Finding::Collapsed { block: 0, pulses: 5.., pilot: false }]),
        "{:?}",
        got.findings
    );
}

#[test]
fn a_few_pulses_under_a_millisecond_alone_at_the_end_are_part_of_the_pause() {
    // Three half-waves of 566 T at the recording's end, behind a block with no pause: no block
    // and, under a millisecond, no pause either. With no signal beside them they are not kept as
    // signal but said, folded into the block's pause.
    let [h, d] = code_pair(b"at the end", 20, 9);
    let mut blocks = vec![h, d, Block::new(Body::PulseSeq { pulses: vec![566; 3] })];
    if let Body::Standard { pause, .. } = &mut blocks[1].body {
        *pause = 0;
    }
    let got = decode(&of_blocks(&blocks).unwrap());
    blocks.pop();
    assert_eq!(got.blocks, blocks, "{:?}", got.findings);
    assert_eq!(got.findings, [Finding::Collapsed { block: 1, pulses: 3, pilot: false }]);
}

#[test]
fn a_block_shaped_segment_between_blocks_is_kept_as_it_is() {
    // A turbo block the ROM cannot read: a tone with a payload.
    let turbo = Block::new(Body::Turbo {
        pilot: 1500,
        sync1: 400,
        sync2: 450,
        zero: 500,
        one: 1000,
        pilot_len: 600,
        used_bits: 8,
        pause: 1000,
        data: vec![0x5A, 0x00, 0xC3, 0xFF],
    });
    let [h, d] = code_pair(b"between   ", 20, 9);
    let got = decode(&of_blocks(&[h.clone(), turbo.clone(), d.clone()]).unwrap());
    assert_eq!(got.blocks.len(), 3, "{:?}", got.blocks);
    assert_eq!(got.blocks[0], h);
    assert_eq!(got.blocks[2], d);
    // Every pulse as it was, the first pilot pulse too, which the silence before it ends with the
    // signal's first edge: as many edges, so the blocks behind play on the tape's levels. Then
    // the pause; and the whole as long to a millisecond.
    let played = lengths(&of_blocks(&got.blocks[1..2]).unwrap());
    let want = lengths(&of_blocks(std::slice::from_ref(&turbo)).unwrap());
    let edges = want.len() - 1;
    assert_eq!(played[..edges], want[..edges]);
    assert_eq!(played.len(), want.len(), "{:?}", &played[edges..]);
    let (kept, was) = (block_duration(&got.blocks[1]), block_duration(&turbo));
    assert!(kept.abs_diff(was) <= 3500, "{kept} against {was}");
    assert_eq!(got.findings, vec![Finding::RawSignal { block: 1 }]);
}

/// A second of silence, 200 pilot half-waves, `tail`, and a second of silence.
fn tone_then(tail: &[u64]) -> Vec<Pulse> {
    let mut l = vec![3_500_000];
    l.extend([2168; 200]);
    l.extend(tail);
    l.push(3_500_000);
    pulses(&l)
}

#[test]
fn a_burst_is_kept_only_block_shaped() {
    let n = |t: u64, n: usize| vec![t; n];
    let gap = |p: &[Pulse]| vec![Part::Gap(0..p.len())];
    let kept =
        |p: &[Pulse]| vec![Part::Gap(0..1), Part::Signal(1..p.len() - 1), Part::Gap(p.len() - 1..p.len())];
    // A tone with nothing behind it is an orphan, which no loader loads.
    let p = tone_then(&[]);
    assert_eq!(sort(&p, 0, 0, |_| false), gap(&p));
    // With TONE_RUN faster pulses behind it, it has a payload; with one fewer, it has none.
    let p = tone_then(&n(1710, TONE_RUN));
    assert_eq!(sort(&p, 0, 0, |_| false), kept(&p));
    let p = tone_then(&n(1710, TONE_RUN - 1));
    assert_eq!(sort(&p, 0, 0, |_| false), gap(&p));
    // Behind a pair that ends the tone, pulses under nine tenths of it (1,951 T) are a payload, and
    // pulses over it a second tone.
    let p = tone_then(&[[1200, 1200].as_slice(), &n(1900, TONE_RUN)].concat());
    assert_eq!(sort(&p, 0, 0, |_| false), kept(&p));
    let p = tone_then(&[[1200, 1200].as_slice(), &n(2000, TONE_RUN)].concat());
    assert_eq!(sort(&p, 0, 0, |_| false), gap(&p));
    // A tone is within ±10%: the ROM's pilot does not run on into its 1 bits.
    let p = tone_then(&[n(1710, TONE_RUN), n(2168, TONE_RUN), n(855, TONE_RUN)].concat());
    assert_eq!(sort(&p, 0, 0, |_| false), kept(&p));
}

#[test]
fn quiet_pulses_and_long_ones_are_gaps_and_kept_pulses_are_signal() {
    let mut p = tone_then(&[1710; 2 * TONE_RUN]);
    // A quiet segment between the tone and its payload: neither side is block-shaped.
    for q in &mut p[195..201] {
        q.quiet = true;
    }
    assert_eq!(sort(&p, 0, 0, |_| false), vec![Part::Gap(0..p.len())]);
    // What the caller keeps, at the front or the end, is signal whatever it is.
    assert_eq!(sort(&p, 3, 0, |_| false), vec![Part::Signal(0..3), Part::Gap(3..p.len())]);
    let n = p.len();
    assert_eq!(sort(&p, 0, 5, |_| false), vec![Part::Gap(0..n - 5), Part::Signal(n - 5..n)]);
    assert_eq!(sort(&p, 3, n, |_| false), vec![Part::Signal(0..n)]);
    // Past 65,535 T a pulse is a gap even inside a burst.
    let p = pulses(&[[2168; 100].as_slice(), &[65536], &[2168; 100]].concat());
    assert_eq!(sort(&p, 0, 0, |_| false), vec![Part::Gap(0..p.len())]);
}

#[test]
fn a_click_in_the_data_loses_that_block_and_no_other() {
    let blocks = tape();
    let mut p = of_blocks(&blocks).unwrap();
    // Into the second block's data: past the first block, whose pause joins the next pilot's
    // first pulse, and the second's pilot and sync. The click is wider than a glitch, which
    // would fold into the half-wave before it.
    let at = of_blocks(&blocks[..1]).unwrap().len() - 1 + 3223 + 2 + 101;
    let cut = clicks(&p[at..at + 1], 1, 600.0, 3);
    p.splice(at..at + 1, cut);
    let got = decode(&p);
    let mut want = datas(&blocks);
    let read = datas(&got.blocks);
    assert!(!read.contains(&want[1]));
    want.remove(1);
    assert!(want.iter().all(|d| read.contains(d)));
    assert!(got
        .findings
        .iter()
        .any(|f| matches!(f, Finding::BadChecksum { .. } | Finding::RawSignal { .. })));
}

#[test]
fn a_bad_checksum_is_read_and_reported() {
    let mut data = with_checksum(0xFF, &[1, 2, 3]);
    *data.last_mut().unwrap() ^= 0x10;
    let blocks = vec![standard(1000, data)];
    let got = decode(&of_blocks(&blocks).unwrap());
    assert_eq!(got.blocks, blocks);
    assert_eq!(got.findings, vec![Finding::BadChecksum { block: 0 }]);
}

#[test]
fn the_block_after_a_header_has_the_headers_length() {
    // The header asks for 10 bytes and the block holds 30: the ROM reads ten, and the rest stays
    // raw signal.
    let [h, _] = code_pair(b"longer    ", 10, 3);
    let long = standard(1000, with_checksum(0xFF, &[0x5A; 28]));
    let got = decode(&of_blocks(&[h.clone(), long]).unwrap());
    assert_eq!(got.blocks[0], h);
    assert!(matches!(&got.blocks[1].body, Body::Standard { data, .. } if data.len() == 12));
    assert!(matches!(got.blocks[2].body, Body::Csw { .. }));

    // Behind the length, a recording's decay: two pulses that pair into a 1 bit, short of a byte.
    // They are the pause's, with the silence after them (its 1 ms opening and the rest).
    let [h, d] = code_pair(b"decay     ", 10, 3);
    let Body::Standard { data, .. } = &d.body else { unreachable!() };
    let tail = Block::new(Body::PulseSeq { pulses: vec![873, 2778] });
    let blocks = [h.clone(), standard(0, data.clone()), tail, Block::new(Body::Pause { pause: 1000 })];
    let got = decode(&of_blocks(&blocks).unwrap());
    assert_eq!(got.blocks, vec![h, standard(1001, data.clone())]);
    assert_eq!(got.findings, vec![Finding::Collapsed { block: 1, pulses: 4, pilot: false }]);

    // An overrun that ends in 1 bits right before the next block's pilot: their halves are as long
    // as the sync loop takes for pilot, and the pilot does not start among them.
    let [h, d] = code_pair(b"runs on   ", 10, 3);
    let Body::Standard { data, .. } = &d.body else { unreachable!() };
    let next = standard(1000, with_checksum(0xFF, &[1, 2, 3]));
    for tail in [vec![0x0F], vec![0x00, 0x3F], vec![0xFF]] {
        let long = standard(0, [data.clone(), tail.clone()].concat());
        let got = decode(&of_blocks(&[h.clone(), long, next.clone()]).unwrap());
        assert_eq!(got.blocks[1], standard(0, data.clone()), "{tail:x?}");
        assert_eq!(&got.blocks[3], &next, "{tail:x?}");
        assert!(matches!(got.blocks[2].body, Body::Csw { pause: 0, .. }), "{tail:x?}: {:?}", got.blocks[2]);
    }

    // Asked for 300 and holding 20: short.
    let [h, _] = code_pair(b"shorter   ", 300, 3);
    let short = standard(1000, with_checksum(0xFF, &[0xA5; 18]));
    let got = decode(&of_blocks(&[h.clone(), short.clone()]).unwrap());
    assert_eq!(got.blocks[1], short);
    assert_eq!(got.findings, vec![Finding::Short { block: 1, expected: 302, read: 20 }]);
    // So with no pause behind it: the next block's pilot, as long as the ROM's leader, ends it.
    let short = standard(0, with_checksum(0xFF, &[0xA5; 18]));
    let got = decode(&of_blocks(&[h, short.clone(), next.clone()]).unwrap());
    assert_eq!(got.blocks[1], short);
    assert_eq!(&got.blocks[2], &next);
}

#[test]
fn a_block_without_a_pause_ends_where_the_header_says() {
    let [h, d] = code_pair(b"no pause  ", 50, 5);
    let d0 = match &d.body {
        Body::Standard { data, .. } => standard(0, data.clone()),
        _ => unreachable!(),
    };
    let next = standard(1000, with_checksum(0xFF, &[7; 5]));
    let blocks = vec![h, d0, next];
    assert_eq!(decode(&of_blocks(&blocks).unwrap()).blocks, blocks);
}

#[test]
fn a_long_silence_is_a_pause_and_pause_blocks() {
    let blocks = vec![standard(1000, with_checksum(0xFF, &[1])), Block::new(Body::Pause { pause: 30000 })];
    let mut p = of_blocks(&blocks).unwrap();
    // One silence of 100 s after the block.
    let tail = p.pop().unwrap();
    let start = tail.start;
    p.push(Pulse { tstates: 100.0 * f64::from(TSTATES_PER_SEC) - 3500.0, start, quiet: false });
    let got = decode(&p);
    assert!(matches!(got.blocks[0].body, Body::Standard { pause: 65535, .. }));
    assert_eq!(got.blocks[1].body, Body::Pause { pause: 34465 });
}

#[test]
fn the_rom_windows_from_its_loops() {
    // The ROM's scheme is the saver's timings the core plays.
    assert_eq!(ROM.pilot, f64::from(RomTimings::PILOT));
    assert_eq!((ROM.sync1, ROM.sync2), (f64::from(RomTimings::SYNC1), f64::from(RomTimings::SYNC2)));
    assert_eq!((ROM.zero, ROM.one), (f64::from(RomTimings::ZERO), f64::from(RomTimings::ONE)));
    assert_eq!(ROM.speed(2168.0 * 1.1).0, 1.1);
    assert_eq!(ROM.asymmetric_halves(), 1282.5);
    assert_eq!(ROM.second_half_most, 2308.0);
    // Leader: 43 to 99 reads a pair.
    assert!(!ROM.leader_pair(895.0 + 59.0 * 42.0, false));
    assert!(ROM.leader_pair(895.0 + 59.0 * 42.0 + 1.0, false));
    assert!(ROM.leader_pair(6736.0, false) && !ROM.leader_pair(6737.0, false));
    assert!(
        ROM.leader_pair(3340.0, true) && !ROM.leader_pair(3339.0, true) && !ROM.leader_pair(6703.0, true)
    );
    // A standard pilot pair, and a one's pair which locks the leader too.
    assert!(ROM.leader_pair(2.0 * 2168.0, false) && ROM.leader_pair(2.0 * 1710.0, false));
    // The sync loop: more pilot from 11 reads to 54.
    assert!(!ROM.pilot_pulse(1048.0) && ROM.pilot_pulse(1049.0) && ROM.pilot_pulse(2168.0));
    assert_eq!(ROM.pilot_pulse_most(), 3644.0);
    // Bits: the threshold inside every position's band, the end by position.
    assert!((2481.0..=2540.0).contains(&ONE_ABOVE));
    const { assert!(2.0 * 855.0 < ONE_ABOVE && 2.0 * 1710.0 > ONE_ABOVE) };
    assert_eq!(ROM.bit_timeout(0), 5561.0);
    assert_eq!(ROM.bit_timeout(1), 5549.0);
    assert_eq!(ROM.bit_timeout(8), 5550.0);
    assert_eq!(ROM.bit_timeout(16), 5546.0);
    assert_eq!(ROM.bit_timeout(17), 5549.0);
}

#[test]
fn another_rows_loops_count_in_its_own_read_period_and_other_work() {
    // The ROM's loops with a sampling loop one T-state shorter: every window moves by a T-state
    // a read, the counters and the other work unchanged.
    let fast = Scheme { read: 58.0, ..ROM };
    assert_eq!(fast.pilot_pulse_most(), 458.0 + 58.0 * 54.0);
    assert!(fast.pilot_pulse(458.0 + 58.0 * 10.0 + 1.0) && !fast.pilot_pulse(458.0 + 58.0 * 10.0));
    assert!(
        fast.leader_pair(895.0 + 58.0 * 99.0, false) && !fast.leader_pair(895.0 + 58.0 * 99.0 + 1.0, false)
    );
    assert!(fast.leader_pair(861.0 + 58.0 * 43.0, true) && !fast.leader_pair(861.0 + 58.0 * 42.0, true));
    assert_eq!(fast.bit_timeout(1), 888.0 + 58.0 * 79.0);
    // Other work and counters of its own.
    let own = Scheme { leader_c: 700.0, sync_c: 400.0, sync_timeout_reads: 50.0, ..fast };
    assert!(own.leader_pair(700.0 + 58.0 * 43.0, false) && !own.leader_pair(700.0 + 58.0 * 42.0, false));
    assert_eq!(own.pilot_pulse_most(), 400.0 + 58.0 * 50.0);
    assert!(own.pilot_pulse(400.0 + 58.0 * 50.0) && !own.pilot_pulse(400.0 + 58.0 * 50.0 + 1.0));
    // A bit loop that reads nine pairs a byte: to its counter the ninth pair is inside the byte
    // and the tenth is a byte's first.
    let nine = Scheme { pairs_per_byte: 9, ..ROM };
    assert_eq!(nine.bit_timeout(0), ROM.bit_timeout(0));
    assert_eq!(nine.bit_timeout(8), ROM.bit_timeout(1));
    assert_eq!(nine.bit_timeout(9), ROM.bit_timeout(8));
    assert_eq!(nine.bit_timeout(18), ROM.bit_timeout(16));
}

/// A pilot of `n` pairs at 2,168 T, then sync and one byte with its checksum.
fn pilot_then_byte(pairs: usize, sync1: u64, sync2: u64) -> Vec<Pulse> {
    let mut l = vec![2168u64; 2 * pairs];
    l.extend([sync1, sync2]);
    for byte in [0xFFu8, 0xFF] {
        for bit in (0..8).rev() {
            let t = if byte >> bit & 1 == 1 { 1710 } else { 855 };
            l.extend([t, t]);
        }
    }
    l.push(1_000_000);
    pulses(&l)
}

#[test]
fn the_leader_needs_its_pairs_and_the_sync_its_window() {
    let read = |p: &[Pulse]| datas(&decode(p).blocks) == [vec![0xFF, 0xFF]];
    // One pair unchecked, 256 checked.
    assert!(read(&pilot_then_byte(257, 667, 735)));
    assert!(!read(&pilot_then_byte(256, 667, 735)));
    // Straight out of the leader the first sync pulse may be 1,054 T, after more pilot 1,048 T.
    // A longer one is more pilot to the ROM, which then takes the second for the first; the
    // pair still reads by its sum, unless it lies past the window, as at the saver's own split.
    assert!(read(&pilot_then_byte(257, 1054, 735)));
    assert!(read(&pilot_then_byte(400, 1048, 735)));
    assert!(read(&pilot_then_byte(400, 1049, 735)));
    assert!(!read(&pilot_then_byte(400, 1049, 1156)));
    // The second only has to come before the counter runs out: 3,573 T behind a one-read sync,
    // 3,042 T behind a ten-read one.
    assert!(read(&pilot_then_byte(400, 400, 3573)));
    assert!(!read(&pilot_then_byte(400, 400, 3574)));
    assert!(read(&pilot_then_byte(400, 1048, 3042)));
    assert!(!read(&pilot_then_byte(400, 1048, 3043)));
}

#[test]
fn a_set_cancel_flag_stops_the_decode() {
    let p = of_blocks(&tape()).unwrap();
    let got = decode_pulses(&p, TSTATES_PER_SEC, &mut |_| {}, &AtomicBool::new(true));
    assert_eq!(got, Err(DecodeError::Cancelled));
}

/// A cancel set while the edges of a long recording are being found ends the decode then: the
/// samples stop, so no pass over them runs to the end. With the flag set from the start, ten
/// minutes of tone come back cancelled at once, where reading them takes seconds.
#[test]
fn a_set_cancel_flag_stops_the_edge_detector() {
    use tapeti_core::audio::encode_wav;
    let rate = 11025;
    let tone: Vec<f32> = (0..rate * 600).map(|i| if i / 7 % 2 == 0 { 0.5 } else { -0.5 }).collect();
    let wav = encode_wav(&tone, rate as u32, 8);
    let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("none".into()) };
    let started = std::time::Instant::now();
    let got = decode_file(
        "t.wav",
        &wav,
        Channels::Only(Channel::Mix),
        Loaders::Recognised,
        Filter::None,
        None,
        &no_zlib,
        &mut |_| {},
        &AtomicBool::new(true),
    );
    assert_eq!(got, Err(DecodeError::Cancelled));
    assert!(started.elapsed().as_millis() < 500, "took {:?}", started.elapsed());
}

#[test]
fn progress_comes_after_every_block_and_at_the_end() {
    let p = of_blocks(&tape()).unwrap();
    let mut seen = Vec::new();
    decode_pulses(&p, TSTATES_PER_SEC, &mut |g| seen.push((g.blocks, g.done)), &AtomicBool::new(false))
        .unwrap();
    let blocks: Vec<usize> = seen.iter().map(|s| s.0).collect();
    assert_eq!(blocks, [1, 2, 3, 4, 5, 6, 6]);
    assert!(seen.windows(2).all(|w| w[0].1 <= w[1].1), "{seen:?}");
    assert_eq!(seen.last().unwrap().1, 1.0);
}

/// Sampled audio reports how far the edge detector has come before any block is read, and a
/// stereo recording read for the best channel counts its three decodes as one, in the half of
/// the bar the signal as it is takes.
#[test]
fn progress_counts_the_edge_detector_and_every_channel() {
    use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
    let blocks = tape();
    let order = playback_order(&blocks, FlowOptions::default());
    let mono = render_tape(&blocks, RenderOptions { sample_rate: 44100, mic: true, amplitude: 0.5 }, &order);
    let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("none".into()) };
    let run = |wav: &[u8]| {
        let mut seen = Vec::new();
        let mut progress = |g: tapeti_decode::entry::Progress| seen.push((g.blocks, g.done));
        decode_file(
            "t.wav",
            wav,
            Channels::Best,
            Loaders::Recognised,
            Filter::None,
            None,
            &no_zlib,
            &mut progress,
            &AtomicBool::new(false),
        )
        .unwrap();
        seen
    };

    let seen = run(&encode_wav(&mono, 44100, 16));
    assert!(seen.windows(2).all(|w| w[0].1 <= w[1].1), "never goes back: {seen:?}");
    assert!(seen[0].0 == 0 && seen[0].1 > 0.0, "the edge detector reports first: {seen:?}");
    assert!(seen.last().is_some_and(|&(blocks, done)| blocks >= 6 && done == 1.0), "{seen:?}");

    let stereo: Vec<f32> = mono.iter().flat_map(|&x| [x, x]).collect();
    let mut wav = encode_wav(&stereo, 44100, 16);
    wav[22] = 2; // two channels: the same samples, read as pairs
    wav[28..32].copy_from_slice(&(44100u32 * 4).to_le_bytes());
    wav[32] = 4;
    let seen = run(&wav);
    assert!(seen.windows(2).all(|w| w[0].1 <= w[1].1 && w[0].0 <= w[1].0), "never goes back: {seen:?}");
    // The count is the most any decode has read so far, which a decode not kept can pass. The
    // signal as it is takes the first half, where a band-pass decode may follow.
    let third = seen.iter().position(|s| s.1 > 2.0 / 3.0 * 0.5).expect("the third decode reports");
    assert!(
        seen[third - 1].0 >= 6 && seen[third - 1].1 == 2.0 / 3.0 * 0.5,
        "each decode is a third of the first half: {seen:?}"
    );
    assert!(seen.last().is_some_and(|&(blocks, done)| blocks >= 6 && done == 1.0), "{seen:?}");
}

#[test]
fn a_wav_decodes_through_the_file_entry_point() {
    use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
    let blocks = tape();
    let order = playback_order(&blocks, FlowOptions::default());
    let samples =
        render_tape(&blocks, RenderOptions { sample_rate: 44100, mic: false, amplitude: 0.8 }, &order);
    let wav = encode_wav(&samples, 44100, 16);
    let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("none".into()) };
    let got = decode_file(
        "t.wav",
        &wav,
        Channels::Only(Channel::Mix),
        Loaders::Recognised,
        Filter::None,
        None,
        &no_zlib,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(got.rate_hz, 44100);
    assert_eq!(datas(&got.blocks), datas(&blocks));
}

/// Whether a pulse of the clean render is a data half-wave: the bits are the only pulses of
/// 855 or 1,710 T.
fn is_data(t: f64) -> bool {
    t == 855.0 || t == 1710.0
}

/// `pulses` with a burst of `burst` (T-states) put into every `every`-th transition between two
/// data half-waves, taken from the halves either side so that every pair keeps its length; and
/// how many went in.
fn glitched(pulses: &[Pulse], every: usize, burst: &[f64]) -> (Vec<Pulse>, usize) {
    let half = burst.len() / 2;
    let (before, after): (f64, f64) = (burst[..half].iter().sum(), burst[half..].iter().sum());
    let mut lengths: Vec<u64> = Vec::new();
    let (mut seen, mut put) = (0, 0);
    let mut carry = 0.0;
    for w in pulses.windows(2) {
        let (x, y) = (w[0].tstates, w[1].tstates);
        let mut x = x - carry;
        carry = 0.0;
        if is_data(w[0].tstates) && is_data(y) {
            seen += 1;
            if seen % every == 0 {
                x -= before;
                lengths.push(x as u64);
                lengths.extend(burst.iter().map(|&t| t as u64));
                carry = after;
                put += 1;
                continue;
            }
        }
        lengths.push(x as u64);
    }
    lengths.push((pulses[pulses.len() - 1].tstates - carry) as u64);
    (common::pulses(&lengths), put)
}

#[test]
fn glitches_inside_the_bits_fold_into_the_half_before_them() {
    // The shapes of a one-bit recording's chatter at 79 T a sample: one and one, one and two,
    // two and one, one and four, three and three; all under the bound.
    let blocks = tape();
    let clean = of_blocks(&blocks).unwrap();
    for (k, burst) in
        [[79.0, 79.0], [79.0, 158.0], [158.0, 79.0], [79.0, 316.0], [237.0, 237.0]].iter().enumerate()
    {
        let (p, put) = glitched(&clean, 7 + k, burst);
        assert!(put > 100, "{put} glitches");
        let got = decode(&p);
        assert_eq!(same_tape(&got.blocks, &blocks, 1.0..=1.0), Ok(()), "{burst:?}: {:?}", got.findings);
    }
    // In every transition, back to back: each fold leaves the next glitch behind a half-wave.
    let (p, _) = glitched(&clean, 1, &[79.0, 79.0]);
    assert_eq!(same_tape(&decode(&p).blocks, &blocks, 1.0..=1.0), Ok(()));
}

#[test]
fn two_pulses_past_the_bound_are_data() {
    // Four and four samples, 632 T: not a glitch, read as the pulses say, which breaks the block.
    let blocks = tape();
    let (p, _) = glitched(&of_blocks(&blocks).unwrap(), 50, &[316.0, 316.0]);
    let got = decode(&p);
    assert!(!datas(&got.blocks).contains(&datas(&blocks)[0]));
}

#[test]
fn a_burst_of_bounces_folds_whole_while_it_stays_under_the_bound() {
    // Two pairs in one transition, 154 77 77 77 T: pair by pair, the pulse behind the first is
    // the second's, no half-wave, and the burst would read as a bit of its own.
    let blocks = tape();
    let clean = of_blocks(&blocks).unwrap();
    let (p, _) = glitched(&clean, 9, &[154.0, 77.0, 77.0, 77.0]);
    assert_eq!(same_tape(&decode(&p).blocks, &blocks, 1.0..=1.0), Ok(()));
    // Three, two, two and one samples: 632 T, past the bound, and read as the pulses say.
    let (p, _) = glitched(&clean, 50, &[237.0, 158.0, 158.0, 79.0]);
    assert!(!datas(&decode(&p).blocks).contains(&datas(&blocks)[0]));
}

#[test]
fn the_bound_lies_under_a_zero_pair_at_the_fastest_speed_the_rom_loads() {
    // Behind a half, the two genuine halves after it last a 0 bit's pair at least; at the
    // fastest speed the ROM loads, 0.831 of the saver's timing, that is 1,421 T.
    const { assert!(GLITCH_MOST < 2.0 * 855.0 * 0.831) };
    let blocks = tape();
    let (p, _) = glitched(&of_blocks(&blocks).unwrap(), 7, &[158.0, 158.0]);
    assert_eq!(same_tape(&decode(&speed(&p, 0.831)).blocks, &blocks, 0.831..=0.831), Ok(()));
}

#[test]
fn a_tape_off_speed_is_read_at_the_speed_its_leader_measures() {
    // From 1.48 slow a 0 bit's pair passes the ROM's threshold, and nearer 1.4 a little jitter or
    // wow takes it there; read at the leader's speed, the threshold moves with the tape. Past 1.55
    // the leader's own window, which measures the speed, does not take the pilot.
    let blocks = tape();
    let clean = of_blocks(&blocks).unwrap();
    for factor in [1.48, 1.5, 1.53] {
        let got = decode(&speed(&clean, factor));
        assert_eq!(same_tape(&got.blocks, &blocks, factor..=factor), Ok(()), "speed {factor}");
    }
    let got = decode(&jitter(&speed(&clean, 1.4), 150.0, 3));
    assert_eq!(same_tape(&got.blocks, &blocks, 1.4..=1.4), Ok(()));
    let got = decode(&wobble(&speed(&clean, 1.3), 0.14, 300_000.0));
    assert_eq!(same_tape(&got.blocks, &blocks, 1.3 * 0.86..=1.3 * 1.14), Ok(()));
    assert!(datas(&decode(&speed(&clean, 1.56)).blocks).is_empty());
}

#[test]
fn a_stray_zero_behind_a_header_is_left_out() {
    // A copier saved the header with its checksum, and the saver added its own: a 0x00.
    let [header, data] = code_pair(b"copied    ", 50, 9);
    let Body::Standard { data: h, .. } = &header.body else { unreachable!() };
    let mut copied = h.clone();
    copied.push(0x00);
    let tape = vec![standard(1000, copied), data.clone()];
    let got = decode(&of_blocks(&tape).unwrap());
    assert_eq!(got.blocks, vec![header.clone(), data.clone()]);
    assert_eq!(got.findings, vec![Finding::StrayZero { block: 0 }]);
    // Its last bit is the block's, run into the saver's closing half-wave, as a block's last 0
    // can be (`a_last_0_run_into_the_savers_closing_half_is_read_from_its_first_half`).
    let mut lens = lengths(&of_blocks(&tape).unwrap());
    let level = lens.iter().position(|&t| t == 3500).unwrap();
    lens[level - 1] += 945;
    let got = decode(&pulses(&lens));
    assert_eq!(datas(&got.blocks), datas(&[header.clone(), data.clone()]));
    assert_eq!(got.findings, vec![Finding::StrayZero { block: 0 }]);

    // Saved with no pause behind it, the next block's pilot straight after the stray zero.
    let mut no_pause = tape.clone();
    if let Body::Standard { pause, .. } = &mut no_pause[0].body {
        *pause = 0;
    }
    let got = decode(&of_blocks(&no_pause).unwrap());
    assert_eq!(datas(&got.blocks), datas(&[header.clone(), data.clone()]));
    assert_eq!(got.findings, vec![Finding::StrayZero { block: 0 }]);

    // Only behind a header whose checksum holds; anything else stays the block's.
    let mut broken = h.clone();
    broken[5] ^= 1;
    for kept in [[broken, vec![0x00]].concat(), [with_checksum(0xFF, &[0x00; 17]), vec![0x00]].concat()] {
        let got = decode(&of_blocks(&[standard(1000, kept.clone())]).unwrap());
        assert_eq!(datas(&got.blocks), vec![kept.clone()], "{kept:?}");
        assert!(!got.findings.contains(&Finding::StrayZero { block: 0 }));
    }
    // And only a single 0x00: behind a header the ROM stops at its 19 bytes, and what follows
    // them in the same block is raw signal.
    for (tail, stray) in [(vec![0x01], false), (vec![0x00, 0x00], true)] {
        let got = decode(&of_blocks(&[standard(1000, [h.clone(), tail.clone()].concat())]).unwrap());
        assert_eq!(datas(&got.blocks), vec![h.clone()], "{tail:?}");
        assert!(got.findings.contains(&Finding::RawSignal { block: 1 }), "{tail:?}: {:?}", got.findings);
        assert_eq!(got.findings.contains(&Finding::StrayZero { block: 0 }), stray, "{tail:?}");
    }
}

#[test]
fn a_worn_tape_reads_no_merged_sync_where_there_is_none() {
    let blocks = tape();
    let clean = of_blocks(&blocks).unwrap();
    for (p, played) in [
        (speed(&clean, 0.85), 0.85..=0.85),
        (speed(&clean, 1.3), 1.3..=1.3),
        (wobble(&clean, 0.12, 700_000.0), 0.88..=1.12),
        (jitter(&clean, 190.0, 7), 1.0..=1.0),
        (jitter(&speed(&clean, 1.4), 150.0, 3), 1.4..=1.4),
    ] {
        let got = decode(&p);
        assert_eq!(same_tape(&got.blocks, &blocks, played), Ok(()));
        assert!(!got.findings.iter().any(|f| matches!(f, Finding::MergedSync { .. })), "{:?}", got.findings);
    }
}

#[test]
fn a_recording_that_moves_one_kind_of_edge_still_reads() {
    // Every edge of one kind 500 T late: each pulse alternately longer and shorter by as much.
    // Pairs keep their sums; the sync pair's first pulse alone would pass the ROM's window.
    let blocks = tape();
    let clean = of_blocks(&blocks).unwrap();
    for d in [-500.0, 300.0, 500.0] {
        let lengths: Vec<u64> = clean
            .iter()
            .enumerate()
            .map(|(i, p)| (p.tstates + if i % 2 == 0 { d } else { -d }).round() as u64)
            .collect();
        let got = decode(&pulses(&lengths));
        assert_eq!(same_tape(&got.blocks, &blocks, 1.0..=1.0), Ok(()), "skew {d}: {:?}", got.findings);
    }
}

#[test]
fn a_header_behind_a_header_is_read_whole() {
    // The ROM asks for a header by its flag: loading the data a header declared, it fails at
    // the next header's first byte and reads none of it. So a header behind a header is not cut
    // to the length the first declared.
    let [h, d] = code_pair(b"twice     ", 10, 3);
    for blocks in [vec![h.clone(), h.clone()], vec![h.clone(), h.clone(), h.clone(), d.clone()]] {
        let got = decode(&of_blocks(&blocks).unwrap());
        assert_eq!(got.blocks, blocks);
        assert!(got.findings.is_empty(), "{:?}", got.findings);
    }
}

#[test]
fn a_block_whose_flag_reads_zero_is_a_header_only_where_its_19_bytes_prove_one() {
    // A data block whose first byte is 0x00 runs past 19 bytes; so does one whose 19 are a flag
    // and 18 copies of one value, which fold clean whatever they hold. Nineteen zeros declare no
    // length either, so the block behind them is read to its own end.
    let long = standard(1000, with_checksum(0x00, &(0..40).collect::<Vec<u8>>()));
    let zeros = standard(1000, vec![0x00; 19]);
    let behind = standard(1000, with_checksum(0xFF, &[0x55; 30]));
    for blocks in [vec![long], vec![zeros, behind]] {
        assert_eq!(decode(&of_blocks(&blocks).unwrap()).blocks, blocks);
    }
}

/// The pulses of `blocks` with the last half-wave of block `n`'s data run into what follows it,
/// `join` pulses in all: the edge that closes it is missing, as on a recording whose last
/// half-wave settles into silence, or a player's pause level that never crosses zero.
fn without_the_final_edge(blocks: &[Block], n: usize, join: usize) -> Vec<Pulse> {
    let mut p = of_blocks(blocks).unwrap();
    let levels: Vec<usize> = (0..p.len()).filter(|&i| p[i].tstates == 3500.0).collect();
    let last = levels[n] - 1;
    let joined: f64 = p[last..last + join].iter().map(|q| q.tstates).sum();
    p[last].tstates = joined;
    p.drain(last + 1..last + join);
    p
}

#[test]
fn the_last_bit_of_a_block_of_known_length_is_read_from_its_first_half_when_the_second_proves_nothing() {
    // Data blocks whose last bit is a 0 and a 1, each with its last half-wave run into the
    // silence behind it: the header says where the block ends, and the half before decides the
    // bit. Without that the pair times out and the block is a byte short.
    let mut last_bits = Vec::new();
    for len in [10, 11] {
        let [h, d] = code_pair(b"settles   ", len, 3);
        let Body::Standard { data, .. } = &d.body else { unreachable!() };
        let blocks = [h, d.clone()];
        let got = decode(&without_the_final_edge(&blocks, 1, 3));
        assert_eq!(datas(&got.blocks), datas(&blocks), "last bit {}", data[data.len() - 1] & 1);
        assert!(got.findings.is_empty(), "{:?}", got.findings);
        last_bits.push(data[data.len() - 1] & 1);
    }
    assert_eq!(last_bits, [0, 1]);
}

#[test]
fn a_last_0_run_into_the_savers_closing_half_is_read_from_its_first_half() {
    // The ROM's saver closes a block with a half-wave of 945 T behind its last bit's. Where that
    // lobe fades into the silence, the edge between it and the bit's second half goes, and a
    // last 0 pairs to 855 + 1,800 T, which the ROM reads as a 1. A last 1 so run on pairs to
    // 1,710 + 2,655 T, whose second half proves nothing already.
    let mut last_bits = Vec::new();
    for len in [10, 11] {
        let [h, d] = code_pair(b"closing   ", len, 3);
        let Body::Standard { data, .. } = &d.body else { unreachable!() };
        let blocks = [h, d.clone()];
        let mut lens = lengths(&of_blocks(&blocks).unwrap());
        let level = lens.iter().rposition(|&t| t == 3500).unwrap();
        lens[level - 1] += 945;
        let got = decode(&pulses(&lens));
        assert_eq!(datas(&got.blocks), datas(&blocks), "last bit {}", data[data.len() - 1] & 1);
        last_bits.push(data[data.len() - 1] & 1);
    }
    assert_eq!(last_bits, [0, 1]);
}

#[test]
fn a_one_ms_pause_level_standing_in_a_headers_last_half_is_not_paired() {
    // A header with a 1 ms pause, its last half-wave and the pause's level one pulse: as a
    // second half that pulse would make the bit a 1. The pilot behind it is not the header's.
    let mut last_bits = Vec::new();
    for name in [b"one ms    ", b"one ms 3  "] {
        let [h, d] = code_pair(name, 10, 3);
        let Body::Standard { data, .. } = &h.body else { unreachable!() };
        let h1 = standard(1, data.clone());
        let blocks = [h1, d];
        let got = decode(&without_the_final_edge(&blocks, 0, 2));
        assert_eq!(datas(&got.blocks), datas(&blocks), "last bit {}", data[18] & 1);
        last_bits.push(data[18] & 1);
    }
    assert_eq!(last_bits, [1, 0]);
}

#[test]
fn a_last_half_wave_run_into_the_gap_is_read_from_its_first_half() {
    // A block with no header in front, its last half-wave run into the silence behind it, or into
    // a 1 ms pause level that never crossed zero with the next pilot behind it: the second half
    // is no data, and the first tells the bit, a 0 or a 1.
    let mut bad = with_checksum(0xFF, &[1, 2, 3, 4, 5]);
    bad[3] ^= 0x10;
    for last in [0xB6, 0xB7] {
        let mut data = bad.clone();
        *data.last_mut().unwrap() = last;
        let silence = [standard(1000, data.clone())];
        let got = decode(&without_the_final_edge(&silence, 0, 3));
        assert_eq!(datas(&got.blocks), datas(&silence), "into silence, last byte {last:02x}");
        assert!(
            !got.findings.iter().any(|f| matches!(f, Finding::PartialFinalByte { .. })),
            "{:?}",
            got.findings
        );
        let pilot = [standard(1, data.clone()), standard(1000, with_checksum(0xFF, &[9; 20]))];
        let got = decode(&without_the_final_edge(&pilot, 0, 2));
        assert_eq!(datas(&got.blocks), datas(&pilot), "into a pause level, last byte {last:02x}");
    }
}

#[test]
fn bits_past_the_last_whole_byte_are_none_of_a_block_whose_saver_ends_it_in_a_checksum() {
    // A dropout five bits into a damaged block's last byte, with the tape going on behind it:
    // the block is its whole bytes, and the five are not kept as a byte of it.
    let mut bad = with_checksum(0xFF, &[1, 2, 3, 4, 5]);
    bad[3] ^= 0x10;
    let mut p = of_blocks(&[standard(1000, bad.clone())]).unwrap();
    let level = p.iter().position(|q| q.tstates == 3500.0).unwrap();
    p[level - 6].tstates = 6000.0;
    let got = decode(&p);
    assert_eq!(datas(&got.blocks)[0], bad[..bad.len() - 1]);
    assert!(
        !got.findings.iter().any(|f| matches!(f, Finding::PartialFinalByte { .. })),
        "{:?}",
        got.findings
    );

    // Behind a block whose checksum holds, bits past it are the boundary, and go.
    let good = with_checksum(0xFF, &[1, 2, 3, 4, 5]);
    let mut p = of_blocks(&[standard(1000, good.clone())]).unwrap();
    let level = p.iter().position(|q| q.tstates == 3500.0).unwrap();
    for _ in 0..2 {
        p.insert(level, Pulse { tstates: 855.0, ..p[level] });
    }
    let got = decode(&p);
    assert_eq!(datas(&got.blocks), vec![good]);
    assert!(
        !got.findings.iter().any(|f| matches!(f, Finding::PartialFinalByte { .. })),
        "{:?}",
        got.findings
    );
}

#[test]
fn a_pilot_one_pulse_into_a_byte_ends_the_block_in_front() {
    // A block with no pause, and a pulse left between it and the next block's pilot, as a
    // pause level cut in two leaves: read on, that pulse and the pilot behind it would make one
    // more byte of 1 bits.
    let a = standard(0, with_checksum(0xFF, &[1, 2, 3]));
    let b = standard(1000, with_checksum(0xFF, &[4, 5, 6]));
    let at = of_blocks(std::slice::from_ref(&a)).unwrap().len();
    let mut p = of_blocks(&[a.clone(), b.clone()]).unwrap();
    assert!(pilot_run_at(&p, at, 2168.0, &ROM), "the next pilot starts at {at}");
    p.insert(at, Pulse { tstates: 1300.0, ..p[at] });
    let got = decode(&p);
    assert_eq!(datas(&got.blocks), datas(&[a, b]), "{:?}", got.findings);
}

/// The pulse index of the first sync pulse of block `k`: behind the `k`th pilot.
fn sync_of(lens: &[u64], k: usize) -> usize {
    (1..lens.len()).filter(|&i| lens[i] == 667 && lens[i - 1] == 2168).nth(k).unwrap()
}

#[test]
fn a_block_behind_a_pilot_shorter_than_the_roms_stands_on_its_own_proof() {
    // A recording that starts 40 pulses before a header's sync, and a 25 ms dropout 40 pulses
    // before the data block's: the ROM, which needs 256 pairs, loads neither. The header proves
    // itself in every field and the data block answers it, so both are read.
    let [header, data] = code_pair(b"cut       ", 100, 3);
    let lens = lengths(&of_blocks(&[header.clone(), data.clone()]).unwrap());
    let (first, second) = (sync_of(&lens, 0), sync_of(&lens, 1));
    let mut cut = lens[first - 40..].to_vec();
    cut[second - first - 1] = 88_290;
    let got = decode(&pulses(&cut));
    assert_eq!(datas(&got.blocks), datas(&[header, data.clone()]), "{:?}", got.findings);
    for block in [0, 1] {
        assert!(got.findings.contains(&Finding::ShortLeader { block, checksum: true }), "{:?}", got.findings);
    }
    // A block no header asks for proves no more than its checksum, which a misread can hold, and
    // behind so short a pilot it stays raw signal; behind 100 pairs, a game loader's leader, it stands
    // on it, unless its checksum fails. A header under 16 pairs of pilot is not read at all.
    let lens = lengths(&of_blocks(std::slice::from_ref(&data)).unwrap());
    let got = decode(&pulses(&lens[sync_of(&lens, 0) - 40..]));
    assert!(!got.blocks.iter().any(|b| matches!(b.body, Body::Standard { .. })), "{:?}", got.blocks);
    assert!(got.findings.contains(&Finding::RawSignal { block: 0 }), "{:?}", got.findings);
    let got = decode(&pulses(&lens[sync_of(&lens, 0) - 2 * LOADER_LEADER_PAIRS - 2..]));
    assert_eq!(datas(&got.blocks), datas(std::slice::from_ref(&data)), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::ShortLeader { block: 0, checksum: true }), "{:?}", got.findings);
    let mut bad = data.clone();
    if let Body::Standard { data, .. } = &mut bad.body {
        data[5] ^= 0x01;
    }
    let lens = lengths(&of_blocks(std::slice::from_ref(&bad)).unwrap());
    let got = decode(&pulses(&lens[sync_of(&lens, 0) - 2 * LOADER_LEADER_PAIRS - 2..]));
    assert!(!got.blocks.iter().any(|b| matches!(b.body, Body::Standard { .. })), "{:?}", got.blocks);
    let [header, data] = code_pair(b"cut       ", 100, 3);
    let lens = lengths(&of_blocks(&[header, data]).unwrap());
    let got = decode(&pulses(&lens[sync_of(&lens, 0) - 30..]));
    assert_eq!(got.blocks.iter().filter(|b| matches!(b.body, Body::Standard { .. })).count(), 1);
}

#[test]
fn a_header_behind_a_short_leader_is_proven_by_the_block_that_answers_it() {
    // A header whose name opens with the keyword CHR$, which the ROM prints as it prints any
    // other: it proves no header in every field, but the block of its length behind it does,
    // as a pair the ROM would load. 40 pulses of its pilot are left; the data block is whole.
    let [header, data] = code_pair(b"\xC2CHANGE   ", 100, 3);
    let lens = lengths(&of_blocks(&[header.clone(), data.clone()]).unwrap());
    let got = decode(&pulses(&lens[sync_of(&lens, 0) - 40..]));
    assert_eq!(datas(&got.blocks), datas(&[header.clone(), data]), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::ShortLeader { block: 0, checksum: true }), "{:?}", got.findings);
    // Behind it a block of another length, which answers it not: the header stays raw signal.
    let other = standard(2000, with_checksum(0xFF, &[7; 60]));
    let lens = lengths(&of_blocks(&[header, other.clone()]).unwrap());
    let got = decode(&pulses(&lens[sync_of(&lens, 0) - 40..]));
    assert_eq!(datas(&got.blocks), datas(&[other]), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::RawSignal { block: 0 }), "{:?}", got.findings);
}

#[test]
fn a_reading_out_of_step_is_not_cut_at_its_runs_of_1_bits() {
    // One half-wave more behind the sync, so each bit's second half pairs with the next bit's first:
    // the 0x55 bytes make pairs of 2,565 T, read as 1s, the 0x33 bytes' 1 bits are in step at
    // 3,420 T, and the runs of 0xFF bytes behind them have halves of 1,710 T.
    let mut bytes = Vec::new();
    for _ in 0..3 {
        bytes.extend([0x55; 39]);
        bytes.extend([0x33; 4]);
        bytes.extend([0xFF; 8]);
    }
    let data = with_checksum(0xFF, &bytes);
    let mut lens = lengths(&of_blocks(&[standard(1000, data.clone())]).unwrap());
    let at = sync_of(&lens, 0) + 2;
    lens.splice(at..at, [855]);
    let got = decode(&pulses(&lens));
    let read: Vec<usize> = got
        .blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::Standard { data, .. } => Some(data.len()),
            _ => None,
        })
        .collect();
    // The last half-wave, left over, reads one bit more from its first half alone, none of a
    // block whose saver ends it in a checksum.
    assert_eq!(read, [data.len()], "{:?}", got.findings);
    assert!(
        !got.findings.iter().any(|f| matches!(f, Finding::Asymmetric { bits, .. } if *bits > 8)),
        "{:?}",
        got.findings
    );
    assert!(got.findings.iter().any(|f| matches!(f, Finding::BadChecksum { .. })), "{:?}", got.findings);
}

#[test]
fn a_game_loader_with_a_shorter_leader_reads_its_rom_blocks() {
    // A copy of LD-BYTES with its wait cut and its leader count at 100 pairs: a block of its own
    // that sets the length, no pause, and the data block behind 202 pairs of the ROM's pilot,
    // flag 0xFF and a checksum. The ROM loads neither the way the game does; both are read.
    let stub = standard(0, with_checksum(0xFF, &[0x01, 0xDD, 0x21, 0xFF, 0xB3, 0x11, 0x2C, 0x01]));
    let body: Vec<u8> = (0..300u32).map(|i| (i * 37 + 5) as u8).collect();
    let level = Block::new(Body::Turbo {
        pilot: RomTimings::PILOT,
        sync1: RomTimings::SYNC1,
        sync2: RomTimings::SYNC2,
        zero: RomTimings::ZERO,
        one: RomTimings::ONE,
        pilot_len: 405,
        used_bits: 8,
        pause: 1000,
        data: with_checksum(0xFF, &body),
    });
    let got = decode(&of_blocks(&[stub.clone(), level]).unwrap());
    assert_eq!(datas(&got.blocks), vec![datas(&[stub])[0].clone(), with_checksum(0xFF, &body)]);
    assert_eq!(got.findings, vec![Finding::ShortLeader { block: 1, checksum: true }]);
}

#[test]
fn a_recording_that_starts_inside_a_block_leaves_its_rest_in_the_lead_in() {
    // Cut a byte, fifty or the whole block in: no pilot, no sync, no flag, nothing a Spectrum
    // loads, and nothing to say where a byte begins. The rest is left out with the lead-in, its
    // pulses counted, and the program behind it reads whole.
    let [_, cut] = code_pair(b"first     ", 300, 1);
    let next = code_pair(b"second    ", 100, 5);
    let lens = lengths(&of_blocks(&[cut, next[0].clone(), next[1].clone()]).unwrap());
    for (bytes_in, held) in [(1, 4818), (50, 4034), (301, 18)] {
        let got = decode(&pulses(&lens[sync_of(&lens, 0) + 2 + 16 * bytes_in..]));
        assert_eq!(datas(&got.blocks), datas(&next), "{bytes_in} bytes in");
        assert!(
            matches!(got.findings[..], [Finding::LeadIn { pulses, .. }] if pulses == held),
            "{bytes_in} bytes in: {:?}",
            got.findings
        );
    }
}

#[test]
fn a_recording_that_starts_at_a_sync_or_inside_a_byte_leaves_its_rest_in_the_lead_in() {
    // Cut at the data block's first sync pulse, its second, its flag, or five half-waves into a
    // byte: no leader for the ROM to lock on, and the program behind reads whole.
    let [_, cut] = code_pair(b"first     ", 300, 1);
    let next = code_pair(b"second    ", 100, 5);
    let lens = lengths(&of_blocks(&[cut, next[0].clone(), next[1].clone()]).unwrap());
    let s = sync_of(&lens, 0);
    for from in [s, s + 1, s + 2, s + 2 + 16 * 3 + 5] {
        let got = decode(&pulses(&lens[from..]));
        assert_eq!(datas(&got.blocks), datas(&next), "from pulse {from}");
        assert!(
            matches!(got.findings[..], [Finding::LeadIn { pulses: 1.., .. }]),
            "{from}: {:?}",
            got.findings
        );
    }
}

#[test]
fn a_recording_that_ends_inside_a_block_says_it_stops_short() {
    // Fifty bytes into the data block, at a byte's end or five bits into the next: the block is
    // its whole bytes, short of what its header asked, its checksum wrong; five bits behind them
    // are none of a block whose saver ends it in a checksum, and play as its pause.
    let [h, d] = code_pair(b"ends      ", 300, 1);
    let lens = lengths(&of_blocks(&[h.clone(), d]).unwrap());
    let s = sync_of(&lens, 1);
    for bits in [0, 5] {
        let mut cut = lens[..s + 2 + 16 * 50 + 2 * bits].to_vec();
        cut.push(3_500_000);
        let got = decode(&pulses(&cut));
        assert_eq!(datas(&got.blocks)[0], datas(std::slice::from_ref(&h))[0]);
        assert!(
            got.findings.contains(&Finding::Short { block: 1, expected: 302, read: 50 }),
            "{:?}",
            got.findings
        );
        assert!(got.findings.contains(&Finding::BadChecksum { block: 1 }), "{:?}", got.findings);
        assert!(
            !got.findings.iter().any(|f| matches!(f, Finding::PartialFinalByte { .. })),
            "{:?}",
            got.findings
        );
    }
}

#[test]
fn a_recording_no_block_reads_in_says_so_and_a_pilot_in_it_is_a_tape_that_did_not_read() {
    // Silence: no first block for a lead-in to lead into.
    let got = decode(&pulses(&[3_500_000]));
    assert_eq!(got.findings, [Finding::NoBlock { ms: 1000, pulses: 0, pilot: PilotHeard::None }]);
    assert!(!got.findings[0].is_problem());
    // Pulses that are no pilot and no block: said, no problem.
    let noise: Vec<u64> = (0..4000).map(|k| [300, 900, 5000, 1300][k % 4]).collect();
    let got = decode(&pulses(&noise));
    assert!(
        matches!(got.findings[..], [Finding::NoBlock { pulses: 4000, pilot: PilotHeard::None, .. }]),
        "{:?}",
        got.findings
    );
    assert!(!got.findings[0].is_problem());
    // A header's pilot with nothing a Spectrum reads behind it: a tape that did not read.
    let got = decode(&pulses(&[vec![2168; 8063], noise.clone()].concat()));
    assert!(got.blocks.is_empty());
    assert!(
        matches!(got.findings[..], [Finding::NoBlock { pulses: 12_063, pilot: PilotHeard::Whole, .. }]),
        "{:?}",
        got.findings
    );
    assert!(got.findings[0].is_problem());
    // The same pilot with a half split in two every `every` halves, as hiss splits one: the
    // leader loop starts again at each split and never holds 256 pairs. In runs of 30 pairs it
    // is the tape's pilot in pieces; in runs of 15, under a short leader's 16, it is not heard.
    let split = |every: usize| -> Vec<u64> {
        (0..8063).flat_map(|k| if k % every == every - 1 { vec![1084, 1084] } else { vec![2168] }).collect()
    };
    for (every, heard) in [(60, PilotHeard::Pieces), (30, PilotHeard::None)] {
        let got = decode(&pulses(&[split(every), noise.clone()].concat()));
        assert!(got.blocks.is_empty());
        assert!(
            matches!(got.findings[..], [Finding::NoBlock { pilot, .. }] if pilot == heard),
            "every {every}: {:?}",
            got.findings
        );
        assert_eq!(got.findings[0].is_problem(), heard == PilotHeard::Pieces);
    }
}

/// A CODE header whose checksum's lowest bit, the block's last bit, is `last`, and its pulses with
/// every edge of one kind `skew` T-states late, the last half-wave run into silence.
fn skewed_last_bit(last: u8, skew: i64) -> (Vec<u8>, Vec<Pulse>) {
    let mut fields = vec![3];
    fields.extend(b"skewed    ");
    fields.extend([100, 0, 0x00, 0x80, 0x00, 0x00]);
    let mut data = with_checksum(0x00, &fields);
    while data[18] & 1 != last {
        fields[16] += 1;
        data = with_checksum(0x00, &fields);
    }
    let lens = lengths(&of_blocks(&[standard(1000, data.clone())]).unwrap());
    let end = sync_of(&lens, 0) + 2 + 19 * 16;
    let mut skewed: Vec<u64> = lens[..end]
        .iter()
        .enumerate()
        .map(|(k, &t)| (t as i64 + if k % 2 == 0 { skew } else { -skew }) as u64)
        .collect();
    *skewed.last_mut().unwrap() += 3_500_000;
    (data, pulses(&skewed))
}

/// The bound of a last bit read from its first half alone: the half stands 427.5 T from the threshold
/// between a 0's and a 1's, and a skew between the two kinds of edge moves a lone half whole,
/// where a pair cancels it. Read right to 400 T either way, as far as a worn head skews one
/// kind of edge; past it a 0 reads as a 1 at 430 T and a 1 as a 0 at 500,
/// and the checksum, whose lowest bit it is, fails.
#[test]
fn a_last_bit_read_from_its_first_half_reads_right_to_a_skew_of_400_t() {
    let read = |last: u8, skew: i64| {
        let (data, p) = skewed_last_bit(last, skew);
        decode(&p).blocks.iter().any(|b| matches!(&b.body, Body::Standard { data: d, .. } if *d == data))
    };
    for last in [0, 1] {
        for skew in [-400, -200, 0, 200, 400] {
            assert!(read(last, skew), "last bit {last}, skew {skew}");
        }
    }
    assert!(!read(0, -430));
    assert!(!read(1, 500));
}

/// A CODE program, its pulse lengths, and where its data block's bits begin: the flag's first
/// half.
fn program_bits() -> ([Block; 2], Vec<u64>, usize) {
    let pair = code_pair(b"unlike    ", 64, 9);
    let lens = lengths(&of_blocks(&pair).unwrap());
    let at = sync_of(&lens, 1) + 2;
    (pair, lens, at)
}

/// The data block's bit `k`, from the flag's top bit.
fn bit_of(data: &Block, k: usize) -> bool {
    match &data.body {
        Body::Standard { data, .. } => data[k / 8] >> (7 - k % 8) & 1 == 1,
        _ => unreachable!(),
    }
}

/// `lens` with the lobe at pulse `i` lost: it and the half-wave either side run into one pulse.
fn without_lobe(lens: &[u64], i: usize) -> Vec<u64> {
    let mut lost = lens[..i - 1].to_vec();
    lost.push(lens[i - 1] + lens[i] + lens[i + 1]);
    lost.extend(&lens[i + 2..]);
    lost
}

#[test]
fn a_pair_that_holds_a_lost_lobe_is_read_as_its_two_bits() {
    // Each of the four lobes of two bits side by side lost in turn, for every two bits: the first lobe
    // runs into the bit in front and the last into the bit behind, the two inside stay in the pair. The
    // ROM's loop reads the pair as one bit, or runs out at four 1 halves, and loads nothing.
    let (pair, lens, at) = program_bits();
    let lost_lobe = |got: &Decoded| {
        got.findings.contains(&Finding::LostLobe { block: 1, checksum: true, disputed: false })
    };
    for two in [[false, false], [false, true], [true, false], [true, true]] {
        let k = (16..64 * 8).find(|&k| [bit_of(&pair[1], k), bit_of(&pair[1], k + 1)] == two).unwrap();
        for lobe in 0..4 {
            let got = decode(&pulses(&without_lobe(&lens, at + 2 * k + lobe)));
            assert_eq!(got.blocks, pair, "{two:?}, lobe {lobe}: {:?}", got.findings);
            assert!(lost_lobe(&got), "{two:?}, lobe {lobe}: {:?}", got.findings);
            assert!(
                !got.findings.iter().any(Finding::is_problem),
                "{two:?}, lobe {lobe}: {:?}",
                got.findings
            );
        }
    }
    // Two lobes lost in one block, a byte apart and far apart, each pair its two bits.
    for (first, second) in [(100, 117), (40, 400)] {
        let lost = without_lobe(&without_lobe(&lens, at + second), at + first);
        let got = decode(&pulses(&lost));
        assert_eq!(got.blocks, pair, "{first}, {second}: {:?}", got.findings);
        assert!(lost_lobe(&got), "{first}, {second}: {:?}", got.findings);
    }
    // With no header in front nothing asks a length, and the block ends where its bits do.
    let alone = [pair[1].clone()];
    let lens = lengths(&of_blocks(&alone).unwrap());
    let at = sync_of(&lens, 0) + 2;
    for i in [100, 201, 302, 403] {
        let got = decode(&pulses(&without_lobe(&lens, at + i)));
        assert_eq!(got.blocks, alone, "{i}: {:?}", got.findings);
        assert!(
            got.findings.contains(&Finding::LostLobe { block: 0, checksum: true, disputed: false }),
            "{i}: {:?}",
            got.findings
        );
    }
}

#[test]
fn a_bit_whose_halves_part_as_a_lost_lobes_is_read_by_its_sum_where_the_checksum_then_holds() {
    let (pair, lens, at) = program_bits();
    let asymmetric = |got: &Decoded| {
        got.findings.iter().find_map(|f| match f {
            Finding::Asymmetric { block: 1, bits, .. } => Some(*bits),
            _ => None,
        })
    };
    // A 1 behind a 0 on a recording whose one kind of edge comes late parts as far as two 0 bits a lobe
    // was lost between, and lasts as long. The ROM reads it by its sum, and where the block's checksum
    // then holds that is the reading: counted, never refused, no lost lobe said; under the bound, uncounted.
    let k = (8..64 * 8).find(|&k| bit_of(&pair[1], k) && !bit_of(&pair[1], k - 1)).unwrap();
    for (halves, counted) in [([1030, 2345], Some(1)), ([1085, 2335], None)] {
        let mut skewed = lens.clone();
        skewed[at + 2 * k..at + 2 * k + 2].copy_from_slice(&halves);
        let got = decode(&pulses(&skewed));
        assert_eq!(datas(&got.blocks), datas(&pair), "{halves:?}");
        assert_eq!(asymmetric(&got), counted, "{halves:?}: {:?}", got.findings);
        assert!(!got.findings.iter().any(|f| matches!(f, Finding::LostLobe { .. })), "{:?}", got.findings);
    }
}

#[test]
fn a_lost_lobe_whose_halves_one_late_kind_of_edge_brings_together_is_told_by_its_sum() {
    let (pair, lens, at) = program_bits();
    let asymmetric = |got: &Decoded| {
        got.findings.iter().find_map(|f| match f {
            Finding::Asymmetric { block: 1, bits, .. } => Some(*bits),
            _ => None,
        })
    };
    // Every half 300 T long and short in turn, from the data's first bit: each pair keeps its sum.
    let skew = |l: &mut [u64], from: usize, merged: usize| {
        for (j, t) in l.iter_mut().enumerate().skip(from) {
            *t = if (j + merged).is_multiple_of(2) { *t - 300 } else { *t + 300 };
        }
    };
    // A lobe lost where a 0 bit meets a 1 merges the 0 and the 1's first half into one half, 3,420 T,
    // paired with the 1's second: 5,130 T, over any bit. Skewed, the halves part by 1,110 T, under what
    // the halves alone count; the sum is two bits', a 0 and a 1, and the lone half, 2,010 T, the 1's.
    let k = (8..64 * 8).find(|&k| !bit_of(&pair[1], k) && bit_of(&pair[1], k + 1)).unwrap();
    let i = at + 2 * k;
    let mut lost = lens[..i].to_vec();
    lost.push(lens[i] + lens[i + 1] + lens[i + 2]);
    lost.extend(&lens[i + 3..]);
    skew(&mut lost, at, i);
    let got = decode(&pulses(&lost));
    assert_eq!(datas(&got.blocks), datas(&pair), "{:?}", got.findings);
    assert!(
        got.findings.contains(&Finding::LostLobe { block: 1, checksum: true, disputed: false }),
        "{:?}",
        got.findings
    );
    assert_eq!(asymmetric(&got), None, "{:?}", got.findings);
    // The same skew with no lobe lost reads whole and counts nothing.
    let mut whole = lens.clone();
    skew(&mut whole, at, i);
    let got = decode(&pulses(&whole));
    assert_eq!(datas(&got.blocks), datas(&pair));
    assert_eq!(asymmetric(&got), None, "{:?}", got.findings);
}

#[test]
fn a_lost_lobe_whose_reading_by_sums_checks_out_by_chance_is_said_in_dispute() {
    // A lobe lost between two 0 bits leaves a pair as long as a 1 bit, which read by its sum is one bit
    // and every bit behind it a place early; the checksum passes that one time in 256, at bits 343 and
    // 421 of this block. Read with the pair as its two bits the block is the tape's, its checksum holding.
    let (pair, lens, at) = program_bits();
    for k in [343, 421] {
        assert!(!bit_of(&pair[1], k) && !bit_of(&pair[1], k + 1));
        // As the saver's halves, and with the lone half drawn out past any bit's sum as a tracked
        // baseline leaves it.
        for drawn in [0, 665] {
            let mut lost = without_lobe(&lens, at + 2 * k + 1);
            lost[at + 2 * k + 1] += drawn;
            let got = decode(&pulses(&lost));
            let disputed = Finding::Asymmetric { block: 1, bits: 1, disputed: true };
            assert!(got.findings.contains(&disputed), "{k}, {drawn}: {:?}", got.findings);
            assert!(disputed.is_problem());
            assert_eq!(datas(&got.blocks)[0], datas(&pair)[0]);
            assert_ne!(datas(&got.blocks)[1], datas(&pair)[1], "{k}, {drawn}");
        }
    }
    // Where the reading by sums fails, the lost lobe is read as its two bits and nothing is in
    // dispute.
    let got = decode(&pulses(&without_lobe(&lens, at + 2 * 100 + 1)));
    assert_eq!(got.blocks, pair, "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

/// `lens` with two lobes lost among three 0 bits whose first half-wave is pulse `i`: five of their
/// six half-waves run into one pulse, the first left alone in front of it, or with `lone_last`
/// the last behind it.
fn three_0s_two_lobes_lost(lens: &[u64], i: usize, lone_last: bool) -> Vec<u64> {
    let from = if lone_last { i } else { i + 1 };
    let mut lost = lens[..from].to_vec();
    lost.push(lens[from..from + 5].iter().sum());
    lost.extend(&lens[from + 5..]);
    lost
}

#[test]
fn three_0_bits_that_lost_two_lobes_read_as_a_0_and_a_1_by_chance_are_said_in_dispute() {
    // A pulse of five 0 halves beside a 0's half lasts, half for half, as long as a 0 and a 1 that lost
    // one lobe, and is read as those two bits: one bit fewer than the tape holds, every bit behind it a
    // place late. The checksum passes that one time in 256, here with the lone half in front and behind.
    let cases = [(code_pair(b"unlike    ", 64, 8), 106, false), (program_bits().0, 343, true)];
    for (pair, k, lone_last) in cases {
        let lens = lengths(&of_blocks(&pair).unwrap());
        let at = sync_of(&lens, 1) + 2;
        assert!((0..3).all(|j| !bit_of(&pair[1], k + j)));
        let got = decode(&pulses(&three_0s_two_lobes_lost(&lens, at + 2 * k, lone_last)));
        let disputed = Finding::LostLobe { block: 1, checksum: false, disputed: true };
        assert!(got.findings.contains(&disputed), "{k}: {:?}", got.findings);
        assert!(disputed.is_problem());
        assert_eq!(datas(&got.blocks)[0], datas(&pair)[0]);
        assert_ne!(datas(&got.blocks)[1], datas(&pair)[1], "{k}");
    }
}

// A block's pilot found from the lock back no further than the block in front: a block no loader
// in force reads, then a short pause, then a block at the ROM's timings behind a long pilot.

/// `bytes` and the parity byte that XORs them to 0.
fn saved(bytes: &[u8]) -> Vec<u8> {
    let mut d = bytes.to_vec();
    d.push(d.iter().fold(0, |x, &v| x ^ v));
    d
}

fn turbo(zero: u16, one: u16, data: Vec<u8>, pilot: u16, pause: u16) -> Block {
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero,
        one,
        pilot_len: pilot,
        used_bits: 8,
        pause,
        data,
    })
}

/// A block at Edge's saver's timings: 301 bytes behind 250 half-waves.
fn edge_block(pause: u16) -> Block {
    turbo(550, 1100, saved(&common::bounds::payload(7, 300)), 250, pause)
}

/// A block at Alkatraz's timings: a flag, 300 bytes and parity behind `pilot` half-waves.
fn alkatraz_block(pilot: u16, pause: u16) -> Block {
    turbo(565, 1129, with_checksum(0xFF, &common::bounds::payload(9, 300)), pilot, pause)
}

/// A block at the ROM's timings behind `pilot` half-waves: a flag, 500 bytes and parity.
fn rom_timed(pilot: u16, pause: u16) -> Block {
    turbo(855, 1710, with_checksum(0xFF, &common::bounds::payload(11, 500)), pilot, pause)
}

fn decode_as(tape: &[Block], loaders: Loaders) -> Decoded {
    let lengths = lengths(&of_blocks(tape).unwrap());
    decode_pulses_as(loaders, &pulses(&lengths), 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

fn duration(blocks: &[Block]) -> f64 {
    of_blocks(blocks).unwrap().iter().map(|p| p.tstates).sum()
}

fn show(got: &Decoded) -> String {
    let blocks: Vec<String> = got
        .blocks
        .iter()
        .enumerate()
        .map(|(i, b)| match &b.body {
            Body::Standard { data, pause } => format!("{i}: standard {} pause {pause}", data.len()),
            Body::Turbo { data, zero, one, pilot_len, pause, .. } => {
                format!("{i}: turbo {} at {zero}/{one} behind {pilot_len} pause {pause}", data.len())
            }
            Body::Csw { .. } => format!("{i}: raw signal"),
            Body::Pause { pause } => format!("{i}: pause {pause}"),
            other => format!("{i}: {other:?}"),
        })
        .collect();
    format!("{}\n{:?}", blocks.join("\n"), got.findings)
}

fn bytes_of(b: &Block) -> Option<&[u8]> {
    match &b.body {
        Body::Standard { data, .. } | Body::Turbo { data, .. } => Some(data),
        _ => None,
    }
}

/// What a decode of a block at the ROM's timings, `middle` 8 ms before a block at the ROM's
/// timings behind `pilot` half-waves, must give back: the first and the last block's bytes, and
/// between them the middle block's signal, read, kept as raw signal or said as a gap that held at
/// least half its pulses. The middle block lasts more than a second; a pilot of 1,000 half-waves
/// lasts 0.6 s.
fn middle_holds(middle: Block, loaders: Loaders, pilot: u16) -> Result<String, String> {
    let held = of_blocks(std::slice::from_ref(&middle)).unwrap().len();
    let lead = standard(1000, with_checksum(0xFF, &common::bounds::payload(3, 100)));
    let tape = [lead, middle, rom_timed(pilot, 1000)];
    let got = decode_as(&tape, loaders);
    let shown = format!(
        "{}\nmiddle block {held} pulses; duration {:.1} ms of {:.1} ms",
        show(&got),
        duration(&got.blocks) / 3500.0,
        duration(&tape) / 3500.0
    );
    let find = |want: &Block| got.blocks.iter().position(|b| bytes_of(b) == bytes_of(want));
    let (Some(first), Some(last)) = (find(&tape[0]), find(&tape[2])) else {
        return Err(format!("the first or the last block did not read\n{shown}"));
    };
    let said = got.findings.iter().any(|f| {
        matches!(f, Finding::Lost { pulses, .. } | Finding::Collapsed { pulses, .. } if *pulses >= held / 2)
    });
    if last > first + 1 || said {
        Ok(shown)
    } else {
        Err(format!("the middle block's signal is in neither a block nor a finding\n{shown}"))
    }
}

fn each_middle_holds(cases: &[(&str, Block, Loaders, u16)]) {
    let mut failed = Vec::new();
    for (name, middle, loaders, pilot) in cases {
        let what = format!("{name}, then a pilot of {pilot}, {loaders:?}");
        match middle_holds(middle.clone(), *loaders, *pilot) {
            Ok(shown) => println!("== {what}: holds\n{shown}"),
            Err(e) => {
                println!("== {what}: FAILS, {e}");
                failed.push(what);
            }
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
fn a_pilot_does_not_reach_back_over_an_edge_block_in_front() {
    let mut cases = Vec::new();
    for pilot in [1000, 1100, 1200, 2000] {
        for loaders in [Loaders::Only(By::Rom), Loaders::Recognised] {
            cases.push(("an Edge block", edge_block(8), loaders, pilot));
        }
    }
    each_middle_holds(&cases);
}

#[test]
fn a_pilot_does_not_reach_back_over_an_alkatraz_block_in_front() {
    let mut cases = Vec::new();
    for pilot in [1000, 2000] {
        for front in [250, 500] {
            let name =
                if front == 250 { "an Alkatraz block behind 250" } else { "an Alkatraz block behind 500" };
            cases.push((name, alkatraz_block(front, 8), Loaders::Only(By::Rom), pilot));
        }
    }
    each_middle_holds(&cases);
}
