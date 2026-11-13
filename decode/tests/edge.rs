// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Edge's routine run at every phase (`common::rom`, with its own [`Loop`], counted from the code
//! its BASIC loader copies to `FF00`): the ROM's `LD-BYTES` with a wait of 24 `DJNZ` passes, a
//! leader of 60 pairs and no flag, calling the ROM's own edge routines. Then the lock the row
//! takes, the threshold, and the signature its BASIC loader carries.

mod common;

use common::bounds::{
    every, holds_locking, payload, phases, pulses, short_halves, Frame, Nominal, Quantity, PILOT,
};
use common::rom::Loop;
use std::sync::atomic::AtomicBool;
use tapeti_decode::framing::{next_block, ROM, SHORT_LEADER_PAIRS};
use tapeti_decode::loaders::edge::{asks, routine, COMPARE, COMPARE_AT, LOCK, LOCK_AT};
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature, EDGE};

/// The saver's half-waves: the ROM's pilot and sync, bits at 550 and 1,100 T.
const SAVER: Nominal = Nominal { pilot: 2168.0, sync1: 667.0, sync2: 735.0, zero: 550.0, one: 1100.0 };

/// A block as the routine reads one: 65 bytes and the parity byte, no flag; the first byte's
/// first bit a 1 where `one_first`, the second byte's a 1, so that every position carries a 1 or
/// a 0 to vary.
fn block(one_first: bool) -> Frame {
    let mut data = payload(1, 65);
    data[0] = data[0] & 0x7F | if one_first { 0x80 } else { 0 };
    data.push(data.iter().fold(0, |x, &b| x ^ b));
    let bits = data.iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1)).collect();
    // The loop reads `len + 2` bytes whatever the first: here every byte of the block.
    Frame { flag: data[0], len: data.len() - 2, bits, bytes: data }
}

#[test]
fn the_routine_holds_its_bounds_and_locks_on_156_to_158_half_waves() {
    // The sync pulses are the ROM's. The lock takes the edge the search sees, the wait's some 37
    // half-waves, the unchecked pair, 60 pairs and the sync loop's first pulse: 156 half-waves with `B`
    // at 0, 158 where the caller's `B` leaves the wait longest.
    let mut b = vec![
        (Quantity::Speed, 1473.0, 1474.0),
        (Quantity::Sync1, 59.0, 58.0),
        (Quantity::Sync1, 1048.0, 1049.0),
        (Quantity::Sync2, 59.0, 58.0),
        (Quantity::Sync2, 3423.0, 3424.0),
        (Quantity::ZeroPair, 967.0, 966.0),
        (Quantity::ZeroPair, 1620.0, 1621.0),
        (Quantity::OnePair, 1716.0, 1715.0),
        (Quantity::OnePair, 5514.0, 5515.0),
        (Quantity::Pilot, 3368.0, 3369.0),
    ];
    b.extend(short_halves(59.0));
    holds_locking(Loop::EDGE, &block(false), &SAVER, &b, (156.0, 158.0));
    // A 1 at the first byte's first bit, which the ROM's flag path reads: from 1,728 T.
    let f = block(true);
    assert!(every(Loop::EDGE, &f, &SAVER, Quantity::OnePair, 1728.0));
    assert!(!every(Loop::EDGE, &f, &SAVER, Quantity::OnePair, 1727.0));
}

/// Where a bit lies in the block, as the loop's delays tell positions apart: the first byte's
/// first bit, a later byte's first bit, a bit inside a byte.
#[derive(Clone, Copy, PartialEq)]
enum Pos {
    First,
    Byte,
    Inside,
}

fn pos(bit: usize) -> Pos {
    match (bit / 8, bit % 8) {
        (0, 0) => Pos::First,
        (_, 0) => Pos::Byte,
        _ => Pos::Inside,
    }
}

/// Whether every phase loads `f` with each pair of value `one` at `at` lasting `x` T, split as
/// evenly as it goes, every other half-wave at its nominal.
fn every_at(f: &Frame, at: Pos, one: bool, x: f64) -> bool {
    let mut h = f.build(&SAVER, Quantity::Speed, 1000.0);
    for (k, &bit) in f.bits.iter().enumerate() {
        if bit == one && pos(k) == at {
            // The opening level, the pilot and the two sync pulses come first.
            let i = 1 + PILOT + 2 + 2 * k;
            h[i] = (x / 2.0).floor();
            h[i + 1] = x - h[i];
        }
    }
    phases(Loop::EDGE, None, f, &h) == 59
}

