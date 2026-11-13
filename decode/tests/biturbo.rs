// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Biturbo's two routines run at every phase (`common::rom`, with their own [`Loop`]s, counted
//! from the code a part header copies): the copy of `LD-BYTES` at `FF4B` in its releases' four
//! border writes, and BITURBO II at `FE00` in its two forms, with the count it draws between a
//! byte's bits. Then the threshold each scheme reads every position by, and the signature.

mod common;

use common::bounds::{every, holds_locking, short_halves, Frame, Nominal, Quantity};
use common::rom::{Loop, DRAWING, DRAWING_COUNT};
use tapeti_decode::framing::Scheme;
use tapeti_decode::loaders::{recognise, Loader as By, Loaders, Signature, BITURBO};

/// The savers' half-waves as the files in circulation carry them: the first routine's blocks and
/// BITURBO II's.
const SAVER: Nominal = Nominal { pilot: 2165.0, sync1: 714.0, sync2: 714.0, zero: 486.0, one: 833.0 };
const SAVER_II: Nominal = Nominal { zero: 700.0, one: 1291.0, ..SAVER };

/// The bounds a routine's lock and bit loop set: a tape slowed until a quantity leaves its window,
/// the first sync pulse to the reads a sync pulse may take behind a pilot pulse, the second to what
/// the counter leaves, a 0 pair and a 1 pair at both ends; any half a read falls in, in the lock's
/// read period and the bit loop's. As for the ROM's loop, the pilot's own length and the fast end
/// are left out: they are where the second's wait lands against the pairs.
fn bounds(
    lock: f64,
    slow: f64,
    sync1: f64,
    sync2: [f64; 2],
    zero: [f64; 2],
    one: [f64; 2],
) -> Vec<(Quantity, f64, f64)> {
    let mut b = vec![
        (Quantity::Speed, slow, slow + 1.0),
        (Quantity::Sync1, lock, lock - 1.0),
        (Quantity::Sync1, sync1, sync1 + 1.0),
        (Quantity::Sync2, sync2[0], sync2[0] - 1.0),
        (Quantity::Sync2, sync2[1], sync2[1] + 1.0),
        (Quantity::ZeroPair, zero[0], zero[0] - 1.0),
        (Quantity::ZeroPair, zero[1], zero[1] + 1.0),
        (Quantity::OnePair, one[0], one[0] - 1.0),
        (Quantity::OnePair, one[1], one[1] + 1.0),
    ];
    // Any half a read of the bit loop falls in; but a 1's first half, which the flag's first bit
    // opens with behind the second sync pulse, to a read of the lock's, which reads that pulse's
    // end: under it both edges can pass between two of its reads.
    b.extend(
        short_halves(54.0).into_iter().filter(|q| q.0 != Quantity::ShortHalf { one: true, first: true }),
    );
    b.push((Quantity::ShortHalf { one: true, first: true }, lock, lock - 1.0));
    b
}

#[test]
fn the_first_routines_loop_holds_its_bounds() {
    // 149 T quicker an edge than the ROM's, 54 T a read: the first sync pulse to 854 T, a tape to 1.196 slow;
    // the second to 2,818 T; a 0 pair from 689 to 1,248 T, a 1 pair from 1,314 T at the first data byte's
    // first bit, run out past 3,138 T. The lock takes 2,128 half-waves with `B` at 0, 2,130 at its longest.
    let b = bounds(54.0, 1196.0, 854.0, [54.0, 2818.0], [689.0, 1248.0], [1314.0, 3138.0]);
    holds_locking(Loop::BITURBO, &Frame::rom(), &SAVER, &b, (2128.0, 2130.0));
}

#[test]
fn its_releases_border_writes_move_every_bound_by_their_t_states() {
    // `LD A,B`, `LD A,B; NOP` and `LD A,R` in front of `AND 07h`: 4, 8 and 9 T more an edge, the
    // first sync pulse's bound that much on (and the slow end with it), the second's and a pair's
    // twice it; the shortest 0 pair a T-state or two either side of that, by the phases.
    for (lp, k, slow, short) in [
        (Loop::BITURBO_B, 4.0, 1202.0, 696.0),
        (Loop::BITURBO_B_NOP, 8.0, 1207.0, 704.0),
        (Loop::BITURBO_R, 9.0, 1209.0, 706.0),
    ] {
        let zero = [short, 1248.0 + 2.0 * k];
        let one = [1314.0 + 2.0 * k, 3138.0 + 2.0 * k];
        let b = bounds(54.0, slow, 854.0 + k, [54.0, 2818.0 + 2.0 * k], zero, one);
        holds_locking(lp, &Frame::rom(), &SAVER, &b, (2128.0, 2130.0));
    }
}

#[test]
fn biturbo_ii_holds_its_bounds_through_its_drawing() {
    // The ROM's lock 68 T dearer an edge: the first sync pulse to 1,116 T, the second from 126 T, where
    // a shorter one makes the flag's first 1 read as a 0, to 3,512 T; a 0 pair from 815 to 2,101 T, a 1
    // pair from 2,166 to 4,992 T, the drawing and the border rewrite moving each bit; a tape to 1.5 slow.
    let b = bounds(59.0, 1500.0, 1116.0, [126.0, 3512.0], [815.0, 2101.0], [2166.0, 4992.0]);
    holds_locking(Loop::BITURBO_II, &Frame::rom(), &SAVER_II, &b, (2128.0, 2130.0));
}

#[test]
fn biturbo_iii_holds_bounds_82_t_a_pair_under_biturbo_iis() {
    // Its border routine 41 T shorter behind every edge and never rewritten.
    let b = bounds(59.0, 1442.0, 1075.0, [59.0, 3430.0], [739.0, 2019.0], [2084.0, 4910.0]);
    holds_locking(Loop::BITURBO_III, &Frame::rom(), &SAVER_II, &b, (2128.0, 2130.0));
}

