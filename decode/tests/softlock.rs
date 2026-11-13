// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Softlock's loader run at every phase (`common::rom`, with its own [`Loop`]s, counted from the
//! copy's code): `LD-BYTES` at `FF00` with an edge routine 80 T quicker, its bits read least
//! significant first, in its three forms. Then the stream behind the first block
//! (`common::softlock`), each byte's first bit with the walk's work in front of it, and the
//! threshold the schemes read every position by. Then the signature.

mod common;

use common::bounds::{holds_locking, payload, pulses, short_halves, Frame, Nominal, Quantity};
use common::rom::Loop;
use common::softlock::{stream, Stream, Tail, DESCRIPTOR};
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature, SOFTLOCK};

/// The saver's half-waves as the files in circulation carry them.
const SAVER: Nominal = Nominal { pilot: 2165.0, sync1: 714.0, sync2: 714.0, zero: 673.0, one: 1346.0 };

/// The bounds the copy's own edge routine sets in the lock, and its bit loop's: the first sync
/// pulse to ten reads behind a pilot pulse, the second to what the counter leaves; a 0 pair to the
/// low end of a position's band (see `band`) at a byte's first bit, a 1 from its top at the flag's,
/// the loop run out past the wrap; any half a read falls in. As for the ROM's loop, the pilot's own
/// length and the fast end are left out: they are where the second's wait lands against the pairs.
fn bounds(speed: f64, sync1: f64, sync2: f64, zero: [f64; 2], one: [f64; 2]) -> Vec<(Quantity, f64, f64)> {
    let mut b = vec![
        (Quantity::Speed, speed, speed + 1.0),
        (Quantity::Sync1, 59.0, 58.0),
        (Quantity::Sync1, sync1, sync1 + 1.0),
        (Quantity::Sync2, 59.0, 58.0),
        (Quantity::Sync2, sync2, sync2 + 1.0),
        (Quantity::ZeroPair, zero[0], zero[0] - 1.0),
        (Quantity::ZeroPair, zero[1], zero[1] + 1.0),
        (Quantity::OnePair, one[0], one[0] - 1.0),
        (Quantity::OnePair, one[1], one[1] + 1.0),
    ];
    b.extend(short_halves(59.0));
    b
}

#[test]
fn the_copys_loop_holds_its_bounds() {
    // The ROM's lock 80 T quicker an edge; the 0 pair at a byte's first bit, the 1 at the flag's; at a
    // tape 1.356 slow the first sync pulse is too long. The lock takes 2,128 half-waves with `B` at 0,
    // 2,130 where the caller's `B` leaves the wait its longest.
    let b = bounds(1356.0, 968.0, 3216.0, [820.0, 1964.0], [2038.0, 7982.0]);
    holds_locking(Loop::SOFTLOCK, &Frame::rom(), &SAVER, &b, (2128.0, 2130.0));
}

#[test]
fn the_copy_whose_lock_calls_the_roms_edges_has_the_roms_lock() {
    // The first sync pulse to the ROM's 1,048 T, the second to 3,376 T behind the saver's 714 T
    // first; the bits as the copy's own; a tape to 1.459 slow, where a 0 pair reaches its band's low end.
    let b = bounds(1459.0, 1048.0, 3376.0, [820.0, 1964.0], [2038.0, 7982.0]);
    holds_locking(Loop::SOFTLOCK_ROM_LOCK, &Frame::rom(), &SAVER, &b, (2128.0, 2130.0));
}

#[test]
fn the_copy_whose_edge_cycles_the_border_reads_its_bits_28_t_on() {
    // 14 T more behind each edge of a bit: a pair's bounds 28 T on, the flag's first edge read by
    // the ROM's routine and so 14 T on.
    let b = bounds(1468.0, 1048.0, 3376.0, [846.0, 1992.0], [2054.0, 8010.0]);
    holds_locking(Loop::SOFTLOCK_CYCLING, &Frame::rom(), &SAVER, &b, (2128.0, 2130.0));
}

// ---- the stream ---------------------------------------------------------------------------

fn bits_of(b: u8) -> impl Iterator<Item = bool> {
    (0..8).map(move |k| b >> (7 - k) & 1 == 1)
}

fn xor(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |x, &b| x ^ b)
}

/// Where a pair is varied: a byte's first bit, by the byte's index on tape.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pos {
    /// The flag's.
    Flag,
    /// The first data byte's.
    FirstByte,
    /// A later data byte's.
    Byte,
    /// A bit inside the second data byte.
    Mid,
    /// The step's `k`-th byte, from 0.
    Descriptor(usize),
    /// The sub-block's first byte.
    Sub,
}

/// A first block of four bytes behind the flag `0xFF` and its check byte, then one step under
/// `tail`: the count and the address, and the sub-block with the saver's check byte, which brings
/// the four and the sub-block to 0. Where `ones` is set every varied position's first bit is a 1,
/// else a 0: a count of `111h` or `10h` and an address whose low bits say the same.
struct Shape {
    bytes: Vec<u8>,
    want: Stream,
    tail: Tail,
}

