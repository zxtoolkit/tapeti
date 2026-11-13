// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The channel of a stereo recording, chosen by decoding each: the choice on constructed
//! decodes, then stereo recordings rendered by `tapeti-core`.

mod common;

use common::{same_tape, span, stereo_wav, trash};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::types::{Block, Body};
use tapeti_decode::combine::{delivered, join, merge, select, select_reading, shape, vote, Heard, Source};
use tapeti_decode::entry::{decode_file, Channels, Decoded, Extent, Finding, Loss, PilotHeard};
use tapeti_decode::loaders::{Loader, Loaders};
use tapeti_decode::readers::Channel;
use tapeti_decode::waveform::edges::Baseline;
use tapeti_decode::waveform::filter::Filter;

fn standard(data: Vec<u8>) -> Block {
    Block::new(Body::Standard { pause: 1000, data })
}

fn checksummed(mut data: Vec<u8>) -> Vec<u8> {
    data.push(data.iter().fold(0, |x, &d| x ^ d));
    data
}

/// A header declaring `payload.len()` bytes and the data block that answers it.
fn program(name: &str, payload: &[u8]) -> Vec<Block> {
    let mut h = vec![0x00, 0x03];
    h.extend(format!("{name:<10}").as_bytes());
    h.extend((payload.len() as u16).to_le_bytes());
    h.extend([0x00, 0x80, 0x00, 0x80]);
    let mut d = vec![0xFF];
    d.extend(payload);
    vec![standard(checksummed(h)), standard(checksummed(d))]
}

/// A data block of `n` bytes that no header answers.
fn lone_block(n: usize) -> Block {
    let mut d = vec![0xFF];
    d.extend((0..n).map(|i| (i as u8).wrapping_mul(29).wrapping_add(5)));
    standard(checksummed(d))
}

/// Three bytes under flag 0x07 whose checksum happens to be good: a block to count, which proves
/// nothing.
fn junk() -> Block {
    standard(vec![0x07, 0x01, 0x06])
}

fn chosen(mix: &[Block], left: &[Block], right: &[Block]) -> usize {
    select(&[mix, left, right])
}

#[test]
fn a_channel_wins_by_delivering_all_the_incumbent_does_and_more_verified_bytes() {
    let a = program("A", &[1, 2, 3, 4]);
    let b = program("B", &[5, 6, 7, 8]);
    let c = program("C", &(0..200u8).collect::<Vec<u8>>());
    let two: Vec<Block> = [a.clone(), b.clone()].concat();
    assert_eq!((delivered(&two), delivered(&c)), ((2, 12, 0), (1, 202, 0)));
    // Alike: the mix.
    assert_eq!(chosen(&a, &a, &a), 0);
    // More bytes, but not the mix's two programs: the mix is kept.
    assert_eq!(chosen(&two, &c, &[]), 0);
    // All the mix's and more: the left.
    assert_eq!(chosen(&two, &[two.clone(), c.clone()].concat(), &[]), 1);
    // The mix counts five chance blocks more, so its shape names it the incumbent. The left
    // adds a third program of three bytes, the right a hundred bytes no header answers: both
    // deliver all the mix does, and the right wins on bytes, a name being no loaded material.
    let counted = [two.clone(), vec![junk(); 5]].concat();
    let named = [two.clone(), program("D", &[9, 10, 11])].concat();
    let bytes = [two.clone(), vec![lone_block(99)]].concat();
    assert!(shape(&counted) > shape(&named));
    assert_eq!((delivered(&named), delivered(&bytes)), ((3, 17, 0), (2, 113, 0)));
    assert_eq!(chosen(&counted, &named, &bytes), 2);
}

#[test]
fn a_copy_and_chance_blocks_deliver_nothing() {
    let once = program("ONCE", &[1, 2, 3, 4, 5]);
    let twice = [once.clone(), once.clone()].concat();
    assert_eq!(delivered(&twice), delivered(&once));
    let junked = [once.clone(), vec![junk(); 10]].concat();
    assert_eq!(delivered(&junked), delivered(&once));
    // One byte over and over checks out at an even length and proves nothing.
    assert_eq!(delivered(&[standard(vec![0xFF, 0xFF, 0xFF, 0xFF])]), (0, 0, 0));
}