#[test]
fn the_figures_behind_the_roms_sync_pulses() {
    // Behind the ROM's saver's 667 and 735 T sync pulses: the first routine's tape to 1.281 slow, its
    // second sync pulse to 2,865 T, BITURBO II's to 3,559 T; the pilot half to 2,967 and 3,425 T at
    // every phase, though the second's wait lands on a pair the leader refuses a few T-states under each.
    let rom_syncs = |n: Nominal| Nominal { sync1: 667.0, sync2: 735.0, ..n };
    let f = Frame::rom();
    let at =
        |lp: Loop, n: Nominal, q: Quantity, x: f64| every(lp, &f, &n, q, x) && !every(lp, &f, &n, q, x + 1.0);
    assert!(at(Loop::BITURBO, rom_syncs(SAVER), Quantity::Speed, 1281.0));
    assert!(at(Loop::BITURBO, rom_syncs(SAVER), Quantity::Sync2, 2865.0));
    assert!(at(Loop::BITURBO_II, rom_syncs(SAVER_II), Quantity::Sync2, 3559.0));
    assert!(at(Loop::BITURBO, SAVER, Quantity::Pilot, 2967.0));
    assert!(at(Loop::BITURBO_II, SAVER_II, Quantity::Pilot, 3425.0));
}

/// The 0 pair's top at each position of a bit loop, from the read that saw the last edge: a pair
/// of `first` and `second` T-states between its edges' first reads, counted from `from` against
/// `one`, the loop reading every `read` T.
fn top(first: f64, second: f64, read: f64, from: u8, one: u8) -> f64 {
    first + second - 2.0 * read + read * f64::from(one - from)
}

/// Whether `scheme`'s threshold lies above every position's 0 top in `tops` and no later than a
/// read past the lowest, where every position reads a 1.
fn inside(scheme: &Scheme, tops: &[f64], read: f64) -> bool {
    let lo = tops.iter().copied().fold(0.0, f64::max);
    let hi = tops.iter().copied().fold(f64::MAX, f64::min);
    lo < scheme.one_above && scheme.one_above <= hi + read
}

#[test]
fn each_schemes_threshold_lies_inside_every_band_its_forms_and_states_give() {
    // The first routine: every position of every release's border write.
    let mut tops = Vec::new();
    for lp in [Loop::BITURBO, Loop::BITURBO_B, Loop::BITURBO_B_NOP, Loop::BITURBO_R] {
        let fold = |b: u8| lp.read * f64::from(b - lp.bit_b);
        tops.push(top(lp.bit, lp.second, lp.read, lp.bit_b, lp.one));
        tops.push(top(lp.bit_byte, lp.second, lp.read, lp.bit_b, lp.one) - fold(lp.byte_b));
        tops.push(top(lp.bit_first_byte, lp.second, lp.read, lp.bit_b, lp.one) - fold(lp.byte_b));
        tops.push(top(lp.bit_flag, lp.second, lp.read, lp.bit_b, lp.one));
    }
    assert!(inside(&BITURBO[0], &tops, 54.0), "{tops:?}");
    assert_eq!(BITURBO[0].one_above, 1290.0);
    // BITURBO II's: a bit inside a byte in every step of the drawing and with each edge 2 T sooner
    // or 1 T later by the rewrite; BITURBO III's with the drawing alone.
    for (scheme, lp, rewrite) in
        [(&BITURBO[1], Loop::BITURBO_II, [-2.0, -1.0, 0.0, 1.0]), (&BITURBO[2], Loop::BITURBO_III, [0.0; 4])]
    {
        let mut tops = vec![top(lp.bit_flag, lp.second, lp.read, lp.bit_b, lp.one)];
        for more in DRAWING.iter().chain([&DRAWING_COUNT]) {
            for r1 in rewrite {
                for r2 in rewrite {
                    tops.push(top(lp.bit + more + r1, lp.second + r2, lp.read, lp.bit_b, lp.one));
                    tops.push(top(lp.bit_byte + r1, lp.second + r2, lp.read, lp.bit_b, lp.one));
                }
            }
        }
        assert!(inside(scheme, &tops, 54.0), "{tops:?}");
    }
    assert_eq!((BITURBO[1].one_above, BITURBO[2].one_above), (2122.0, 2039.0));
}

/// A part header of `len` bytes with the flag `0xFF`, `text` at `at`, every other byte a space.
fn header(len: usize, texts: &[(usize, &[u8])]) -> Vec<u8> {
    let mut b = vec![b' '; len];
    b[0] = 0xFF;
    for &(at, t) in texts {
        b[at..at + t.len()].copy_from_slice(t);
    }
    b
}

#[test]
fn the_signature_is_the_texts_its_part_headers_carry() {
    let gb = b"G.B. MAX";
    assert_eq!(recognise(&header(300, &[(0x49, gb)])), Some(Signature::Biturbo));
    assert_eq!(recognise(&header(313, &[(0x58, gb)])), Some(Signature::Biturbo));
    assert_eq!(recognise(&header(300, &[(0x60, gb)])), Some(Signature::Biturbo));
    // Starting past 0x60, or in a block no longer than 0x122 bytes, it names nothing.
    assert_eq!(recognise(&header(300, &[(0x61, gb)])), None);
    assert_eq!(recognise(&header(0x122, &[(0x49, gb)])), None);
    assert_eq!(recognise(&header(0x123, &[(0x49, gb)])), Some(Signature::Biturbo));
    // BITURBO II's two texts, or BITURBO III's, each at its offset; either alone names nothing.
    let ii = [(0x130, &b"BITURBO II "[..]), (0x160, &b"BITURBO DUE "[..])];
    let iii = [(0x130, &b"BITURBO III"[..]), (0x160, &b"BITURBO III "[..])];
    assert_eq!(recognise(&header(1025, &ii)), Some(Signature::Biturbo));
    assert_eq!(recognise(&header(1025, &iii)), Some(Signature::Biturbo));
    assert_eq!(recognise(&header(1025, &ii[..1])), None);
    assert_eq!(recognise(&header(1025, &ii[1..])), None);
    assert_eq!(recognise(&header(1025, &[(0x131, b"BITURBO II"), (0x160, b"BITURBO ")])), None);
    assert_eq!(Signature::Biturbo.loader(), By::Biturbo);
    assert_eq!(Signature::Biturbo.title(), "Biturbo");
    assert_eq!(By::by_name("biturbo"), Some(By::Biturbo));
    assert_eq!(By::Biturbo.schemes(), &BITURBO);
    assert!(By::Biturbo.checksum());
    assert_eq!(Loaders::all().iter().position(|l| *l == Loaders::Only(By::Biturbo)), Some(12));
    const { assert!(!BITURBO[0].headers && BITURBO[1].whole_bytes && BITURBO[2].checksum) };
}

// ---- the reader -------------------------------------------------------------------------

