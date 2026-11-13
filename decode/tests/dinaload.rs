// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Dinaload's routine, which Poliload's releases share, run at every phase (`common::rom`, with
//! its own [`Loop`], counted from the code its loader block decrypts): the ROM's `LD-BYTES` with a
//! wait of one `DJNZ` pass and one leader pair. Then the signature its loader blocks carry.

mod common;

use common::bounds::{every, holds_locking, payload, short_halves, Frame, Quantity, ROM as SAVER};
use common::rom::Loop;
use tapeti_decode::framing::ROM;
use tapeti_decode::loaders::dinaload::{asks, stream, Stream};
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature, DINALOAD};

/// A sub-block as the files carry one: flag `0xFF`, 129 bytes (Dinaload's 128 and the sequence
/// number), the parity byte; the first data byte's first bit a 1 where `one_first`, so that a 1
/// pair at that position is varied too.
fn sub_block(one_first: bool) -> Frame {
    let mut data = payload(9, 129);
    data[0] = data[0] & 0x7F | if one_first { 0x80 } else { 0 };
    let mut bytes = vec![0xFF];
    bytes.extend(data);
    bytes.push(bytes.iter().fold(0, |x, &b| x ^ b));
    let bits = bytes.iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1)).collect();
    Frame { flag: 0xFF, len: 129, bits, bytes }
}

#[test]
fn the_routine_holds_the_roms_bounds_and_locks_on_four_half_waves() {
    // Every window the ROM's. The lock takes four half-waves whatever `B`: the first search sees the edge
    // in front of the first, the wait of one `DJNZ` pass ends inside the second, where the unchecked pair
    // sees that half's edge at once, and the leader pair is the third and fourth.
    let mut b = vec![
        (Quantity::Speed, 1449.0, 1450.0),
        (Quantity::Sync1, 59.0, 58.0),
        (Quantity::Sync1, 1048.0, 1049.0),
        (Quantity::Sync2, 59.0, 58.0),
        (Quantity::Sync2, 3423.0, 3424.0),
        (Quantity::ZeroPair, 980.0, 979.0),
        (Quantity::ZeroPair, 2478.0, 2479.0),
        (Quantity::OnePair, 2552.0, 2551.0),
        (Quantity::OnePair, 5546.0, 5547.0),
        (Quantity::Pilot, 3385.0, 3386.0),
    ];
    b.extend(short_halves(59.0));
    holds_locking(Loop::DINALOAD, &sub_block(false), &SAVER, &b, (4.0, 4.0));
    // A 1 at the first data byte's first bit: the ROM's bounds there too.
    let f = sub_block(true);
    assert!(every(Loop::DINALOAD, &f, &SAVER, Quantity::OnePair, 2552.0));
    assert!(!every(Loop::DINALOAD, &f, &SAVER, Quantity::OnePair, 2551.0));
}

#[test]
fn the_bit_loop_and_the_sync_are_the_roms_at_every_position() {
    // So every position's band is the ROM's (`tests/rom.rs`), and the scheme the ROM's but for the
    // leader pair's 10 T and its count.
    let (d, r) = (Loop::DINALOAD, Loop::ROM);
    assert_eq!(
        [d.bit_flag, d.bit_first_byte, d.bit_byte, d.bit, d.second, d.sync_from_leader, d.sync, d.sync2],
        [r.bit_flag, r.bit_first_byte, r.bit_byte, r.bit, r.second, r.sync_from_leader, r.sync, r.sync2]
    );
    assert_eq!((d.bit_b, d.byte_b, d.one, d.flag, d.parity), (r.bit_b, r.byte_b, r.one, r.flag, r.parity));
    assert_eq!(d.leader_first - r.leader_first, 10.0);
    assert_eq!(DINALOAD.leader_first_c - ROM.leader_first_c, 10.0);
    assert_eq!(DINALOAD.one_above, ROM.one_above);
    assert_eq!((DINALOAD.leader_pairs, d.leader_pairs), (1, 1));
}

/// A loader block: flag `0xFF`, a getter of `mask` over `buffer` and the copy of `LD-BYTES`
/// filling `fills` with `count` bytes, at `at` in the block, the parity byte.
fn loader_block(len: usize, at: usize, mask: u8, buffer: u16, fills: u16, count: u16) -> Vec<u8> {
    let [bl, bh] = buffer.to_le_bytes();
    let [fl, fh] = fills.to_le_bytes();
    let [cl, ch] = count.to_le_bytes();
    let getter =
        [0x4F, 0x3C, 0xE6, mask, 0x32, 0x28, 0x63, 0x21, bl, bh, 0x06, 0x00, 0x09, 0x7E, 0xA9, 0x12, 0xC9];
    let head = [0xDD, 0x21, fl, fh, 0x11, cl, ch, 0x3E, 0xFF, 0x37, 0x14, 0x08, 0x15, 0x3A, 0xD8, 0xFC];
    let mut b = vec![0xFF];
    b.extend((0..len).map(|i| (i * 7) as u8 & 0x3F));
    b[at..at + getter.len()].copy_from_slice(&getter);
    b[at + 0x100..at + 0x100 + head.len()].copy_from_slice(&head);
    b.push(b.iter().fold(0, |x, &v| x ^ v));
    b
}

