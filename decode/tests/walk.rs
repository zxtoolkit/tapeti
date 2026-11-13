// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! SpeedLock's table walk and its key (`loaders::speedlock::Walk`): the key read off Block 1's own
//! bytes, the first call and the table, a sub-block that lands on the table and extends it, a
//! two-byte sub-block that changes the key, the epilogue; the walk over a composite part's chain,
//! where the table's length finds a sub-block the signal alone does not and a table that lies is
//! not believed; SpeedLock 5 under each of its two keys, and by the stage where its Block 1 is cut
//! short; a walk that ends at a ROM header; the keys in the group names and the sample tape decoded
//! back with them.

mod common;

use common::bounds::payload;
use common::same_tape;
use std::sync::atomic::AtomicBool;
use tapeti_core::bits::{crypt_preset_for, encrypt_bytes};
use tapeti_core::parser::parse_tzx;
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_pulses_as, Decoded};
use tapeti_decode::loaders::speedlock::{
    keyed_name, load_address, parse_group_name, Key, Loads, Walk, KEYS, TABLE_AT, TONES,
};
use tapeti_decode::loaders::{Loader as By, Loaders};
use tapeti_decode::pulses::of_blocks;

// ---- Block 1 as a loader writes it --------------------------------------------------------

const C1: Key = KEYS[1];
const EE: Key = KEYS[2];

/// A table entry: `addr`, `len - 1`, page 10h.
fn entry(addr: u16, len: usize) -> [u8; 5] {
    let [a0, a1] = addr.to_le_bytes();
    let [l0, l1] = ((len - 1) as u16).to_le_bytes();
    [a0, a1, l0, l1, 0x10]
}

/// Block 1's image: the first call `LD IX,first.0; LD DE,first.1 - 1`, the table's `entries` at
/// `at` with a 0 length behind them, then `LD DE,000Eh`, the rest filler.
fn image(first: Option<(u16, usize)>, at: usize, entries: &[[u8; 5]]) -> Vec<u8> {
    let mut image = payload(5, 256);
    if let Some((pos, len)) = first {
        let [p0, p1] = pos.to_le_bytes();
        let [l0, l1] = ((len - 1) as u16).to_le_bytes();
        image[..7].copy_from_slice(&[0xDD, 0x21, p0, p1, 0x11, l0, l1]);
    } else {
        image[..7].copy_from_slice(&[0xC3, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00]);
    }
    let mut k = at;
    for e in entries {
        image[k..k + 5].copy_from_slice(e);
        k += 5;
    }
    image[k..k + 5].fill(0);
    image[k + 5..k + 8].copy_from_slice(&[0x11, 0x0E, 0x00]);
    image
}

fn encrypt(plain: &[u8], key: Key) -> Vec<u8> {
    encrypt_bytes(plain, key.xor, key.add)
}

#[test]
fn the_key_is_the_one_under_which_block_1_opens_with_its_first_call_or_shows_its_table() {
    let plain = image(Some((0x8000, 768)), TABLE_AT[0], &[entry(0x8300, 256)]);
    for key in KEYS {
        let walk = Walk::of(&encrypt(&plain, key), Loads::Unknown).expect("a key fits");
        assert_eq!(walk.key(), key);
        assert_eq!(walk.expect(), Some(768));
    }
    // No opening: the table's usual first entry names the key; a table at 0x61 as well.
    let signed = image(None, TABLE_AT[1], &[entry(0x8000, 768), entry(0x8300, 256)]);
    let mut walk = Walk::of(&encrypt(&signed, EE), Loads::Unknown).expect("the table shows");
    assert_eq!((walk.key(), walk.expect()), (EE, None));
    walk.loaded(&payload(1, 100));
    assert_eq!(walk.expect(), Some(768));
    walk.loaded(&payload(2, 768));
    assert_eq!(walk.expect(), Some(256));
    // Neither: no key fits, and a page byte alone does not make a table.
    let mut plain = payload(9, 256);
    plain[TABLE_AT[0] + 4] = 0x10;
    assert_eq!(Walk::of(&encrypt(&plain, C1), Loads::Unknown), None);
}