fn tape() -> Vec<Block> {
    let payload: Vec<u8> = (0..300u32).map(|i| (i * 37 + 11) as u8).collect();
    [program("first", &payload), program("second", &payload[..200]), vec![lone_block(120)]].concat()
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

fn render(blocks: &[Block]) -> Vec<f32> {
    let order = playback_order(blocks, FlowOptions::default());
    render_tape(blocks, RenderOptions { sample_rate: 44100, mic: false, amplitude: 0.5 }, &order)
}

fn decode(wav: &[u8], channels: Channels) -> Decoded {
    let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("none".into()) };
    decode_file(
        "t.wav",
        wav,
        channels,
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
fn the_best_channel_rescues_a_skewed_stereo_recording() {
    // The right head 11 samples behind the left: mixed, the two cancel at 44100 / 22 Hz, 2 kHz,
    // the pitch of a 0 bit's pair, and the data band is lost. Real heads have been measured
    // drifting from 2 to 7 samples apart; 11 is past that, so the loss is plain to see.
    let s = render(&tape());
    let late: Vec<f32> = std::iter::repeat_n(0.0, 11).chain(s.iter().copied()).collect();
    let wav = stereo_wav(&s, &late);
    let mixed = decode(&wav, Channels::Only(Channel::Mix));
    assert_ne!(datas(&mixed.blocks), datas(&tape()), "the mix still reads every block");

    let best = decode(&wav, Channels::Best);
    assert_eq!(same_tape(&best.blocks, &tape(), 1.0..=1.0), Ok(()), "{:?}", best.findings);
    assert_eq!(best.findings[0], Finding::Channel { kept: Channel::Left });
}

#[test]
fn a_silent_channel_costs_nothing() {
    // The mix is the live channel at half the level, and every level the decoder reads by is
    // relative: all three decodes read the tape, and the tie goes to the mix.
    let s = render(&tape());
    let best = decode(&stereo_wav(&s, &vec![0.0; s.len()]), Channels::Best);
    assert_eq!(same_tape(&best.blocks, &tape(), 1.0..=1.0), Ok(()));
    assert_eq!(best.findings[0], Finding::Channel { kept: Channel::Mix });
}

#[test]
fn a_mono_recording_is_decoded_once() {
    let s = render(&tape());
    let mono = tapeti_core::audio::encode_wav(&s, 44100, 16);
    let best = decode(&mono, Channels::Best);
    assert_eq!(same_tape(&best.blocks, &tape(), 1.0..=1.0), Ok(()));
    assert!(!best.findings.iter().any(|f| matches!(f, Finding::Channel { .. })));
}

#[test]
fn a_block_each_channel_loses_comes_from_the_other() {
    // The left channel loses the second program's data, the right the third's, and the right
    // head lies 11 samples behind, so that the mix loses the data band. No decode holds all
    // three programs; merged they are whole.
    let blocks = [
        program("ONE", &(0..64u8).collect::<Vec<u8>>()),
        program("TWO", &(0..64u8).map(|k| k.wrapping_mul(3).wrapping_add(2)).collect::<Vec<u8>>()),
        program("THREE", &(0..64u8).map(|k| k.wrapping_mul(7).wrapping_add(3)).collect::<Vec<u8>>()),
    ]
    .concat();
    let s = render(&blocks);
    let mut left = s.clone();
    let mut right: Vec<f32> = std::iter::repeat_n(0.0, 11).chain(s.iter().copied()).collect();
    trash(&mut left, span(&blocks, 3, render), 1);
    trash(&mut right, span(&blocks, 5, render), 2);
    let wav = stereo_wav(&left, &right);
    for only in [Channel::Mix, Channel::Left, Channel::Right] {
        assert_ne!(datas(&decode(&wav, Channels::Only(only)).blocks), datas(&blocks), "{only:?} alone");
    }
    let best = decode(&wav, Channels::Best);
    assert_eq!(same_tape(&best.blocks, &blocks, 1.0..=1.0), Ok(()), "{:?}", best.findings);
    let from: Vec<&Finding> =
        best.findings.iter().filter(|f| matches!(f, Finding::FromChannel { .. })).collect();
    assert_eq!(from.len(), 1, "{:?}", best.findings);
}

/// `blocks` as a decode lays them out: block `i` from `at` plus 100,000 samples a block, its
/// signal 90,000 of them, then its pause.
fn laid(blocks: Vec<Block>, at: f64) -> Decoded {
    Decoded {
        extents: (0..blocks.len())
            .map(|i| {
                let start = at + i as f64 * 100_000.0;
                Extent { start, end: start + 100_000.0, signal_end: start + 90_000.0 }
            })
            .collect(),
        blocks,
        findings: Vec::new(),
        rate_hz: 44100,
        collapsed_ends: [0; 2],
    }
}

/// `blocks` with the bits of `bits` flipped in each byte `at` of block `k`.
fn flipped(blocks: &[Block], k: usize, at: &[usize], bits: u8) -> Vec<Block> {
    let mut blocks = blocks.to_vec();
    if let Body::Standard { data, .. } = &mut blocks[k].body {
        for &i in at {
            data[i] ^= bits;
        }
    }
    blocks
}

fn combined(base: &Decoded, donors: &[(Source, &Decoded)]) -> Decoded {
    let mut base = base.clone();
    merge(&mut base, donors);
    base
}

#[test]
fn a_block_is_taken_where_another_reading_proves_more_at_the_same_place() {
    let a = program("A", &[1, 2, 3, 4]);
    let b = program("BEE", &[5, 6, 7, 8, 9, 10]);
    let broken = flipped(&a, 1, &[2], 1);
    let right = Source::Channel(Channel::Right);
    // A failed block behind the header is replaced from the donor.
    let got = combined(&laid(broken.clone(), 0.0), &[(right, &laid(a.clone(), 0.0))]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings, [Finding::FromChannel { block: 1, channel: Channel::Right }]);
    // Not from a donor whose read fails there too.
    let got = combined(&laid(broken.clone(), 0.0), &[(right, &laid(broken.clone(), 0.0))]);
    assert_eq!(got.blocks, broken);
    // Nor from a donor that reads the same program elsewhere in the recording, where the base
    // reads another one whole: a block is met where it lies, a header against a header is one
    // rank, and one reading against one decides nothing.
    let base = laid([broken.clone(), b.clone()].concat(), 0.0);
    let got = combined(&base, &[(right, &laid(a.clone(), 200_000.0))]);
    assert_eq!(got.blocks, base.blocks);
}

#[test]
fn a_block_taken_over_a_reading_that_slipped_takes_the_place_of_its_overrun_too() {
    // The base read the data block to its length with its bits slipped and read on past it,
    // an overrun that starts inside the block's own signal: it goes with the failed read.
    let a = program("A", &(0..64u8).collect::<Vec<u8>>());
    let raw = Block::new(Body::Csw {
        pause: 0,
        sample_rate: 44100,
        compression: 1,
        pulse_count: 3,
        data: vec![1, 2, 3],
    });
    let mut base = laid(flipped(&a, 1, &[9], 0x40), 0.0);
    base.extents[1] = Extent { start: 100_000.0, signal_end: 189_500.0, end: 189_500.0 };
    base.blocks.push(raw);
    base.extents.push(Extent { start: 189_500.0, signal_end: 190_200.0, end: 200_000.0 });
    base.findings.push(Finding::Overrun { block: 2 });
    let band = Source::BandPass;
    let got = combined(&base, &[(band, &laid(a.clone(), 0.0))]);
    assert_eq!(got.blocks.len(), 2, "{:?}", got.blocks);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.extents[1].end, 200_000.0);
    assert_eq!(got.findings, [Finding::BandPass { block: 1 }]);
}

/// A raw signal block of `runs` pulses of 10 samples, and where it lies.
fn raw_signal(runs: u32, start: f64, pause: u16) -> (Block, Extent) {
    let data = vec![10; runs as usize];
    let block = Block::new(Body::Csw { pause, sample_rate: 44100, compression: 1, pulse_count: runs, data });
    let signal_end = start + 10.0 * f64::from(runs);
    (block, Extent { start, signal_end, end: signal_end + 441.0 * f64::from(pause) / 10.0 })
}

#[test]
fn a_block_read_inside_raw_signal_leaves_the_rest_of_it_raw_signal_where_a_reading_read_a_block() {
    // The signal as it is kept the whole tape as raw signal; the band-pass reads the header
    // and fails the blocks either side. The header goes in, and the raw signal in front of it
    // and behind, where the band-pass read a block, stays as it was, cut at the header.
    let a = program("A", &(0..64u8).collect::<Vec<u8>>());
    let lone = lone_block(40);
    let mut base = laid(Vec::new(), 0.0);
    let (raw, extent) = raw_signal(29_000, 0.0, 227);
    base.blocks.push(raw);
    base.extents.push(extent);
    base.findings.push(Finding::RawSignal { block: 0 });
    let band = laid(
        [flipped(std::slice::from_ref(&lone), 0, &[3], 1), vec![a[0].clone()], flipped(&a[1..], 0, &[5], 1)]
            .concat(),
        0.0,
    );
    let got = combined(&base, &[(Source::BandPass, &band)]);
    assert_eq!(got.blocks.len(), 3, "{:?}", got.blocks);
    assert_eq!(got.blocks[1], Block::new(Body::Standard { pause: 0, data: datas(&a)[0].clone() }));
    assert!(matches!(got.blocks[0].body, Body::Csw { .. }) && matches!(got.blocks[2].body, Body::Csw { .. }));
    assert_eq!(
        got.extents,
        [
            Extent { start: 0.0, signal_end: 100_000.0, end: 100_000.0 },
            Extent { start: 100_000.0, signal_end: 190_000.0, end: 190_000.0 },
            Extent { start: 190_000.0, signal_end: 290_000.0, end: extent.end },
        ]
    );
    assert!(matches!(got.blocks[2].body, Body::Csw { pause: 227, .. }), "{:?}", got.blocks[2]);
    let mut said = got.findings.clone();
    said.sort_by_key(|f| f.block());
    assert_eq!(
        said,
        [Finding::RawSignal { block: 0 }, Finding::BandPass { block: 1 }, Finding::RawSignal { block: 2 }]
    );

    // Where no reading read a block there, and nothing is shaped like one, it plays as the
    // header's pause, and what lay in front as the lead-in.
    let band = laid(vec![a[0].clone()], 100_000.0);
    let got = combined(&base, &[(Source::BandPass, &band)]);
    assert_eq!(got.blocks.len(), 1, "{:?}", got.blocks);
    assert_eq!(got.extents[0], Extent { start: 100_000.0, signal_end: 190_000.0, end: extent.end });
}

#[test]
fn a_block_one_reading_reads_whole_answers_the_header_another_read() {
    // The tracked baseline reads the header and not the block, the zero line the block and not the
    // header: the block answers the tracked baseline's header, so it is the tape's.
    let a = program("A", &(0..200u8).collect::<Vec<u8>>());
    let tracked = laid(flipped(&a, 1, &[7], 0x10), 0.0);
    let zero = laid(flipped(&a, 0, &[4], 0x02), 0.0);
    let got = combined(&tracked, &[(Source::Baseline(Baseline::Zero), &zero)]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings, [Finding::FromBaseline { block: 1, baseline: Baseline::Zero }]);
}

#[test]
fn a_block_another_reading_puts_where_a_pilot_was_heard_is_no_longer_lost() {
    // The tracked baseline heard the data block's pilot in the header's pause and read nothing of it;
    // the zero line reads it there.
    let a = program("A", &(0..200u8).collect::<Vec<u8>>());
    let lost = |block| Finding::Lost { block, pulses: 4000, what: Loss::Pilot };
    let mut tracked = laid(a[..1].to_vec(), 0.0);
    tracked.extents[0].end = 200_000.0;
    tracked.findings = vec![lost(Some(0))];
    let zero = laid(a.clone(), 0.0);
    let got = combined(&tracked, &[(Source::Baseline(Baseline::Zero), &zero)]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings, [Finding::FromBaseline { block: 1, baseline: Baseline::Zero }]);
    // Before the first block, where the lead-in held it.
    let mut tracked = laid(Vec::new(), 0.0);
    tracked.findings = vec![Finding::LeadIn { ms: 4000, pulses: 4000 }, lost(None)];
    let got = combined(&tracked, &[(Source::Baseline(Baseline::Zero), &zero)]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert!(!got.findings.contains(&lost(None)), "{:?}", got.findings);
}

#[test]
fn a_block_no_reading_reads_whole_is_read_byte_by_byte_where_most_readings_agree() {
    let a = program("A", &(0..200u8).map(|k| k.wrapping_mul(13).wrapping_add(1)).collect::<Vec<u8>>());
    let wrong_at = |at: &[usize]| laid(flipped(&a, 1, at, 0x10), 0.0);
    let voted = |base: &Decoded, readings: &[&Decoded]| {
        let mut base = base.clone();
        vote(&mut base, readings);
        base
    };
    // Three readings, each wrong at a byte of its own: every byte has a majority.
    let base = wrong_at(&[7]);
    let (r1, r2, r3) = (wrong_at(&[7]), wrong_at(&[50]), wrong_at(&[120]));
    let got = voted(&base, &[&r1, &r2, &r3]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings, [Finding::Voted { block: 1, readings: 3 }]);
    // Two are not a vote.
    assert_eq!(voted(&base, &[&r1, &r2]).blocks, base.blocks);
    // Two readings wrong alike at a byte outvote the one right there, and the checksum then
    // fails: nothing is taken.
    assert_eq!(voted(&base, &[&r1, &wrong_at(&[7, 50]), &r3]).blocks, base.blocks);
    // A reading that slips out of step counts up to the slip: behind it three are left in step,
    // two of them right.
    let mut slipped = laid(a.clone(), 0.0);
    if let Body::Standard { data, .. } = &mut slipped.blocks[1].body {
        let tail: Vec<u8> = data[100..].iter().map(|&d| d.rotate_left(1) ^ 0x5A).collect();
        data[100..].copy_from_slice(&tail);
    }
    let r4 = wrong_at(&[60]);
    let got = voted(&base, &[&slipped, &r2, &r3, &r4]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings, [Finding::Voted { block: 1, readings: 4 }]);
    // Where the slip leaves two in step, a byte one of them misreads has no vote.
    assert_eq!(voted(&base, &[&slipped, &r2, &r3]).blocks, base.blocks);
}

#[test]
fn a_header_one_reading_reads_whole_goes_in_front_of_the_block_another_read() {
    // The left channel reads the block and not the header, the mix the header and not the
    // block: the header goes in front, and the block behind it answers it.
    let a = program("A", &(0..200u8).collect::<Vec<u8>>());
    let left = laid(flipped(&a, 0, &[4], 0x02), 0.0);
    let mix = laid(flipped(&a, 1, &[7], 0x10), 0.0);
    let got = combined(&left, &[(Source::Channel(Channel::Mix), &mix)]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings, [Finding::FromChannel { block: 0, channel: Channel::Mix }]);
    // A header whose name is colour codes proves itself only by the block behind it, and does
    // where it would stand.
    let coded = program("\u{10}\u{2}MINER", &(0..200u8).collect::<Vec<u8>>());
    let left = laid(flipped(&coded, 0, &[4], 0x02), 0.0);
    let got = combined(&left, &[(Source::Channel(Channel::Mix), &laid(coded.clone(), 0.0))]);
    assert_eq!(datas(&got.blocks), datas(&coded));
}

#[test]
fn at_one_rank_a_block_read_through_the_roms_sync_outranks_one_read_out_of_step_through_a_form() {
    // Both channels read the block through a merged sync, out of step: the same bit wrong in
    // every byte, so the checksum holds. The mix reads it through the sync pair; all three
    // answer the header, and the two alike are outranked by how the third was read.
    let a = program("A", &(0..112u8).collect::<Vec<u8>>());
    let out_of_step = flipped(&a, 1, &(1..=112).collect::<Vec<usize>>(), 0x08);
    let merged = |blocks: &[Block]| {
        let mut d = laid(blocks.to_vec(), 0.0);
        d.findings.push(Finding::MergedSync { block: 1 });
        d
    };
    let (left, right) = (merged(&out_of_step), merged(&out_of_step));
    let mix = laid(a.clone(), 0.0);
    let donors = [(Source::Channel(Channel::Mix), &mix), (Source::Channel(Channel::Right), &right)];
    let got = combined(&left, &donors);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings, [Finding::FromChannel { block: 1, channel: Channel::Mix }]);
    // The other way about, the reading through the sync pair prevails.
    let got = combined(&laid(a.clone(), 0.0), &[(Source::Channel(Channel::Left), &left)]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert!(got.findings.is_empty(), "{:?}", got.findings);
}

#[test]
fn a_reading_through_the_sync_pair_with_two_bytes_wrong_does_not_outrank_one_through_a_form() {
    // A screen read through a merged sync, whole, and through the sync pair with bit 3 wrong in
    // two attributes, the checksum holding: the same start, so the sync decides nothing; the
    // two readings alike prevail over the one.
    let a = program("SCREEN", &(0..6912u32).map(|k| (k * 7 + 3) as u8).collect::<Vec<u8>>());
    let mut whole = laid(a.clone(), 0.0);
    whole.findings.push(Finding::MergedSync { block: 1 });
    let damaged = laid(flipped(&a, 1, &[6623, 6728], 0x08), 0.0);
    let got = combined(&whole, &[(Source::Channel(Channel::Right), &damaged)]);
    assert_eq!(datas(&got.blocks), datas(&a));
    let other = whole.clone();
    let got = combined(
        &whole,
        &[(Source::Channel(Channel::Left), &other), (Source::Channel(Channel::Right), &damaged)],
    );
    assert_eq!(datas(&got.blocks), datas(&a));
    // Two alike against it, the damaged reading kept gives way to them.
    let got = combined(
        &damaged,
        &[(Source::Channel(Channel::Left), &whole), (Source::Channel(Channel::Right), &other)],
    );
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings[1..], [Finding::BothChannels { block: 1 }]);
}

#[test]
fn at_one_rank_a_block_read_through_fewer_asymmetric_halves_outranks_the_other() {
    // A reading a bit out from a lost lobe on, whose checksum holds by chance, the same bit
    // wrong in an even number of bytes, against the tape's: both answer the header, and the
    // pair whose halves no saver writes tells them apart, whichever was kept.
    let a = program("A", &(0..112u8).collect::<Vec<u8>>());
    let out = flipped(&a, 1, &(40..=111).collect::<Vec<usize>>(), 0x10);
    let through = |blocks: &[Block], bits: usize, more: Option<Finding>| {
        let mut d = laid(blocks.to_vec(), 0.0);
        if bits > 0 {
            d.findings.push(Finding::Asymmetric { block: 1, bits });
        }
        d.findings.extend(more);
        d
    };
    let got = combined(&through(&out, 1, None), &[(Source::Channel(Channel::Left), &through(&a, 0, None))]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings, [Finding::FromChannel { block: 1, channel: Channel::Left }]);
    let got = combined(&through(&a, 0, None), &[(Source::Channel(Channel::Left), &through(&out, 1, None))]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert!(got.findings.is_empty(), "{:?}", got.findings);
    // Fewer, not none; and over a reading by the peak slicer.
    let got = combined(&through(&out, 2, None), &[(Source::Channel(Channel::Left), &through(&a, 1, None))]);
    assert_eq!(datas(&got.blocks), datas(&a));
    let faded = Some(Finding::FadeSlicer { block: 1 });
    let got =
        combined(&through(&out, 1, None), &[(Source::Baseline(Baseline::Tracked), &through(&a, 0, faded))]);
    assert_eq!(datas(&got.blocks), datas(&a));
}

#[test]
fn the_bits_two_readings_differ_in_go_to_the_one_that_read_them_clear_of_the_threshold() {
    // Bit 4 of two bytes read 1 for 0, each from a pair a few T over the threshold: the two cancel in the
    // checksum, and both readings answer the header. A pair of asymmetric halves elsewhere in the
    // reading clear of the threshold would rank it under the other.
    let a = program("A", &(0..112u8).collect::<Vec<u8>>());
    let wrong = flipped(&a, 1, &[5, 40], 0x10);
    let (first, second) = (8 * 5 + 3, 8 * 40 + 3);
    let read = |blocks: &[Block], near: &[u32], asymmetric: usize| {
        let mut d = laid(blocks.to_vec(), 0.0);
        if !near.is_empty() {
            d.findings.push(Finding::NearThreshold { block: 1, bits: near.to_vec() });
        }
        if asymmetric > 0 {
            d.findings.push(Finding::Asymmetric { block: 1, bits: asymmetric });
        }
        d
    };
    let left = Source::Channel(Channel::Left);
    let got = combined(&read(&wrong, &[first, second], 0), &[(left, &read(&a, &[], 1))]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(
        got.findings,
        [
            Finding::Asymmetric { block: 1, bits: 1 },
            Finding::FromChannel { block: 1, channel: Channel::Left }
        ]
    );
    let got = combined(&read(&a, &[], 1), &[(left, &read(&wrong, &[first, second], 0))]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings, [Finding::Asymmetric { block: 1, bits: 1 }]);
    // Bits either read near the threshold elsewhere in the block say nothing of the two in
    // dispute; the block that enters brings its own.
    let got = combined(&read(&wrong, &[7, first, second], 0), &[(left, &read(&a, &[7, 99, 500], 1))]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert!(got.findings.contains(&Finding::NearThreshold { block: 1, bits: vec![7, 99, 500] }));
    assert_eq!(got.findings.len(), 3, "{:?}", got.findings);
    // Where the one read one of the two clear too, as the other did, the threshold explains only
    // half of what parts them: the pairs of asymmetric halves decide, as they do where neither
    // read any bit near.
    let got = combined(&read(&wrong, &[first], 0), &[(left, &read(&a, &[], 1))]);
    assert_eq!(datas(&got.blocks), datas(&wrong));
    let got = combined(&read(&wrong, &[first], 1), &[(left, &read(&a, &[], 0))]);
    assert_eq!(datas(&got.blocks), datas(&a));
    // Both read the two near it, or the other one of them: a reading that reads bits near the
    // threshold right and left is no judge of the two.
    let near = [first, second];
    for others in [&near[..], &near[..1]] {
        let got = combined(&read(&wrong, &near, 0), &[(left, &read(&a, others, 1))]);
        assert_eq!(datas(&got.blocks), datas(&wrong));
    }
    // One near it at each: likewise.
    let got = combined(&read(&wrong, &[first], 0), &[(left, &read(&a, &[second], 1))]);
    assert_eq!(datas(&got.blocks), datas(&wrong));
    // A block voted byte by byte is no one reading's bits, and none of them is known to be clear.
    let mut voted = read(&a, &[], 1);
    voted.findings.push(Finding::Voted { block: 1, readings: 3 });
    let got = combined(&read(&wrong, &near, 0), &[(left, &voted)]);
    assert_eq!(datas(&got.blocks), datas(&wrong));
    // Two readings alike that read the bits near the threshold do not outvote the one clear of it.
    let other = read(&wrong, &near, 0);
    let got = combined(&read(&a, &[], 0), &[(left, &other), (Source::Channel(Channel::Right), &other)]);
    assert_eq!(datas(&got.blocks), datas(&a));
}

/// A turbo block at about twice the ROM's speed: signal shaped like a block that the ROM's
/// windows do not read, which a decode keeps as raw signal.
fn turbo() -> Block {
    let data: Vec<u8> = (0..200u32).map(|i| (i * 41 + 7) as u8).collect();
    Block::new(Body::Turbo {
        pilot: 1100,
        sync1: 330,
        sync2: 370,
        zero: 430,
        one: 860,
        pilot_len: 3000,
        used_bits: 8,
        pause: 1000,
        data,
    })
}

#[test]
fn a_segment_one_channel_heard_as_silence_takes_the_others_raw_signal() {
    // The right channel holds a turbo block the left never recorded, and loses the second
    // program's data, so the left is kept: it reads more. The turbo block is no ROM block and
    // proves nothing, but the left heard nothing there, so it comes from the right.
    let blocks: Vec<Block> = [
        program("ONE", &(0..64u8).collect::<Vec<u8>>()),
        vec![turbo()],
        program("TWO", &(0..64u8).map(|k| k.wrapping_mul(5)).collect::<Vec<u8>>()),
    ]
    .concat();
    let s = render(&blocks);
    let mut left = s.clone();
    let mut right = s.clone();
    let quiet = span(&blocks, 2, render);
    left[quiet.start - 22050..quiet.end].iter_mut().for_each(|v| *v = 0.0);
    trash(&mut right, span(&blocks, 4, render), 3);
    let wav = stereo_wav(&left, &right);

    let got = decode(&wav, Channels::Best);
    assert_eq!(got.findings.first(), Some(&Finding::Channel { kept: Channel::Left }), "{:?}", got.findings);
    assert_eq!(datas(&got.blocks), datas(&blocks), "{:?}", got.findings);
    let raw: Vec<usize> =
        (0..got.blocks.len()).filter(|&i| matches!(got.blocks[i].body, Body::Csw { .. })).collect();
    assert_eq!(raw, [2], "the turbo block, as raw signal, in its place: {:?}", got.findings);
    assert!(
        got.findings.contains(&Finding::FromChannel { block: 2, channel: Channel::Mix }),
        "{:?}",
        got.findings
    );
    // The pause in front still runs to the segment, about a second as the tape has it.
    let Body::Standard { pause, .. } = got.blocks[1].body else { unreachable!() };
    assert!(pause.abs_diff(1000) <= 600, "a pause of {pause} ms");

    // The left alone plays the segment as the pause of the block in front.
    let left_only = decode(&wav, Channels::Only(Channel::Left));
    assert!(!left_only.blocks.iter().any(|b| matches!(b.body, Body::Csw { .. })));
}

/// The one-track case above with the right track `lag` samples behind the left: what the decode
/// keeps, as block lengths (0 for raw signal).
fn one_track_lagging(lag: usize) -> Vec<usize> {
    let blocks: Vec<Block> = [
        program("ONE", &(0..64u8).collect::<Vec<u8>>()),
        vec![turbo()],
        program("TWO", &(0..64u8).map(|k| k.wrapping_mul(5)).collect::<Vec<u8>>()),
    ]
    .concat();
    let s = render(&blocks);
    let quiet = span(&blocks, 2, render);
    let mut left = s.clone();
    let mut right: Vec<f32> = std::iter::repeat_n(0.0, lag).chain(s.iter().copied()).take(s.len()).collect();
    left[quiet.start - 22050..quiet.end].iter_mut().for_each(|v| *v = 0.0);
    let trashed = span(&blocks, 4, render);
    trash(&mut right, trashed.start + lag..trashed.end + lag, 3);
    let got = decode(&stereo_wav(&left, &right), Channels::Best);
    got.blocks
        .iter()
        .map(|b| match &b.body {
            Body::Standard { data, .. } => data.len(),
            _ => 0,
        })
        .collect()
}

#[test]
fn a_segment_one_track_heard_comes_in_to_a_lag_of_4000_samples() {
    // The raw-signal rung takes another reading's segment matched to the blocks either side
    // within `POSITION_TOL`, 1,000 samples; past that, an extra header can enter the pause in
    // front of it as a block too many. Two heads 0.9 mm apart lag 2.4 samples per 10' of azimuth.
    assert_eq!(one_track_lagging(4000), [19, 66, 0, 19, 66]);
    assert_eq!(one_track_lagging(5000), [19, 19, 66, 0, 19, 19, 66]);
}

#[test]
fn raw_signal_goes_only_where_the_kept_decode_heard_silence_and_read_nothing_proved() {
    let ext = |start: f64, signal_end: f64, end: f64| Extent { start, end, signal_end };
    let raw = Block::new(Body::Csw {
        pause: 1500,
        sample_rate: 44100,
        compression: 1,
        pulse_count: 3,
        data: vec![10, 20, 30],
    });
    let bad = standard(vec![0x80, 0x01, 0x02, 0x04]);
    let [h1, d1] = <[Block; 2]>::try_from(program("LOADER", &[1, 2, 3])).unwrap();
    let [h2, _] = <[Block; 2]>::try_from(program("NEXT", &[4, 5, 6])).unwrap();
    let tape = |middle: Vec<(Block, Extent)>, next_at: f64| {
        let mut rows =
            vec![(h1.clone(), ext(0.0, 9_000.0, 9_500.0)), (d1.clone(), ext(10_000.0, 40_000.0, 200_000.0))];
        rows.extend(middle);
        rows.push((h2.clone(), ext(next_at, next_at + 9_000.0, next_at + 9_500.0)));
        let (blocks, extents) = rows.into_iter().unzip();
        Decoded { blocks, extents, findings: Vec::new(), rate_hz: 44100, collapsed_ends: [0; 2] }
    };
    let donor = |end: f64| tape(vec![(raw.clone(), ext(41_000.0, end, 199_000.0))], 200_000.0);
    let combined = |base: &Decoded, donor: &Decoded| {
        let mut b = base.clone();
        merge(&mut b, &[(Source::Channel(Channel::Right), donor)]);
        b
    };

    // The data block's pause runs over the segment: the recording goes in, and the pause
    // in front of it ends where it starts.
    let silent = tape(Vec::new(), 200_000.0);
    let out = combined(&silent, &donor(190_000.0));
    assert_eq!(out.blocks.len(), 4, "{:?}", out.blocks);
    assert_eq!(out.blocks[2], raw);
    assert_eq!(out.extents[2], ext(41_000.0, 190_000.0, 199_000.0));
    assert_eq!(out.findings, [Finding::FromChannel { block: 2, channel: Channel::Right }]);
    let Body::Standard { pause, .. } = out.blocks[1].body else { unreachable!() };
    assert_eq!(pause, 23, "1,000 samples at 44.1 kHz");
    // A bad read and pause blocks in the segment give way to it too.
    let pieces = tape(
        vec![
            (bad.clone(), ext(40_500.0, 52_000.0, 52_000.0)),
            (Block::new(Body::Pause { pause: 3000 }), ext(52_000.0, 52_000.0, 190_000.0)),
        ],
        200_000.0,
    );
    let out = combined(&pieces, &donor(190_000.0));
    assert_eq!(out.blocks.len(), 4, "{:?}", out.blocks);
    assert_eq!(out.blocks[2], raw);
    // A recording whose pause runs on past where the next block starts ends its pause there, so
    // that nothing after it moves.
    let mut late = tape(vec![(raw.clone(), ext(41_000.0, 60_000.0, 260_000.0))], 200_000.0);
    late.blocks.pop();
    late.extents.pop();
    let out = combined(&silent, &late);
    assert_eq!(out.blocks.len(), 4, "{:?}", out.blocks);
    assert_eq!(out.extents[2], ext(41_000.0, 60_000.0, 200_000.0));
    let Body::Csw { pause, .. } = out.blocks[2].body else { unreachable!() };
    assert_eq!(pause, 3175, "140,000 samples at 44.1 kHz");

    // An overrun is the donor's reading of the tail of the block in front, which the kept reading
    // read to its own end: it comes only behind that block taken from the donor.
    let mut overrun = donor(190_000.0);
    overrun.findings.push(Finding::Overrun { block: 2 });
    assert_eq!(combined(&silent, &overrun).blocks, silent.blocks, "an overrun");

    // Nothing moves for a recording past the next block's start, where the segment held a
    // block whose checksum holds, or where it heard signal and played no pause.
    assert_eq!(combined(&silent, &donor(205_000.0)).blocks, silent.blocks, "past the next block");
    let proved = tape(
        vec![(standard(checksummed(vec![0xFF, 9, 9, 8])), ext(40_500.0, 52_000.0, 190_000.0))],
        200_000.0,
    );
    assert_eq!(combined(&proved, &donor(190_000.0)).blocks, proved.blocks, "a block that proves itself");
    let mut heard = tape(vec![(bad.clone(), ext(40_500.0, 190_000.0, 190_000.0))], 200_000.0);
    heard.extents[1].end = 40_000.0;
    if let Body::Standard { pause, .. } = &mut heard.blocks[1].body {
        *pause = 0;
    }
    assert_eq!(combined(&heard, &donor(190_000.0)).blocks, heard.blocks, "no silence");
}

#[test]
fn a_block_both_channels_read_alike_outvotes_the_mixs_other_reading() {
    let channels = |left: &Decoded, right: &Decoded| {
        [(Source::Channel(Channel::Left), left.clone()), (Source::Channel(Channel::Right), right.clone())]
    };
    let vote = |base: &Decoded, left: &Decoded, right: &Decoded| {
        let donors = channels(left, right);
        combined(base, &donors.iter().map(|(s, d)| (*s, d)).collect::<Vec<_>>())
    };
    // The mix reads bit 6 of two spaces in the header's name as a 1: "`", the checksum holding.
    let tape = program("MACHINE", &[1, 2, 3, 4]);
    let misread = flipped(&tape, 0, &[10, 11], 0x40);
    let got = vote(&laid(misread.clone(), 0.0), &laid(tape.clone(), 2.0), &laid(tape.clone(), -2.0));
    assert_eq!(datas(&got.blocks), datas(&tape));
    assert_eq!(got.findings, [Finding::BothChannels { block: 0 }]);
    // Not where the channels differ from each other, or one reads nothing whole there.
    let other = flipped(&tape, 0, &[3, 4], 0x01);
    let broken = flipped(&tape, 0, &[3], 0x01);
    for right in [other, broken] {
        let got = vote(&laid(misread.clone(), 0.0), &laid(tape.clone(), 0.0), &laid(right, 0.0));
        assert_eq!(datas(&got.blocks), datas(&misread));
        assert!(got.findings.is_empty());
    }
    // A block is met at its own place: the pause of the block before it, running 20 samples
    // into it in one channel, does not make that block the one to compare.
    let leg = flipped(&tape, 1, &[2, 3], 0x04);
    let mut right = laid(tape.clone(), 0.0);
    right.extents[0].end += 20.0;
    let got = vote(&laid(leg, 0.0), &laid(tape.clone(), 0.0), &right);
    assert_eq!(datas(&got.blocks), datas(&tape));
    assert_eq!(got.findings, [Finding::BothChannels { block: 1 }]);
}

#[test]
fn runs_of_one_byte_that_check_out_name_no_incumbent() {
    // The left channel reads the pilots and both headers as runs of 0xFF, cut into blocks of an
    // even length, which check out, and the code block a bit out, its checksum holding by
    // chance. The mix reads both programs whole.
    let whole = [program("3D", &[1, 2, 3, 4]), program("TANX", &(0..200u8).collect::<Vec<u8>>())].concat();
    let slipped = standard(checksummed((0..201u8).map(|k| k.wrapping_mul(13) | 0x80).collect()));
    let scraps = [vec![standard(vec![0xFF; 6]); 7], vec![slipped]].concat();
    assert_eq!(chosen(&whole, &scraps, &whole), 0);
    assert!(shape(&scraps) < shape(&whole));
}

/// A header-shaped block declaring `len` bytes for the next, with its checksum good or spoiled.
fn fragment_header(len: usize, checks: bool) -> Block {
    let mut h = vec![0x00, 0x03];
    h.extend(b"fragment  ");
    h.extend((len as u16).to_le_bytes());
    h.extend([0x00, 0x80, 0x00, 0x80]);
    let mut h = checksummed(h);
    if !checks {
        h[1] ^= 0x01;
    }
    standard(h)
}

#[test]
fn two_fragments_that_both_fail_pair_nothing_in_the_shape() {
    // The tracked baseline reads a long block out of step and in fragments, cut at its runs of
    // 1 bits: among them one that checks out by chance, and a 19-byte fragment under a 0x00 byte
    // followed by one as long as its bytes 12 and 13 say, both failing.
    let whole = [program("LONG", &[1, 2, 3, 4]), vec![lone_block(300)]].concat();
    let mut broken = lone_block(30);
    if let Body::Standard { data, .. } = &mut broken.body {
        data[5] ^= 0x10;
    }
    let fragments =
        [program("LONG", &[1, 2, 3, 4]), vec![lone_block(99), fragment_header(30, false), broken.clone()]]
            .concat();
    assert!(shape(&fragments) < shape(&whole), "{:?} {:?}", shape(&fragments), shape(&whole));
    assert_eq!(select(&[&fragments, &whole]), 1);
    // A one-bit slip lies in the header or in its block: the other checks out, and the pair
    // still counts.
    let slipped = [fragment_header(30, false), lone_block(30)];
    let spoiled = [fragment_header(30, true), broken];
    assert_eq!((shape(&slipped).0, shape(&spoiled).0), (2, 2));
    assert_eq!(shape(&fragments[4..]).0, 0);
}

#[test]
fn a_block_enters_over_a_failed_reading_of_it_only_where_the_checksum_tells_the_two_apart() {
    // The zero line reads a long block in step with the tracked baseline but fails its checksum:
    // whether they part at one byte, a burst of them, two places whose differences do not cancel, or
    // the failed reading slips from one byte on, the tracked baseline's checksum holds and wins.
    let a = program("LONG", &(0..2000u32).map(|k| (k * 13 + 1) as u8).collect::<Vec<u8>>());
    let tracked = Source::Baseline(Baseline::Tracked);
    for failed in [
        flipped(&a, 1, &[700], 0x01),
        flipped(&a, 1, &[700, 701, 702], 0x01),
        flipped(&flipped(&a, 1, &[300], 0x20), 1, &[1200], 0x04),
        flipped(&a, 1, &(1500..1991).collect::<Vec<usize>>(), 0x55),
    ] {
        let got = combined(&laid(failed, 0.0), &[(tracked, &laid(a.clone(), 0.0))]);
        assert_eq!(datas(&got.blocks), datas(&a));
    }
    // Where they part at two places by the same bit, the tracked baseline's checksum may hold despite being
    // wrong twice, here at 300 and 1200, where the failed reading has them right; with the failed
    // reading also slipping at 1900, the checksum cannot tell the two apart and the failure stands.
    let damaged = flipped(&a, 1, &[300, 1200], 0x20);
    let failed = laid(flipped(&a, 1, &(1900..1991).collect::<Vec<usize>>(), 0x55), 0.0);
    let got = combined(&failed, &[(tracked, &laid(damaged, 0.0))]);
    assert_eq!(got.blocks, failed.blocks);
}

#[test]
fn a_reading_that_checks_out_against_a_failed_one_parting_twice_is_not_kept_for_it() {
    // As the merge above: the tracked baseline holds by bit 5 wrong at 300 and 1200, the zero line fails
    // and slips at 1900, and both read every other block alike. The selection keeps the zero line here,
    // and the tracked baseline only where the checksum tells the two apart.
    let a = program("LONG", &(0..2000u32).map(|k| (k * 13 + 1) as u8).collect::<Vec<u8>>());
    let tape = [a.clone(), program("NEXT", &[1, 2, 3])].concat();
    let damaged = laid(flipped(&tape, 1, &[300, 1200], 0x20), 0.0);
    let failed = laid(flipped(&tape, 1, &(1900..1991).collect::<Vec<usize>>(), 0x55), 0.0);
    assert_eq!(select(&[&failed.blocks[..], &damaged.blocks[..]]), 1);
    assert_eq!(select_reading(&[Some(&failed), Some(&damaged)]), 0);
    let once = laid(flipped(&tape, 1, &[700], 0x01), 0.0);
    assert_eq!(select_reading(&[Some(&once), Some(&laid(tape.clone(), 0.0))]), 1);
    let twice = laid(flipped(&flipped(&tape, 1, &[300], 0x20), 1, &[1200], 0x04), 0.0);
    assert_eq!(select_reading(&[Some(&twice), Some(&laid(tape.clone(), 0.0))]), 1);
    assert_eq!(select_reading(&[None, Some(&damaged)]), 1);
}

/// A reading of no block at all, `pilot` where it heard a pilot the ROM locks on.
fn nothing_read(pilot: bool) -> Decoded {
    let pilot = if pilot { PilotHeard::Whole } else { PilotHeard::None };
    Decoded { findings: vec![Finding::NoBlock { ms: 9000, pulses: 9000, pilot }], ..laid(Vec::new(), 0.0) }
}

#[test]
fn a_reading_of_no_block_at_all_is_not_kept_over_one_that_read_a_block_however_it_failed() {
    // A worn tape: the zero line, whose short lobes no longer cross, reads no block at all, and
    // the tracked baseline reads the header with its checksum wrong. Kept, the zero line would drop the
    // header and all that is said of it, since the merge takes nothing a donor failed to read.
    let failed = laid(flipped(&program("A", &[1, 2, 3, 4]), 0, &[3], 0x01)[..1].to_vec(), 0.0);
    assert_eq!(select_reading(&[Some(&nothing_read(true)), Some(&failed)]), 1);
    // Where none read one, the first that did not fail.
    assert_eq!(select_reading(&[None, Some(&nothing_read(false)), Some(&nothing_read(true))]), 1);
    assert_eq!(select_reading(&[None, None]), 0);
}

#[test]
fn a_recording_no_reading_reads_a_block_of_holds_a_pilot_any_of_them_heard() {
    let got = combined(&nothing_read(false), &[(Source::Baseline(Baseline::Tracked), &nothing_read(true))]);
    assert_eq!(got.findings, [Finding::NoBlock { ms: 9000, pulses: 9000, pilot: PilotHeard::Whole }]);
    // A block put in leaves the segment before it a lead-in.
    let a = program("A", &[1, 2, 3, 4]);
    let got = combined(&nothing_read(false), &[(Source::BandPass, &laid(a.clone(), 44_100.0))]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert!(got.findings.contains(&Finding::LeadIn { ms: 1000, pulses: 9000 }), "{:?}", got.findings);
    assert!(!got.findings.iter().any(|f| matches!(f, Finding::NoBlock { .. })), "{:?}", got.findings);
}

#[test]
fn a_block_whose_last_byte_was_filled_out_proves_nothing_where_the_0s_complete_its_checksum() {
    // A reading stops five bits into the checksum byte of a block it read one bit wrong, and the
    // 0s the decode fills the byte out with make up for that bit: the checksum holds, by bits
    // that were never read.
    let a = program("A", &(0..200u8).map(|k| k.wrapping_mul(7).wrapping_add(3)).collect::<Vec<u8>>());
    let tape = [a.clone(), program("NEXT", &[1, 2, 3])].concat();
    let Body::Standard { data, .. } = &tape[1].body else { unreachable!() };
    let unread = data[data.len() - 1] & 0x07;
    assert_ne!(unread, 0, "the 0s must differ from the bits they stand for");
    let mut filled = laid(flipped(&tape, 1, &[7], unread), 0.0);
    if let Body::Standard { data, .. } = &mut filled.blocks[1].body {
        *data.last_mut().unwrap() &= 0xF8;
        assert!(data.iter().fold(0, |x, &d| x ^ d) == 0, "the checksum holds by the 0s");
    }
    filled.findings = vec![Finding::PartialFinalByte { block: 1, used_bits: 5, completes: true }];
    let failed = laid(flipped(&tape, 1, &[50], 0x01), 0.0);

    // Not put over a reading that fails there.
    let got = combined(&failed, &[(Source::Baseline(Baseline::Tracked), &filled)]);
    assert_eq!(got.blocks, failed.blocks);
    // Not kept for it: the two weigh alike, and the first prevails.
    assert_eq!(select_reading(&[Some(&failed), Some(&filled)]), 0);
    // Read again byte by byte where it was kept, its filled-out byte no vote.
    let wrong_at = |at: &[usize]| laid(flipped(&tape, 1, at, 0x10), 0.0);
    let mut base = filled.clone();
    vote(&mut base, &[&filled, &wrong_at(&[60]), &wrong_at(&[90]), &wrong_at(&[120])]);
    assert_eq!(datas(&base.blocks), datas(&tape));
    assert_eq!(base.findings, [Finding::Voted { block: 1, readings: 4 }]);
}

#[test]
fn a_header_another_reading_proves_brings_in_the_block_at_the_length_it_asks() {
    // The kept reading read the header a bit late, its checksum holding, and cut the block behind
    // at the length the shifted header asks; another reads both right. The header enters as one in
    // every field, and the block answering it goes in over the cut one, read again at the header's length.
    let a = program("ARCHIVE", &(0..144u8).map(|k| k.wrapping_mul(37).wrapping_add(11)).collect::<Vec<u8>>());
    let header = datas(&a)[0].clone();
    let shifted: Vec<u8> =
        (0..header.len()).map(|i| header[i] << 1 | header.get(i + 1).map_or(0, |n| n >> 7)).collect();
    let cut = datas(&a)[1][..34].to_vec();
    let late = laid(vec![standard(shifted.clone()), standard(cut)], 0.0);
    assert_eq!(tapeti_decode::proof::of(&shifted), tapeti_decode::proof::Proof::Trivial);
    let got = combined(&late, &[(Source::Baseline(Baseline::Tracked), &laid(a.clone(), 0.0))]);
    assert_eq!(datas(&got.blocks), datas(&a), "{:?}", got.findings);
}

#[test]
fn a_header_read_with_its_stray_zero_takes_the_place_of_one_whose_zero_ran_on() {
    // The zero line reads a copier's header through a bit whose halves no saver writes, with its
    // stray 0x00 behind as an overrun kept as raw signal; the tracked baseline reads the same header with no
    // such bit, the zero inside its block, and ranks higher, so it comes with the zero, leaving no raw stub.
    let a = program("COPIED", &(0..64u8).collect::<Vec<u8>>());
    let mut zero = laid(a.clone(), 0.0);
    zero.extents[0] = Extent { start: 0.0, signal_end: 89_000.0, end: 89_100.0 };
    zero.blocks.insert(
        1,
        Block::new(Body::Csw {
            pause: 0,
            sample_rate: 44100,
            compression: 1,
            pulse_count: 26,
            data: vec![9; 26],
        }),
    );
    zero.extents.insert(1, Extent { start: 89_100.0, signal_end: 89_400.0, end: 100_000.0 });
    zero.findings = vec![
        Finding::Asymmetric { block: 0, bits: 1 },
        Finding::RawSignal { block: 1 },
        Finding::Overrun { block: 1 },
    ];
    let mut tracked = laid(a.clone(), 0.0);
    tracked.findings = vec![Finding::StrayZero { block: 0 }];
    let got = combined(&zero, &[(Source::Baseline(Baseline::Tracked), &tracked)]);
    assert_eq!(datas(&got.blocks), datas(&a), "{:?}", got.blocks);
    assert_eq!(got.blocks.len(), 2, "{:?}", got.blocks);
    assert!(got.findings.contains(&Finding::StrayZero { block: 0 }), "{:?}", got.findings);
    assert!(
        !got.findings.iter().any(|f| matches!(f, Finding::Overrun { .. } | Finding::RawSignal { .. })),
        "{:?}",
        got.findings
    );
    // As high, the zero line reading through no asymmetric bit: the tracked baseline read the stray zero
    // into the header's block, and its read takes the overrun's place.
    zero.findings.remove(0);
    let got = combined(&zero, &[(Source::Baseline(Baseline::Tracked), &tracked)]);
    assert_eq!(got.blocks.len(), 2, "{:?}", got.blocks);
    assert!(got.findings.contains(&Finding::StrayZero { block: 0 }), "{:?}", got.findings);
    // With no overrun to take, the same bytes stay the kept reading's.
    let mut plain = laid(a.clone(), 0.0);
    plain.findings = vec![Finding::Asymmetric { block: 0, bits: 1 }];
    let got = combined(&plain, &[(Source::Baseline(Baseline::Tracked), &tracked)]);
    assert_eq!(got.findings, plain.findings);
}

#[test]
fn a_block_read_a_bit_late_gives_way_to_the_read_its_header_answers() {
    // The kept reading read the data block a bit late, its flag 0xFF shifted to 0xFE and checksum
    // holding as a slip does half the time; another reads it right. The ROM loads a block behind a
    // header only under flag 0xFF.
    let a = program("A", &(0..64u8).collect::<Vec<u8>>());
    let right = datas(&a)[1].clone();
    let mut late = right.clone();
    late[0] = 0xFE;
    let n = late.len();
    late[n - 1] = late[..n - 1].iter().fold(0, |x, &d| x ^ d);
    let late_tape = vec![a[0].clone(), standard(late)];
    let left = Source::Channel(Channel::Left);
    let got = combined(&laid(late_tape.clone(), 0.0), &[(left, &laid(a.clone(), 0.0))]);
    assert_eq!(datas(&got.blocks), datas(&a));
    assert_eq!(got.findings, [Finding::FromChannel { block: 1, channel: Channel::Left }]);
    let got = combined(&laid(a.clone(), 0.0), &[(left, &laid(late_tape, 0.0))]);
    assert_eq!(got.blocks, a);
    assert!(got.findings.is_empty(), "{:?}", got.findings);
}

/// The bytes of every block of data, a turbo loader's included.
fn bytes(blocks: &[Block]) -> Vec<Vec<u8>> {
    blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::Standard { data, .. } | Body::Turbo { data, .. } | Body::PureData { data, .. } => {
                Some(data.clone())
            }
            _ => None,
        })
        .collect()
}

/// A turbo loader's block of `data`, as a reader of one writes it.
fn read_block(data: Vec<u8>) -> Block {
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero: 564,
        one: 1129,
        pilot_len: 2000,
        used_bits: 8,
        pause: 1000,
        data,
    })
}

fn turbo_bytes(seed: u8) -> Vec<u8> {
    (0..300u32).map(|i| (i * 37 + 11) as u8 ^ seed).collect()
}

#[test]
fn a_turbo_loaders_block_counts_as_bytes_read_and_the_channel_that_reads_it_is_kept() {
    let a = program("A", &[1, 2, 3, 4]);
    let read = read_block(turbo_bytes(0));
    let with: Vec<Block> = [a.clone(), vec![read.clone()]].concat();
    let raw: Vec<Block> = [a.clone(), vec![raw_signal(400, 0.0, 1000).0]].concat();
    assert_eq!(delivered(&with), (1, 6, 300));
    assert_eq!(delivered(&raw), (1, 6, 0));
    // The same block twice is read once.
    assert_eq!(delivered(&[a.clone(), vec![read.clone(), read.clone()]].concat()), (1, 6, 300));
    // A channel that reads the turbo part is kept over one that leaves it raw signal, and a
    // channel that verifies more bytes, delivering all the other does, over one that reads more.
    assert_eq!(select(&[&raw, &with]), 1);
    let more: Vec<Block> =
        [a.clone(), program("B", &(0..64u8).collect::<Vec<u8>>()), vec![lone_block(8)]].concat();
    assert_eq!(select(&[&with, &more]), 1);
    assert!(shape(&with) > shape(&raw));
}

#[test]
fn a_turbo_loaders_block_enters_over_raw_signal_or_silence_and_never_over_a_checksummed_block() {
    let a = program("A", &[1, 2, 3, 4]);
    let b = program("B", &[5, 6, 7, 8]);
    let read = read_block(turbo_bytes(0));
    let whole: Vec<Block> = [a.clone(), vec![read.clone()], b.clone()].concat();
    let donor = laid(whole.clone(), 0.0);
    // Over raw signal at its place.
    let mut raw = laid([a.clone(), vec![raw_signal(400, 0.0, 1000).0], b.clone()].concat(), 0.0);
    raw.extents[2] = donor.extents[2];
    let got = combined(&raw, &[(Source::Channel(Channel::Left), &donor)]);
    assert_eq!(bytes(&got.blocks), bytes(&whole), "{:?}", got.findings);
    assert_eq!(got.findings, [Finding::FromChannel { block: 2, channel: Channel::Left }]);
    // Over silence heard there: the pause of the block in front.
    let mut silent = laid([a.clone(), b.clone()].concat(), 0.0);
    silent.extents[1].end += 100_000.0;
    silent.extents[2].start += 100_000.0;
    silent.extents[2].end += 100_000.0;
    silent.extents[2].signal_end += 100_000.0;
    silent.extents[3].start += 100_000.0;
    silent.extents[3].end += 100_000.0;
    silent.extents[3].signal_end += 100_000.0;
    let got = combined(&silent, &[(Source::Baseline(Baseline::Tracked), &donor)]);
    assert_eq!(bytes(&got.blocks), bytes(&whole), "{:?}", got.findings);
    assert!(
        got.findings.contains(&Finding::FromBaseline { block: 2, baseline: Baseline::Tracked }),
        "{:?}",
        got.findings
    );
    // Never over a block that checks out at its place, which displaces it in turn.
    let proven: Vec<Block> = [a.clone(), vec![lone_block(298)], b.clone()].concat();
    let got = combined(&laid(proven.clone(), 0.0), &[(Source::Channel(Channel::Right), &donor)]);
    assert_eq!(bytes(&got.blocks), bytes(&proven));
    assert!(got.findings.is_empty(), "{:?}", got.findings);
    let got = combined(&donor, &[(Source::Channel(Channel::Right), &laid(proven.clone(), 0.0))]);
    assert_eq!(bytes(&got.blocks), bytes(&proven), "{:?}", got.findings);
    assert_eq!(got.findings, [Finding::FromChannel { block: 2, channel: Channel::Right }]);
    // Over a ROM reading of the same segment that proves nothing: the bits read as 0s.
    let zeros = standard(vec![0; 300]);
    let got = combined(
        &laid([a.clone(), vec![zeros], b.clone()].concat(), 0.0),
        &[(Source::Channel(Channel::Left), &donor)],
    );
    assert_eq!(bytes(&got.blocks), bytes(&whole), "{:?}", got.findings);
}

#[test]
fn turbo_readings_tie_by_how_many_read_alike_and_the_rest_is_voted_byte_by_byte() {
    let a = program("A", &[1, 2, 3, 4]);
    let tape: Vec<Block> = [a.clone(), vec![read_block(turbo_bytes(0))]].concat();
    let other: Vec<Block> = [a.clone(), vec![read_block(turbo_bytes(0x40))]].concat();
    let left = laid(tape.clone(), 2.0);
    let right = laid(tape.clone(), -2.0);
    // Two channels alike outvote the mix's reading.
    let got = combined(
        &laid(other.clone(), 0.0),
        &[(Source::Channel(Channel::Left), &left), (Source::Channel(Channel::Right), &right)],
    );
    assert_eq!(bytes(&got.blocks), bytes(&tape));
    assert_eq!(got.findings, [Finding::BothChannels { block: 2 }]);
    // One channel alone does not: the reading kept prevails.
    let got = combined(&laid(other.clone(), 0.0), &[(Source::Channel(Channel::Left), &left)]);
    assert_eq!(bytes(&got.blocks), bytes(&other));
    assert!(got.findings.is_empty(), "{:?}", got.findings);
    // Three readings each wrong in one byte of their own: the majority of each byte is taken.
    let wrong = |at: usize| {
        let mut d = turbo_bytes(0);
        d[at] ^= 0x10;
        laid([a.clone(), vec![read_block(d)]].concat(), 0.0)
    };
    let (mix, l, r) = (wrong(5), wrong(9), wrong(200));
    let mut base = mix.clone();
    vote(&mut base, &[&mix, &l, &r]);
    assert_eq!(bytes(&base.blocks), bytes(&tape));
    assert_eq!(base.findings, [Finding::Voted { block: 2, readings: 3 }]);
    // Two readings cannot vote.
    let mut base = mix.clone();
    vote(&mut base, &[&mix, &l]);
    assert_eq!(bytes(&base.blocks), bytes(&mix.blocks));
}

/// A block as the Paul Owens Protection System's saver writes one: the flag `0x98`, 300 bytes
/// from `seed`, the ROM's checksum.
fn owens_bytes(seed: u8) -> Vec<u8> {
    let mut d = vec![0x98];
    d.extend((0..300u32).map(|i| (i * 37 + 11) as u8 ^ seed));
    checksummed(d)
}

/// A reading of `blocks`, each turbo block among them read by Paul Owens' loader, whose blocks
/// end in the ROM's checksum.
fn read_by_owens(blocks: Vec<Block>, at: f64) -> Decoded {
    let mut d = laid(blocks, at);
    for i in 0..d.blocks.len() {
        if let Body::Turbo { data, .. } = &d.blocks[i].body {
            let checked = Some(data.iter().fold(0, |x, &b| x ^ b) == 0);
            d.findings.push(Finding::ReadBy { block: i, loader: Loader::PaulOwens, checked });
        }
    }
    d
}

#[test]
fn a_turbo_block_that_carries_the_roms_checksum_stands_by_it() {
    let a = program("A", &[1, 2, 3, 4]);
    let data = owens_bytes(0);
    let owens = |d: Vec<u8>| Block::new(Loader::PaulOwens.block(d, 2000, 8));
    let tape: Vec<Block> = [a.clone(), vec![owens(data.clone())]].concat();
    let own = read_by_owens(tape.clone(), 0.0);
    let right = Source::Channel(Channel::Right);
    // Weighed as the standard block its bytes are: a reading that reads it is kept over one
    // that leaves raw signal, and ties with the ROM's reading of the same bytes, the first kept.
    let raw = laid([a.clone(), vec![raw_signal(400, 0.0, 1000).0]].concat(), 0.0);
    let rom = laid([a.clone(), vec![standard(data.clone())]].concat(), 0.0);
    assert_eq!(select_reading(&[Some(&raw), Some(&own)]), 1);
    assert_eq!(select_reading(&[Some(&rom), Some(&own)]), 0);
    assert_eq!(select_reading(&[Some(&own), Some(&rom)]), 0);
    // In the merge it ranks at its proof: the ROM's reading of its very bytes, which never saw
    // the loader named, gives way to it, and it gives way to no such reading.
    let got = combined(&rom, &[(right, &own)]);
    assert!(matches!(got.blocks[2].body, Body::Turbo { pause: 1000, .. }), "{:?}", got.blocks[2].body);
    assert_eq!(bytes(&got.blocks), bytes(&tape));
    assert_eq!(
        got.findings,
        [
            Finding::ReadBy { block: 2, loader: Loader::PaulOwens, checked: Some(true) },
            Finding::FromChannel { block: 2, channel: Channel::Right }
        ]
    );
    let got = combined(&own, &[(right, &rom)]);
    assert!(matches!(got.blocks[2].body, Body::Turbo { .. }));
    assert_eq!(got.findings, [Finding::ReadBy { block: 2, loader: Loader::PaulOwens, checked: Some(true) }]);
    // Nor to a standard block of other bytes that checks out at its place: at one rank, the
    // reading kept stands.
    let other = laid([a.clone(), vec![lone_block(301)]].concat(), 0.0);
    let got = combined(&own, &[(right, &other)]);
    assert_eq!(bytes(&got.blocks), bytes(&tape), "{:?}", got.findings);
    // Where its checksum fails it stands as read, under any block that checks out: the loader's
    // own reading whose checksum holds, or the ROM's of other bytes.
    let mut bad = data.clone();
    bad[5] ^= 0x10;
    let failed = read_by_owens([a.clone(), vec![owens(bad)]].concat(), 0.0);
    let got = combined(&failed, &[(right, &own)]);
    assert_eq!(bytes(&got.blocks), bytes(&tape), "{:?}", got.findings);
    assert!(
        got.findings.contains(&Finding::FromChannel { block: 2, channel: Channel::Right }),
        "{:?}",
        got.findings
    );
    let got = combined(&failed, &[(right, &other)]);
    assert_eq!(bytes(&got.blocks), bytes(&other.blocks), "{:?}", got.findings);
    // Voted on only where its checksum fails, to bytes whose checksum holds.
    let wrong = |at: usize| {
        let mut d = data.clone();
        d[at] ^= 0x10;
        read_by_owens([a.clone(), vec![owens(d)]].concat(), 0.0)
    };
    let (mix, l, r) = (wrong(5), wrong(9), wrong(200));
    let mut base = mix.clone();
    vote(&mut base, &[&mix, &l, &r]);
    assert_eq!(bytes(&base.blocks), bytes(&tape));
    assert_eq!(
        base.findings,
        [
            Finding::ReadBy { block: 2, loader: Loader::PaulOwens, checked: Some(true) },
            Finding::Voted { block: 2, readings: 3 }
        ]
    );
    let others = read_by_owens([a.clone(), vec![owens(owens_bytes(0x40))]].concat(), 0.0);
    let mut base = own.clone();
    vote(&mut base, &[&others, &others, &others]);
    assert_eq!(bytes(&base.blocks), bytes(&tape));
    assert_eq!(base.findings, own.findings);
}

/// A part a loader reads as one, written as a group named `name`: a train of two bursts behind
/// clicks and an end pair, a marker, then `data` as pure data with the pause. The data block is
/// the part's seventh block.
fn part_blocks(name: &str, data: Vec<u8>) -> Vec<Block> {
    let tone = || Block::new(Body::PureTone { pulse_len: 2168, count: 216 });
    let pulses = |p: &[u16]| Block::new(Body::PulseSeq { pulses: p.to_vec() });
    vec![
        Block::new(Body::GroupStart { name: name.into() }),
        tone(),
        pulses(&[715, 715]),
        tone(),
        pulses(&[3153, 3153]),
        pulses(&[1129, 1129, 1129, 1129, 1129, 1129, 564, 564, 1129, 1129, 564, 564]),
        Block::new(Body::PureData { zero: 564, one: 1129, used_bits: 8, pause: 1000, data }),
        Block::new(Body::GroupEnd),
    ]
}

/// A reading of `blocks`, each pure data block among them read by a loader whose own check says
/// `checked` of it. The merge and the selection read the finding, not the loader, so which loader
/// is named does not matter here.
fn read_part(blocks: Vec<Block>, at: f64, checked: Option<bool>) -> Decoded {
    let mut d = laid(blocks, at);
    for i in 0..d.blocks.len() {
        if matches!(d.blocks[i].body, Body::PureData { .. }) {
            d.findings.push(Finding::ReadBy { block: i, loader: Loader::Alkatraz, checked });
            if checked == Some(false) {
                d.findings.push(Finding::BadChecksum { block: i });
            }
        }
    }
    d
}

#[test]
fn a_parts_bytes_count_as_read_and_as_verified_where_its_loaders_check_holds() {
    let a = program("A", &[1, 2, 3, 4]);
    let data = checksummed(turbo_bytes(0));
    let with: Vec<Block> = [a.clone(), part_blocks("SpeedLock 1 block 1", data.clone())].concat();
    // Weighed by the bytes alone, the part's data is read; a reading that holds it is kept over
    // one that leaves raw signal.
    assert_eq!(delivered(&with), (1, 6, 301));
    let raw = laid([a.clone(), vec![raw_signal(400, 0.0, 1000).0]].concat(), 0.0);
    let unchecked = read_part(with.clone(), 0.0, None);
    assert_eq!(select_reading(&[Some(&raw), Some(&unchecked)]), 1);
    // Where the loader's check holds, the data is verified, which a reading whose check fails
    // or that makes none cannot match.
    let checked = read_part(with.clone(), 0.0, Some(true));
    let failed = read_part(with.clone(), 0.0, Some(false));
    assert_eq!(select_reading(&[Some(&unchecked), Some(&checked)]), 1);
    assert_eq!(select_reading(&[Some(&checked), Some(&unchecked)]), 0);
    assert_eq!(select_reading(&[Some(&failed), Some(&checked)]), 1);
    // A short block's check proves less: under 64 bytes it is neither verified nor read.
    let short: Vec<Block> =
        [a.clone(), part_blocks("SpeedLock 1 block 1", checksummed(vec![7; 20]))].concat();
    assert_eq!(select_reading(&[Some(&read_part(short.clone(), 0.0, Some(true))), Some(&checked)]), 1);
}

#[test]
fn a_part_enters_the_merge_whole_and_is_never_cut() {
    let a = program("A", &[1, 2, 3, 4]);
    let b = program("B", &[5, 6, 7, 8]);
    let data = checksummed(turbo_bytes(0));
    let whole: Vec<Block> = [a.clone(), part_blocks("SpeedLock 1 block 1", data.clone()), b.clone()].concat();
    let donor = read_part(whole.clone(), 0.0, Some(true));
    let left = Source::Channel(Channel::Left);
    // Over raw signal at its place the part enters whole, its framing with its data, and the
    // pause the raw signal played goes on its last block that plays one.
    let mut base = laid([a.clone(), vec![raw_signal(400, 0.0, 1000).0], b.clone()].concat(), 0.0);
    base.extents[2] = Extent { start: 200_000.0, signal_end: 990_000.0, end: 1_000_000.0 };
    for k in 3..5 {
        let start = 1_000_000.0 + (k - 3) as f64 * 100_000.0;
        base.extents[k] = Extent { start, signal_end: start + 90_000.0, end: start + 100_000.0 };
    }
    base.findings.push(Finding::RawSignal { block: 2 });
    let got = combined(&base, &[(left, &donor)]);
    assert_eq!(got.blocks.len(), whole.len(), "{:?}", got.blocks);
    assert_eq!(bytes(&got.blocks), bytes(&whole));
    assert!(matches!(got.blocks[2].body, Body::GroupStart { .. }));
    assert!(matches!(got.blocks[9].body, Body::GroupEnd));
    assert!(matches!(got.blocks[8].body, Body::PureData { pause: 227, .. }), "{:?}", got.blocks[8].body);
    assert_eq!(
        got.findings,
        [
            Finding::ReadBy { block: 8, loader: Loader::Alkatraz, checked: Some(true) },
            Finding::FromChannel { block: 8, channel: Channel::Left }
        ]
    );
    // A standard block another reading proves over the part's data is ranked against the whole
    // part: at one rank the part stands, and where it ranks higher it takes the part's place
    // whole, framing and all, since a part is never cut.
    let mut other = laid([a.clone(), vec![lone_block(300)], b.clone()].concat(), 0.0);
    other.extents[2] = donor.extents[8];
    for k in 3..5 {
        other.extents[k] = donor.extents[k + 7];
    }
    let got = combined(&donor, &[(left, &other)]);
    assert_eq!(bytes(&got.blocks), bytes(&whole), "{:?}", got.findings);
    assert!(got.findings.iter().all(|f| !matches!(f, Finding::FromChannel { .. })), "{:?}", got.findings);
    let weak: Vec<Block> = [
        a.clone(),
        part_blocks("SpeedLock 1 block 1", checksummed(turbo_bytes(0)[..40].to_vec())),
        b.clone(),
    ]
    .concat();
    let got = combined(&read_part(weak, 0.0, Some(true)), &[(left, &other)]);
    assert_eq!(bytes(&got.blocks), bytes(&other.blocks), "{:?}", got.findings);
    assert_eq!(got.blocks.len(), 5);
    assert!(got.blocks.iter().all(|b| !matches!(b.body, Body::GroupStart { .. } | Body::GroupEnd)));
}

#[test]
fn a_part_both_readings_hold_is_merged_block_of_data_by_block_of_data() {
    let a = program("A", &[1, 2, 3, 4]);
    let data = checksummed(turbo_bytes(0));
    let mut bad = data.clone();
    bad[5] ^= 0x10;
    let part = |d: Vec<u8>| [a.clone(), part_blocks("SpeedLock 1 block 1", d)].concat();
    let base = read_part(part(bad), 0.0, Some(false));
    let donor = read_part(part(data.clone()), 0.0, Some(true));
    let right = Source::Channel(Channel::Right);
    // The donor's data block takes the place of the base's inside the group, which stays whole.
    let got = combined(&base, &[(right, &donor)]);
    assert_eq!(bytes(&got.blocks), bytes(&donor.blocks));
    assert_eq!(got.blocks.len(), donor.blocks.len());
    assert!(matches!(got.blocks[2].body, Body::GroupStart { .. }));
    assert!(matches!(got.blocks[9].body, Body::GroupEnd));
    assert_eq!(
        got.findings,
        [
            Finding::ReadBy { block: 8, loader: Loader::Alkatraz, checked: Some(true) },
            Finding::FromChannel { block: 8, channel: Channel::Right }
        ]
    );
    // At one rank the base's stands, as any block's does.
    let other = read_part(part(checksummed(turbo_bytes(0x40))), 0.0, Some(true));
    let got = combined(&donor, &[(right, &other)]);
    assert_eq!(got.blocks, donor.blocks);
    assert_eq!(got.findings, donor.findings);
    // A block of data no reading's check holds is voted on byte by byte, as a turbo block is.
    let wrong = |at: usize| {
        let mut d = turbo_bytes(0);
        d[at] ^= 0x10;
        read_part(part(d), 0.0, None)
    };
    let (mix, l, r) = (wrong(5), wrong(9), wrong(200));
    let mut voted = mix.clone();
    vote(&mut voted, &[&mix, &l, &r]);
    assert_eq!(bytes(&voted.blocks), bytes(&part(turbo_bytes(0))));
    assert_eq!(
        voted.findings,
        [
            Finding::ReadBy { block: 8, loader: Loader::Alkatraz, checked: None },
            Finding::Voted { block: 8, readings: 3 }
        ]
    );
}

#[test]
fn a_block_of_data_read_split_where_a_lobe_was_lost_ranks_below_one_read_whole() {
    // A split that makes a check hold may do so by chance, on a block that failed for another
    // reason, so where two readings hold at one place the one read whole stands; over a reading
    // whose check fails, the split one still comes in.
    let a = program("A", &[1, 2, 3, 4]);
    let part = |d: Vec<u8>| [a.clone(), part_blocks("SpeedLock 1 block 1", d)].concat();
    let split = |d: Vec<u8>| {
        let mut r = read_part(part(d), 0.0, Some(true));
        r.findings.push(Finding::LostLobe { block: 8 });
        r
    };
    let whole = read_part(part(checksummed(turbo_bytes(0))), 0.0, Some(true));
    let chance = split(checksummed(turbo_bytes(0x40)));
    let right = Source::Channel(Channel::Right);
    let got = combined(&chance, &[(right, &whole)]);
    assert_eq!(bytes(&got.blocks), bytes(&whole.blocks), "{:?}", got.findings);
    let got = combined(&whole, &[(right, &chance)]);
    assert_eq!(got.blocks, whole.blocks);
    let mut bad = checksummed(turbo_bytes(0));
    bad[5] ^= 0x10;
    let failed = read_part(part(bad), 0.0, Some(false));
    let repaired = split(checksummed(turbo_bytes(0)));
    let got = combined(&failed, &[(right, &repaired)]);
    assert_eq!(bytes(&got.blocks), bytes(&repaired.blocks), "{:?}", got.findings);
}

#[test]
fn the_parts_of_a_merged_decode_are_named_as_one_decode_s() {
    // The base read the first part and kept the second as raw signal; the donor named its
    // second part as a chaining reading of it alone would. Merged, both are the tape's version
    // and numbered in order.
    let a = program("A", &[1, 2, 3, 4]);
    let first = part_blocks("SpeedLock 1 block 1", checksummed(turbo_bytes(0)));
    let second = part_blocks("SpeedLock 2 block 1", checksummed(turbo_bytes(0x40)));
    let mut base =
        read_part([a.clone(), first.clone(), vec![raw_signal(400, 0.0, 1000).0]].concat(), 0.0, Some(true));
    base.extents[10] = Extent { start: 1_000_000.0, signal_end: 1_790_000.0, end: 1_800_000.0 };
    base.findings.push(Finding::RawSignal { block: 10 });
    let donor = read_part([a, first, second].concat(), 0.0, Some(true));
    let got = combined(&base, &[(Source::Channel(Channel::Left), &donor)]);
    let names: Vec<&str> = got
        .blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::GroupStart { name } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["SpeedLock 2 block 1", "SpeedLock 2 block 2"], "{:?}", got.findings);
}