#[test]
fn the_signature_is_the_stream_its_loader_block_carries() {
    // Poliload's getter of 32 bytes and the copy that fills it, anywhere in the block, plain; the
    // length asked is the count with the flag and the parity byte.
    let poli = loader_block(2048, 0x400, 0x1F, 0x6306, 0x6306, 0x22);
    assert_eq!(recognise(&poli), Some(Signature::Poliload));
    assert_eq!(stream(&poli), Some(Stream { signature: Signature::Poliload, len: 36 }));
    let poli = loader_block(3000, 0x10, 0x1F, 0x60D7, 0x60D7, 0x23);
    assert_eq!(stream(&poli).map(|s| s.len), Some(37));
    // Dinaload's getter of 128 bytes: the other loader's mask names the other loader.
    let dina = loader_block(852, 0x80, 0x7F, 0xFB91, 0xFB91, 0x81);
    assert_eq!(recognise(&dina), Some(Signature::Dinaload));
    assert_eq!(stream(&dina), Some(Stream { signature: Signature::Dinaload, len: 131 }));
    // A copy that fills another buffer than the getter's, or another mask, names nothing.
    assert_eq!(recognise(&loader_block(852, 0x80, 0x7F, 0xFB91, 0xFB92, 0x81)), None);
    assert_eq!(recognise(&loader_block(852, 0x80, 0x3F, 0xFB91, 0xFB91, 0x81)), None);
    // Nor does the text a Dinaload block's first layer runs as code, with no stream behind it.
    let mut text = vec![0xFF, 0xF3, 0xAF];
    text.extend(b"DINALOAD 0.0 POR PABLO ARIZA");
    text.extend([0u8; 64]);
    assert_eq!(recognise(&text), None);
    assert_eq!(Signature::Dinaload.loader(), By::Dinaload);
    assert_eq!(Signature::Poliload.loader(), By::Dinaload);
    assert_eq!((Signature::Dinaload.title(), Signature::Poliload.title()), ("Dinaload", "Poliload"));
    assert_eq!(By::by_name("dinaload"), Some(By::Dinaload));
    assert_eq!(By::Dinaload.schemes(), std::slice::from_ref(&DINALOAD));
    assert!(By::Dinaload.checksum());
    assert_eq!(Loaders::all().iter().position(|l| *l == Loaders::Only(By::Dinaload)), Some(13));
    const { assert!(!DINALOAD.headers && DINALOAD.whole_bytes) };
    assert_eq!(asks(&[]), None);
}

// ---- the reader -------------------------------------------------------------------------

use common::degrade::{hiss, wow};
use common::{lengths, pulses, span, stereo_wav, trash};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::parser::parse_tzx;
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding, Loss};
use tapeti_decode::framing::SHORT_LEADER_PAIRS;
use tapeti_decode::pulses::of_blocks;
use tapeti_decode::waveform::filter::Filter;

/// What a loader block asks of its saver: the getter's mask (`7Fh` Dinaload's, `1Fh` Poliload's) and
/// the count the copy of `LD-BYTES` asks.
#[derive(Clone, Copy, PartialEq)]
struct Saver {
    mask: u8,
    count: u16,
}

/// Dinaload's: 128 bytes and the sequence byte, 131 on tape.
const DINA: Saver = Saver { mask: 0x7F, count: 0x81 };
/// Poliload's on one release: 32 bytes and a 16-bit sequence number, 36 on tape.
const POLI: Saver = Saver { mask: 0x1F, count: 0x22 };
/// Poliload's on another: one byte more, 37 on tape.
const POLI_37: Saver = Saver { mask: 0x1F, count: 0x23 };

impl Saver {
    fn stem(self) -> &'static str {
        if self.mask == 0x7F {
            "Dinaload group "
        } else {
            "Poliload group "
        }
    }

    /// Its loader block: Dinaload's 852-byte `cargador`, Poliload's 2,048-byte one.
    fn loader(self) -> Vec<u8> {
        if self.mask == 0x7F {
            loader_block(852, 0x80, self.mask, 0xFB91, 0xFB91, self.count)
        } else {
            loader_block(2048, 0x400, self.mask, 0x6306, 0x6306, self.count)
        }
    }
}

fn standard(data: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::Standard { pause, data })
}

/// `flag`, `bytes` and the parity byte that XORs them to 0.
fn framed(flag: u8, bytes: &[u8]) -> Vec<u8> {
    let mut d = vec![flag];
    d.extend(bytes);
    d.push(d.iter().fold(0, |x, &b| x ^ b));
    d
}

/// A ROM header of type `kind` named `name` asking for `len` bytes.
fn rom_header(kind: u8, name: &str, len: usize) -> Block {
    let mut h = vec![kind];
    h.extend(format!("{name:<10}").as_bytes());
    h.extend((len as u16).to_le_bytes());
    h.extend([0x00, 0x80, len as u8, (len >> 8) as u8]);
    standard(framed(0x00, &h), 1000)
}

/// The BASIC program and the loader block of `s` in front of a part, each behind its header.
fn front(s: Saver) -> Vec<Block> {
    let basic = framed(0xFF, &payload(3, 63));
    let loader = s.loader();
    vec![
        rom_header(0, "CARGADOR", basic.len() - 2),
        standard(basic, 1000),
        rom_header(3, "cargador", loader.len() - 2),
        standard(loader, 1000),
    ]
}