impl Shape {
    fn new(tail: Tail, ones: bool) -> Shape {
        let mut first = vec![0xFF];
        first.extend(payload(9, 4));
        first.push(xor(&first));
        let (count, at): (u16, u16) = if ones { (0x111, 0x8101) } else { (0x10, 0x8000) };
        let [c0, c1] = count.to_le_bytes();
        let [a0, a1] = at.to_le_bytes();
        let d = [c0, c1, a0, a1].map(u8::reverse_bits);
        let mut sub = payload(5, usize::from(count));
        sub[0] = sub[0] & 0x7F | u8::from(ones) << 7;
        sub.push(xor(&d) ^ xor(&sub));
        let bytes = [&first[..], &d[..], &sub[..]].concat();
        Shape { bytes, want: Stream { first, steps: vec![(d, sub)] }, tail }
    }

    /// The bit `pos` names: the flag is byte 0, the first block's data bytes 1 to 4, its check byte
    /// 5, the step's four 6 to 9 and the sub-block's first 10.
    fn bit(&self, pos: Pos) -> usize {
        match pos {
            Pos::Flag => 0,
            Pos::FirstByte => 8,
            Pos::Byte => 16,
            Pos::Mid => 19,
            Pos::Descriptor(k) => 8 * (6 + k),
            Pos::Sub => 80,
        }
    }

    /// The half-waves, the pair at `pos` made `x` T-states where given.
    fn halves(&self, vary: Option<(Pos, f64)>) -> Vec<f64> {
        let mut v = vec![100.0];
        v.extend(std::iter::repeat_n(SAVER.pilot, 3223));
        v.extend([SAVER.sync1, SAVER.sync2]);
        let at = vary.map(|(pos, x)| (self.bit(pos), x));
        for (i, bit) in self.bytes.iter().flat_map(|&b| bits_of(b)).enumerate() {
            match at {
                Some((k, x)) if k == i => v.extend([(x / 2.0).floor(), (x / 2.0).ceil()]),
                _ => {
                    let h = if bit { SAVER.one } else { SAVER.zero };
                    v.extend([h, h]);
                }
            }
        }
        v.push(1_000_000.0);
        v
    }

    /// Whether every phase of `lp` reads the stream right with the pair at `pos` made `x`.
    fn every(&self, lp: Loop, pos: Pos, x: f64) -> bool {
        let p = pulses(&self.halves(Some((pos, x))));
        (0..59).all(|phase| stream(lp, &p, f64::from(phase), 4, &[self.tail]).as_ref() == Some(&self.want))
    }
}

/// A position's band in `lp`: every phase reads a 0 pair at `zero` and some phase not 1 T longer,
/// every phase a 1 pair at `one` and some not 1 T shorter, where the shapes give the position
/// each value.
fn band(lp: Loop, tail: Tail, pos: Pos, zero: Option<f64>, one: Option<f64>) {
    let (z, o) = (Shape::new(tail, false), Shape::new(tail, true));
    if let Some(x) = zero {
        assert!(z.every(lp, pos, x) && !z.every(lp, pos, x + 1.0), "{tail:?} {pos:?}: a 0 to {x}");
    }
    if let Some(x) = one {
        assert!(o.every(lp, pos, x) && !o.every(lp, pos, x - 1.0), "{tail:?} {pos:?}: a 1 from {x}");
    }
}

/// Every position's band, `(tail, position, a 0 to, a 1 from)`, in the copy's own form.
const BANDS: [(Tail, Pos, Option<f64>, Option<f64>); 13] = [
    (Tail::E, Pos::Flag, None, Some(2038.0)),
    (Tail::E, Pos::FirstByte, None, Some(2027.0)),
    (Tail::E, Pos::Byte, Some(1964.0), None),
    (Tail::E, Pos::Mid, Some(1967.0), None),
    (Tail::E, Pos::Descriptor(0), Some(1940.0), Some(1999.0)),
    (Tail::E, Pos::Descriptor(1), Some(1940.0), Some(1999.0)),
    (Tail::E, Pos::Descriptor(2), Some(1955.0), Some(2014.0)),
    (Tail::E, Pos::Descriptor(3), Some(1940.0), Some(1999.0)),
    (Tail::E, Pos::Sub, Some(1964.0), Some(2023.0)),
    (Tail::Plus, Pos::Sub, Some(1964.0), Some(2023.0)),
    (Tail::Minus, Pos::Sub, Some(1964.0), Some(2023.0)),
    (Tail::Y, Pos::Sub, Some(1961.0), Some(2020.0)),
    (Tail::S, Pos::Sub, Some(1982.0), Some(2041.0)),
];

