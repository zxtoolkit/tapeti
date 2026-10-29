// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! SpeedLock's clicking reader (`loaders::speedlock`): synthetic tapes in the form Taper writes
//! SpeedLock 1 to 3's parts, decoded whole under the signature their BASIC loader carries, under
//! the train alone and under the loader named; the marker at each width with the block's check
//! deciding; the train's end on a damaged recording; and the two traps, a ROM block whose 1 bits
//! run as pilot and tone runs in front of a ROM block, which must read no part, as must every
//! sample tape with no SpeedLock; and a recording of a SpeedLock 2 tape, and what wears it out.

mod common;

use common::bounds::payload;
use common::degrade::{hiss, spacing_loss, speed as play_at, wow};
use common::{lengths, pulses, same_tape};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::parser::parse_tzx;
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding, Loss};
use tapeti_decode::loaders::speedlock::{group_name, parse_group_name, Marker, MARKERS};
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature};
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

/// A program block of `len` bytes behind its flag, holding each of `texts` at its offset from
/// the flag.
fn program(len: usize, texts: &[(usize, &[u8])]) -> Vec<u8> {
    let mut d = vec![0xFF];
    d.extend(payload(9, len));
    for &(at, text) in texts {
        d[at..at + text.len()].copy_from_slice(text);
    }
    checksummed(d)
}

/// The texts SpeedLock 1's and 2's BASIC loaders print, at `at` and 0x1B behind it.
fn texts(at: usize) -> Vec<(usize, &'static [u8])> {
    vec![(at, b"Protected by SPEEDLOCK"), (at + 0x1B, b"SPEEDLOCK Protection System")]
}

/// A BASIC loader behind its header: SpeedLock 2's, 0x6EC bytes with the texts at 0x6A, or one
/// with no text at all.
fn basic(signed: bool) -> Vec<Block> {
    let p = program(0x6EC - 2, &if signed { texts(0x6A) } else { Vec::new() });
    vec![header(0, "LOADER", p.len() - 2), standard(p, 1000)]
}

/// `body` with the byte behind it that makes the whole XOR to 0, the loader's check.
fn with_parity(body: &[u8]) -> Vec<u8> {
    checksummed(body.to_vec())
}

fn tone(count: u16) -> Block {
    Block::new(Body::PureTone { pulse_len: 2168, count })
}

fn seq(halves: &[u16]) -> Block {
    Block::new(Body::PulseSeq { pulses: halves.to_vec() })
}

/// A clicking train of bursts of `counts` halves, a click between every two and the end pair.
fn train(counts: &[u16]) -> Vec<Block> {
    let mut out = Vec::new();
    for (i, &c) in counts.iter().enumerate() {
        if i > 0 {
            out.push(seq(&[715, 715]));
        }
        out.push(tone(c));
    }
    out.push(seq(&[3153, 3153]));
    out
}

/// The marker's bits at the data's halves.
fn marker(m: Marker) -> Block {
    let halves: Vec<u16> = (0..m.width())
        .rev()
        .flat_map(|k| if m.value >> k & 1 == 1 { [1129, 1129] } else { [564, 564] })
        .collect();
    seq(&halves)
}

/// The mid-sync: 00000, eleven 1s, 00000, at 875 and 1,750 T halves.
fn mid_sync() -> Block {
    let bits = [false; 5].iter().chain(&[true; 11]).chain(&[false; 5]);
    let halves: Vec<u16> = bits.flat_map(|&b| if b { [1750, 1750] } else { [875, 875] }).collect();
    seq(&halves)
}

fn pure_data(data: Vec<u8>, used_bits: u8, pause: u16) -> Block {
    Block::new(Body::PureData { zero: 564, one: 1129, used_bits, pause, data })
}

/// A part as Taper writes a clicking block: the group named `name`, a train of three bursts,
/// marker `m`, then each of `chunks` (its bytes, the bits of its last, its pause) as pure data,
/// a mid-sync between every two.
fn part(name: &str, m: Marker, chunks: &[(Vec<u8>, u8, u16)]) -> Vec<Block> {
    let mut out = vec![Block::new(Body::GroupStart { name: name.into() })];
    out.extend(train(&[212, 220, 212]));
    out.push(marker(m));
    for (i, (data, used_bits, pause)) in chunks.iter().enumerate() {
        if i > 0 {
            out.push(mid_sync());
        }
        out.push(pure_data(data.clone(), *used_bits, *pause));
    }
    out.push(Block::new(Body::GroupEnd));
    out
}