/// A sub-block of `s` on tape, its bytes from `seed`: flag `0xFF`, the count, the parity byte.
fn saved(s: Saver, seed: u64) -> Vec<u8> {
    framed(0xFF, &payload(seed, usize::from(s.count)))
}

/// A sub-block as the files write one: a turbo block at the ROM's timings behind `pilot`
/// half-waves.
fn turbo(data: Vec<u8>, pilot: u16, pause: u16) -> Block {
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero: 855,
        one: 1710,
        pilot_len: pilot,
        used_bits: 8,
        pause,
        data,
    })
}

fn group(stem: &str, n: usize) -> Block {
    Block::new(Body::GroupStart { name: format!("{stem}{n}") })
}

fn group_end() -> Block {
    Block::new(Body::GroupEnd)
}

/// Group `n` of `count` sub-blocks of `s`, the first behind `tone` half-waves and the rest behind
/// 13, `pause` ms behind each but the last and `last` behind that; the bytes from `seed` on.
fn group_of(s: Saver, n: usize, count: usize, tone: u16, pause: u16, last: u16, seed: u64) -> Vec<Block> {
    let mut blocks = vec![group(s.stem(), n)];
    for i in 0..count {
        let pilot = if i == 0 { tone } else { 13 };
        let p = if i + 1 == count { last } else { pause };
        blocks.push(turbo(saved(s, seed + i as u64), pilot, p));
    }
    blocks.push(group_end());
    blocks
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    let p = of_blocks(tape).unwrap();
    decode_pulses_as(loaders, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

fn read_blocks(got: &Decoded) -> Vec<&Block> {
    got.blocks.iter().filter(|b| !matches!(b.body, Body::Csw { .. } | Body::Pause { .. })).collect()
}

/// `got` holds `want`'s blocks in order, raw signal and pause blocks left out: each the same but
/// for a pilot's count within 2 and a pause within 2 ms and 1%.
fn same(got: &Decoded, want: &[Block]) -> Result<(), String> {
    let got = read_blocks(got);
    let kinds = |b: &[&Block]| b.iter().map(|b| format!("{:02x}", b.id())).collect::<Vec<_>>().join(" ");
    if got.len() != want.len() {
        let want: Vec<&Block> = want.iter().collect();
        return Err(format!(
            "{} blocks [{}] where the tape has {} [{}]",
            got.len(),
            kinds(&got),
            want.len(),
            kinds(&want)
        ));
    }
    let close = |a: u16, b: u16| a.abs_diff(b) <= 2 + b / 100;
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        let alike = match (&g.body, &w.body) {
            (Body::Standard { data: a, pause: pa }, Body::Standard { data: b, pause: pb }) => {
                a == b && close(*pa, *pb)
            }
            (
                Body::Turbo { pilot, sync1, sync2, zero, one, pilot_len, used_bits, pause, data },
                Body::Turbo {
                    pilot: p,
                    sync1: s1,
                    sync2: s2,
                    zero: z,
                    one: o,
                    pilot_len: pl,
                    used_bits: u,
                    pause: q,
                    data: d,
                },
            ) => {
                (pilot, sync1, sync2, zero, one, used_bits, data) == (p, s1, s2, z, o, u, d)
                    && pilot_len.abs_diff(*pl) <= 2
                    && close(*pause, *q)
            }
            (a, b) => a == b,
        };
        if !alike {
            return Err(format!("block {i} is {:?}, not {:?}", g.body, w.body));
        }
    }
    Ok(())
}

/// The blocks a decode says Dinaload read, with the parity's verdict, and those whose signature
/// named it, with the signature.
type ReadBy = (Vec<(usize, Option<bool>)>, Vec<(usize, Signature)>);

fn read_by(got: &Decoded) -> ReadBy {
    let (mut read, mut named) = (Vec::new(), Vec::new());
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: By::Dinaload, checked } => read.push((block, checked)),
            Finding::Loader { block, loader: By::Dinaload, signature } => named.push((block, signature)),
            _ => {}
        }
    }
    (read, named)
}

fn turbo_blocks(got: &Decoded) -> Vec<usize> {
    (0..got.blocks.len()).filter(|&i| matches!(got.blocks[i].body, Body::Turbo { .. })).collect()
}

fn bytes_of(b: &Block) -> Option<&[u8]> {
    match &b.body {
        Body::Standard { data, .. } | Body::Turbo { data, .. } => Some(data),
        _ => None,
    }
}