#[test]
fn each_position_reads_a_0_and_a_1_as_its_delays_give() {
    // The first byte's first bit behind the sync, the ROM's flag path and 2 T more: a 0 pair to
    // 1,669 T, a 1 from 1,728 T. A later byte's first bit, behind the store, 32 T sooner than the
    // ROM's: 1,620 and 1,679 T. A bit inside a byte, 2 T later than the ROM's: 1,657 and 1,716 T.
    let (zero, one) = (block(false), block(true));
    for (at, z, o) in [
        (Pos::First, [611.0, 1669.0], [1728.0, 5563.0]),
        (Pos::Byte, [680.0, 1620.0], [1679.0, 5514.0]),
        (Pos::Inside, [950.0, 1657.0], [1716.0, 5551.0]),
    ] {
        let f = if at == Pos::First { &one } else { &zero };
        let z0 = &zero;
        assert!(every_at(z0, at, false, z[0]) && !every_at(z0, at, false, z[0] - 1.0), "a 0's shortest");
        assert!(every_at(z0, at, false, z[1]) && !every_at(z0, at, false, z[1] + 1.0), "a 0's longest");
        assert!(every_at(f, at, true, o[0]) && !every_at(f, at, true, o[0] - 1.0), "a 1's shortest");
        assert!(every_at(f, at, true, o[1]) && !every_at(f, at, true, o[1] + 1.0), "a 1's longest");
    }
}

#[test]
fn the_rows_lock_is_whole_on_121_half_waves_where_the_routine_needs_156() {
    // `framing` models no wait: the row locks whole on the unchecked pair and 60 pairs, which the
    // routine would spend some 37 half-waves of waiting in front of. Under that it reads the block
    // as a short leader's, since the scheme's 60 pairs lie above `SHORT_LEADER_PAIRS`.
    let f = block(false);
    let cancel = AtomicBool::new(false);
    let row = |n: f64| {
        let p = pulses(&f.build(&SAVER, Quantity::PilotCount, n));
        next_block(&p, 0, None, &EDGE, &cancel).map(|b| (b.data == f.bytes, b.short_leader))
    };
    assert_eq!([row(121.0), row(120.0)], [Some((true, false)), Some((true, true))]);
    const { assert!(EDGE.leader_pairs > SHORT_LEADER_PAIRS) };
    let routine = |n: f64| phases(Loop::EDGE, Some(0), &f, &f.build(&SAVER, Quantity::PilotCount, n));
    assert!(routine(156.0) == 59 && routine(155.0) < 59);
}

#[test]
fn the_scheme_is_the_roms_but_for_the_lock_and_the_bit_loop() {
    // The threshold lies inside every position's band, 1,669 to 1,679 T (`every_scheme_is_its_loop`
    // in `tests/injecta.rs`), and the ROM's 2,510 T would read every bit of the saver's as a 0.
    assert_eq!(EDGE.one_above, 1674.0);
    const { assert!(2.0 * SAVER.one < ROM.one_above) };
    let (e, r) = (Loop::EDGE, Loop::ROM);
    assert_eq!(
        [e.read, e.second, e.leader, e.sync_from_leader, e.sync, e.sync2, e.start],
        [r.read, r.second, r.leader, r.sync_from_leader, r.sync, r.sync2, r.start]
    );
    assert_eq!(
        (e.leader_b, e.leader_few, e.sync_b, e.sync_pilot, e.bit_b, e.byte_b),
        (0x9C, 0xC6, 0xC9, 0xD4, 0xB0, 0xB2)
    );
    assert_eq!([e.leader_first - r.leader_first, e.bit - r.bit, e.bit_flag - r.bit_flag], [14.0, 2.0, 2.0]);
    assert_eq!([e.bit_byte, e.bit_first_byte], [r.bit_byte - 32.0, r.bit_byte - 32.0]);
    assert_eq!((e.wait, e.wait_turn, e.leader_pairs, EDGE.leader_pairs), (80_642.0, 13.0, 60, 60));
    assert_eq!((e.flag, e.parity, e.pairs), (false, true, 8));
    assert_eq!((EDGE.zero, EDGE.one, EDGE.pilot_halves), (550.0, 1100.0, 250));
    const { assert!(!EDGE.headers && EDGE.checksum && EDGE.whole_bytes) };
}

/// A 292-byte BASIC block as the releases' are, flag and parity byte included, with `pieces` at
/// their offsets and every other byte 0.
fn basic(pieces: &[(usize, &[u8])]) -> Vec<u8> {
    let mut b = vec![0x00; 292];
    b[..5].copy_from_slice(&[0xFF, 0x00, 0x01, 0x0B, 0x01]);
    for &(at, piece) in pieces {
        b[at..at + piece.len()].copy_from_slice(piece);
    }
    b[291] = b[..291].iter().fold(0, |x, &v| x ^ v);
    b
}