#[test]
fn each_byte_of_the_stream_reads_in_the_band_the_walk_puts_it_in() {
    // A descriptor byte has the copy's way out and the walk's call in front of it where a byte of a
    // block has the store, 24 T less, and 15 T more behind `PUSH IX`; a sub-block's first byte has the tail:
    // `INC IXH`'s and `DEC IXH`'s at the store's T-state, `LD IY,nn`'s 3 T less, the stack-mover's 18 T more.
    for (tail, pos, zero, one) in BANDS {
        band(Loop::SOFTLOCK, tail, pos, zero, one);
    }
    assert_eq!(DESCRIPTOR, [-24.0, -24.0, -9.0, -24.0]);
    for (tail, pos, zero, one) in [BANDS[4], BANDS[8], BANDS[12]] {
        band(Loop::SOFTLOCK_ROM_LOCK, tail, pos, zero, one);
    }
    // The copy whose edge cycles the border: every band 28 T on, the flag's 14.
    let on = |x: Option<f64>, by: f64| x.map(|x| x + by);
    for (tail, pos, zero, one) in BANDS {
        let by = if pos == Pos::Flag { 14.0 } else { 28.0 };
        band(Loop::SOFTLOCK_CYCLING, tail, pos, on(zero, by), on(one, by));
    }
}

#[test]
fn one_threshold_lies_inside_every_band_of_every_form() {
    // The threshold above every low end and at or under every top: 1,982 to 1,999 T for the copy's own
    // form, the stack-moving tail included; 1,996 to 1,999 T for the copy whose lock calls the ROM's
    // edges and the one whose edge cycles the border, 28 T on, without that tail, which only the first has.
    let fits = |s: f64, bands: &[(Option<f64>, Option<f64>)]| {
        bands.iter().all(|&(zero, one)| zero.is_none_or(|z| s > z) && one.is_none_or(|o| s <= o))
    };
    let own: Vec<_> = BANDS.iter().map(|b| (b.2, b.3)).collect();
    assert!(fits(SOFTLOCK[0].one_above, &own));
    let cycling: Vec<_> = BANDS
        .iter()
        .filter(|b| b.0 != Tail::S)
        .map(|b| {
            let by = if b.1 == Pos::Flag { 14.0 } else { 28.0 };
            (b.2.map(|z| z + by), b.3.map(|o| o + by))
        })
        .collect();
    assert!(fits(SOFTLOCK[1].one_above, &[&own[..], &cycling[..]].concat()));
    assert_eq!([SOFTLOCK[0].one_above, SOFTLOCK[1].one_above], [1998.0, 1998.0]);
    // The cycling copy's figures lie within a read of the second scheme's.
    let lp = Loop::SOFTLOCK_CYCLING;
    let pair = |first: f64| first + lp.second - 2.0 * lp.read;
    let fold = |c: f64| c - lp.read * f64::from(lp.byte_b - lp.bit_b);
    let s = &SOFTLOCK[1];
    for (scheme, cycling) in [
        (s.bit_c, pair(lp.bit)),
        (s.bit_c_byte, fold(pair(lp.bit_byte))),
        (s.bit_c_first_byte, fold(pair(lp.bit_first_byte))),
        (s.bit_c_flag, pair(lp.bit_flag)),
    ] {
        assert!((cycling - scheme).abs() < s.read, "{scheme} against {cycling}");
    }
}

#[test]
fn the_bits_are_read_least_significant_first_and_written_as_they_play() {
    // The copy shifts each bit into `L` from `80h` with `RR L`: what it stores is the mirror of the
    // byte as it plays, which is what the oracle and the files carry. A count of 10h plays as 08h.
    let s = Shape::new(Tail::E, false);
    assert_eq!(s.want.steps[0].0[0], 0x08);
    let p = pulses(&s.halves(None));
    let got = stream(Loop::SOFTLOCK, &p, 0.0, 4, &[Tail::E]).unwrap();
    assert_eq!(got.steps[0].1.len(), 0x11);
    // The first block and each step with its sub-block XOR to 0, as the saver writes them.
    assert_eq!(xor(&got.first), 0);
    assert_eq!(xor(&got.steps[0].0) ^ xor(&got.steps[0].1), 0);
}

// ---- the signature ----------------------------------------------------------------------

/// A BASIC program block of `len` bytes, flag and parity byte included, carrying each piece at its
/// offset, the rest filler.
fn program(len: usize, pieces: &[(usize, &[u8])]) -> Vec<u8> {
    let mut d = vec![0xFFu8];
    d.extend(payload(3, len - 2));
    for &(at, piece) in pieces {
        d[at..at + piece.len()].copy_from_slice(piece);
    }
    d.push(xor(&d));
    d
}

const LOADING: &[u8] = b"LOADING";
/// The `POKE`'s operands: 23613 listed and 20107 stored, then `,0` and the next number's marker.
const POKE: &[u8] = &[b'2', b'3', b'6', b'1', b'3', 0x0E, 0x00, 0x00, 0x8B, 0x4E, 0x00, b',', b'0', 0x0E];