/// The 6-bit marker most releases compare.
const USUAL: Marker = MARKERS[1];

/// A block of `len` bytes from `seed` with its parity byte.
fn block(seed: u64, len: usize) -> Vec<u8> {
    with_parity(&payload(seed, len))
}

/// A SpeedLock 1 tape's two parts: the bootstrap, then the game's bytes, which begin 0x00.
fn sl1_parts(version: u8) -> Vec<Block> {
    let mut game = payload(2, 1000);
    game[0] = 0x00;
    [
        part(&group_name(version, 1), USUAL, &[(block(1, 256), 8, 1500)]),
        part(&group_name(version, 2), USUAL, &[(with_parity(&game), 8, 1000)]),
    ]
    .concat()
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    decode_on(&of_blocks(tape).unwrap(), loaders)
}

fn decode_on(p: &[tapeti_decode::pulses::Pulse], loaders: Loaders) -> Decoded {
    decode_pulses_as(loaders, p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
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

/// The pure data blocks of `blocks`: their bytes and the bits of their last.
fn data_of(blocks: &[Block]) -> Vec<(Vec<u8>, u8)> {
    blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::PureData { data, used_bits, .. } => Some((data.clone(), *used_bits)),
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

fn no_part(got: &Decoded) -> bool {
    groups(&got.blocks).is_empty() && read_by(got) == (vec![], vec![])
}

// ---- the signature -----------------------------------------------------------------------

#[test]
fn the_basic_loaders_texts_and_code_name_speedlock() {
    assert_eq!(recognise(&program(0x6EA, &texts(0x6A))), Some(Signature::SpeedLock));
    assert_eq!(
        recognise(&program(0x6EA, &texts(0x300))),
        Some(Signature::SpeedLock),
        "the first text elsewhere"
    );
    assert_eq!(recognise(&program(0x6EA, &texts(0x6A)[..1])), None, "the first text alone");
    assert_eq!(
        recognise(&program(0x6EA, &[texts(0x6A)[0], (0x6A + 0x1C, texts(0)[1].1)])),
        None,
        "a byte apart"
    );
    assert_eq!(recognise(&program(0x1400, &texts(0x1001))), None, "the texts past a BASIC program's length");
    assert_eq!(recognise(&program(0x1400, &texts(0x1000))), Some(Signature::SpeedLock));
    let code: Vec<(usize, &[u8])> = vec![(0x3C, &[0xF3]), (0x49, &[0xAF, 0xD3, 0xFE])];
    assert_eq!(recognise(&program(100, &code)), Some(Signature::SpeedLock), "SpeedLock 7's code");
    assert_eq!(recognise(&program(100, &code[..1])), None);
    assert_eq!(recognise(&program(100, &[code[0], (0x4A, code[1].1)])), None, "the code a byte on");
    assert_eq!(Signature::SpeedLock.loader(), By::SpeedLock);
    assert_eq!(Signature::SpeedLockTrain.loader(), By::SpeedLock);
    assert_eq!(By::by_name("speedlock"), Some(By::SpeedLock));
    assert!(By::SpeedLock.about().contains("clicking train"));
    assert!(Loaders::all().contains(&Loaders::Only(By::SpeedLock)));
}

// ---- SpeedLock 1 --------------------------------------------------------------------------

#[test]
fn a_speedlock_1_tape_reads_whole_under_its_signature_and_under_the_loader_named() {
    let tape: Vec<Block> = [basic(true), sl1_parts(1)].concat();
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    let (read, named) = read_by(&got);
    assert_eq!(read, [(10, Some(true)), (20, Some(true))], "{:?}", got.findings);
    assert_eq!(named, [(1, Signature::SpeedLock)]);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    // The loader named reads a side with no BASIC loader; the ROM alone keeps the parts raw.
    let side = sl1_parts(1);
    let got = decode(&side, Loaders::Only(By::SpeedLock));
    same_tape(&got.blocks, &side, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got).0, [(8, Some(true)), (18, Some(true))]);
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert!(no_part(&rom), "{:?}", rom.blocks);
    assert!(rom.findings.iter().any(|f| matches!(f, Finding::RawSignal { .. })), "{:?}", rom.findings);
}

#[test]
fn a_train_with_no_signature_in_front_names_the_loader_by_itself() {
    let tape: Vec<Block> = [basic(false), sl1_parts(1)].concat();
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    let (read, named) = read_by(&got);
    assert_eq!(read, [(10, Some(true)), (20, Some(true))]);
    assert_eq!(named, [(2, Signature::SpeedLockTrain)], "{:?}", got.findings);
    assert!(got.findings[1].text().starts_with("A SpeedLock train"), "{}", got.findings[1].text());
    // Found by its train, a part stands only on a block whose check holds; the loader named
    // reads it either way, saying the check failed.
    let mut broken = tape.clone();
    if let Body::PureData { data, .. } = &mut broken[10].body {
        data[100] ^= 0x10;
    }
    let got = decode(&broken, Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [group_name(1, 1)], "{:?}", got.findings);
    assert_eq!(read_by(&got).0, [(11, Some(true))], "behind the first part as raw signal");
    let lost = |f: &Finding| matches!(f, Finding::Lost { block: Some(2), what: Loss::Train, .. });
    assert!(got.findings.iter().any(lost), "the train heard and not read is said: {:?}", got.findings);
    let got = decode(&broken, Loaders::Only(By::SpeedLock));
    same_tape(&got.blocks, &broken, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got).0, [(10, Some(false)), (20, Some(true))]);
    assert!(got.findings.contains(&Finding::BadChecksum { block: 10 }));
}

#[test]
fn bits_behind_the_checked_bytes_are_kept_and_the_check_still_holds() {
    for (used, extra) in [(1, 0x80), (2, 0xC0), (2, 0x40)] {
        let mut data = block(3, 300);
        data.push(extra);
        let tape = part(&group_name(1, 1), USUAL, &[(data, used, 1500)]);
        let got = decode(&tape, Loaders::Only(By::SpeedLock));
        same_tape(&got.blocks, &tape, 1.0..=1.0)
            .unwrap_or_else(|e| panic!("{used} bits of {extra:02x}: {e}"));
        assert_eq!(read_by(&got).0, [(8, Some(true))]);
    }
}

#[test]
fn the_marker_reads_whole_at_each_width_and_the_block_s_check_decides_between_them() {
    // The data's first bit is 0 and its parity byte is odd and not 1, so the 6-bit marker also
    // reads whole on a 5-bit tape, one data bit late, and the 6-bit marker's 7-bit reading of a
    // 7-bit tape's bytes is one early; under either the shifted bytes' XOR fails.
    for m in MARKERS {
        let mut body = payload(4, 400);
        body[0] &= 0x7F;
        let xor = body.iter().fold(0u8, |x, &b| x ^ b);
        body[399] ^= xor ^ 0x55;
        let tape = part(&group_name(1, 1), m, &[(with_parity(&body), 8, 1000)]);
        let got = decode(&tape, Loaders::Only(By::SpeedLock));
        same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{m:?}: {e}"));
        assert_eq!(read_by(&got).0, [(8, Some(true))], "{m:?}");
    }
}

// ---- SpeedLock 2 --------------------------------------------------------------------------

/// A SpeedLock 2 tape: the bootstrap, then a block of a loading screen and two sub-blocks
/// chained behind mid-syncs.
fn sl2_tape() -> Vec<Block> {
    let chain = [(block(5, 6912), 8, 0), (block(6, 512), 8, 0), (block(7, 256), 8, 1000)];
    [
        basic(true),
        part(&group_name(2, 1), USUAL, &[(block(1, 256), 8, 1500)]),
        part(&group_name(2, 2), USUAL, &chain),
    ]
    .concat()
}

#[test]
fn a_speedlock_2_part_chains_sub_blocks_behind_mid_syncs() {
    let tape = sl2_tape();
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
    let (read, named) = read_by(&got);
    assert_eq!(read, [(10, Some(true)), (20, Some(true)), (22, Some(true)), (24, Some(true))]);
    assert_eq!(named, [(1, Signature::SpeedLock)]);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    // A sub-block whose check fails is written as read, and the chain goes on behind it.
    let mut broken = tape.clone();
    if let Body::PureData { data, .. } = &mut broken[22].body {
        data[7] ^= 0x01;
    }
    let got = decode(&broken, Loaders::Recognised);
    same_tape(&got.blocks, &broken, 1.0..=1.0).unwrap();
    assert_eq!(read_by(&got).0, [(10, Some(true)), (20, Some(true)), (22, Some(false)), (24, Some(true))]);
    assert!(got.findings.contains(&Finding::BadChecksum { block: 22 }), "{:?}", got.findings);
}

#[test]
fn the_sample_tape_decodes_back_whole() {
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (SpeedLock 2).tzx").unwrap();
    let tape = parse_tzx(&bytes).unwrap().blocks;
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&tape, loaders);
        assert_eq!(data_of(&got.blocks), data_of(&tape), "{loaders:?}");
        assert_eq!(groups(&got.blocks), groups(&tape));
        assert_eq!(read_by(&got).0.len(), 4);
        assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
    }
}