#[test]
fn the_signature_is_the_routines_lock_and_its_bit_loops_compare() {
    // The routine at 0x19 of the block, where its BASIC loader's stub copies it from; anywhere
    // else in the block too, the compare at its distance behind the lock.
    let at = 0x19;
    let named = basic(&[(at + LOCK_AT, &LOCK), (at + COMPARE_AT, &COMPARE)]);
    assert_eq!((recognise(&named), routine(&named)), (Some(Signature::Edge), Some(at)));
    let moved = basic(&[(0x40 + LOCK_AT, &LOCK), (0x40 + COMPARE_AT, &COMPARE)]);
    assert_eq!(routine(&moved), Some(0x40));
    // Either piece alone names nothing; nor does the lock with the ROM's bit loop's compare
    // behind it, as another loader's copy has, the compare a byte off, or the ROM's own leader.
    assert_eq!(recognise(&basic(&[(at + LOCK_AT, &LOCK)])), None);
    assert_eq!(recognise(&basic(&[(at + COMPARE_AT, &COMPARE)])), None);
    let mut rom_bits = COMPARE;
    rom_bits[1] = 0xCB;
    assert_eq!(recognise(&basic(&[(at + LOCK_AT, &LOCK), (at + COMPARE_AT, &rom_bits)])), None);
    assert_eq!(recognise(&basic(&[(at + LOCK_AT, &LOCK), (at + COMPARE_AT + 1, &COMPARE)])), None);
    let rom_leader =
        [0x06, 0x9C, 0xCD, 0xE3, 0x05, 0x30, 0xE4, 0x3E, 0xC6, 0xB8, 0x30, 0xE0, 0x24, 0x20, 0xF1];
    assert_eq!(recognise(&basic(&[(at + LOCK_AT, &rom_leader), (at + COMPARE_AT, &COMPARE)])), None);
    assert_eq!(asks(&[]), None);
    assert_eq!(Signature::Edge.loader(), By::Edge);
    assert_eq!(Signature::Edge.title(), "Edge");
    assert_eq!(By::by_name("edge"), Some(By::Edge));
    assert_eq!(By::Edge.schemes(), std::slice::from_ref(&EDGE));
    assert!(By::Edge.checksum());
    assert_eq!(Loaders::all().iter().position(|l| *l == Loaders::Only(By::Edge)), Some(14));
}

// ---- the reader -------------------------------------------------------------------------

use common::degrade::{hiss, wow};
use common::{lengths, span, stereo_wav, trash};
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::parser::parse_tzx;
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding};
use tapeti_decode::loaders::edge::{table, Entry, BIT_LOOP, JUMP_AT, WALK};
use tapeti_decode::pulses::of_blocks;
use tapeti_decode::waveform::filter::Filter;

/// The routine as a BASIC loader carries it, 256 bytes copied to `base`: the head walking a table
/// of `entries` down from `top`, [`LOCK`], [`COMPARE`] and the bit loop's jump at their offsets,
/// the jump into `game` behind the last block, and the entries below `top`, each with two bytes
/// the walk never reads; the rest 0.
fn routine_at(base: u16, top: u16, entries: &[Entry], game: u16) -> Vec<u8> {
    let mut code = vec![0u8; 256];
    let [tl, th] = top.to_le_bytes();
    code[..8].copy_from_slice(&[0x31, 0xFF, 0xFF, 0x21, tl, th, 0x06, entries.len() as u8]);
    code[8..8 + WALK.len()].copy_from_slice(&WALK);
    code[LOCK_AT..LOCK_AT + LOCK.len()].copy_from_slice(&LOCK);
    code[COMPARE_AT..COMPARE_AT + COMPARE.len()].copy_from_slice(&COMPARE);
    let [jl, jh] = (base + BIT_LOOP).to_le_bytes();
    code[JUMP_AT..JUMP_AT + 3].copy_from_slice(&[0xD2, jl, jh]);
    let [gl, gh] = game.to_le_bytes();
    code[0x96..0x99].copy_from_slice(&[0xC3, gl, gh]);
    for (k, e) in entries.iter().enumerate() {
        let at = usize::from(top - base) - 6 * (k + 1);
        let [cl, ch] = e.count.to_le_bytes();
        let [al, ah] = e.at.to_le_bytes();
        code[at..at + 6].copy_from_slice(&[cl, ch, al, ah, 0x00, 0x5D]);
    }
    code
}