fn no_problem(got: &Decoded) {
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

/// `got` reads `tape` whole, every turbo block Dinaload's with its parity holding, the blocks at
/// `named` naming it.
fn whole(got: &Decoded, tape: &[Block], named: &[(usize, Signature)]) {
    same(got, tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    let (read, by) = read_by(got);
    assert_eq!(read.iter().map(|&(b, _)| b).collect::<Vec<_>>(), turbo_blocks(got), "{:?}", got.findings);
    assert!(read.iter().all(|&(_, c)| c == Some(true)), "{:?}", got.findings);
    assert_eq!(by, named, "{:?}", got.findings);
    no_problem(got);
}

#[test]
fn a_sub_block_behind_13_half_waves_and_a_7_ms_pause_reads_whole_and_the_rom_reads_nothing_there() {
    let mut tape = front(DINA);
    tape.extend([group(DINA.stem(), 1), turbo(saved(DINA, 10), 13, 7), group_end()]);
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, &[(3, Signature::Dinaload)]);
    assert!(
        matches!(&got.blocks[5].body, Body::Turbo { pilot: 2168, sync1: 667, sync2: 735, zero: 855, one: 1710, used_bits: 8, data, .. } if data.len() == 131),
        "{:?}",
        got.blocks[5].body
    );
    // The ROM alone locks on no leader of 13 half-waves: the sub-block is no block to it.
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert_eq!(read_blocks(&rom).len(), 4, "{:?}", rom.blocks);
    assert!(read_by(&rom).0.is_empty());
}

#[test]
fn the_loaders_lock_is_whole_at_four_half_waves_and_says_no_short_leader() {
    const { assert!(SHORT_LEADER_PAIRS > DINALOAD.leader_pairs) };
    for pilot in [4, 6, 11, 13, 23] {
        let mut tape = front(DINA);
        tape.extend([group(DINA.stem(), 1), turbo(saved(DINA, 11), pilot, 8), group_end()]);
        let got = decode(&tape, Loaders::Recognised);
        whole(&got, &tape, &[(3, Signature::Dinaload)]);
        assert!(
            !got.findings.iter().any(|f| matches!(f, Finding::ShortLeader { .. })),
            "{pilot}: {:?}",
            got.findings
        );
    }
}

#[test]
fn a_run_of_20_sub_blocks_reads_each_at_its_length() {
    let mut tape = front(DINA);
    tape.extend(group_of(DINA, 1, 20, 3220, 8, 1000, 20));
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, &[(3, Signature::Dinaload)]);
}

#[test]
fn a_false_lock_in_data_followed_by_too_few_bytes_yields_no_block() {
    // Between two sub-blocks, bytes no loader reads: seven 1 bits, a leader pair and more pilot to the
    // routine's lock, a 0 for its sync, `0xFF` for the flag it compares, eight bytes and the pause. The
    // lock reads them and runs out short of the length asked: no block, and the sub-block behind reads.
    let mut tape = front(DINA);
    tape.extend([group(DINA.stem(), 1), turbo(saved(DINA, 30), 3220, 8)]);
    let mut junk = vec![0xFE, 0xFF];
    junk.extend(payload(31, 8));
    tape.push(Block::new(Body::PureData { zero: 855, one: 1710, used_bits: 8, pause: 8, data: junk }));
    tape.extend([turbo(saved(DINA, 32), 13, 1000), group_end()]);
    let got = decode(&tape, Loaders::Recognised);
    // The bytes no loader read play as the pause of the sub-block in front.
    let want: Vec<&Block> = tape.iter().filter(|b| !matches!(b.body, Body::PureData { .. })).collect();
    let read = read_blocks(&got);
    assert_eq!(read.len(), want.len(), "{:?}", got.findings);
    for (g, w) in read.iter().zip(&want) {
        assert_eq!((g.id(), bytes_of(g)), (w.id(), bytes_of(w)), "{:?}", got.findings);
    }
    assert_eq!(read_by(&got).0, vec![(5, Some(true)), (6, Some(true))], "{:?}", got.findings);
    assert!(
        got.findings.iter().any(|f| matches!(f, Finding::Collapsed { block: 5, pilot: false, .. })),
        "{:?}",
        got.findings
    );
}

#[test]
fn a_false_lock_in_hiss_yields_no_block() {
    // The pause between two sub-blocks holds a burst of pulses of pilot length, each one the sync
    // loop takes for pilot and no two alike as a tone's are, which the lock takes for leader, sync
    // and flag until the quiet behind them: no block.
    let mut tape = front(DINA);
    tape.extend([group(DINA.stem(), 1), turbo(saved(DINA, 40), 3220, 40), turbo(saved(DINA, 41), 13, 1000)]);
    tape.push(group_end());
    let p = of_blocks(&tape).unwrap();
    let mut t = lengths(&p);
    // The pause of the first sub-block is its longest pulse.
    let (at, _) = t.iter().enumerate().filter(|(_, &l)| l > 100_000).nth(4).unwrap();
    let mut rng = common::Rng::new(7);
    let mut burst = vec![17_500u64];
    burst.extend((0..60).map(|_| 1100 + (rng.unit() * 2400.0) as u64));
    burst.push(17_500);
    t.splice(at..at + 1, burst);
    let held: u64 = t[at..at + 62].iter().sum();
    let got =
        decode_pulses_as(Loaders::Recognised, &pulses(&t), 3_500_000, &mut |_| {}, &AtomicBool::new(false))
            .unwrap();
    // The burst plays as the pause it lies in.
    let mut want = tape.clone();
    let Body::Turbo { pause, .. } = &mut want[5].body else { unreachable!() };
    *pause = (held as f64 / 3500.0).round() as u16;
    same(&got, &want).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert_eq!(read_by(&got).0, vec![(5, Some(true)), (6, Some(true))], "{:?}", got.findings);
    assert!(
        got.findings.iter().any(|f| matches!(f, Finding::Collapsed { block: 5, pilot: false, .. })),
        "{:?}",
        got.findings
    );
}