#[test]
fn a_train_whose_bursts_repeat_is_written_in_a_loop() {
    // Seven bursts, 212 and 220 halves turn about: the first outside the loop, three cycles of
    // the two behind their clicks inside it.
    let mut tape = vec![Block::new(Body::GroupStart { name: group_name(1, 1) })];
    tape.extend(train(&[212, 220, 212, 220, 212, 220, 212]));
    tape.extend([marker(USUAL), pure_data(block(1, 100), 8, 1000), Block::new(Body::GroupEnd)]);
    let got = decode(&tape, Loaders::Only(By::SpeedLock));
    let want = [
        Block::new(Body::GroupStart { name: group_name(1, 1) }),
        tone(212),
        Block::new(Body::LoopStart { count: 3 }),
        seq(&[715, 715]),
        tone(220),
        seq(&[715, 715]),
        tone(212),
        Block::new(Body::LoopEnd),
        seq(&[3153, 3153]),
    ];
    assert_eq!(&got.blocks[..want.len()], &want[..]);
    assert_eq!(data_of(&got.blocks), data_of(&tape));
}

// ---- the train's end on a damaged recording ---------------------------------------------

/// The pulses of `tape`, with the first pulse of `t` T-states and the ones behind it changed by
/// `by`.
fn moved(tape: &[Block], t: u64, by: &[i64]) -> Vec<tapeti_decode::pulses::Pulse> {
    let mut l = lengths(&of_blocks(tape).unwrap());
    let at = l.iter().position(|&x| x == t).expect("the pulse");
    for (k, d) in by.iter().enumerate() {
        l[at + k] = (l[at + k] as i64 + d) as u64;
    }
    pulses(&l)
}