/// The BASIC loader's block, flag and parity byte included: line 1 a REM holding the stub `LD
/// HL,5CE3h; LD DE,base; LD BC,0100h; LDIR; JP base` and `code` behind it at 0x19 of the block,
/// line 2 `RANDOMIZE USR 23765`, the stub.
fn loader(code: &[u8], base: u16) -> Vec<u8> {
    let [bl, bh] = base.to_le_bytes();
    let mut line1 = vec![0xEA, 0x20, 0x20, 0x20, 0x20, 0x20];
    line1.extend([0x21, 0xE3, 0x5C, 0x11, bl, bh, 0x01, 0x00, 0x01, 0xED, 0xB0, 0xC3, bl, bh]);
    line1.extend(code);
    line1.push(0x0D);
    let mut line2 = vec![0xF9, 0xC0];
    line2.extend(b"23765");
    line2.extend([0x0E, 0x00, 0x00, 0xD5, 0x5C, 0x00, 0x0D]);
    let mut d = vec![0xFF];
    for (n, body) in [(1u16, line1), (2, line2)] {
        d.extend(n.to_be_bytes());
        d.extend((body.len() as u16).to_le_bytes());
        d.extend(body);
    }
    d.push(d.iter().fold(0, |x, &v| x ^ v));
    d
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

/// A ROM header of type `kind` named `name` asking for `len` bytes, with `param1` as the type has it.
fn rom_header(kind: u8, name: &str, len: usize, param1: u16) -> Block {
    let mut h = vec![kind];
    h.extend(format!("{name:<10}").as_bytes());
    h.extend((len as u16).to_le_bytes());
    h.extend(param1.to_le_bytes());
    h.extend((len as u16).to_le_bytes());
    standard(framed(0x00, &h), 1000)
}

/// The Program header and the BASIC loader carrying `code`, the loader's pause 0 as the releases
/// write it.
fn front(code: &[u8], base: u16) -> Vec<Block> {
    let basic = loader(code, base);
    vec![rom_header(0, "demo", basic.len() - 2, 1), standard(basic, 0)]
}

/// A block as the routine's saver writes it: `bytes` and the parity byte that XORs them to 0.
fn saved(bytes: &[u8]) -> Vec<u8> {
    let mut d = bytes.to_vec();
    d.push(d.iter().fold(0, |x, &v| x ^ v));
    d
}

/// A block as the files write one: a turbo block at the saver's timings behind `pilot`
/// half-waves.
fn turbo(data: Vec<u8>, pilot: u16, pause: u16) -> Block {
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero: 550,
        one: 1100,
        pilot_len: pilot,
        used_bits: 8,
        pause,
        data,
    })
}

const SCREEN: Entry = Entry { count: 300, at: 0x4000 };
const GAME: Entry = Entry { count: 1000, at: 0x6000 };