use common::bounds::payload;
use common::degrade::{hiss, wow};
use std::sync::atomic::AtomicBool;
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::parser::parse_tzx;
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, decode_pulses_as, Channels, Decoded, Finding};
use tapeti_decode::framing;
use tapeti_decode::loaders::biturbo::{
    calls, Call, BITURBO_AT, BITURBO_III_BORDER, BITURBO_II_AT, BITURBO_II_BORDER, BITURBO_II_PIECES,
    BITURBO_PIECES, TAIL_OTHER, TAIL_SCREEN,
};
use tapeti_decode::pulses::of_blocks;
use tapeti_decode::waveform::filter::Filter;

/// A number as a BASIC line holds it: the digits shown, then `0Eh` and the five bytes of `v`.
fn num(shown: &str, v: u16) -> Vec<u8> {
    let mut b = shown.as_bytes().to_vec();
    b.extend([0x0E, 0, 0]);
    b.extend(v.to_le_bytes());
    b.push(0);
    b
}

/// The part headers' line, `PAPER NOT PI: BORDER NOT PI: INK NOT PI: CLS: RANDOMIZE USR (PEEK
/// 23635+256*PEEK 23636+56)` with `n` behind the "56", then `:` and the title, which lands at
/// 0x49 of the block.
fn line(n: u16, title: &[u8]) -> Vec<u8> {
    let mut t = vec![0xDA, 0xC3, 0xA7, b':', 0xE7, 0xC3, 0xA7, b':', 0xD9, 0xC3, 0xA7, b':', 0xFB, b':'];
    t.extend([0xF9, 0xC0, b'(', 0xBE]);
    t.extend(num("23635", 23635));
    t.push(b'+');
    t.extend(num("256", 256));
    t.extend([b'*', 0xBE]);
    t.extend(num("23636", 23636));
    t.push(b'+');
    t.extend(num("56", n));
    t.extend([b')', b':', 0x16, 0, 0, 0x7F, b' ']);
    t.extend(title);
    let mut l = vec![0, 0];
    l.extend((n - 1).to_le_bytes());
    l.extend(t);
    l
}

/// A part header's block of `total` bytes: the line, the stub at byte 91 of the program copying
/// `image` to `dest`, filler, the flag and the check byte.
fn part_header(title: &[u8], dest: u16, image: &[u8], total: usize) -> Vec<u8> {
    let mut p = line(91, title);
    p.resize(91, 0x06);
    p.extend([0xF3, 0x31, 0x00, 0x00, 0x21, 0x13, 0x00, 0x09, 0x11]);
    p.extend(dest.to_le_bytes());
    p.push(0x01);
    p.extend((image.len() as u16).to_le_bytes());
    p.extend([0xED, 0xB0, 0xC3]);
    p.extend(dest.to_le_bytes());
    p.extend(image);
    p.resize(total - 2, 0x80);
    framed(0xFF, &p)
}

/// `flag`, `bytes` and the check byte that XORs them to 0.
fn framed(flag: u8, bytes: &[u8]) -> Vec<u8> {
    let mut d = vec![flag];
    d.extend(bytes);
    d.push(d.iter().fold(0, |x, &b| x ^ b));
    d
}

/// Memory from `at`, written a piece at a time at its address.
struct Mem {
    at: u16,
    bytes: Vec<u8>,
}

impl Mem {
    fn new(at: u16, len: usize) -> Mem {
        Mem { at, bytes: vec![0; len] }
    }
    fn put(&mut self, a: u16, b: &[u8]) {
        let i = usize::from(a - self.at);
        self.bytes[i..i + b.len()].copy_from_slice(b);
    }
    fn pieces(&mut self, at: u16, pieces: &[(usize, &[u8])]) {
        for &(off, b) in pieces {
            self.put(at + off as u16, b);
        }
    }
}

fn le(v: u16) -> [u8; 2] {
    v.to_le_bytes()
}

/// `LD IX,load; LD DE,len` and `CALL FF4Bh`, or three `NOP`s in the call's place.
fn slot(load: u16, len: u16, call: bool) -> Vec<u8> {
    let mut s = vec![0xDD, 0x21, le(load)[0], le(load)[1], 0x11, le(len)[0], le(len)[1]];
    s.extend(if call { [0xCD, 0x4B, 0xFF] } else { [0x00; 3] });
    s
}

/// The way out of the first routine's edge routine: `AND 04h; OR 08h; OUT (FEh),A; SCF; RET`.
const EXIT: [u8; 8] = [0xE6, 0x04, 0xF6, 0x08, 0xD3, 0xFE, 0x37, 0xC9];

/// The routine at `FF4B` with the flag `FFh`, the border and the way out.
fn routine(m: &mut Mem) {
    m.pieces(BITURBO_AT, &BITURBO_PIECES);
    m.put(BITURBO_AT + 1, &[0xFF]);
    m.put(BITURBO_AT + 0x0D, &[0x04]);
    m.put(BITURBO_AT + 0x97, &EXIT);
}

/// A 300-byte header of types 1 and 2: two slots at `FF30`, `EI; LD SP,0; JP game` and the
/// routine.
fn two_slots(first: Vec<u8>, second: Vec<u8>, game: u16) -> Vec<u8> {
    let mut m = Mem::new(0xFF30, 0xC2);
    m.put(0xFF30, &first);
    m.put(0xFF3A, &second);
    m.put(0xFF44, &[0xFB, 0x31, 0x00, 0x00, 0xC3, le(game)[0], le(game)[1]]);
    routine(&mut m);
    part_header(b"G.B. MAX", 0xFF30, &m.bytes[..0xBC], 300)
}

/// A 330-byte header of the counted screen: the screen's call behind a count at `5B00h`, the
/// code at `FFEBh` behind the routine sending it round again until the count is `screens`, then
/// the game's call.
fn counted_screen(screens: u8, screen: (u16, u16), game: (u16, u16)) -> Vec<u8> {
    let mut m = Mem::new(0xFF26, 0xDA);
    m.put(0xFF26, &[0xAF, 0x21, 0x00, 0x5B, 0x77, 0xD5, 0xD1]);
    m.put(0xFF2D, &slot(screen.0, screen.1, true));
    m.put(0xFF37, &[0x21, 0x00, 0x5B, 0x34, 0xCD, 0xEB, 0xFF]);
    m.put(0xFF3E, &slot(game.0, game.1, true));
    m.put(0xFF48, &[0xC3, le(game.0)[0], le(game.0)[1]]);
    routine(&mut m);
    m.put(0xFFEB, &[0x21, 0x00, 0x80, 0x11, 0x00, 0x40, 0x01, 0x00, 0x1B, 0xED, 0xB0]);
    m.put(0xFFF6, &[0x3A, 0x00, 0x5B, 0x00, 0xFE, screens, 0xC8, 0xC3, 0x2D, 0xFF]);
    part_header(b"G.B. MAX", 0xFF26, &m.bytes, 330)
}