#[test]
fn the_walk_calls_for_each_entry_then_reads_the_epilogue_and_the_rest_open_ended() {
    let plain = image(Some((0x4000, 6912)), TABLE_AT[0], &[entry(0x8000, 768), entry(0x8300, 256)]);
    let mut walk = Walk::of(&encrypt(&plain, C1), Loads::Unknown).unwrap();
    let mut lengths = vec![walk.expect()];
    for n in [6912, 768, 256, 15, 7] {
        walk.loaded(&payload(n as u64, n));
        lengths.push(walk.expect());
    }
    assert_eq!(lengths, [Some(6912), Some(768), Some(256), None, None, None]);
    assert_eq!(walk.keys(), [(1, C1)]);
}

#[test]
fn a_sub_block_that_lands_on_the_table_extends_it_where_the_base_is_known() {
    // Block 1 at FE00h; its table ends behind the second entry, a 10-byte sub-block that lands on
    // that end and carries two more entries.
    let base = 0xFE00;
    let at = TABLE_AT[0];
    let more: Vec<u8> = [entry(0x8400, 64), entry(0x9000, 100)].concat();
    let plain = image(Some((0x8000, 768)), at, &[entry(base + at as u16 + 5, more.len())]);
    for (loads, extended) in [(Loads::At(base), true), (Loads::Unknown, false), (Loads::Fixed, false)] {
        let mut walk = Walk::of(&encrypt(&plain, C1), loads).unwrap();
        walk.loaded(&payload(1, 768));
        assert_eq!(walk.expect(), Some(10));
        walk.loaded(&encrypt(&more, C1));
        assert_eq!(walk.expect(), extended.then_some(64), "{loads:?}");
        if extended {
            walk.loaded(&payload(2, 64));
            assert_eq!(walk.expect(), Some(100));
        }
    }
    // A sub-block not as long as the call said is not stored into the image.
    let mut walk = Walk::of(&encrypt(&plain, C1), Loads::At(base)).unwrap();
    walk.loaded(&payload(1, 768));
    walk.loaded(&encrypt(&more[..9], C1));
    assert_eq!(walk.expect(), None);
}

#[test]
fn block_1_loads_at_a_fixed_address_for_speedlock_5_and_6_by_the_first_call_s_side_of_c000h() {
    for (pos, base) in [(0x8000, 0xBEC5), (0xC001, 0xFEC5), (0xC000, 0xBEC5)] {
        let plain = image(Some((pos, 768)), TABLE_AT[0], &[]);
        let walk = Walk::of(&encrypt(&plain, EE), Loads::Fixed).unwrap();
        assert_eq!(walk.base(), Some(base), "{pos:04X}");
    }
    // With no first call there is no side to tell.
    let plain = image(None, TABLE_AT[0], &[entry(0x8000, 768)]);
    assert_eq!(Walk::of(&encrypt(&plain, EE), Loads::Fixed).unwrap().base(), None);
}

#[test]
fn a_two_byte_sub_block_that_decrypts_to_ld_a_changes_the_key_from_the_next_sub_block_on() {
    let plain = image(Some((0x8000, 768)), TABLE_AT[0], &[entry(0xFD80, 2), entry(0x8300, 256)]);
    let mut walk = Walk::of(&encrypt(&plain, C1), Loads::Unknown).unwrap();
    walk.loaded(&payload(1, 768));
    walk.loaded(&encrypt(&[0x3E, 0x5A], C1));
    let new = Key { xor: 0x5A, add: 0x11 };
    assert_eq!(walk.key(), new);
    assert_eq!(walk.keys(), [(1, C1), (3, new)]);
    // Two bytes that are not `LD A,n` change nothing.
    let mut walk = Walk::of(&encrypt(&plain, C1), Loads::Unknown).unwrap();
    walk.loaded(&payload(1, 768));
    walk.loaded(&encrypt(&[0xC9, 0x5A], C1));
    assert_eq!(walk.keys(), [(1, C1)]);
}