#[test]
fn a_closing_pair_measuring_click_length_is_the_end_behind_two_bursts_and_no_train_behind_one() {
    let tape = part(&group_name(1, 1), USUAL, &[(block(1, 300), 8, 1000)]);
    // The end pair's second half shortened to 966 T: the pair sums inside the click's bound.
    let got = decode_on(&moved(&tape, 3153, &[-21, -2187]), Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), data_of(&tape), "{:?}", got.findings);
    assert_eq!(read_by(&got).0, [(8, Some(true))]);
    // One burst, then such a pair: a ROM block's pilot and sync, which no marker follows.
    let lone: Vec<Block> = [vec![Block::new(Body::GroupStart { name: group_name(1, 1) })], train(&[220])]
        .concat()
        .into_iter()
        .chain([marker(USUAL), pure_data(block(1, 300), 8, 1000), Block::new(Body::GroupEnd)])
        .collect();
    let got = decode_on(&moved(&lone, 3153, &[-21, -2187]), Loaders::Only(By::SpeedLock));
    assert!(no_part(&got), "{:?}", got.blocks);
    // Left whole, a lone burst's train reads: a recording that starts inside the train.
    let got = decode(&lone, Loaders::Only(By::SpeedLock));
    assert_eq!(data_of(&got.blocks), data_of(&lone), "{:?}", got.findings);
}