/// A screen's call as the header's code makes it: the load ends at `9B00h`, which BITURBO II's
/// tail takes for a screen. The tail copies `1B00h` bytes down whatever was loaded.
const SCREEN: (u16, u16) = (0x9A00, 0x100);

/// A 1,025-byte header of type 3: the image at `FC71`, with the counter form (`screens` screens
/// counted at `FFFFh`) or the plain form (one screen), then the game's call, and BITURBO II at
/// `FE00` in the form `border` gives; the texts at 0x130 and 0x160 of the block.
fn type3(border: (usize, &[u8]), screens: Option<u8>, game: (u16, u16)) -> Vec<u8> {
    let mut m = Mem::new(0xFC71, 0x38E);
    let screen_call = [0xDD, 0x21, le(SCREEN.0)[0], le(SCREEN.0)[1], 0x11, le(SCREEN.1)[0], le(SCREEN.1)[1]];
    let game_call =
        [0xDD, 0x21, le(game.0)[0], le(game.0)[1], 0x11, le(game.1)[0], le(game.1)[1], 0xC3, 0, 0xFE];
    let copy = [0x21, 0x00, 0x80, 0x11, 0x00, 0x40, 0x01, 0x00, 0x1B, 0xED, 0xB0];
    const AFTER_SCREEN: u16 = 0xFC90;
    const AFTER_GAME: u16 = 0xFCC0;
    match screens {
        Some(n) => {
            m.put(0xFC71, &[0x21, 0xFF, 0xFF, 0x34]);
            m.put(0xFC75, &screen_call);
            m.put(0xFC7C, &[0xC3, 0x00, 0xFE]);
            m.put(AFTER_SCREEN, &copy);
            m.put(AFTER_SCREEN + 11, &[0x3A, 0xFF, 0xFF, 0xFE, n, 0x28, 0x03, 0xC3, 0x71, 0xFC]);
            m.put(AFTER_SCREEN + 21, &game_call);
        }
        None => {
            m.put(0xFC71, &screen_call);
            m.put(0xFC78, &[0xC3, 0x00, 0xFE]);
            m.put(AFTER_SCREEN, &copy);
            m.put(AFTER_SCREEN + 11, &[0x3E, 0x47, 0x32, 0xFD, 0x5A, 0xF3]);
            m.put(AFTER_SCREEN + 17, &game_call);
        }
    }
    m.put(
        AFTER_GAME,
        &[
            0xAF,
            0xD3,
            0xFE,
            0xED,
            0x4F,
            0xED,
            0x56,
            0xFD,
            0x21,
            0x3A,
            0x5C,
            0xC3,
            le(game.0)[0],
            le(game.0)[1],
        ],
    );
    // Block offsets 0x130 and 0x160 lie at image offsets 0xC1 and 0xF1.
    m.put(0xFC71 + 0xC1, b"BITURBO II ");
    m.put(0xFC71 + 0xF1, b"BITURBO DUE ");
    m.pieces(BITURBO_II_AT, &BITURBO_II_PIECES);
    m.put(BITURBO_II_AT + 9, &[0xFF]);
    m.put(BITURBO_II_AT + 0x38, &[0x02]);
    m.put(TAIL_SCREEN, &le(AFTER_SCREEN));
    m.put(TAIL_OTHER, &le(AFTER_GAME));
    m.put(BITURBO_II_AT + 0x100, &[0x78, 0x00]);
    m.pieces(BITURBO_II_AT, &[border]);
    let h = part_header(b"TAPETI DEMO", 0xFC71, &m.bytes, 1025);
    assert_eq!((&h[0x130..0x13A], &h[0x160..0x168]), (&b"BITURBO II"[..], &b"BITURBO "[..]));
    h
}

fn standard(data: Vec<u8>, pause: u16) -> Block {
    Block::new(Body::Standard { pause, data })
}

/// A ROM header of type `kind` named `name` asking for `len` bytes.
fn rom_header(kind: u8, name: &str, len: usize) -> Block {
    let mut h = vec![kind];
    h.extend(format!("{name:<10}").as_bytes());
    h.extend((len as u16).to_le_bytes());
    h.extend([0x00, 0x00, len as u8, (len >> 8) as u8]);
    standard(framed(0x00, &h), 1000)
}

/// The first routine's bits as the saver writes them, and BITURBO II's.
const BITS: (u16, u16) = (486, 833);
const BITS_II: (u16, u16) = (700, 1291);

/// A part's block as the files in circulation write one: a turbo block behind the ROM's pilot
/// and sync at 714 / 714, `pilot` pulses of pilot, the bits at `bits`.
fn turbo(bits: (u16, u16), pilot: u16, pause: u16, data: Vec<u8>) -> Block {
    Block::new(Body::Turbo {
        pilot: 2165,
        sync1: 714,
        sync2: 714,
        zero: bits.0,
        one: bits.1,
        pilot_len: pilot,
        used_bits: 8,
        pause,
        data,
    })
}

/// A ROM header and the part header `code` of `len` bytes behind it, named `name`.
fn front(name: &str, code: Vec<u8>) -> Vec<Block> {
    vec![rom_header(0, name, code.len() - 2), standard(code, 1000)]
}

/// A part of type 2: a screen of 0x300 bytes at pause 0 and a game of 0x500, the bytes from `seed`.
fn type2_part(seed: u64) -> Vec<Block> {
    let mut tape = front("part 2", two_slots(slot(0x4000, 0x300, true), slot(0x6000, 0x500, true), 0x6000));
    tape.push(turbo(BITS, 3230, 0, framed(0xFF, &payload(seed, 0x300))));
    tape.push(turbo(BITS, 3230, 1000, framed(0xFF, &payload(seed + 1, 0x500))));
    tape
}