#[test]
fn the_load_address_is_summed_from_the_basic_loader_s_code() {
    // Behind each ADD HL,DE an LD BC or LD DE adds its operand; PUSH DE behind one ends the sum.
    let code = [
        0x00, 0x19, 0x11, 0x00, 0x80, 0x3E, 0x19, 0x01, 0x05, 0x7E, 0x19, 0xC9, 0x19, 0xD5, 0x19, 0x11, 0x01,
        0x00,
    ];
    assert_eq!(load_address(&code), Some(0x8000 + 0x7E05));
    assert_eq!(load_address(&code[..13]), None);
    assert_eq!(load_address(&[0x19]), None);
}

#[test]
fn the_group_name_carries_the_keys_and_keeps_its_version_and_number() {
    assert_eq!(keyed_name(7, 2, &[]), "SpeedLock 7 block 2");
    assert_eq!(keyed_name(7, 2, &[(1, C1)]), "SpeedLock 7 block 2 (XOR C1, ADD 11)");
    let name = keyed_name(7, 2, &[(1, C1), (5, Key { xor: 0x5A, add: 0x11 })]);
    assert_eq!(name, "SpeedLock 7 block 2 (XOR C1, ADD 11; from 5: XOR 5A, ADD 11)");
    assert_eq!(tapeti_decode::loaders::speedlock::parse_group_name(&name), Some((7, 2)));
}

// ---- a composite tape in Taper's form ------------------------------------------------------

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

/// A BASIC loader behind its header, carrying SpeedLock 7's code and, where `at` is given, the
/// code that sums Block 1's load address.
fn basic(at: Option<u16>) -> Vec<Block> {
    let mut d = vec![0xFF];
    d.extend(payload(9, 200));
    d[0x3C] = 0xF3;
    d[0x49..0x4C].copy_from_slice(&[0xAF, 0xD3, 0xFE]);
    if let Some(at) = at {
        let [lo, hi] = at.to_le_bytes();
        d[0x60..0x66].copy_from_slice(&[0x19, 0x11, lo, hi, 0x19, 0xD5]);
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

/// A lead-in of 260 halves, the ROM's sync pair, the seven tones and the marker at `speed`.
fn train(speed: Speed) -> Vec<Block> {
    let mut halves = vec![667, 735];
    halves.extend(TONES.iter().flat_map(|t| [t.half as u16; 2]));
    let (zero, one) = speed.halves();
    let marker: Vec<u16> =
        [1, 1, 1, 0, 1, 0].iter().flat_map(|&b| if b == 1 { [one, one] } else { [zero, zero] }).collect();
    vec![tone(2168, 260), seq(&halves), seq(&marker)]
}

/// The mid-sync: 00000, eleven 1s, 00000, at 875 and 1,750 T halves.
fn mid_sync() -> Block {
    let bits = [false; 5].iter().chain(&[true; 11]).chain(&[false; 5]);
    let halves: Vec<u16> = bits.flat_map(|&b| if b { [1750, 1750] } else { [875, 875] }).collect();
    seq(&halves)
}

/// Pure data at `speed`, `used_bits` of its last byte played.
fn pure_data(speed: Speed, data: Vec<u8>, used_bits: u8, pause: u16) -> Block {
    let (zero, one) = speed.halves();
    Block::new(Body::PureData { zero, one, used_bits, pause, data })
}

/// A composite part as Taper writes it: the group `name`, the train, then each of `subs`, its
/// bytes and the bits of its last byte played, a mid-sync between every two.
fn part(name: &str, speed: Speed, subs: &[(Vec<u8>, u8)], pause: u16) -> Vec<Block> {
    let mut out = vec![Block::new(Body::GroupStart { name: name.into() })];
    out.extend(train(speed));
    for (i, (data, used_bits)) in subs.iter().enumerate() {
        if i > 0 {
            out.push(mid_sync());
        }
        let pause = if i + 1 == subs.len() { pause } else { 0 };
        out.push(pure_data(speed, data.clone(), *used_bits, pause));
    }
    out.push(Block::new(Body::GroupEnd));
    out
}

/// Block 2's chain: `subs` encrypted with `key`, each with the bits of its last byte played, the
/// parity over every whole byte as the last byte of the last.
fn chain(subs: &[(Vec<u8>, u8)], key: Key) -> Vec<(Vec<u8>, u8)> {
    let mut out: Vec<(Vec<u8>, u8)> = subs.iter().map(|(d, bits)| (encrypt(d, key), *bits)).collect();
    let whole = |(d, bits): &(Vec<u8>, u8)| d[..d.len() - usize::from(*bits < 8)].to_vec();
    let parity = out.iter().flat_map(whole).fold(0, |x, d| x ^ d);
    out.last_mut().unwrap().0.push(parity);
    out
}

/// A tape of a BASIC loader, Block 1 holding `block_1` under `key`, `between` in front of Block
/// 2 of `subs`, the groups named for `version` with the key.
fn tape(
    version: u8,
    speed: Speed,
    key: Key,
    block_1: &[u8],
    subs: &[(Vec<u8>, u8)],
    between: Vec<Block>,
) -> Vec<Block> {
    let block_1 = checksummed(encrypt(block_1, key));
    let name = |n| keyed_name(version, n, &[(1, key)]);
    [
        basic(Some(0xFE00)),
        part(&name(1), speed, &[(block_1, 8)], 1500),
        between,
        part(&name(2), speed, &chain(subs, key), 1000),
    ]
    .concat()
}

fn decode(tape: &[Block], loaders: Loaders) -> Decoded {
    decode_pulses_as(loaders, &of_blocks(tape).unwrap(), 3_500_000, &mut |_| {}, &AtomicBool::new(false))
        .unwrap()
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

/// The pure data blocks of `blocks`: their bytes and the bits of the last.
fn data_of(blocks: &[Block]) -> Vec<(Vec<u8>, u8)> {
    blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::PureData { data, used_bits, .. } => Some((data.clone(), *used_bits)),
            _ => None,
        })
        .collect()
}

fn whole(n: usize, seed: u64) -> (Vec<u8>, u8) {
    (payload(seed, n), 8)
}

#[test]
fn the_table_s_length_finds_a_sub_block_whose_last_byte_is_cut_in_front_of_the_mid_sync() {
    // At 6 and 7's speed the data loop reads a mid-sync's bits as bits, and a sub-block that
    // ends in a partial byte is found only where the table says how long it is.
    let block_1 = image(Some((0x8000, 768)), TABLE_AT[0], &[entry(0x8300, 256), entry(0x8400, 64)]);
    let mut cut = payload(2, 257);
    // The cut byte plays five bits and holds 0s behind them: C0h once encrypted.
    cut[256] = 0x12;
    let subs = [whole(768, 1), (cut, 5), whole(64, 3), whole(14, 4)];
    let tape = tape(7, Speed::Fast, C1, &block_1, &subs, Vec::new());
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&tape, loaders);
        same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap_or_else(|e| panic!("{loaders:?}: {e}"));
    }
}