#[test]
fn an_edge_moved_into_the_end_pair_leaves_the_bytes_as_written() {
    // The last pilot half lengthened and the end's first half shortened by the same edge, then
    // the second a little short and the marker's first half with it: the block read one bit
    // late would still XOR to 0, so the bytes are what is asserted.
    let tape = part(&group_name(1, 1), USUAL, &[(block(8, 300), 8, 1000)]);
    for by in [[405, -163, -5, -189], [300, -300, 0, 0], [-200, 200, 0, 0], [660, -660, 0, 0]] {
        let mut l = lengths(&of_blocks(&tape).unwrap());
        let at = l.iter().position(|&x| x == 3153).expect("the end pair");
        for (k, d) in by.iter().enumerate() {
            let i = at - 1 + k;
            l[i] = (l[i] as i64 + d) as u64;
        }
        let got = decode_on(&pulses(&l), Loaders::Only(By::SpeedLock));
        assert_eq!(data_of(&got.blocks), data_of(&tape), "moved by {by:?}: {:?}", got.findings);
        assert_eq!(read_by(&got).0, [(8, Some(true))], "moved by {by:?}");
    }
}

// ---- the traps ----------------------------------------------------------------------------

#[test]
fn a_rom_block_of_ff_runs_with_zeros_between_is_no_train() {
    // Its 1 bits run as pilot at 0.79 of the speed and each 0 bit's pair is click-length.
    let mut data = vec![0xFF];
    for _ in 0..40 {
        data.extend([0xFF; 40]);
        data.push(0x00);
        data.extend([0xFF; 40]);
        data.push(0x7F);
    }
    let data = checksummed(data);
    let tape = vec![header(3, "FILL", data.len() - 2), standard(data, 1000)];
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&tape, loaders);
        same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{loaders:?}: {e}"));
        assert!(no_part(&got), "{loaders:?}: {:?}", got.findings);
    }
}

/// A decryption stage as raw signal: tone runs of five pitches, 40 halves each.
fn stage() -> Vec<Block> {
    [3000, 1500, 2500, 800, 3000]
        .into_iter()
        .map(|t| Block::new(Body::PureTone { pulse_len: t, count: 40 }))
        .collect()
}

#[test]
fn tone_runs_in_front_of_a_rom_block_make_no_train_and_in_front_of_a_part_name_version_3() {
    let rom: Vec<Block> =
        [stage(), vec![header(3, "CODE", 500), standard(checksummed(payload(3, 501)), 1000)]].concat();
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&rom, loaders);
        assert!(no_part(&got), "{loaders:?}: {:?}", got.findings);
        assert_eq!(data_of(&got.blocks), []);
        assert!(matches!(&got.blocks.last().unwrap().body, Body::Standard { .. }), "{:?}", got.blocks);
    }
    // The stage in front of a part names it SpeedLock 3, every part of the tape with it; the
    // stage itself stays raw signal, written as it was heard.
    let tape: Vec<Block> =
        [basic(true), sl1_parts(3)[..11].to_vec(), stage(), sl1_parts(3)[11..].to_vec()].concat();
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [group_name(3, 1), group_name(3, 2)], "{:?}", got.findings);
    assert_eq!(data_of(&got.blocks), data_of(&tape));
    assert!(got.blocks.iter().any(|b| matches!(b.body, Body::Csw { .. })), "{:?}", got.blocks);
}

#[test]
fn the_sample_tapes_with_no_speedlock_read_no_part() {
    for name in ["Tapeti demo.tzx", "Tapeti demo (variant).tzx"] {
        let bytes = std::fs::read(format!("../core/tests/samples/{name}")).unwrap();
        let tape = parse_tzx(&bytes).unwrap().blocks;
        for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
            let got = decode(&tape, loaders);
            assert!(read_by(&got).0.is_empty(), "{name} under {loaders:?}: {:?}", got.findings);
            assert!(
                groups(&got.blocks).iter().all(|g| parse_group_name(g).is_none()),
                "{name}: {:?}",
                got.blocks
            );
        }
    }
}