/// A part of type 3 in the counter form, `screens` screens and a game of 0x400 bytes at `bits`.
fn type3_part(border: (usize, &[u8]), screens: u8, bits: (u16, u16), seed: u64) -> Vec<Block> {
    let mut tape = front("part 3", type3(border, Some(screens), (0x6000, 0x400)));
    for k in 0..screens {
        tape.push(turbo(bits, 3300, 0, framed(0xFF, &payload(seed + u64::from(k), 0x100))));
    }
    tape.push(turbo(bits, 3300, 1000, framed(0xFF, &payload(seed + 10, 0x400))));
    tape
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    let p = of_blocks(tape).unwrap();
    decode_pulses_as(loaders, &p, 3_500_000, &mut |_| {}, &AtomicBool::new(false)).unwrap()
}

/// `got` holds `want`'s blocks in order, raw signal and pause blocks left out: each the same but
/// for a pilot's count within 4 and a pause within 2 ms and 1%.
fn same(got: &Decoded, want: &[Block]) -> Result<(), String> {
    same_blocks(&read_blocks(got), want)
}

fn read_blocks(got: &Decoded) -> Vec<&Block> {
    got.blocks.iter().filter(|b| !matches!(b.body, Body::Csw { .. } | Body::Pause { .. })).collect()
}