#[test]
fn a_groups_first_sub_block_behind_3220_half_waves_is_the_loaders_over_the_roms_verified_reading() {
    let mut tape = front(DINA);
    tape.extend(group_of(DINA, 1, 3, 3220, 8, 1000, 50));
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, &[(3, Signature::Dinaload)]);
    // The ROM alone reads the same bytes behind that tone, and proves them.
    let rom = decode(&tape, Loaders::Only(By::Rom));
    let read = read_blocks(&rom);
    assert_eq!(read.len(), 5, "{:?}", rom.blocks);
    assert!(
        matches!(&read[4].body, Body::Standard { data, .. } if data == &saved(DINA, 50)),
        "{:?}",
        read[4]
    );
    assert!(read_by(&rom).0.is_empty());
}

#[test]
fn a_standard_block_between_groups_is_the_roms_and_the_part_goes_on_behind_it() {
    // A block of 1,536 bytes the game loads itself, and on another release a loader block of the
    // same length, which asks the length again.
    for (between, named) in [
        (framed(0xFF, &payload(60, 1534)), vec![(3, Signature::Poliload)]),
        (
            loader_block(1536, 0x100, 0x1F, 0x60D7, 0x60D7, 0x23),
            vec![(3, Signature::Poliload), (9, Signature::Poliload)],
        ),
    ] {
        let mut tape = front(POLI_37);
        tape.extend(group_of(POLI_37, 1, 3, 1927, 8, 3000, 60));
        tape.push(standard(between, 1000));
        tape.extend(group_of(POLI_37, 2, 3, 1927, 8, 3000, 70));
        let got = decode(&tape, Loaders::Recognised);
        whole(&got, &tape, &named);
        assert!(matches!(&got.blocks[9].body, Body::Standard { .. }), "{:?}", got.blocks[9].body);
    }
}

/// The tape of [`a_standard_block_between_groups_is_the_roms_and_the_part_goes_on_behind_it`] with
/// a game's own block of 1,536 bytes between the groups, `pause` ms behind it.
fn between_groups(pause: u16) -> Vec<Block> {
    let mut tape = front(POLI_37);
    tape.extend(group_of(POLI_37, 1, 3, 1927, 8, 3000, 60));
    tape.push(standard(framed(0xFF, &payload(60, 1534)), pause));
    tape.extend(group_of(POLI_37, 2, 3, 1927, 8, 3000, 70));
    tape
}

/// Where the between-groups block's pilot starts in `t`: the third run of a data block's pilot
/// (the BASIC block's, the loader block's, then that one's).
fn between_pilot(t: &[u64]) -> usize {
    let runs: Vec<_> = pilot_runs(t).into_iter().filter(|&(_, n)| (3000..4000).contains(&n)).collect();
    assert_eq!(runs.len(), 3, "{runs:?}");
    runs[2].0
}

#[test]
fn a_click_in_the_pilot_of_a_standard_block_between_groups_leaves_it_the_roms() {
    // The click splits the pilot's 21st half-wave in three, the sum unchanged, or four pulses stand in
    // front of the tone: the loader's lock, which counts one leader pair, lies in front of the ROM's on
    // the same tone, both readings' bytes beginning at one pulse: one pilot, the longer block proving itself.
    let tape = between_groups(1000);
    let t = lengths(&of_blocks(&tape).unwrap());
    let s = between_pilot(&t);
    let mut clicked = t.clone();
    clicked.splice(s + 19..s + 20, [800, 300, 1068]);
    let mut noise = t.clone();
    noise.splice(s..s, [2168, 2168, 700, 700]);
    for (what, l) in [("click", clicked), ("noise", noise)] {
        let got = decode_lengths(&l);
        same(&got, &tape).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
    }
}

#[test]
fn a_standard_block_between_groups_whose_checksum_fails_is_still_the_roms_whole_block() {
    // One data bit flipped, the parity byte as saved: the loader's 37 bytes fail their parity, and
    // the ROM's reading runs on to the block's end. With no pause in front of the next group's
    // tone the ROM's reading stops at that tone all the same.
    for pause in [1000, 0] {
        let mut tape = between_groups(pause);
        let Body::Standard { data, .. } = &mut tape[9].body else { unreachable!() };
        data[500] ^= 0x10;
        let want = data.clone();
        let got = decode(&tape, Loaders::Recognised);
        let at =
            got.blocks.iter().position(|b| matches!(&b.body, Body::Standard { data, .. } if *data == want));
        let at = at.unwrap_or_else(|| panic!("{pause}: {:?}\n{:?}", got.blocks, got.findings));
        assert!(got.findings.contains(&Finding::BadChecksum { block: at }), "{pause}: {:?}", got.findings);
        assert_eq!(
            read_by(&got).0.iter().filter(|&&(_, c)| c == Some(true)).count(),
            6,
            "{pause}: {:?}",
            got.findings
        );
    }
}

#[test]
fn a_standard_block_between_groups_with_a_lost_lobe_stays_the_roms() {
    // Two half-waves of a 0 bit 500 bytes in run together into one: the ROM's reading is a bit out
    // of step from there, fails its checksum and stops; what is left of the block is said lost, no
    // sub-block of 37 bytes is cut out of it, and the group behind reads whole.
    let tape = between_groups(1000);
    let mut t = lengths(&of_blocks(&tape).unwrap());
    let s = between_pilot(&t);
    let sync = (s..t.len() - 1).find(|&i| t[i] == 667 && t[i + 1] == 735).unwrap();
    let at = (sync + 2 + 16 * 500..).find(|&i| t[i] == 855 && t[i + 1] == 855).unwrap();
    t.splice(at..at + 2, [1710]);
    let got = decode_lengths(&t);
    // The standard block between the groups: behind the first group's three sub-blocks.
    let first = read_by(&got).0[2].0;
    let at = (first + 1..got.blocks.len()).find(|&i| matches!(got.blocks[i].body, Body::Standard { .. }));
    let at = at.unwrap_or_else(|| panic!("{:?}\n{:?}", got.blocks, got.findings));
    assert!(got.findings.contains(&Finding::BadChecksum { block: at }), "{:?}", got.findings);
    assert!(
        got.findings
            .iter()
            .any(|f| matches!(f, Finding::Lost { block: Some(b), what: Loss::Rest, .. } if *b == at)),
        "{:?}",
        got.findings
    );
    let read = read_by(&got).0;
    assert_eq!(read.len(), 6, "{:?}", got.findings);
    assert!(read.iter().all(|&(_, c)| c == Some(true)), "{:?}", got.findings);
}