// ---- a SpeedLock tape on two channels ----------------------------------------------------

/// The SpeedLock 2 sample tape: a BASIC loader carrying its texts (block 2), Block 1 (block 13),
/// and Block 2's chain of a screen (25), 513 bytes (27) and 257 bytes (29) behind mid-syncs.
fn speedlock_tape() -> Vec<Block> {
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (SpeedLock 2).tzx").unwrap();
    tapeti_core::parser::parse_tzx(&bytes).unwrap().blocks
}

/// The bytes of `blocks`' standard blocks, then of their blocks of data, and the names of their
/// groups.
type Read = (Vec<Vec<u8>>, Vec<Vec<u8>>, Vec<String>);

fn read_of(blocks: &[Block]) -> Read {
    let mut read: Read = (Vec::new(), Vec::new(), Vec::new());
    for b in blocks {
        match &b.body {
            Body::Standard { data, .. } => read.0.push(data.clone()),
            Body::PureData { data, .. } => read.1.push(data.clone()),
            Body::GroupStart { name } => read.2.push(name.clone()),
            _ => {}
        }
    }
    read
}

/// What SpeedLock's check said of each block of data `got` holds.
fn speedlock_checks(got: &Decoded) -> Vec<Option<bool>> {
    got.findings
        .iter()
        .filter_map(|f| match f {
            Finding::ReadBy { loader: Loader::SpeedLock, checked, .. } => Some(*checked),
            _ => None,
        })
        .collect()
}