/// A tape as the releases are: the BASIC loader carrying the routine at `FF00` with a table of
/// `entries`, then each entry's block of filler from `seed` on behind `pilot` half-waves, pause 0
/// between and `last` ms behind the last.
fn tape(entries: &[Entry], pilot: u16, last: u16, seed: u64) -> Vec<Block> {
    let mut t = front(&routine_at(0xFF00, 0xFFC7, entries, 0x6100), 0xFF00);
    for (k, e) in entries.iter().enumerate() {
        let pause = if k + 1 == entries.len() { last } else { 0 };
        t.push(turbo(saved(&payload(seed + k as u64, usize::from(e.count))), pilot, pause));
    }
    t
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

/// The blocks a decode says Edge read, with the parity's verdict, and those whose signature
/// named it.
type ReadBy = (Vec<(usize, Option<bool>)>, Vec<(usize, Signature)>);

fn read_by(got: &Decoded) -> ReadBy {
    let (mut read, mut named) = (Vec::new(), Vec::new());
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: By::Edge, checked } => read.push((block, checked)),
            Finding::Loader { block, loader: By::Edge, signature } => named.push((block, signature)),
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

/// `got` reads `tape` whole, every turbo block Edge's with its parity holding, the blocks at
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
fn a_tape_of_two_blocks_reads_whole_and_the_rom_keeps_raw_signal() {
    let t = tape(&[SCREEN, GAME], 250, 1000, 10);
    let got = decode(&t, Loaders::Recognised);
    whole(&got, &t, &[(1, Signature::Edge)]);
    assert!(
        matches!(&got.blocks[2].body, Body::Turbo { pilot: 2168, sync1: 667, sync2: 735, zero: 550, one: 1100, used_bits: 8, pause: 0, data, .. } if data.len() == 301),
        "{:?}",
        got.blocks[2].body
    );
    assert!(matches!(&got.blocks[3].body, Body::Turbo { data, .. } if data.len() == 1001));
    // The ROM alone: a leader of 125 pairs is short of its 256, and the bytes behind it, every
    // pair a 0 bit, prove nothing, so both blocks stay raw signal.
    let rom = decode(&t, Loaders::Only(By::Rom));
    assert_eq!(read_blocks(&rom).len(), 2, "{:?}", rom.blocks);
    assert!(rom.blocks.iter().any(|b| matches!(b.body, Body::Csw { .. })), "{:?}", rom.blocks);
    assert!(read_by(&rom).0.is_empty());
}

#[test]
fn pilots_of_158_and_122_half_waves_lock_whole_and_one_of_121_reads_behind_a_short_leader() {
    // The pilot follows the loader's last bit with no pause between, so the edge the search finds
    // and the unchecked pair are the pilot's own first two half-waves: the row's 60 pairs lock
    // whole on 122, one more than behind a pause.
    for pilot in [158, 122] {
        let t = tape(&[SCREEN, GAME], pilot, 1000, 20);
        let got = decode(&t, Loaders::Recognised);
        whole(&got, &t, &[(1, Signature::Edge)]);
        assert!(
            !got.findings.iter().any(|f| matches!(f, Finding::ShortLeader { .. })),
            "{pilot}: {:?}",
            got.findings
        );
    }
    // Under a scheme whose saver writes no ROM blocks the block behind a short leader stands as
    // read.
    for pilot in [121, 120] {
        let t = tape(&[SCREEN, GAME], pilot, 1000, 21);
        let got = decode(&t, Loaders::Recognised);
        same(&got, &t).unwrap_or_else(|e| panic!("{pilot}: {e}\n{:?}", got.findings));
        assert_eq!(read_by(&got).0, vec![(2, Some(true)), (3, Some(true))], "{pilot}: {:?}", got.findings);
        assert!(got.findings.contains(&Finding::ShortLeader { block: 2 }), "{pilot}: {:?}", got.findings);
    }
}

#[test]
fn the_roms_reading_of_0x00_bytes_behind_its_own_whole_lock_gives_way_and_stops_at_the_second_pilot() {
    // A first pilot the ROM's 256 pairs lock on: its bit loop reads every pair of the block as a
    // 0 bit, a block of 0x00 bytes proving nothing, and stops where the second pilot's run begins.
    let mut t = tape(&[SCREEN, GAME], 250, 1000, 30);
    let Body::Turbo { pilot_len, .. } = &mut t[2].body else { unreachable!() };
    *pilot_len = 520;
    let got = decode(&t, Loaders::Recognised);
    whole(&got, &t, &[(1, Signature::Edge)]);
    let rom = decode(&t, Loaders::Only(By::Rom));
    let read = read_blocks(&rom);
    assert_eq!(read.len(), 3, "{:?}", rom.blocks);
    assert!(
        matches!(&read[2].body, Body::Standard { data, .. } if data.len() == 301 && data.iter().all(|&b| b == 0)),
        "{:?}",
        read[2].body
    );
}

#[test]
fn a_first_block_opening_with_a_hundred_0x00_bytes_is_data() {
    let mut t = tape(&[SCREEN, GAME], 250, 1000, 40);
    let mut first = vec![0u8; 100];
    first.extend(payload(41, 200));
    t[2] = turbo(saved(&first), 250, 0);
    let got = decode(&t, Loaders::Recognised);
    whole(&got, &t, &[(1, Signature::Edge)]);
    assert!(!got.findings.iter().any(|f| matches!(f, Finding::Lost { .. })), "{:?}", got.findings);
}

#[test]
fn a_block_cut_by_the_recordings_end_is_the_loaders_as_far_as_it_goes_and_ends_the_part() {
    let t = tape(&[SCREEN, GAME], 250, 1000, 50);
    let p = of_blocks(&t).unwrap();
    // The second block's last 40 bytes and the two pulses of its pause.
    let cut = &p[..p.len() - 40 * 16 - 2];
    let got =
        decode_pulses_as(Loaders::Recognised, cut, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    assert_eq!(read_blocks(&got).len(), 4, "{:?}", got.findings);
    let Body::Turbo { data, zero: 550, one: 1100, used_bits: 8, .. } = &got.blocks[3].body else {
        panic!("{:?}", got.blocks[3].body)
    };
    assert_eq!(data[..], saved(&payload(51, 1000))[..961], "{:?}", got.findings);
    assert!(
        got.findings.contains(&Finding::Short { block: 3, expected: 1001, read: 961 }),
        "{:?}",
        got.findings
    );
    assert_eq!(read_by(&got).0.len(), 2, "{:?}", got.findings);
}

#[test]
fn the_block_behind_a_block_cut_short_is_read_by_the_routines_saver_s_timings() {
    // A splice 100 bytes into the first block: 20 bytes' pulses become one of 10,000 T, too long
    // a gap to read on through. The part ends at that block, and the game's block behind it is
    // still the routine's saver's, read by the row.
    let t = tape(&[SCREEN, GAME], 250, 1000, 10);
    let mut l = lengths(&of_blocks(&t).unwrap());
    let sync = (0..l.len() - 1).filter(|&i| l[i] == 667 && l[i + 1] == 735).nth(2).unwrap();
    let at = sync + 2 + 16 * 100;
    l.splice(at..at + 320, [10_000]);
    let got = decode_pulses_as(
        Loaders::Recognised,
        &common::pulses(&l),
        3_500_000,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    let game = bytes_of(&t[3]).unwrap();
    let at = got.blocks.iter().position(
        |b| matches!(&b.body, Body::Turbo { data, zero: 550, one: 1100, used_bits: 8, .. } if data == game),
    );
    let at = at.unwrap_or_else(|| panic!("{:?}\n{:?}", got.blocks, got.findings));
    assert!(read_by(&got).0.contains(&(at, Some(true))), "{:?}", got.findings);
}

#[test]
fn a_standard_block_in_an_entrys_place_is_the_roms_and_ends_the_part() {
    // A ROM block a byte longer than the second entry, and one as long: the loader's lock reads its
    // pairs as 1 bits, bytes of 0xFF to the length asked or short of it, and the ROM's reading
    // proves itself with its bits at the ROM's saver's lengths.
    for extra in [1, 0] {
        let mut t = front(&routine_at(0xFF00, 0xFFC7, &[SCREEN, GAME], 0x6100), 0xFF00);
        t.push(turbo(saved(&payload(60, 300)), 250, 0));
        t.push(standard(framed(0xFF, &payload(61, 999 + extra)), 1000));
        t.push(standard(framed(0xFF, &payload(62, 0x200)), 1000));
        let got = decode(&t, Loaders::Recognised);
        same(&got, &t).unwrap_or_else(|e| panic!("{extra}: {e}\n{:?}", got.findings));
        assert_eq!(read_by(&got).0, vec![(2, Some(true))], "{extra}: {:?}", got.findings);
        no_problem(&got);
    }
}

#[test]
fn a_standard_block_shorter_than_its_entry_is_the_roms_and_ends_the_part() {
    // The loader reads the ROM's pairs as 1 bits and stops short of the entry with the block; the
    // ROM's reading proves itself at the ROM's saver's timing.
    let mut t = front(&routine_at(0xFF00, 0xFFC7, &[SCREEN, GAME], 0x6100), 0xFF00);
    t.push(turbo(saved(&payload(60, 300)), 250, 0));
    t.push(standard(framed(0xFF, &payload(61, 900)), 1000));
    let got = decode(&t, Loaders::Recognised);
    same(&got, &t).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert_eq!(read_by(&got).0, vec![(2, Some(true))], "{:?}", got.findings);
    no_problem(&got);
}

#[test]
fn a_rom_header_named_with_control_codes_in_an_entrys_place_is_the_roms() {
    // A printable name, then one opening with `INK 2` (`Proof::Trivial`, but a header the ROM
    // honours), the header's pause 1 s and 3 s: the header and the block it asks for are the ROM's.
    for (name, pause) in [("demo", 1000), ("\x10\x02demo", 1000), ("\x10\x02demo", 3000)] {
        let mut t = front(&routine_at(0xFF00, 0xFFC7, &[SCREEN, GAME], 0x6100), 0xFF00);
        let Body::Standard { data: header, .. } = rom_header(3, name, 0x200, 0x8000).body else {
            unreachable!()
        };
        t.push(standard(header, pause));
        t.push(standard(framed(0xFF, &payload(30, 0x200)), 1000));
        let got = decode(&t, Loaders::Recognised);
        same(&got, &t).unwrap_or_else(|e| panic!("{name:?}, {pause}: {e}\n{:?}", got.findings));
        assert!(turbo_blocks(&got).is_empty(), "{name:?}, {pause}: {:?}", got.blocks);
    }
}

/// `data` at the ROM's timings behind `pilot` half-waves, as a turbo block writes it.
fn rom_timed(data: Vec<u8>, pilot: u16) -> Block {
    Block::new(Body::Turbo {
        pilot: 2168,
        sync1: 667,
        sync2: 735,
        zero: 855,
        one: 1710,
        pilot_len: pilot,
        used_bits: 8,
        pause: 1000,
        data,
    })
}

#[test]
fn under_edge_alone_a_rom_block_behind_a_short_pilot_is_the_roms() {
    // A leader the ROM's lock calls short and Edge's row's takes whole: the ROM's reading of a header
    // behind 160 or 300 half-waves, or of a headerless block proving itself behind 300 (100 pairs or
    // more, where it stands on its own proof), is not Edge's bytes, the row reading the ROM's pairs as 1s.
    let Body::Standard { data: header, .. } = rom_header(3, "demo", 0x200, 0x8000).body else {
        unreachable!()
    };
    let block = framed(0xFF, &payload(40, 0x200));
    for (pilot, first) in [(160, header.clone()), (300, header.clone()), (300, block.clone())] {
        {
            let t = [rom_timed(first.clone(), pilot), standard(block.clone(), 1000)];
            let got = decode(&t, Loaders::Only(By::Edge));
            let read: Vec<&Block> = read_blocks(&got);
            assert!(
                matches!(read.first().map(|b| &b.body), Some(Body::Standard { data, .. }) if *data == first),
                "{pilot}: {:?}\n{:?}",
                got.blocks,
                got.findings
            );
        }
    }
}

#[test]
fn the_blocks_the_game_loads_behind_the_part_are_the_roms_and_a_header_hands_the_tape_back() {
    let mut t = tape(&[SCREEN, GAME], 250, 1000, 70);
    t.push(standard(framed(0xFF, &payload(72, 0x300)), 1000));
    t.push(rom_header(3, "next", 0x200, 0x8000));
    t.push(standard(framed(0xFF, &payload(73, 0x200)), 1000));
    let got = decode(&t, Loaders::Recognised);
    whole(&got, &t, &[(1, Signature::Edge)]);
    assert!(got.blocks[4..7].iter().all(|b| matches!(b.body, Body::Standard { .. })), "{:?}", got.blocks);
    // A block at the loader's speed behind the header is nobody's: the ROM is loading again.
    t.push(turbo(saved(&payload(74, 300)), 250, 1000));
    let got = decode(&t, Loaders::Recognised);
    assert_eq!(read_by(&got).0.len(), 2, "{:?}", got.findings);
    assert_eq!(read_blocks(&got).len(), t.len() - 1, "{:?}", got.blocks);
    assert!(got.blocks.iter().any(|b| matches!(b.body, Body::Csw { .. })), "{:?}", got.blocks);
}

#[test]
fn a_dropout_inside_a_block_is_read_on_behind_it_and_the_next_block_reads() {
    let t = tape(&[SCREEN, GAME], 250, 1000, 80);
    let p = of_blocks(&t).unwrap();
    let mut l = lengths(&p);
    // Inside the first block, three 1 bits of one byte replaced by one gap as long as all three, 6,600 T,
    // past the pair the loader's bit loop times out at; a gap of two, 4,400 T, is a 1 pair to it still.
    // The bits begin behind the third sync pair, the header's and the loader's coming first, with no flag.
    let sync = (0..l.len() - 1).filter(|&i| l[i] == 667 && l[i + 1] == 735).nth(2).unwrap();
    let first = saved(&payload(80, 300));
    let ones: Vec<bool> =
        first[8..].iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1)).collect();
    let k = (0..ones.len() - 2).find(|&k| ones[k..k + 3].iter().all(|&o| o) && k % 8 <= 5).unwrap();
    let at = sync + 2 + 16 * 8 + 2 * k;
    assert_eq!(&l[at..at + 6], &[1100; 6], "{:?}", &l[at - 4..at + 8]);
    l.splice(at..at + 6, [6600]);
    let got = decode_pulses_as(
        Loaders::Recognised,
        &common::pulses(&l),
        3_500_000,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(read_blocks(&got).len(), t.len(), "{:?}", got.findings);
    let Body::Turbo { data, .. } = &got.blocks[2].body else { panic!("{:?}", got.blocks[2].body) };
    let mut want = first.clone();
    let bit = 64 + k;
    want[bit / 8] &= !(0xE0 >> (bit % 8));
    assert_eq!(data, &want, "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::Dropout { block: 2, from: bit, bits: 3 }), "{:?}", got.findings);
    assert!(got.findings.contains(&Finding::BadChecksum { block: 2 }), "{:?}", got.findings);
    assert_eq!(read_by(&got).0, vec![(2, Some(false)), (3, Some(true))], "{:?}", got.findings);
    assert_eq!(bytes_of(&got.blocks[3]), bytes_of(&t[3]));
}

#[test]
fn a_table_of_three_entries_loads_three_blocks() {
    let third = Entry { count: 0x100, at: 0x5B00 };
    let t = tape(&[SCREEN, GAME, third], 250, 1000, 90);
    let got = decode(&t, Loaders::Recognised);
    whole(&got, &t, &[(1, Signature::Edge)]);
    assert_eq!(turbo_blocks(&got), [2, 3, 4]);
}

#[test]
fn a_routine_at_another_base_asks_the_same_lengths() {
    let mut t = front(&routine_at(0xFE40, 0xFF07, &[SCREEN, GAME], 0x6100), 0xFE40);
    assert_eq!(table(bytes_of(&t[1]).unwrap()), Some(vec![SCREEN, GAME]));
    t.push(turbo(saved(&payload(95, 300)), 250, 0));
    t.push(turbo(saved(&payload(96, 1000)), 250, 1000));
    let got = decode(&t, Loaders::Recognised);
    whole(&got, &t, &[(1, Signature::Edge)]);
}

#[test]
fn only_edge_reads_a_recording_that_starts_past_the_basic_loader_and_only_rom_keeps_raw_signal() {
    // No loader block: nothing asks a length, and each pilot is read to where its bits stop,
    // which is the block's end, the parity byte last.
    let t = tape(&[SCREEN, GAME], 250, 1000, 100);
    let side = &t[2..];
    let got = decode(side, Loaders::Only(By::Edge));
    whole(&got, side, &[]);
    let rom = decode(side, Loaders::Only(By::Rom));
    assert!(read_blocks(&rom).is_empty(), "{:?}", rom.blocks);
    assert!(rom.blocks.iter().any(|b| matches!(b.body, Body::Csw { .. })), "{:?}", rom.blocks);
    // With the loader in front, the forced pick reads as the default does.
    let got = decode(&t, Loaders::Only(By::Edge));
    whole(&got, &t, &[]);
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
fn a_stereo_recording_with_a_channel_damaged_over_one_block_reads_whole_from_both() {
    // The left channel over the second block, the right over the header: each is read on the
    // other alone.
    let t = tape(&[SCREEN, GAME], 250, 1000, 110);
    let (mut left, mut right) = (render(&t), render(&t));
    trash(&mut left, span(&t, 3, render), 3);
    trash(&mut right, span(&t, 0, render), 4);
    let got = decode_wav(&stereo_wav(&left, &right));
    same(&got, &t).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    let (read, named) = read_by(&got);
    assert_eq!(
        (read, named),
        (vec![(2, Some(true)), (3, Some(true))], vec![(1, Signature::Edge)]),
        "{:?}",
        got.findings
    );
    assert!(got.findings.iter().any(|f| matches!(f, Finding::FromChannel { .. })), "{:?}", got.findings);
}

fn carrying(blocks: &[Block]) -> Vec<&Block> {
    blocks.iter().filter(|b| bytes_of(b).is_some()).collect()
}

/// `got` reads the sample tape `tape` whole: every block of bytes back, both turbo blocks Edge's
/// with the parity holding, the loader named once.
fn sample_whole(got: &Decoded, tape: &[Block], what: &str) {
    let (want, read) = (carrying(tape), carrying(&got.blocks));
    assert_eq!(read.len(), want.len(), "{what}: {:?}", got.findings);
    for (g, w) in read.iter().zip(&want) {
        assert_eq!(bytes_of(g), bytes_of(w), "{what}");
    }
    let (by, named) = read_by(got);
    assert_eq!((by.len(), named.len()), (2, 1), "{what}: {:?}", got.findings);
    assert!(by.iter().all(|&(_, c)| c == Some(true)), "{what}: {:?}", got.findings);
    assert!(matches!(read.last().map(|b| &b.body), Some(Body::Standard { .. })), "{what}: {:?}", read.last());
    no_problem(got);
}

#[test]
fn the_sample_tape_reads_whole() {
    // The BASIC loader carrying the routine with a table of two entries, a screen and a game at
    // its speed, and a block the game loads through the ROM behind them.
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (Edge).tzx").unwrap();
    let t = parse_tzx(&bytes).unwrap().blocks;
    let basic = bytes_of(&t[2]).unwrap();
    assert_eq!(routine(basic), Some(0x19));
    assert_eq!(
        table(basic),
        Some(vec![Entry { count: 0x1B00, at: 0x4000 }, Entry { count: 0x1000, at: 0x6000 }])
    );
    let got = decode(&t, Loaders::Recognised);
    sample_whole(&got, &t, "pulses");
}

#[test]
fn a_recording_of_the_sample_reads_whole_through_hiss_and_wow() {
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (Edge).tzx").unwrap();
    let t = parse_tzx(&bytes).unwrap().blocks;
    let x = render(&t);
    for (what, worn) in [("clean", x.clone()), ("hiss", hiss(&x, 24, 7)), ("wow", wow(&x, 44100, 0.05, 1.0))]
    {
        let got = decode_wav(&encode_wav(&worn, 44100, 16));
        sample_whole(&got, &t, what);
    }
}