#[test]
fn a_rom_header_behind_the_part_hands_the_tape_back() {
    let mut tape = front(DINA);
    tape.extend(group_of(DINA, 1, 5, 3220, 8, 1000, 80));
    tape.push(rom_header(3, "next", 0x300));
    tape.push(standard(framed(0xFF, &payload(81, 0x300)), 1000));
    // Sub-blocks behind the header are nobody's: the ROM is loading again.
    tape.push(turbo(saved(DINA, 82), 13, 1000));
    let got = decode(&tape, Loaders::Recognised);
    let read = read_blocks(&got);
    assert_eq!(read.len(), tape.len() - 1, "{:?}", got.findings);
    for (g, w) in read.iter().zip(&tape) {
        assert_eq!((g.id(), bytes_of(g)), (w.id(), bytes_of(w)), "{:?}", got.findings);
    }
    assert_eq!(read_by(&got).0.len(), 5, "{:?}", got.findings);
    assert!(matches!(&got.blocks[11].body, Body::Standard { .. }));
    assert!(matches!(&got.blocks[12].body, Body::Standard { pause, .. } if *pause > 1000));
    assert!(
        got.findings.iter().any(|f| matches!(f, Finding::Collapsed { block: 12, pilot: false, .. })),
        "{:?}",
        got.findings
    );
}

#[test]
fn poliloads_sub_blocks_read_at_the_length_asked_off_each_loader_block() {
    for s in [POLI, POLI_37] {
        let mut tape = front(s);
        tape.extend(group_of(s, 1, 12, 138, 8, 3000, 90));
        tape.extend(group_of(s, 2, 12, 1851, 9, 3000, 110));
        let got = decode(&tape, Loaders::Recognised);
        whole(&got, &tape, &[(3, Signature::Poliload)]);
        assert!(
            matches!(&got.blocks[4].body, Body::GroupStart { name } if name == "Poliload group 1"),
            "{:?}",
            got.blocks[4].body
        );
    }
}

#[test]
fn a_sub_block_cut_by_the_recordings_end_is_the_loaders_as_far_as_it_goes() {
    let mut tape = front(DINA);
    tape.extend(group_of(DINA, 1, 3, 3220, 8, 1000, 100));
    let p = of_blocks(&tape).unwrap();
    // The last sub-block's last 40 bytes and the two pulses of its pause.
    let cut = &p[..p.len() - 40 * 16 - 2];
    let got =
        decode_pulses_as(Loaders::Recognised, cut, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    let last = *turbo_blocks(&got).last().unwrap();
    let Body::Turbo { data, .. } = &got.blocks[last].body else { unreachable!() };
    assert!(matches!(got.blocks.last().map(|b| &b.body), Some(Body::GroupEnd)));
    assert_eq!(data[..], saved(DINA, 102)[..91], "{:?}", got.findings);
    assert!(
        got.findings.contains(&Finding::Short { block: last, expected: 131, read: 91 }),
        "{:?}",
        got.findings
    );
    assert_eq!(read_by(&got).0.len(), 3);
}

#[test]
fn a_dropout_inside_a_sub_block_is_read_on_behind_it_and_the_next_sub_block_reads() {
    let mut tape = front(DINA);
    tape.extend(group_of(DINA, 1, 3, 3220, 8, 1000, 120));
    let p = of_blocks(&tape).unwrap();
    let mut t = lengths(&p);
    // Inside the second sub-block, two 1 bits replaced by one gap as long as both; its bits begin
    // behind the sixth sync pair, whose two lengths nothing else on the tape has.
    let bits = |k: usize| {
        let sync = (0..t.len() - 1).filter(|&i| t[i] == 667 && t[i + 1] == 735).nth(5).unwrap();
        sync + 2 + 16 * 8 + 2 * k
    };
    let second = saved(DINA, 121);
    let ones: Vec<bool> =
        second[8..].iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1)).collect();
    let k = ones.windows(2).position(|w| w == [true, true]).unwrap();
    let at = bits(k);
    assert_eq!(&t[at..at + 4], &[1710, 1710, 1710, 1710], "{:?}", &t[at - 4..at + 8]);
    t.splice(at..at + 4, [6840]);
    let got =
        decode_pulses_as(Loaders::Recognised, &pulses(&t), 3_500_000, &mut |_| {}, &AtomicBool::new(false))
            .unwrap();
    assert_eq!(read_blocks(&got).len(), tape.len(), "{:?}", got.findings);
    let Body::Turbo { data, .. } = &got.blocks[6].body else { panic!("{:?}", got.blocks[6].body) };
    let mut want = saved(DINA, 121);
    let bit = 64 + k;
    want[bit / 8] &= !(0xC0 >> (bit % 8));
    assert_eq!(data, &want, "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::Dropout { block: 6, from: bit, bits: 2 }), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::BadChecksum { block: 6 }), "{:?}", got.findings);
    assert_eq!(
        read_by(&got).0,
        vec![(5, Some(true)), (6, Some(false)), (7, Some(true))],
        "{:?}",
        got.findings
    );
}