/// [`same`] over blocks already picked.
fn same_blocks(got: &[&Block], want: &[Block]) -> Result<(), String> {
    let kinds = |b: &[&Block]| b.iter().map(|b| format!("{:02x}", b.id())).collect::<Vec<_>>().join(" ");
    if got.len() != want.len() {
        let want: Vec<&Block> = want.iter().collect();
        return Err(format!(
            "{} blocks [{}] where the tape has {} [{}]",
            got.len(),
            kinds(got),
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
                    && pilot_len.abs_diff(*pl) <= 4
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

/// The blocks `got` says Biturbo read, with the check byte's verdict, and those whose signature
/// named it.
fn read_by(got: &Decoded) -> (Vec<(usize, Option<bool>)>, Vec<usize>) {
    let (mut read, mut named) = (Vec::new(), Vec::new());
    for f in &got.findings {
        match *f {
            Finding::ReadBy { block, loader: By::Biturbo, checked } => read.push((block, checked)),
            Finding::Loader { block, loader: By::Biturbo, .. } => named.push(block),
            _ => {}
        }
    }
    (read, named)
}

fn turbo_blocks(got: &Decoded) -> Vec<usize> {
    (0..got.blocks.len()).filter(|&i| matches!(got.blocks[i].body, Body::Turbo { .. })).collect()
}

/// Whether `b` is a standard block of nothing but 0x00: the ROM's reading of the first routine's
/// bits, every pair under its threshold.
fn zeros(b: &Block) -> bool {
    matches!(&b.body, Body::Standard { data, .. } if data.iter().all(|&v| v == 0))
}

fn no_problem(got: &Decoded) {
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

/// `got` reads `tape` whole, every turbo block Biturbo's with its check holding, the part
/// headers at `named` naming it.
fn whole(got: &Decoded, tape: &[Block], named: &[usize]) {
    same(got, tape).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    let (read, by) = read_by(got);
    assert_eq!(read.iter().map(|&(b, _)| b).collect::<Vec<_>>(), turbo_blocks(got), "{:?}", got.findings);
    assert!(read.iter().all(|&(_, c)| c == Some(true)), "{:?}", got.findings);
    assert_eq!(by, named, "{:?}", got.findings);
    no_problem(got);
}

#[test]
fn a_part_of_type_2_reads_whole_and_the_roms_reading_of_0x00_bytes_loses() {
    let tape = type2_part(1);
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, &[1]);
    assert!(
        matches!(got.blocks[2].body, Body::Turbo { pause: 0, zero: 486, one: 833, .. }),
        "{:?}",
        got.blocks[2].body
    );
    // The ROM alone reads every pair as a 0 bit: bytes of 0x00, which prove nothing.
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert_eq!(rom.blocks.len(), 4, "{:?}", rom.findings);
    assert!(rom.blocks[2..].iter().all(zeros), "{:?}", rom.blocks);
    assert!(read_by(&rom).0.is_empty());
}

#[test]
fn a_block_the_saver_wrote_longer_than_its_call_reads_to_its_check_byte() {
    // The calls ask 0x300 and 0x500 bytes; the saver wrote 0x30 and 0x3C of 0s more under each
    // check byte, as some releases' blocks are. The routine loads what its call counts and the tape
    // plays on; the check byte says where the saver's block ends.
    let mut tape = front("long", two_slots(slot(0x4000, 0x300, true), slot(0x6000, 0x500, true), 0x6000));
    let long = |seed: u64, len: usize, more: usize| {
        let mut b = payload(seed, len);
        b.resize(len + more, 0);
        framed(0xFF, &b)
    };
    tape.push(turbo(BITS, 3230, 0, long(5, 0x300, 0x30)));
    tape.push(turbo(BITS, 3230, 1000, long(6, 0x500, 0x3C)));
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, &[1]);
    // Where the bytes behind the call's count do not make the check byte hold, the block is the
    // call's length, its check failing, and the rest the overrun.
    let mut bad = tape.clone();
    let Body::Turbo { data, .. } = &mut bad[3].body else { unreachable!() };
    let last = data.len() - 1;
    data[last] ^= 0x01;
    let got = decode(&bad, Loaders::Recognised);
    let game = got.blocks.iter().rev().find_map(|b| match &b.body {
        Body::Turbo { data, .. } => Some(data.len()),
        _ => None,
    });
    assert_eq!(game, Some(0x502), "{:?}", got.findings);
    assert!(got.findings.iter().any(|f| matches!(f, Finding::Overrun { .. })), "{:?}", got.findings);
}

#[test]
fn a_block_of_biturbo_ii_or_iii_saved_longer_than_its_call_stays_the_loaders() {
    // The ROM reads these bits byte for byte, so its reading of a game block the saver wrote 0x3C
    // bytes longer than its call proves itself and is longer than the call; the timing is the
    // loader's saver's, and the block the loader's.
    for border in [BITURBO_II_BORDER, BITURBO_III_BORDER] {
        let mut tape = type3_part(border, 1, BITS_II, 90);
        let mut game = payload(100, 0x400);
        game.resize(0x400 + 0x3C, 0);
        let last = tape.len() - 1;
        tape[last] = turbo(BITS_II, 3300, 1000, framed(0xFF, &game));
        let got = decode(&tape, Loaders::Recognised);
        whole(&got, &tape, &[1]);
    }
}

/// Where the screen of [`with_a_run`] holds two `FF` bytes in a row.
const RUN: usize = 0x100;

/// [`type2_part`] with two `FF` bytes in a row at [`RUN`] of the screen's payload.
fn with_a_run(seed: u64) -> Vec<Block> {
    let mut tape = type2_part(seed);
    let mut screen = payload(seed, 0x300);
    screen[RUN..RUN + 2].copy_from_slice(&[0xFF, 0xFF]);
    tape[2] = turbo(BITS, 3230, 0, framed(0xFF, &screen));
    tape
}

fn decode_lengths(l: &[u64]) -> Decoded {
    decode_pulses_as(Loaders::Recognised, &common::pulses(l), 3_500_000, &mut |_| {}, &AtomicBool::new(false))
        .unwrap()
}

#[test]
fn a_dropout_inside_a_parts_block_is_said_and_its_check_does_not_hold() {
    let t = with_a_run(1);
    let l = common::lengths(&of_blocks(&t).unwrap());
    // Undamaged, both blocks are Biturbo's with their checks holding, and nothing is a problem.
    let got = decode_lengths(&l);
    let turbos = turbo_blocks(&got);
    assert_eq!(turbos.len(), 2, "{:?}", got.findings);
    assert_eq!(read_by(&got).0, vec![(turbos[0], Some(true)), (turbos[1], Some(true))], "{:?}", got.findings);
    no_problem(&got);

    // The screen's bits begin behind its sync pair, 714 / 714, the flag first. The 32 pulses of
    // the two `FF` bytes' 16 bits become one gap as long as all of them.
    let sync = (0..l.len() - 1).position(|i| l[i] == 714 && l[i + 1] == 714).unwrap();
    let at = sync + 2 + 16 * (1 + RUN);
    assert_eq!(&l[at..at + 32], &[833; 32], "{:?}", &l[at - 4..at + 36]);
    let gap: u64 = l[at..at + 32].iter().sum();
    assert_eq!(gap, 26_656);
    let mut cut = l.clone();
    cut.splice(at..at + 32, [gap]);
    let got = decode_lengths(&cut);
    let screen = turbo_blocks(&got)[0];
    // The two bytes were never read: the gap is said, and the check cannot hold over them.
    assert!(
        got.findings.iter().any(|f| matches!(f, Finding::Dropout { block, .. } if *block == screen)),
        "no Dropout on block {screen}: {:?}",
        got.findings
    );
    let checked = read_by(&got).0.iter().find(|&&(b, _)| b == screen).map(|&(_, c)| c);
    assert_ne!(checked, Some(Some(true)), "{:?}", got.findings);
}

#[test]
fn a_part_of_type_1_loads_one_block_where_the_screens_call_is_nopped() {
    let mut tape = front("part 1", two_slots(slot(0x4000, 0x1B00, false), slot(0x4000, 0x800, true), 0x4100));
    tape.push(turbo(BITS, 8350, 1000, framed(0xFF, &payload(3, 0x800))));
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, &[1]);
}

#[test]
fn the_counted_screen_reads_its_screen_three_times_and_then_the_game() {
    let mut tape = front("counted", counted_screen(3, (0x8000, 0x200), (0x61A8, 0x400)));
    for k in 0..3 {
        tape.push(turbo(BITS, 3230, 0, framed(0xFF, &payload(20 + k, 0x200))));
    }
    tape.push(turbo(BITS, 3230, 1000, framed(0xFF, &payload(30, 0x400))));
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, &[1]);
}

#[test]
fn a_part_of_type_3_prevails_over_the_roms_verified_reading_of_its_blocks() {
    for border in [BITURBO_II_BORDER, BITURBO_III_BORDER] {
        let tape = type3_part(border, 3, BITS_II, 40);
        let got = decode(&tape, Loaders::Recognised);
        whole(&got, &tape, &[1]);
        // The ROM reads the same bytes: every 0 pair under its threshold and every 1 pair over.
        let rom = decode(&tape, Loaders::Only(By::Rom));
        assert_eq!(rom.blocks.len(), tape.len(), "{:?}", rom.findings);
        for (g, w) in rom.blocks[2..].iter().zip(&tape[2..]) {
            let (Body::Standard { data, .. }, Body::Turbo { data: d, .. }) = (&g.body, &w.body) else {
                panic!("{:?} for {:?}", g.body, w.body)
            };
            assert_eq!(data, d);
        }
        no_problem(&rom);
    }
}

#[test]
fn bits_faster_than_their_pilot_turn_the_roms_reading_wrong_and_leave_the_loaders() {
    // Bits 5% faster than the saver's at the pilot's speed: a 1 pair of 2,452 T, under the ROM's
    // threshold at some phases and over BITURBO II's at all. The blocks are written at the
    // scheme's nominals.
    let tape = type3_part(BITURBO_II_BORDER, 2, (665, 1226), 50);
    let want = type3_part(BITURBO_II_BORDER, 2, BITS_II, 50);
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &want, &[1]);
    let rom = decode(&tape, Loaders::Only(By::Rom));
    let right = rom.blocks.iter().filter(|b| want.iter().any(|w| proof_bytes(w) == proof_bytes(b))).count();
    assert_eq!(right, 2, "{:?}", rom.blocks.iter().map(|b| b.id()).collect::<Vec<_>>());
}

fn proof_bytes(b: &Block) -> Option<&[u8]> {
    match &b.body {
        Body::Standard { data, .. } | Body::Turbo { data, .. } => Some(data),
        _ => None,
    }
}

#[test]
fn a_standard_block_in_a_calls_place_is_the_roms_and_ends_the_part() {
    // The plain form asks for a screen and the game; a ROM block a byte longer than the screen's
    // call, as long, or shorter stands in its place, and the game behind it, which the ROM reads whole, is the ROM's
    // too, as every block behind a part is.
    for len in [0x101, 0x100, 0xC0] {
        let mut tape = front("plain", type3(BITURBO_II_BORDER, None, (0x6000, 0x400)));
        tape.push(standard(framed(0xFF, &payload(60, len)), 1000));
        tape.push(turbo(BITS_II, 3300, 1000, framed(0xFF, &payload(61, 0x400))));
        let got = decode(&tape, Loaders::Recognised);
        assert_eq!(got.blocks.len(), 4, "{len}: {:?}", got.findings);
        assert!(
            matches!(&got.blocks[2].body, Body::Standard { data, .. } if Some(data.as_slice()) == proof_bytes(&tape[2]))
        );
        assert!(
            matches!(&got.blocks[3].body, Body::Standard { data, .. } if Some(data.as_slice()) == proof_bytes(&tape[3])),
            "{:?}",
            got.blocks[3].body
        );
        assert!(read_by(&got).0.is_empty(), "{:?}", got.findings);
        no_problem(&got);
    }
}