#[test]
fn a_table_that_lies_about_a_length_is_not_believed_and_the_signal_decides() {
    let block_1 = image(Some((0x8000, 768)), TABLE_AT[0], &[entry(0x8300, 200), entry(0x8400, 64)]);
    let subs = [whole(768, 1), whole(256, 2), whole(64, 3), whole(14, 4)];
    let tape = tape(7, Speed::Fast, C1, &block_1, &subs, Vec::new());
    let got = decode(&tape, Loaders::Recognised);
    same_tape(&got.blocks, &tape, 1.0..=1.0).unwrap();
}

#[test]
fn a_speedlock_5_part_is_named_with_the_key_its_own_bytes_give() {
    // The table Block 1 carries names the slow part 5, with one tone in front of Block 2 or no
    // stage at all; the key is read off Block 1 under either of SpeedLock 5's keys, and the core's
    // preset follows it.
    let one_tone: Vec<Block> = (0..10).flat_map(|_| [tone(1000, 200), seq(&[300, 300])]).collect();
    for key in [EE, KEYS[3]] {
        for stage in [one_tone.clone(), Vec::new()] {
            let block_1 = image(Some((0x8000, 768)), TABLE_AT[0], &[entry(0x8300, 256)]);
            let subs = [whole(768, 1), whole(256, 2), whole(14, 4)];
            let staged = !stage.is_empty();
            let tape = tape(5, Speed::Slow, key, &block_1, &subs, stage);
            let got = decode(&tape, Loaders::Recognised);
            assert_eq!(data_of(&got.blocks), data_of(&tape), "{key:?}, stage {staged}");
            assert_eq!(groups(&got.blocks), groups(&tape), "{key:?}, stage {staged}");
            assert_eq!(crypt_preset_for(&groups(&tape)[1]), Some((key.xor, key.add)));
        }
    }
}