#[test]
fn the_text_its_basic_loader_prints_and_the_numbers_behind_it_name_it() {
    // `LOADING` at 0x42 and the `POKE`'s operands at 0x55, in programs of 323 to 467 bytes.
    for len in [323, 357, 467] {
        assert_eq!(recognise(&program(len, &[(0x42, LOADING), (0x55, POKE)])), Some(Signature::Softlock));
    }
    // One alone, either a byte off, or the second cut by the block's end names nothing.
    assert_eq!(recognise(&program(357, &[(0x42, LOADING)])), None);
    assert_eq!(recognise(&program(357, &[(0x55, POKE)])), None);
    assert_eq!(recognise(&program(357, &[(0x43, LOADING), (0x55, POKE)])), None);
    assert_eq!(recognise(&program(357, &[(0x42, LOADING), (0x56, POKE)])), None);
    let cut = program(357, &[(0x42, LOADING), (0x55, POKE)]);
    assert_eq!(recognise(&cut[..0x62]), None);
    assert_eq!(recognise(&cut[..0x63]), Some(Signature::Softlock));
    // `LOADING` in a game's code, far into a long block, names nothing either.
    assert_eq!(recognise(&program(0x4000, &[(0x1042, LOADING), (0x1055, POKE)])), None);
    assert_eq!(Signature::Softlock.loader(), By::Softlock);
    assert_eq!(Signature::Softlock.title(), "Softlock");
    assert_eq!(By::by_name("softlock"), Some(By::Softlock));
    assert_eq!(By::Softlock.schemes(), &SOFTLOCK);
    assert!(!By::Softlock.checksum());
    assert_eq!(Loaders::all().iter().position(|l| *l == Loaders::Only(By::Softlock)), Some(11));
    const { assert!(!SOFTLOCK[0].headers && !SOFTLOCK[0].whole_bytes && !SOFTLOCK[1].checksum) };
}

// ---- the reader -------------------------------------------------------------------------

use common::degrade::{hiss, wow};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding, Loss};
use tapeti_decode::loaders::softlock::{GROUP, HEAD};
use tapeti_decode::pulses::{from_tstates, of_blocks, Pulse};
use tapeti_decode::waveform::filter::Filter;

/// The five tails as a sub-block's load writes them at `5B1C`, stored bytes: the first block's
/// whole, the others over its front.
const TAIL_E: [u8; 9] = [0xDD, 0x7D, 0xDD, 0xB4, 0xC8, 0xD1, 0xC3, 0x70, 0xFF];
const TAIL_PLUS: [u8; 2] = [0xDD, 0x24];
const TAIL_MINUS: [u8; 2] = [0xDD, 0x25];
const TAIL_Y: [u8; 5] = [0xFD, 0x21, 0xD4, 0x23, 0x00];
const TAIL_S: [u8; 11] = [0xD1, 0xFD, 0xE1, 0x31, 0xC0, 0xFF, 0xFD, 0xE5, 0xC3, 0x70, 0xFF];
/// The title's code, which a load at `5B00` leaves in place of the head.
const TITLE: [u8; 6] = [0xAF, 0xD3, 0xFE, 0x21, 0x00, 0xAC];

/// Bytes as they play, from the bytes the copy stores.
fn played(stored: &[u8]) -> Vec<u8> {
    stored.iter().map(|b| b.reverse_bits()).collect()
}

/// The first block as it plays: the flag, `1C00h` bytes stored from `4000h` with `walk` at `5B00`
/// and filler from `seed` elsewhere, and the check byte that folds it to 0.
fn first_block(walk: &[u8], seed: u64) -> Vec<u8> {
    let mut stored = payload(seed, 0x1C00);
    stored[0x1B00..0x1B00 + walk.len()].copy_from_slice(walk);
    let mut block = vec![0xFF];
    block.extend(played(&stored));
    block.push(xor(&block));
    block
}

/// A step as it plays: its four bytes, `count` and `address` as the walk reads them, and its
/// sub-block of `count + 1` bytes, `stored` first and filler from `seed` behind, the last the check
/// byte that folds the pair to 0.
fn step(count: u16, address: u16, stored: &[u8], seed: u64) -> ([u8; 4], Vec<u8>) {
    let [c0, c1] = count.to_le_bytes();
    let [a0, a1] = address.to_le_bytes();
    let d = [c0, c1, a0, a1].map(u8::reverse_bits);
    let mut body = payload(seed, usize::from(count));
    body[..stored.len()].copy_from_slice(stored);
    let mut sub = played(&body);
    sub.push(xor(&d) ^ xor(&sub));
    (d, sub)
}

/// A stream as it plays: the first block, each step's four bytes and sub-block, and the bits
/// behind the title's load.
struct Played {
    first: Vec<u8>,
    steps: Vec<([u8; 4], Vec<u8>)>,
    rest: Vec<u8>,
}