#[test]
fn a_headerless_rom_block_behind_a_part_stays_the_rom_s() {
    // Its pilot is one burst and its sync pair click-length; its flag 0xFF behind them opens the
    // 7-bit marker's bits but is no whole marker.
    let rom = standard(checksummed([vec![0xFF], payload(6, 600)].concat()), 1000);
    let turbo = Block::new(By::Alkatraz.block(payload(7, 800), 3000, 8));
    let tape: Vec<Block> = [basic(true), sl1_parts(1), vec![rom, turbo]].concat();
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(got.blocks[..23], tape[..23], "{:?}", got.findings);
    assert_eq!(read_by(&got).0, [(10, Some(true)), (20, Some(true))]);
}

#[test]
fn a_tape_s_parts_are_named_by_the_highest_version_read_and_numbered_in_order() {
    assert_eq!(parse_group_name(&group_name(2, 7)), Some((2, 7)));
    assert_eq!(parse_group_name("SpeedLock 2.5 block 1"), None);
    assert_eq!(parse_group_name("Level 1"), None);
    // The first part chains nothing; the second does, and both are SpeedLock 2.
    let tape = sl2_tape();
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [group_name(2, 1), group_name(2, 2)]);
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
/// groups as named, each block of data checked and no problem. The train's counts are left out:
/// a burst rising out of a pause through worn treble or hiss shows its first halves late.
fn whole(got: &Decoded, tape: &[Block]) -> Result<(), String> {
    let first = |what: &str, g: &dyn std::fmt::Debug, w: &dyn std::fmt::Debug| {
        Err(format!("{what}: {g:?}, not {w:?}"))
    };
    if standards(&got.blocks) != standards(tape) {
        return first("standard blocks", &standards(&got.blocks).len(), &standards(tape).len());
    }
    if data_of(&got.blocks) != data_of(tape) {
        let lens = |b: &[Block]| data_of(b).iter().map(|d| (d.0.len(), d.1)).collect::<Vec<_>>();
        return first("blocks of data", &lens(&got.blocks), &lens(tape));
    }
    if groups(&got.blocks) != groups(tape) {
        return first("groups", &groups(&got.blocks), &groups(tape));
    }
    let checked: Vec<Option<bool>> = read_by(got).0.iter().map(|r| r.1).collect();
    if checked != vec![Some(true); data_of(tape).len()] {
        return first("checks", &checked, &data_of(tape).len());
    }
    match got.findings.iter().find(|f| f.is_problem()) {
        Some(f) => first("a problem", f, &"none"),
        None => Ok(()),
    }
}

#[test]
fn a_recording_of_a_speedlock_2_tape_reads_whole() {
    let tape = sl2_tape();
    let x = render(&tape);
    whole(&decode_wav(&x), &tape).unwrap();
    // Worn as a cassette wears, inside what `where_the_clicking_reader_gives_out` measures.
    for (what, worn) in [
        ("hiss", hiss(&x, 16, 7)),
        ("treble", spacing_loss(&x, 44100, 3.0)),
        ("wow", wow(&x, 44100, 0.08, 1.0)),
        ("slow", play_at(&x, 1.3)),
        ("fast", play_at(&x, 0.85)),
    ] {
        let got = decode_wav(&worn);
        whole(&got, &tape).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
    }
}

/// The last step of each defect the reader reads the tape whole through, printed; run with
/// `cargo test --release -p tapeti-decode --test clicking -- --ignored --nocapture`.
#[test]
#[ignore]
fn where_the_clicking_reader_gives_out() {
    let tape = sl2_tape();
    let x = render(&tape);
    let reads = |worn: &[f32]| whole(&decode_wav(worn), &tape).is_ok();
    let last = |what: &str, steps: &[f64], at: &dyn Fn(f64) -> Vec<f32>| {
        let tolerance = steps.iter().take_while(|&&s| reads(&at(s))).last();
        println!("clicking {what}: whole through {tolerance:?} of {steps:?}");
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