/// A BASIC loader behind its header that names no loader.
fn unsigned_basic() -> Vec<Block> {
    let d = checksummed([vec![0xFF], payload(9, 200)].concat());
    vec![header(0, "LOADER", d.len() - 2), standard(d, 1000)]
}

#[test]
fn a_part_behind_a_rom_header_is_named_without_the_walk_of_the_program_in_front() {
    // Program A, SpeedLock 5: Block 1 carrying a table, then Block 2 of the sub-blocks it calls.
    let block_1 = image(Some((0x8000, 768)), TABLE_AT[0], &[entry(0x8300, 256)]);
    let a_name = |n| keyed_name(5, n, &[(1, EE)]);
    // Block 2 broken where its marker reads `110110`, no loader's: no part is read there.
    let program_a = |broken: bool| -> Vec<Block> {
        let subs = chain(&[whole(768, 1), whole(256, 2), whole(14, 4)], EE);
        let mut part_2 = part(&a_name(2), Speed::Slow, &subs, 1000);
        if broken {
            let (zero, one) = Speed::Slow.halves();
            let halves: Vec<u16> =
                [1, 1, 0, 1, 1, 0].iter().flat_map(|&b| [if b == 1 { one } else { zero }; 2]).collect();
            part_2[3] = seq(&halves);
        }
        let block_1 = checksummed(encrypt(&block_1, EE));
        [unsigned_basic(), part(&a_name(1), Speed::Slow, &[(block_1, 8)], 1500), part_2].concat()
    };
    // Program B, SpeedLock 4: a Block 1 that carries no table, then Block 2.
    let mut block_2: Vec<(Vec<u8>, u8)> =
        [768, 256, 64].iter().enumerate().map(|(k, &n)| whole(n, 2 + k as u64)).collect();
    let parity = block_2.iter().flat_map(|(d, _)| d).fold(0, |x, &d| x ^ d);
    block_2[2].0.push(parity);
    let program_b: Vec<Block> = [
        unsigned_basic(),
        part(&keyed_name(4, 1, &[]), Speed::Slow, &[(checksummed(payload(1, 256)), 8)], 1500),
        part(&keyed_name(4, 2, &[]), Speed::Slow, &block_2, 1000),
    ]
    .concat();
    let name = |v, n| keyed_name(v, n, &[]);
    // B alone; A whole in front of B.
    let got = decode(&program_b, Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [name(4, 1), name(4, 2)]);
    let tape = [program_a(false), program_b.clone()].concat();
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(groups(&got.blocks), [a_name(1), a_name(2), name(4, 3), name(4, 4)]);
    // A's Block 2 broken, so its part is passed over and A's Block 1 is the last group in front of
    // B's: B's Block 1 is read under no walk of A's, and named 4.
    let tape = [program_a(true), program_b.clone()].concat();
    let got = decode(&tape, Loaders::Recognised);
    assert_eq!(data_of(&got.blocks)[1..], data_of(&program_b)[..], "B's blocks");
    assert_eq!(groups(&got.blocks), [a_name(1), name(4, 2), name(4, 3)]);
}

/// A decryption stage of waves: sweeps of 243 halves from 3,125 T down to a tenth of that.
fn waves() -> Vec<Block> {
    let sweep: Vec<u16> = (0..243).map(|k| (3125.0 - k as f64 * 2812.5 / 243.0) as u16).collect();
    (0..6).map(|_| seq(&sweep)).collect()
}