#[test]
fn a_block_cut_by_the_recordings_end_is_the_loaders_as_far_as_it_goes() {
    for (tape, bits) in [(type2_part(70), BITS), (type3_part(BITURBO_II_BORDER, 1, BITS_II, 80), BITS_II)] {
        let p = of_blocks(&tape).unwrap();
        // The game's last 0x200 bytes and its pause.
        let cut = &p[..p.len() - 0x200 * 16 - 1];
        let got = decode_pulses_as(Loaders::Recognised, cut, 3_500_000, &mut |_| {}, &AtomicBool::new(false))
            .unwrap();
        let last = got.blocks.len() - 1;
        let Some(Body::Turbo { data, zero, one, .. }) = got.blocks.last().map(|b| &b.body) else {
            panic!("{:?}", got.blocks.last())
        };
        let Some(whole) = proof_bytes(tape.last().unwrap()) else { unreachable!() };
        assert!(
            (*zero, *one) == bits && data.len() < whole.len() && whole.starts_with(data),
            "{:?}",
            got.findings
        );
        assert!(
            got.findings.iter().any(|f| matches!(f, Finding::Short { block, expected, .. } if *block == last && *expected == whole.len())),
            "{:?}",
            got.findings
        );
        assert_eq!(read_by(&got).0.len(), turbo_blocks(&got).len());
    }
}

#[test]
fn the_block_behind_a_block_cut_short_is_read_by_the_routines_saver_s_timings() {
    // The first call's block loses 20 bytes 100 bytes in, one pulse of 10,000 T in their place:
    // the part ends at that block, and the game's block behind it is still the routine's saver's,
    // read by the row as under the forced pick.
    for (tape, bits) in [(type2_part(10), BITS), (type3_part(BITURBO_II_BORDER, 1, BITS_II, 20), BITS_II)] {
        let mut l = common::lengths(&of_blocks(&tape).unwrap());
        let sync = (0..l.len() - 1).position(|i| l[i] == 714 && l[i + 1] == 714).unwrap();
        let at = sync + 2 + 16 * 100;
        l.splice(at..at + 320, [10_000]);
        for loaders in [Loaders::Recognised, Loaders::Only(By::Biturbo)] {
            let got = decode_pulses_as(
                loaders,
                &common::pulses(&l),
                3_500_000,
                &mut |_| {},
                &AtomicBool::new(false),
            )
            .unwrap();
            let game = proof_bytes(tape.last().unwrap()).unwrap();
            let at = got.blocks.iter().position(|b| {
                matches!(&b.body, Body::Turbo { data, zero, one, used_bits: 8, .. } if data == game && (*zero, *one) == bits)
            });
            let at = at.unwrap_or_else(|| panic!("{loaders:?}: {:?}\n{:?}", got.blocks, got.findings));
            assert!(read_by(&got).0.contains(&(at, Some(true))), "{loaders:?}: {:?}", got.findings);
        }
    }
}

#[test]
fn a_header_whose_code_reaches_no_routine_opens_no_part() {
    // The line, the stub and `G.B. MAX`, with code that returns to the ROM: no routine, so the
    // blocks behind are read as the ROM in force reads them, measured or standard.
    let mut tape = front("no part", part_header(b"G.B. MAX", 0xFF30, &[0xC3, 0x00, 0x13], 300));
    tape.push(turbo((564, 1129), 3000, 1000, framed(0xFF, &payload(90, 0x300))));
    tape.push(standard(framed(0xFF, &payload(91, 0x200)), 1000));
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(got.blocks.len(), 4, "{:?}", got.findings);
    assert_eq!(read_by(&got), (vec![], vec![1]), "{:?}", got.findings);
    assert!(
        got.findings.iter().any(|f| matches!(f, Finding::Measured { block: 2, .. })),
        "{:?}",
        got.findings
    );
    assert_eq!(proof_bytes(&got.blocks[2]), proof_bytes(&tape[2]));
    assert!(matches!(&got.blocks[3].body, Body::Standard { .. }));
    assert_eq!(proof_bytes(&got.blocks[3]), proof_bytes(&tape[3]));
    no_problem(&got);
}

/// A header whose stub copies 0x2000 bytes of `JR NZ,+0` to `8000h`: a branch on a flag the reader
/// does not follow at every instruction, both ways landing on the next.
fn branching_everywhere() -> Vec<u8> {
    part_header(b"G.B. MAX", 0x8000, &[0x20, 0x00].repeat(0x1000), 0x2100)
}

/// `calls` of [`branching_everywhere`] on a thread of `stack` bytes, or of the default size.
fn calls_on_a_thread(stack: Option<usize>) -> Option<Vec<Call>> {
    let h = branching_everywhere();
    let b = std::thread::Builder::new();
    let b = match stack {
        Some(s) => b.stack_size(s),
        None => b,
    };
    b.spawn(move || calls(&h).map(|c| c.calls)).unwrap().join().unwrap()
}

#[test]
fn code_that_branches_at_every_instruction_is_no_part_on_a_512k_stack() {
    assert_eq!(calls_on_a_thread(Some(512 * 1024)), None);
}

#[test]
fn code_that_branches_at_every_instruction_is_no_part_on_the_default_stack() {
    assert_eq!(calls_on_a_thread(None), None);
}