/// Where each run of the ROM's pilot half-waves (2,168 T) starts in `t`, and how long it is.
fn pilot_runs(t: &[u64]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < t.len() {
        let s = i;
        while i < t.len() && t[i] == 2168 {
            i += 1;
        }
        if i > s {
            runs.push((s, i - s));
        } else {
            i += 1;
        }
    }
    runs
}

/// `t` with six pulses in front of the pilot starting at `s`, behind the pause: an unchecked pair,
/// a leader pair and a sync pair, a whole lock to the routine, which then reads the pilot behind
/// as 1 bits. Two ways: the noise behind the pulse that ends the pause, which holds the pilot's
/// first half-wave, and that half-wave split off behind the noise.
fn with_locking_noise(t: &[u64], s: usize) -> [Vec<u64>; 2] {
    let noise = [2168, 2168, 2168, 2168, 700, 700];
    let mut merged = t.to_vec();
    merged.splice(s..s, noise);
    let mut split = t.to_vec();
    let mut between = vec![t[s - 1] - 2168];
    between.extend(noise);
    between.push(2168);
    split.splice(s - 1..s, between);
    [merged, split]
}

/// Whether Dinaload read a block of exactly `bytes` with its parity holding.
fn read_clean(got: &Decoded, bytes: &[u8]) -> bool {
    read_by(got).0.iter().any(|&(b, c)| c == Some(true) && bytes_of(&got.blocks[b]) == Some(bytes))
}

fn decode_lengths(t: &[u64]) -> Decoded {
    decode_pulses_as(Loaders::Recognised, &pulses(t), 3_500_000, &mut |_| {}, &AtomicBool::new(false))
        .unwrap()
}

#[test]
fn a_whole_false_lock_in_front_of_a_23_half_wave_pilot_gives_way_to_the_sub_block_behind() {
    // The false lock reads the pilot's pairs as 1s, the flag `FFh` among them, and on to the length
    // asked through the sub-block's own bits; its parity fails, and the lock behind it holds.
    let mut tape = front(DINA);
    tape.extend([group(DINA.stem(), 1), turbo(saved(DINA, 150), 3220, 8), turbo(saved(DINA, 151), 23, 1000)]);
    tape.push(group_end());
    let t = lengths(&of_blocks(&tape).unwrap());
    let runs: Vec<_> = pilot_runs(&t).into_iter().filter(|&(_, n)| (20..=24).contains(&n)).collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let sub_blocks = [saved(DINA, 150), saved(DINA, 151)];
    for noisy in with_locking_noise(&t, runs[0].0) {
        let got = decode_lengths(&noisy);
        assert!(read_clean(&got, &saved(DINA, 151)), "{:?}\n{:?}", got.blocks, got.findings);
        for b in &got.blocks {
            if let Body::Turbo { data, .. } = &b.body {
                assert!(sub_blocks.contains(data), "{:?}", got.findings);
            }
        }
    }
}

#[test]
fn a_false_lock_whose_flag_fails_in_front_of_a_13_half_wave_pilot_leaves_the_sub_block_behind() {
    // Behind 13 half-waves the false lock's flag reads `FEh`, and the pilot and its sync lie inside
    // that byte's sixteen pulses: the search goes on from behind the false lock's sync.
    let mut tape = front(DINA);
    tape.extend(group_of(DINA, 1, 3, 3220, 8, 1000, 160));
    let t = lengths(&of_blocks(&tape).unwrap());
    let tone = pilot_runs(&t).into_iter().find(|&(_, n)| n > 3000 && n < 3300).unwrap().0;
    let (s, _) = pilot_runs(&t).into_iter().find(|&(at, n)| at > tone && (11..=13).contains(&n)).unwrap();
    for noisy in with_locking_noise(&t, s) {
        let got = decode_lengths(&noisy);
        assert_eq!(read_by(&got).0.len(), 3, "{:?}\n{:?}", got.blocks, got.findings);
        for seed in 160..163 {
            assert!(read_clean(&got, &saved(DINA, seed)), "{seed}: {:?}", got.findings);
        }
    }
}

#[test]
fn groups_open_at_the_savers_tone_and_close_before_the_next_or_a_standard_block() {
    // Two groups behind a data block's pilot each; a sub-block behind 23 half-waves opens none,
    // one behind 40 does.
    let mut tape = front(DINA);
    tape.extend(group_of(DINA, 1, 5, 3220, 8, 1000, 130));
    tape.extend(group_of(DINA, 2, 5, 3220, 8, 1000, 140));
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, &[(3, Signature::Dinaload)]);
    let mut tape = front(DINA);
    tape.extend([group(DINA.stem(), 1), turbo(saved(DINA, 150), 3220, 8), turbo(saved(DINA, 151), 23, 8)]);
    tape.extend([group_end(), group(DINA.stem(), 2), turbo(saved(DINA, 152), 40, 1000), group_end()]);
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, &[(3, Signature::Dinaload)]);
}