/// The stream a release of the first form loads: the first block with the walk, a load under the
/// first block's tail, the loads that write `INC IXH`, under it `LD IY,nn` and the head back, then
/// `DEC IXH`, under which the title's load lands at `5B00` from a descriptor saying `5C00h`; one
/// byte behind it that nothing reads.
fn walked(seed: u64) -> Played {
    let reload: Vec<u8> = [&HEAD[..], &TAIL_E[..]].concat();
    Played {
        first: first_block(&reload, seed),
        steps: vec![
            step(0x20, 0x8000, &[], seed + 1),
            step(2, 0x5B1C, &TAIL_PLUS, seed + 2),
            step(0x10, 0x9B00, &[], seed + 3),
            step(5, 0x5A1C, &TAIL_Y, seed + 4),
            step(0x64, 0x5B00, &reload, seed + 5),
            step(2, 0x5B1C, &TAIL_MINUS, seed + 6),
            step(0x30, 0x5C00, &TITLE, seed + 7),
        ],
        rest: vec![0x00],
    }
}

fn turbo(data: Vec<u8>) -> Block {
    Block::new(Body::Turbo {
        pilot: 2165,
        sync1: 714,
        sync2: 714,
        zero: 673,
        one: 1346,
        pilot_len: 8300,
        used_bits: 8,
        pause: 0,
        data,
    })
}

fn data(bytes: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::PureData { zero: 673, one: 1346, used_bits: 8, pause, data: bytes })
}

fn standard(data: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::Standard { pause, data })
}

/// A header of type `kind` named `name` asking for `len` bytes.
fn header(kind: u8, name: &str, len: usize) -> Block {
    let mut h = vec![0x00, kind];
    h.extend(format!("{name:<10}").as_bytes());
    h.extend((len as u16).to_le_bytes());
    h.extend([0x00, 0x80, 0x00, 0x80]);
    h.push(xor(&h));
    standard(h, 1000)
}

/// The BASIC loader's header and program block, carrying the signature.
fn front() -> Vec<Block> {
    vec![header(0, "softlock", 355), standard(program(357, &[(0x42, LOADING), (0x55, POKE)]), 2000)]
}

/// The stream as the files in circulation write it, in group `group`, the pause on its last block.
fn written(s: &Played, group: usize, pause: u16) -> Vec<Block> {
    let mut v =
        vec![Block::new(Body::GroupStart { name: format!("{GROUP}{group}") }), turbo(s.first.clone())];
    for (d, sub) in &s.steps {
        v.push(data(d.to_vec(), 0));
        v.push(data(sub.clone(), 0));
    }
    v.push(data(s.rest.clone(), pause));
    v.push(Block::new(Body::GroupEnd));
    v
}

/// What the saver's fold says of each block of the stream, in order: the first block's own, none
/// on a descriptor, a sub-block's with its descriptor, none on the last block.
fn folds(s: &Played) -> Vec<Option<bool>> {
    let mut v = vec![Some(true)];
    for _ in &s.steps {
        v.extend([None, Some(true)]);
    }
    v.push(None);
    v
}

/// Every byte of the stream as it plays, which the ROM's loop reads as one block.
fn all_bytes(s: &Played) -> Vec<u8> {
    let mut v = s.first.clone();
    for (d, sub) in &s.steps {
        v.extend(d);
        v.extend(sub);
    }
    v.extend(&s.rest);
    v
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    let p = of_blocks(tape).unwrap();
    decode_pulses_as(loaders, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

/// `got` holds `want`'s blocks in order, raw signal and pause blocks left out: each the same but
/// for a pilot's count within 4 (the slicer loses a half-wave or three where the tone rises out of
/// the pause through hiss) and a pause within 2 ms and 1%.
fn same(got: &Decoded, want: &[Block]) -> Result<(), String> {
    let got: Vec<&Block> =
        got.blocks.iter().filter(|b| !matches!(b.body, Body::Csw { .. } | Body::Pause { .. })).collect();
    let kinds = |b: &[&Block]| b.iter().map(|b| format!("{:02x}", b.id())).collect::<Vec<_>>().join(" ");
    if got.len() != want.len() {
        let w: Vec<&Block> = want.iter().collect();
        return Err(format!(
            "{} blocks [{}] where the tape has {} [{}]",
            got.len(),
            kinds(&got),
            w.len(),
            kinds(&w)
        ));
    }
    let close = |a: u16, b: u16| a.abs_diff(b) <= 2 + b / 100;
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        let alike = match (&g.body, &w.body) {
            (
                Body::PureData { zero: za, one: oa, used_bits: ua, pause: pa, data: da },
                Body::PureData { zero: zb, one: ob, used_bits: ub, pause: pb, data: db },
            ) => (za, oa, ua, da) == (zb, ob, ub, db) && close(*pa, *pb),
            (Body::Standard { data: a, pause: pa }, Body::Standard { data: b, pause: pb }) => {
                a == b && close(*pa, *pb)
            }
            (
                Body::Turbo {
                    pilot: a1,
                    sync1: a2,
                    sync2: a3,
                    zero: a4,
                    one: a5,
                    pilot_len: pa,
                    used_bits: ua,
                    pause: qa,
                    data: da,
                },
                Body::Turbo {
                    pilot: b1,
                    sync1: b2,
                    sync2: b3,
                    zero: b4,
                    one: b5,
                    pilot_len: pb,
                    used_bits: ub,
                    pause: qb,
                    data: db,
                },
            ) => {
                (a1, a2, a3, a4, a5, ua, da) == (b1, b2, b3, b4, b5, ub, db)
                    && pa.abs_diff(*pb) <= 4
                    && close(*qa, *qb)
            }
            (a, b) => a == b,
        };
        if !alike {
            return Err(format!("block {i} is {:?}, not {:?}", g.body, w.body));
        }
    }
    Ok(())
}

/// The blocks `got` says Softlock read, with the fold, and those whose signature named it.
fn read_by(got: &Decoded) -> (Vec<(usize, Option<bool>)>, Vec<usize>) {
    let (mut read, mut named) = (Vec::new(), Vec::new());
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: By::Softlock, checked } => read.push((block, checked)),
            Finding::Loader { block, loader: By::Softlock, .. } => named.push(block),
            _ => {}
        }
    }
    (read, named)
}