#[test]
fn the_menus_blocks_behind_a_part_are_measured_or_the_roms() {
    // A block at a speed the ROM reads as 0x00 bytes is read by timings measured from it; one at
    // 760 / 1,516 T, which the ROM's loop reads right, and a standard block are the ROM's.
    let mut tape = type2_part(100);
    tape.push(turbo((564, 1129), 3000, 1000, framed(0xFF, &payload(101, 0x300))));
    tape.push(turbo((760, 1516), 3000, 1000, framed(0xFF, &payload(102, 0x300))));
    tape.push(standard(framed(0xFF, &payload(103, 0x200)), 1000));
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(got.blocks.len(), tape.len(), "{:?}", got.findings);
    same_blocks(&read_blocks(&got)[..4], &tape[..4]).unwrap_or_else(|e| panic!("{e}\n{:?}", got.findings));
    assert_eq!(read_by(&got).0.len(), 2, "{:?}", got.findings);
    assert!(
        got.findings.iter().any(|f| matches!(f, Finding::Measured { block: 4, .. })),
        "{:?}",
        got.findings
    );
    assert!(matches!(&got.blocks[5].body, Body::Standard { .. }), "{:?}", got.blocks[5].body);
    assert!(matches!(&got.blocks[6].body, Body::Standard { .. }));
    for (i, (g, w)) in got.blocks.iter().zip(&tape).enumerate().skip(4) {
        assert_eq!(proof_bytes(g), proof_bytes(w), "{i}");
    }
    no_problem(&got);
}

#[test]
fn only_biturbo_reads_the_parts_and_only_rom_keeps_the_roms_readings() {
    let mut tape = type2_part(110);
    tape.extend(type3_part(BITURBO_III_BORDER, 2, BITS_II, 120));
    let got = decode(&tape, Loaders::Recognised);
    whole(&got, &tape, &[1, 5]);
    let forced = decode(&tape, Loaders::Only(By::Biturbo));
    whole(&forced, &tape, &[]);
    let rom = decode(&tape, Loaders::Only(By::Rom));
    assert_eq!(rom.blocks.len(), tape.len(), "{:?}", rom.findings);
    assert!(rom.blocks[2..4].iter().all(zeros), "{:?}", rom.blocks);
    for (i, (g, w)) in rom.blocks.iter().zip(&tape).enumerate().skip(6) {
        assert!(matches!(&g.body, Body::Standard { .. }), "{i}");
        assert_eq!(proof_bytes(g), proof_bytes(w), "{i}");
    }
    assert!(read_by(&rom).0.is_empty());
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
fn a_pair_only_biturbo_iis_loop_times_out_on_is_read_by_the_roms_loop() {
    // A 1 bit 0x200 bytes into the game whose pair lies between BITURBO II's loop's timeout and the
    // ROM's, at 44.1 kHz as a recording has it: the routine's loop stops there, and the block is read
    // on behind the gap to the call's length, whole, at the routine's saver's timing, so it stays
    // the loader's. The ROM's loop reads that pair as a 1 and the block to the same bytes, its
    // checksum holding, so the gap's bits are its: the block whole, its check holding.
    let (lo, hi) = (BITURBO[1].bit_timeout(20), framing::ROM.bit_timeout(20));
    assert!(lo + 40.0 < hi, "{lo} {hi}");
    let pair = ((lo + hi) / 2.0) as u16;
    let mut tape = type3_part(BITURBO_II_BORDER, 1, BITS_II, 110);
    let last = tape.len() - 1;
    let Body::Turbo { data: game, .. } = tape[last].body.clone() else { unreachable!() };
    let at = 0x200;
    let k = (0..8).find(|k| game[at] >> (7 - k) & 1 == 1).unwrap();
    let mut front = turbo(BITS_II, 3300, 0, game[..=at].to_vec());
    if let Body::Turbo { used_bits, .. } = &mut front.body {
        *used_bits = k as u8;
    }
    let mut halves = vec![1291, pair - 1291];
    for b in k + 1..8 {
        let half = if game[at] >> (7 - b) & 1 == 1 { 1291 } else { 700 };
        halves.extend([half, half]);
    }
    tape[last] = front;
    tape.push(Block::new(Body::PulseSeq { pulses: halves }));
    tape.push(Block::new(Body::PureData {
        zero: 700,
        one: 1291,
        used_bits: 8,
        pause: 1000,
        data: game[at + 1..].to_vec(),
    }));
    let got = decode_wav(&render(&tape));
    let at = got.blocks.iter().position(|b| {
        matches!(&b.body, Body::Turbo { data, zero, one, .. } if *data == game && (*zero, *one) == BITS_II)
    });
    let at = at.unwrap_or_else(|| panic!("{:?}\n{:?}", got.blocks, got.findings));
    assert!(read_by(&got).0.contains(&(at, Some(true))), "{:?}", got.findings);
    assert!(!got.findings.iter().any(Finding::is_problem), "{:?}", got.findings);
}

#[test]
fn a_recording_of_the_tape_reads_whole() {
    let mut tape = type2_part(130);
    tape.extend(type3_part(BITURBO_II_BORDER, 2, BITS_II, 140));
    tape.push(standard(framed(0xFF, &payload(150, 0x200)), 1000));
    let x = render(&tape);
    for (what, worn) in [("clean", x.clone()), ("hiss", hiss(&x, 24, 7)), ("wow", wow(&x, 44100, 0.05, 1.0))]
    {
        let got = decode_wav(&worn);
        same(&got, &tape).unwrap_or_else(|e| panic!("{what}: {e}\n{:?}", got.findings));
        let (read, named) = read_by(&got);
        assert_eq!((read.len(), named), (5, vec![1, 5]), "{what}: {:?}", got.findings);
        assert!(read.iter().all(|&(_, c)| c == Some(true)), "{what}: {:?}", got.findings);
    }
}

#[test]
fn the_sample_tape_reads_whole() {
    // Two parts and the menu's block behind them: a part of type 2, a part of type 3 in the
    // counter form, and a block at 760 / 1,516 T, which the ROM's loop reads right and the decode
    // writes as the standard block it loads.
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (Biturbo).tzx").unwrap();
    let tape = parse_tzx(&bytes).unwrap().blocks;
    let got = decode(&tape, Loaders::Recognised);
    let carrying: Vec<&Block> = tape.iter().filter(|b| proof_bytes(b).is_some()).collect();
    let read: Vec<&Block> = got.blocks.iter().filter(|b| proof_bytes(b).is_some()).collect();
    assert_eq!(read.len(), carrying.len(), "{:?}", got.findings);
    for (g, w) in read.iter().zip(&carrying) {
        assert_eq!(proof_bytes(g), proof_bytes(w));
    }
    let (by, named) = read_by(&got);
    assert_eq!((by.len(), named.len()), (5, 2), "{:?}", got.findings);
    assert!(by.iter().all(|&(_, c)| c == Some(true)));
    assert!(matches!(read.last().map(|b| &b.body), Some(Body::Standard { .. })), "{:?}", read.last());
    no_problem(&got);
}