#[test]
fn a_speedlock_5_program_whose_block_1_is_cut_short_is_named_5_by_the_waves_in_front_of_block_2() {
    // Block 1 carrying a table under the key, behind the first call where `opening` (else the key
    // shows by the table's usual first entry alone), its first `cut` bytes on tape (all of them and
    // the parity where `None`), waves, then Block 2's chain under the key.
    let speedlock_5 = |opening: bool, cut: Option<usize>| -> Vec<Block> {
        let (plain, lens): (_, &[usize]) = if opening {
            (image(Some((0x8000, 768)), TABLE_AT[0], &[entry(0x8300, 256)]), &[768, 256, 14])
        } else {
            (image(None, TABLE_AT[1], &[entry(0x8000, 768), entry(0x8300, 256)]), &[100, 768, 256, 14])
        };
        let mut block_1 = checksummed(encrypt(&plain, EE));
        if let Some(n) = cut {
            block_1.truncate(n);
        }
        let subs: Vec<(Vec<u8>, u8)> =
            lens.iter().enumerate().map(|(s, &n)| whole(n, s as u64 + 1)).collect();
        let name = |n| keyed_name(5, n, &[(1, EE)]);
        [
            basic(Some(0xFE00)),
            part(&name(1), Speed::Slow, &[(block_1, 8)], 1500),
            waves(),
            part(&name(2), Speed::Slow, &chain(&subs, EE), 1000),
        ]
        .concat()
    };
    let versions = |blocks: &[Block]| {
        groups(blocks).iter().map(|g| parse_group_name(g).map(|(v, _)| v)).collect::<Vec<_>>()
    };
    for opening in [true, false] {
        let tape = speedlock_5(opening, None);
        let got = decode(&tape, Loaders::Recognised);
        assert_eq!(data_of(&got.blocks), data_of(&tape), "opening {opening}");
        assert_eq!(versions(&got.blocks), [Some(5), Some(5)], "opening {opening}");
    }
    // Block 1's bits stop ten bytes in, or five, inside the first call: where no key fits what is
    // left, nothing of it says whether a table is walked, and the waves in front of Block 2 are
    // SpeedLock 5's stage.
    for (opening, cut) in [(true, 10), (false, 10), (true, 5)] {
        let tape = speedlock_5(opening, Some(cut));
        let got = decode(&tape, Loaders::Recognised);
        let what = format!("opening {opening}, cut to {cut}: {:?}", got.findings);
        assert!(data_of(&got.blocks)[1..] == data_of(&tape)[1..], "Block 2 reads: {what}");
        assert_eq!(versions(&got.blocks), [Some(5), Some(5)], "{what}");
    }
}

// ---- the sample ---------------------------------------------------------------------------

fn sample() -> Vec<Block> {
    let bytes = std::fs::read("../core/tests/samples/Tapeti demo (SpeedLock 7).tzx").unwrap();
    parse_tzx(&bytes).unwrap().blocks
}

#[test]
fn the_sample_s_block_1_walks_its_chain_with_the_extension_and_the_re_key() {
    let tape = sample();
    let data = data_of(&tape);
    let basic = tape.iter().find_map(|b| match &b.body {
        Body::Standard { data, .. } if data[0] == 0xFF => Some(&data[1..data.len() - 1]),
        _ => None,
    });
    let base = load_address(basic.unwrap()).unwrap();
    assert_eq!(base, 0xFE00);
    let block_1 = &data[0].0[..data[0].0.len() - 1];
    let mut walk = Walk::of(block_1, Loads::At(base)).unwrap();
    let mut lengths = Vec::new();
    for (sub, _) in &data[1..] {
        lengths.push(walk.expect());
        walk.loaded(sub);
    }
    assert_eq!(lengths, [Some(6912), Some(768), Some(10), Some(2), Some(64), None]);
    assert_eq!(walk.keys(), [(1, C1), (5, Key { xor: 0x5A, add: 0x11 })]);
}

#[test]
fn the_sample_tape_decodes_back_with_its_keys_in_the_group_names() {
    let tape = sample();
    for loaders in [Loaders::Recognised, Loaders::Only(By::SpeedLock)] {
        let got = decode(&tape, loaders);
        assert_eq!(data_of(&got.blocks), data_of(&tape), "{loaders:?}");
        assert_eq!(groups(&got.blocks), groups(&tape), "{loaders:?}");
        assert!(got.findings.iter().all(|f| !f.is_problem()), "{loaders:?}: {:?}", got.findings);
    }
}