/// The groups `got` holds, by name.
fn groups(got: &Decoded) -> Vec<&str> {
    got.blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::GroupStart { name } => Some(name.as_str()),
            _ => None,
        })
        .collect()
}

/// The folds `got` says of the stream's blocks, which follow its group's start, against `want`.
fn check_folds(got: &Decoded, want: &[Option<bool>]) {
    let (read, _) = read_by(got);
    let start = got.blocks.iter().position(|b| matches!(b.body, Body::GroupStart { .. })).unwrap() + 1;
    let blocks: Vec<usize> = read.iter().map(|&(b, _)| b).collect();
    assert_eq!(blocks, (start..start + want.len()).collect::<Vec<_>>(), "{:?}", got.findings);
    assert_eq!(read.iter().map(|&(_, c)| c).collect::<Vec<_>>(), want, "{:?}", got.findings);
}

#[test]
fn a_stream_reads_whole_through_every_tail_and_is_written_as_the_files_carry_it() {
    let s = walked(20);
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert_eq!(read_by(&got).1, vec![1]);
    check_folds(&got, &folds(&s));
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

#[test]
fn the_stack_tail_of_the_second_form_is_walked() {
    // Under `INC IXH` a load of eleven bytes at 5B1C writes the tail that moves the stack; the steps
    // behind it load at the address as read, the last the title's at 5B00.
    let reload: Vec<u8> = [&HEAD[..], &TAIL_E[..]].concat();
    let s = Played {
        first: first_block(&reload, 30),
        steps: vec![
            step(0x20, 0x8000, &[], 31),
            step(2, 0x5B1C, &TAIL_PLUS, 32),
            step(0x0B, 0x5A1C, &TAIL_S, 33),
            step(0x40, 0x6000, &[], 34),
            step(0x30, 0x5B00, &TITLE, 35),
        ],
        rest: vec![0x00],
    };
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    check_folds(&got, &folds(&s));
}

#[test]
fn a_pair_that_does_not_fold_is_said_and_the_walk_goes_on() {
    let mut s = walked(21);
    // A filler byte of the third step's sub-block, which lands nowhere near the walk.
    s.steps[2].1[3] ^= 0x10;
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    let mut want = folds(&s);
    want[6] = Some(false);
    check_folds(&got, &want);
    let bad: Vec<usize> = got
        .findings
        .iter()
        .filter_map(|f| match f {
            Finding::BadChecksum { block } => Some(*block),
            _ => None,
        })
        .collect();
    assert_eq!(bad, vec![3 + 6]);
}

#[test]
fn a_first_block_without_the_walk_is_no_part() {
    // The bytes at 5B00 are a jump, no head: the copy loads no stream there, and the pilot is read
    // as one block of every byte, as it is with no reader for the loader.
    let mut s = walked(22);
    s.first = first_block(&[0xC3, 0x00, 0x60], 22);
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let got = decode(&tape, Loaders::Recognised);
    assert!(groups(&got).is_empty(), "{:?}", got.findings);
    let all = all_bytes(&s);
    let whole = got.blocks.iter().any(|b| match &b.body {
        Body::Standard { data, .. } | Body::Turbo { data, .. } => *data == all,
        _ => false,
    });
    assert!(whole, "{:?}", got.blocks.iter().map(|b| b.id()).collect::<Vec<_>>());
    assert_eq!(read_by(&got).1, vec![1]);
}

#[test]
fn a_tail_the_walk_does_not_know_cuts_the_stream() {
    // The second step writes `DD 23` at 5B1C; the third step's four bytes are read, and the walk
    // cannot say what they load, so the stream ends there and the bytes behind are raw signal.
    let reload: Vec<u8> = [&HEAD[..], &TAIL_E[..]].concat();
    let s = Played {
        first: first_block(&reload, 40),
        steps: vec![
            step(0x20, 0x8000, &[], 41),
            step(2, 0x5B1C, &[0xDD, 0x23], 42),
            step(0x10, 0x9B00, &[], 43),
            step(0x30, 0x5C00, &TITLE, 44),
        ],
        rest: vec![0x00],
    };
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let got = decode(&tape, Loaders::Recognised);
    let kept: Vec<Block> = got
        .blocks
        .iter()
        .filter(|b| !matches!(b.body, Body::Csw { .. } | Body::Pause { .. }))
        .cloned()
        .collect();
    // The bytes behind the cut are a gap the third step's four bytes carry as their pause, said
    // to hold the rest of a block.
    let n = 2 + 2 + 4 + 2;
    let Some(Body::PureData { pause, .. }) = kept.get(n - 2).map(|b| &b.body) else {
        panic!("{:?}", got.findings)
    };
    let mut want: Vec<Block> = tape[..n - 2].to_vec();
    want.push(data(s.steps[2].0.to_vec(), *pause));
    want.push(Block::new(Body::GroupEnd));
    same(&Decoded { blocks: kept[..n.min(kept.len())].to_vec(), ..got.clone() }, &want)
        .unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    check_folds(&got, &[Some(true), None, Some(true), None, Some(true), None]);
    let lost =
        |f: &Finding| matches!(f, Finding::Lost { block: Some(b), what: Loss::Rest, .. } if *b == n - 2);
    assert!(got.findings.iter().any(lost), "{:?}", got.findings);
}

#[test]
fn a_sub_block_cut_by_the_recordings_end_is_cut() {
    let s = walked(23);
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let pulses = of_blocks(&tape).unwrap();
    // The recording ends 12 bytes before the last sub-block's end.
    let end = of_blocks(&tape[..tape.len() - 2]).unwrap().len() - 12 * 16;
    let got = decode_pulses_as(
        Loaders::Recognised,
        &pulses[..end],
        3_500_000,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    let mut want = folds(&s);
    want.truncate(want.len() - 1);
    *want.last_mut().unwrap() = Some(false);
    check_folds(&got, &want);
    let last = got.blocks.len() - 1;
    assert!(matches!(got.blocks[last].body, Body::GroupEnd), "{:?}", got.blocks[last].body);
    let Body::PureData { data, .. } = &got.blocks[last - 1].body else {
        panic!("{:?}", got.blocks[last - 1].body)
    };
    assert_eq!(data.len(), 0x31 - 12);
    assert!(got.findings.contains(&Finding::BadChecksum { block: last - 1 }), "{:?}", got.findings);
    assert!(!got.findings.iter().any(|f| matches!(f, Finding::Lost { what: Loss::Train, .. })));
}

#[test]
fn a_stream_over_65535_bytes_reads_whole_where_the_roms_reading_is_no_block() {
    let reload: Vec<u8> = [&HEAD[..], &TAIL_E[..]].concat();
    let s = Played {
        first: first_block(&reload, 50),
        steps: vec![step(0xF000, 0x6000, &[], 51), step(0x30, 0x5B00, &TITLE, 52)],
        rest: vec![0x00],
    };
    assert!(all_bytes(&s).len() > 0xFFFF);
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    check_folds(&got, &folds(&s));
}

#[test]
fn the_stream_is_read_from_the_start_under_only_softlock_and_is_the_roms_under_only_rom() {
    let s = walked(24);
    let tape = written(&s, 1, 2000);
    let got = decode(&tape, Loaders::Only(By::Softlock));
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    check_folds(&got, &folds(&s));
    assert!(read_by(&got).1.is_empty());
    // Under the ROM alone the whole stream is one standard block, which proves itself: the
    // saver's check bytes fold every byte of it to 0.
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let got = decode(&tape, Loaders::Only(By::Rom));
    assert!(groups(&got).is_empty());
    let all = all_bytes(&s);
    let rom =
        got.blocks.iter().filter(|b| matches!(&b.body, Body::Standard { data, .. } if *data == all)).count();
    assert_eq!(rom, 1, "{:?}", got.blocks.iter().map(|b| b.id()).collect::<Vec<_>>());
    assert!(read_by(&got).0.is_empty());
}

#[test]
fn a_rom_header_behind_the_stream_hands_the_tape_back_to_the_rom() {
    let s = walked(25);
    let mut tape = front();
    tape.extend(written(&s, 1, 1000));
    tape.push(header(3, "code", 100));
    let mut code = vec![0xFF];
    code.extend(payload(26, 100));
    code.push(xor(&code));
    tape.push(standard(code, 1000));
    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    check_folds(&got, &folds(&s));
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

#[test]
fn a_pilot_broken_long_before_the_lock_is_the_streams_not_the_pause_in_front() {
    let s = walked(20);
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let pulses = of_blocks(&tape).unwrap();
    let decode = |p: &[Pulse]| {
        decode_pulses_as(Loaders::Recognised, p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
    };
    let program_pause = |got: &Decoded| {
        got.blocks.iter().find_map(|b| match &b.body {
            Body::Standard { pause, data } if data.len() == 357 => Some(*pause),
            _ => None,
        })
    };
    let pilot_len = |got: &Decoded| {
        got.blocks.iter().find_map(|b| match &b.body {
            Body::Turbo { pilot_len, .. } => Some(*pilot_len),
            _ => None,
        })
    };
    let pilot_said =
        |got: &Decoded| got.findings.iter().any(|f| matches!(f, Finding::Collapsed { pilot: true, .. }));

    // Undamaged: the program keeps its 2 s, the first block its 8,300 pilot pulses.
    let got = decode(&pulses);
    same(&got, &tape).unwrap_or_else(|e| panic!("clean: {e}\n{:?}", got.findings));
    check_folds(&got, &folds(&s));
    assert!(!pilot_said(&got), "clean: {:?}", got.findings);

    // Three pilot pulses 2,000 into the pilot merged into one: two edges lost, the lock well behind.
    let k0 = of_blocks(&tape[..front().len() + 1]).unwrap().len();
    let k = (k0..).find(|&i| pulses[i].tstates == 2165.0).unwrap() + 2000;
    assert!(pulses[k - 5..k + 3000].iter().all(|p| p.tstates == 2165.0));
    let mut lengths: Vec<u64> = pulses.iter().map(|p| p.tstates as u64).collect();
    lengths.splice(k..k + 3, [3 * 2165]);
    let got = decode(&from_tstates(&lengths));
    // The pause in front keeps its 2 s, and the pulses in front of the merge are counted once, in
    // the pilot.
    let pause = program_pause(&got).unwrap_or_else(|| panic!("no program block: {:?}", got.findings));
    let pilot = pilot_len(&got).unwrap();
    assert!(pause.abs_diff(2000) <= 22, "program pause {pause} ms, pilot {pilot}: {:?}", got.findings);
    assert!(!pilot_said(&got), "{:?}", got.findings);
    let accounted = f64::from(pause) * 3500.0 + f64::from(pilot) * 2165.0;
    assert!(
        accounted <= 2000.0 * 3500.0 + 8300.0 * 2165.0 + 50.0 * 3500.0,
        "{accounted} T in pause and pilot"
    );
    same(&got, &tape).unwrap_or_else(|e| panic!("merged: {e}\n{:?}", got.findings));
    check_folds(&got, &folds(&s));
}

#[test]
fn a_one_bit_with_unequal_halves_at_the_end_of_a_descriptor_reads_as_a_one() {
    let s = walked(20);
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let pulses = of_blocks(&tape).unwrap();
    // The first descriptor's last bit, the top bit of its address 8000h as stored: a 1, the last
    // pair of the four bytes behind the first block, with the sub-block's first bit straight behind.
    assert_eq!(s.steps[0].0[3], 0x01);
    let n = of_blocks(&tape[..front().len() + 3]).unwrap().len();
    let sync = (0..n).rev().find(|&i| pulses[i].tstates == 714.0 && pulses[i - 1].tstates == 714.0).unwrap();
    assert_eq!(n - (sync + 1), 2 * ((0x1C02 + 4) * 8), "the pair is the last of the 0x1C06th byte");
    assert_eq!([pulses[n - 2].tstates, pulses[n - 1].tstates], [1346.0, 1346.0]);

    let got = decode(&tape, Loaders::Recognised);
    same(&got, &tape).unwrap_or_else(|e| panic!("clean: {e}\n{:?}", got.findings));
    check_folds(&got, &folds(&s));

    // The pair's first half 400 T shorter and its second 400 T longer, the sum unchanged: the bit
    // loop reads a 1 by the pair, and so does the copy, which has no gap behind the four bytes.
    let mut lengths: Vec<u64> = pulses.iter().map(|p| p.tstates as u64).collect();
    (lengths[n - 2], lengths[n - 1]) = (946, 1746);
    let p = from_tstates(&lengths);
    let got =
        decode_pulses_as(Loaders::Recognised, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    same(&got, &tape).unwrap_or_else(|e| panic!("946/1746: {e}\n{:?}", got.findings));
    check_folds(&got, &folds(&s));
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

#[test]
fn a_recording_of_the_tape_reads_whole() {
    let s = walked(27);
    let mut tape = front();
    tape.extend(written(&s, 1, 2000));
    let x = render(&tape);
    for (what, worn) in [("clean", x.clone()), ("hiss", hiss(&x, 24, 7)), ("wow", wow(&x, 44100, 0.05, 1.0))]
    {
        let got = decode_wav(&worn);
        same(&got, &tape).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
        check_folds(&got, &folds(&s));
    }
}