#[test]
fn only_dinaload_reads_a_second_side_and_only_rom_keeps_raw_signal() {
    // No loader block: nothing asks a length, and each pilot is read to where its bits stop. A
    // group's first, behind a data block's pilot, is the standard block the ROM proves, as the
    // forced pick of any turbo row has it; the group opens at the sub-block behind it.
    let mut tape = group_of(DINA, 1, 6, 3220, 8, 1000, 160);
    tape.extend(group_of(DINA, 2, 6, 3220, 8, 1000, 170));
    let got = decode(&tape, Loaders::Only(By::Dinaload));
    let mut want = Vec::new();
    for g in [0, 8] {
        let Body::Turbo { data, pause, .. } = &tape[g + 1].body else { unreachable!() };
        want.push(standard(data.clone(), *pause));
        want.push(tape[g].clone());
        want.extend(tape[g + 2..g + 8].iter().cloned());
    }
    same(&got, &want).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert_eq!(read_by(&got).0.len(), 10, "{:?}", got.findings);
    no_problem(&got);
    // With its loader block in front, the forced pick reads as the default does.
    let mut named = front(DINA);
    named.extend(tape.iter().cloned());
    let got = decode(&named, Loaders::Only(By::Dinaload));
    whole(&got, &named, &[]);
    // The ROM alone reads each group's first behind its tone and nothing behind a leader of 13
    // half-waves: the sub-blocks, no burst with a tone in front, are counted into the pauses.
    let rom = decode(&named, Loaders::Only(By::Rom));
    assert_eq!(read_blocks(&rom).len(), 6, "{:?}", rom.blocks);
    assert!(rom.blocks.iter().all(|b| !matches!(b.body, Body::Csw { .. })), "{:?}", rom.blocks);
    let collapsed: Vec<usize> = rom
        .findings
        .iter()
        .filter_map(|f| match f {
            Finding::Collapsed { block, pilot: false, .. } => Some(*block),
            _ => None,
        })
        .collect();
    assert_eq!(collapsed, [4, 5], "{:?}", rom.findings);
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
fn a_recording_of_100_sub_blocks_reads_whole_through_hiss_and_wow() {
    let mut tape = front(DINA);
    tape.extend(group_of(DINA, 1, 55, 3220, 8, 1000, 200));
    tape.extend(group_of(DINA, 2, 45, 3220, 8, 1000, 300));
    let x = render(&tape);
    for (what, worn) in [("clean", x.clone()), ("hiss", hiss(&x, 24, 7)), ("wow", wow(&x, 44100, 0.05, 1.0))]
    {
        let got = decode_wav(&encode_wav(&worn, 44100, 16));
        same(&got, &tape).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
        let (read, named) = read_by(&got);
        assert_eq!((read.len(), named), (100, vec![(3, Signature::Dinaload)]), "{what}: {:?}", got.findings);
        assert!(read.iter().all(|&(_, c)| c == Some(true)), "{what}: {:?}", got.findings);
    }
}

#[test]
fn a_stereo_recording_with_each_channel_damaged_in_turn_reads_whole_from_both() {
    let mut tape = front(POLI);
    tape.extend(group_of(POLI, 1, 100, 138, 8, 3000, 400));
    tape.extend(group_of(POLI, 2, 100, 1851, 8, 3000, 500));
    let (mut left, mut right) = (render(&tape), render(&tape));
    for k in [20, 21, 60, 150] {
        trash(&mut left, span(&tape, k, render), 1 + k as u64);
    }
    for k in [40, 41, 90, 180] {
        trash(&mut right, span(&tape, k, render), 2 + k as u64);
    }
    let got = decode_wav(&stereo_wav(&left, &right));
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    let (read, named) = read_by(&got);
    assert_eq!((read.len(), named), (200, vec![(3, Signature::Poliload)]), "{:?}", got.findings);
    assert!(read.iter().all(|&(_, c)| c == Some(true)), "{:?}", got.findings);
    assert!(got.findings.iter().any(|f| matches!(f, Finding::FromChannel { .. })), "{:?}", got.findings);
}

#[test]
fn the_sample_tape_reads_whole() {
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (Dinaload).tzx").unwrap();
    let tape = parse_tzx(&bytes).unwrap().blocks;
    let got = decode(&tape, Loaders::Recognised);
    let carrying: Vec<&Block> = tape.iter().filter(|b| bytes_of(b).is_some()).collect();
    let read: Vec<&Block> = got.blocks.iter().filter(|b| bytes_of(b).is_some()).collect();
    assert_eq!(read.len(), carrying.len(), "{:?}", got.findings);
    for (g, w) in read.iter().zip(&carrying) {
        assert_eq!(bytes_of(g), bytes_of(w));
    }
    let groups: Vec<&str> = got
        .blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::GroupStart { name } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(groups, ["Dinaload group 1", "Dinaload group 2", "Poliload group 3"], "{:?}", got.blocks);
    let (by, named) = read_by(&got);
    assert_eq!(by.len(), 36, "{:?}", got.findings);
    assert!(by.iter().all(|&(_, c)| c == Some(true)));
    assert_eq!(named.iter().map(|&(_, s)| s).collect::<Vec<_>>(), [Signature::Dinaload, Signature::Poliload]);
    no_problem(&got);
}