/// `got` reads `tape` whole: every block's bytes, the groups as named, every block of data
/// checked and no problem.
fn speedlock_whole(got: &Decoded, tape: &[Block]) {
    assert_eq!(read_of(&got.blocks), read_of(tape), "{:?}", got.findings);
    assert_eq!(speedlock_checks(got), [Some(true); 4], "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

/// Samples `from` to `to` thousandths into the signal of block `k` of `tape`'s rendering, its
/// pause left out.
fn inside(tape: &[Block], k: usize, from: usize, to: usize) -> std::ops::Range<usize> {
    let mut tape = tape.to_vec();
    if let Body::PureData { pause, .. } = &mut tape[k].body {
        *pause = 0;
    }
    let s = span(&tape, k, render);
    s.start + s.len() * from / 1000..s.start + s.len() * to / 1000
}

#[test]
fn a_speedlock_part_one_channel_loses_is_read_on_the_other() {
    // The left channel loses the BASIC loader, so only the train names SpeedLock there; the right
    // loses Block 2's marker, so it reads no part there and keeps the rest of it as raw signal.
    // Folded, the BASIC comes from the right and the part, whole, from the left.
    let tape = speedlock_tape();
    let x = render(&tape);
    let (mut left, mut right) = (x.clone(), x.clone());
    trash(&mut left, span(&tape, 2, render), 3);
    trash(&mut right, span(&tape, 24, render), 5);
    let wav = stereo_wav(&left, &right);
    let alone = |only| read_of(&decode(&wav, Channels::Only(only)).blocks);
    assert_eq!(alone(Channel::Left).0.len(), 1, "the left reads the header alone");
    assert_eq!(alone(Channel::Right).2.len(), 1, "the right reads Block 1's part alone");
    let got = decode(&wav, Channels::Best);
    speedlock_whole(&got, &tape);
    assert!(
        got.findings.contains(&Finding::FromChannel { block: 1, channel: Channel::Right }),
        "{:?}",
        got.findings
    );
}

#[test]
fn a_sub_block_each_channel_loses_comes_from_the_other() {
    // Each channel reads the chain on with one sub-block failing its check. The left's noise reads a bit
    // too many: noise that loses one moves the mid-sync behind off a byte's end, where the loader
    // misses it too.
    let tape = speedlock_tape();
    let x = render(&tape);
    // The right head 7 samples behind the left: the mix, whose data lobes cancel, holds neither.
    let late: Vec<f32> = std::iter::repeat_n(0.0, 7).chain(x.iter().copied()).collect();
    let (mut left, mut right) = (x.clone(), late);
    let ms2 = |r: std::ops::Range<usize>| r.start..r.start + 88;
    trash(&mut left, ms2(inside(&tape, 27, 500, 1000)), 2);
    trash(&mut right, ms2(inside(&tape, 29, 500, 1000)), 2);
    let wav = stereo_wav(&left, &right);
    for only in [Channel::Mix, Channel::Left, Channel::Right] {
        let alone = decode(&wav, Channels::Only(only));
        assert_ne!(speedlock_checks(&alone), [Some(true); 4], "{only:?} alone: {:?}", alone.findings);
    }
    speedlock_whole(&decode(&wav, Channels::Best), &tape);
}

#[test]
fn a_sub_block_the_kept_reading_s_chain_lacks_enters_behind_it_inside_the_group() {
    // The left loses the mid-sync in front of the 257-byte sub-block, so its chain lacks it: under noise it
    // reads the 513-byte one long, over the noise and the sub-block behind; under a dropout its chain ends
    // there and the rest is raw signal. The right loses the BASIC loader.
    let tape = speedlock_tape();
    let x = render(&tape);
    for dropout in [false, true] {
        let (mut left, mut right) = (x.clone(), x.clone());
        let lost = span(&tape, 28, render);
        if dropout {
            left[lost].fill(0.0);
        } else {
            trash(&mut left, lost, 3);
        }
        trash(&mut right, span(&tape, 2, render), 5);
        let wav = stereo_wav(&left, &right);
        let alone = decode(&wav, Channels::Only(Channel::Left));
        assert_eq!(read_of(&alone.blocks).1.len(), 3, "dropout {dropout}: {:?}", alone.findings);
        let got = decode(&wav, Channels::Best);
        assert_eq!(got.findings[0], Finding::Channel { kept: Channel::Left }, "{:?}", got.findings);
        speedlock_whole(&got, &tape);
        let last = |kind: fn(&Body) -> bool| got.blocks.iter().rposition(|b| kind(&b.body)).unwrap();
        let data = last(|b| matches!(b, Body::PureData { .. }));
        let end = last(|b| matches!(b, Body::GroupEnd));
        assert!(data < end, "dropout {dropout}: {:?}", &got.blocks[data..]);
        let kinds: Vec<_> =
            got.blocks[data - 3..=end].iter().map(|b| std::mem::discriminant(&b.body)).collect();
        let want: Vec<_> = tape[26..=30].iter().map(|b| std::mem::discriminant(&b.body)).collect();
        assert_eq!(kinds, want, "dropout {dropout}: {:?}", &got.blocks[data - 3..=end]);
    }
}

#[test]
fn a_marker_whose_zero_lobes_cancel_in_the_mix_is_read_on_a_channel() {
    // The right head 7 samples behind the left, a 0 bit's half at 44.1 kHz: mixed, the 0 lobes of
    // the marker and the data cancel and no block of data reads, while the ROM blocks and the
    // mid-sync, whose halves are longer, still do; either channel alone reads the tape whole.
    let tape = speedlock_tape();
    let x = render(&tape);
    let late: Vec<f32> = std::iter::repeat_n(0.0, 7).chain(x.iter().copied()).collect();
    let wav = stereo_wav(&x, &late);
    let mixed = read_of(&decode(&wav, Channels::Only(Channel::Mix)).blocks);
    assert_eq!(mixed.0, read_of(&tape).0);
    assert!(mixed.1.iter().all(|d| !read_of(&tape).1.contains(d)), "{:?}", mixed.1);
    let best = decode(&wav, Channels::Best);
    speedlock_whole(&best, &tape);
    assert_eq!(best.findings[0], Finding::Channel { kept: Channel::Left }, "{:?}", best.findings);
}

/// The bits of `data`, each byte's top bit first.
fn bits_of(data: &[u8]) -> Vec<bool> {
    data.iter().flat_map(|&d| (0..8).map(move |b| d & (0x80 >> b) != 0)).collect()
}

/// `bits` as bytes, the last filled out with 0s.
fn bytes_of(bits: &[bool]) -> Vec<u8> {
    bits.chunks(8).map(|c| (0..8).fold(0u8, |v, k| v << 1 | u8::from(c.get(k) == Some(&true)))).collect()
}

/// `blocks` with block `k`'s bytes replaced by `data`.
fn with_data(blocks: &[Block], k: usize, data: Vec<u8>) -> Vec<Block> {
    let mut blocks = blocks.to_vec();
    if let Body::Standard { data: d, .. } = &mut blocks[k].body {
        *d = data;
    }
    blocks
}

/// `base` joined from `readings`, heard by the channels `channels` in order, the first kept.
fn joined_by(base: &Decoded, readings: &[&Decoded], channels: &[Channel]) -> Decoded {
    let mut base = base.clone();
    join(&mut base, readings, Some(Heard { channels, kept: channels[0] }));
    base
}

/// `base` joined from `readings`, each heard by a channel of its own: the mix, the left, the right.
fn joined(base: &Decoded, readings: &[&Decoded]) -> Decoded {
    joined_by(base, readings, &[Channel::Mix, Channel::Left, Channel::Right][..readings.len()])
}

#[test]
fn a_block_each_reading_loses_at_its_own_place_is_joined_from_the_start_of_one_and_the_end_of_another() {
    // A block no header asks for. One reading stops at byte 250, where a lobe was lost; another
    // reads on through a loss at byte 100 to the block's end, three bits short from there. Neither
    // checks out.
    let tape = [program("A", &[1, 2, 3]), vec![lone_block(400)]].concat();
    let data = datas(&tape)[2].clone();
    let mut stopped = laid(with_data(&tape, 2, data[..250].to_vec()), 0.0);
    stopped.findings = vec![
        Finding::BadChecksum { block: 2 },
        Finding::Lost { block: Some(2), pulses: 999, what: Loss::Rest },
    ];
    let mut bits = bits_of(&data);
    bits.drain(805..808);
    let mut slipped = laid(with_data(&tape, 2, bytes_of(&bits)), 0.0);
    slipped.findings = vec![
        Finding::PartialFinalByte { block: 2, used_bits: 5, completes: false },
        Finding::BadChecksum { block: 2 },
    ];
    let got = joined(&stopped, &[&stopped, &slipped]);
    assert_eq!(datas(&got.blocks), datas(&tape));
    assert_eq!(got.findings, [Finding::Joined { block: 2 }]);
    // Stopped at byte 101, the first is in step with the second for 3 bits only: no join.
    let mut early = laid(with_data(&tape, 2, data[..101].to_vec()), 0.0);
    early.findings = stopped.findings.clone();
    assert_eq!(joined(&early, &[&early, &slipped]), early);
}

#[test]
fn a_gap_a_dropout_took_is_filled_from_a_reading_that_read_past_it() {
    // A block a header asks 302 bytes for: one reading lost 37 bits from bit 803 to a dropout and
    // read on behind it, another stopped at byte 140, past the gap. Its start and the first's end
    // hold the block, and the checksum holds.
    let tape = program("A", &(0..300u32).map(|k| (k * 37 + 9) as u8).collect::<Vec<u8>>());
    let data = datas(&tape)[1].clone();
    let mut bits = bits_of(&data);
    bits[803..840].fill(false);
    let mut gapped = laid(with_data(&tape, 1, bytes_of(&bits)), 0.0);
    gapped.findings =
        vec![Finding::BadChecksum { block: 1 }, Finding::Dropout { block: 1, from: 803, bits: 37 }];
    let mut short = laid(with_data(&tape, 1, data[..140].to_vec()), 0.0);
    short.findings =
        vec![Finding::BadChecksum { block: 1 }, Finding::Short { block: 1, expected: 302, read: 140 }];
    let got = joined(&gapped, &[&gapped, &short]);
    assert_eq!(datas(&got.blocks), datas(&tape));
    assert_eq!(got.findings, [Finding::Joined { block: 1 }]);
}

#[test]
fn a_gap_no_reading_reads_through_narrows_to_the_bits_none_read() {
    // Two readings lose one dropout, from bit 803 to 840 and from 808 to 836: neither reads
    // through it, and the block keeps the bits either read, the gap the 28 neither did.
    let tape = program("A", &(0..300u32).map(|k| (k * 37 + 9) as u8).collect::<Vec<u8>>());
    let data = datas(&tape)[1].clone();
    let gapped = |from: usize, to: usize| {
        let mut bits = bits_of(&data);
        bits[from..to].fill(false);
        let mut d = laid(with_data(&tape, 1, bytes_of(&bits)), 0.0);
        d.findings =
            vec![Finding::BadChecksum { block: 1 }, Finding::Dropout { block: 1, from, bits: to - from }];
        d
    };
    let (wide, narrow) = (gapped(803, 840), gapped(808, 836));
    let got = joined(&wide, &[&wide, &narrow]);
    assert_eq!(got.blocks, narrow.blocks);
    assert_eq!(got.findings, narrow.findings);
    // The narrower one a reading of the same channel, the other baseline of the same samples: its
    // bits at the hole's edge are no second hearing, and the gap stays.
    let same = joined_by(&wide, &[&wide, &narrow], &[Channel::Left, Channel::Left]);
    assert_eq!(same, wide);
    // Both readings of the left channel, the one kept, and the block taken from the right: the left's
    // readings are another hearing of it, and the gap narrows.
    let mut taken = wide.clone();
    taken.findings.push(Finding::FromChannel { block: 1, channel: Channel::Right });
    let got = joined_by(&taken, &[&wide, &narrow], &[Channel::Left, Channel::Left]);
    assert!(got.findings.contains(&Finding::Dropout { block: 1, from: 808, bits: 28 }), "{:?}", got.findings);
}

#[test]
fn a_block_read_on_behind_a_dropout_enters_over_a_reading_that_stopped_at_it() {
    // A block a header asks 302 bytes for: the reading kept stopped at byte 100, at the dropout,
    // another read on behind it with 37 bits from bit 803 lost. No join proves the block, which
    // still proves nothing, but it comes in at its length with the gap said, where the short one was.
    let tape = program("A", &(0..300u32).map(|k| (k * 37 + 9) as u8).collect::<Vec<u8>>());
    let data = datas(&tape)[1].clone();
    let mut bits = bits_of(&data);
    bits[803..840].fill(false);
    let mut gapped = laid(with_data(&tape, 1, bytes_of(&bits)), 0.0);
    gapped.findings =
        vec![Finding::BadChecksum { block: 1 }, Finding::Dropout { block: 1, from: 803, bits: 37 }];
    let mut short = laid(with_data(&tape, 1, data[..100].to_vec()), 0.0);
    short.findings =
        vec![Finding::BadChecksum { block: 1 }, Finding::Short { block: 1, expected: 302, read: 100 }];
    let left = Source::Channel(Channel::Left);
    let got = joined(&combined(&short, &[(left, &gapped)]), &[&short, &gapped]);
    assert_eq!(datas(&got.blocks), datas(&gapped.blocks));
    assert_eq!(
        got.findings,
        [
            Finding::BadChecksum { block: 1 },
            Finding::Dropout { block: 1, from: 803, bits: 37 },
            Finding::FromChannel { block: 1, channel: Channel::Left },
        ]
    );
    // A third reading, of the right channel, that lost the dropout from bit 810 to 830 narrows the
    // gap to its 20 bits.
    let mut narrower = bits_of(&data);
    narrower[810..830].fill(false);
    let mut third = laid(with_data(&tape, 1, bytes_of(&narrower)), 0.0);
    third.findings =
        vec![Finding::BadChecksum { block: 1 }, Finding::Dropout { block: 1, from: 810, bits: 20 }];
    let got = joined(&combined(&short, &[(left, &gapped)]), &[&short, &gapped, &third]);
    assert_eq!(datas(&got.blocks), datas(&third.blocks));
    assert!(got.findings.contains(&Finding::Dropout { block: 1, from: 810, bits: 20 }), "{:?}", got.findings);
    // Over a reading of the block at its length, failing, the gapped one does not enter: the bits
    // the gap took were read there.
    let failed = laid(flipped(&tape, 1, &[150], 1), 0.0);
    let mut failed_said = failed.clone();
    failed_said.findings = vec![Finding::BadChecksum { block: 1 }];
    assert_eq!(combined(&failed_said, &[(left, &gapped)]), failed_said);
}

// ---- two bits read across the threshold on one channel -----------------------------------

/// A data block of `data` as the ROM's saver writes it, in pulses, each bit's two half-waves the
/// saver's but for the bits in `written`, and a second's pause.
fn in_pulses(data: &[u8], written: &[(usize, [u16; 2])]) -> Vec<Block> {
    let halves: Vec<u16> = bits_of(data)
        .iter()
        .enumerate()
        .flat_map(|(n, &one)| {
            let saved = if one { 1710 } else { 855 };
            written.iter().find(|(bit, _)| *bit == n).map_or([saved; 2], |(_, halves)| *halves)
        })
        .collect();
    let mut blocks = vec![
        Block::new(Body::PureTone { pulse_len: 2168, count: 3223 }),
        Block::new(Body::PulseSeq { pulses: vec![667, 735] }),
    ];
    blocks.extend(halves.chunks(254).map(|c| Block::new(Body::PulseSeq { pulses: c.to_vec() })));
    blocks.push(Block::new(Body::Pause { pause: 1000 }));
    blocks
}

#[test]
fn two_bits_one_channel_reads_across_the_threshold_are_read_from_the_channel_clear_of_it() {
    let tape = program("A", &(0..40u32).map(|k| (k * 7 + 3) as u8).collect::<Vec<u8>>());
    let Body::Standard { data, .. } = &tape[1].body else { unreachable!() };
    let (first, second, lopsided) = (8 * 7 + 3, 8 * 30 + 3, 8 * 19);
    let bits = bits_of(data);
    assert!(!bits[first] && !bits[second] && bits[lopsided]);
    // On the left a 0 lasts 140 T over the threshold, and the eight bits behind each run short by as much
    // so that the tracks stay in step: read as 1s, the two cancel in the checksum.
    let mut long = Vec::new();
    for at in [first, second] {
        long.push((at, [1325; 2]));
        // 940 T less over the sixteen halves behind.
        for k in 1..=8 {
            let saved = if bits[at + k] { 1710 } else { 855 };
            long.push((at + k, if k <= 6 { [saved - 59; 2] } else { [saved - 58; 2] }));
        }
    }
    let header = vec![tape[0].clone()];
    let left = render(&[header.clone(), in_pulses(data, &long)].concat());
    // On the right the same bits are the saver's; a 1 elsewhere has halves no saver writes.
    let right = render(&[header, in_pulses(data, &[(lopsided, [2500, 920])])].concat());
    assert_eq!(left.len(), right.len());
    // Inverted, so the mix cancels.
    let inverted: Vec<f32> = right.iter().map(|v| -v).collect();
    let wav = stereo_wav(&left, &inverted);

    let wrong = flipped(&tape, 1, &[7, 30], 0x10);
    let alone = decode(&wav, Channels::Only(Channel::Left));
    assert_eq!(datas(&alone.blocks), datas(&wrong), "{:?}", alone.findings);
    let near = Finding::NearThreshold { block: 1, bits: vec![first as u32, second as u32] };
    assert!(alone.findings.contains(&near), "{:?}", alone.findings);
    assert!(!alone.findings.iter().any(|f| matches!(f, Finding::Asymmetric { .. })), "{:?}", alone.findings);
    let alone = decode(&wav, Channels::Only(Channel::Right));
    assert_eq!(datas(&alone.blocks), datas(&tape), "{:?}", alone.findings);
    assert!(alone.findings.contains(&Finding::Asymmetric { block: 1, bits: 1 }), "{:?}", alone.findings);
    assert!(
        !alone.findings.iter().any(|f| matches!(f, Finding::NearThreshold { .. })),
        "{:?}",
        alone.findings
    );
    assert!(datas(&decode(&wav, Channels::Only(Channel::Mix)).blocks).is_empty());

    let got = decode(&wav, Channels::Best);
    assert_eq!(datas(&got.blocks), datas(&tape), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}
