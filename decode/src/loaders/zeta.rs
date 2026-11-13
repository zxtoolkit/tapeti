// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! ZetaLoad's timings and the facts of its format.
//!
//! One routine loads both blocks: a leader its own loop counts, the sync pair, a flag read bit by bit,
//! then `DE + 1` bytes stored as `(byte XOR key) XOR FFh`. Block 1's code calls it again for Block 2,
//! behind whose bytes it walks the table Block 1 carries ([`TABLE_AT`]). Every loop times a pair of
//! edges with one counter, a read every 54 T ([`READ`]); the figures here are counted from the
//! routine's code read off a release's memory, and `tests/common/zeta.rs` runs each loop at every
//! phase.

use super::speedlock::Count;
use super::{recognise, Loader, Signature};
use crate::entry::{Finding, Reading};
use crate::framing::{next_lock, read_asked, read_bits, Scheme};
use crate::proof;
use crate::pulses::Pulse;
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use tapeti_core::types::{Block, Body};

/// The T-states of one read of the EAR bit: `RRA; XOR C; AND 20h; JR Z` back to `INC B; RET Z; LD
/// A,7Fh; IN A,(FEh)`, the ROM's sampling loop without its BREAK test.
pub const READ: f64 = 54.0;

/// The saver's pilot half, 808 Hz: 2,165 T as the files in circulation carry it.
pub const PILOT: f64 = 3_500_000.0 / 1616.0;

/// The saver's two sync pulses, both at 2,450 Hz: 714 T as written.
pub const SYNC: f64 = 3_500_000.0 / 4900.0;

/// The flags' 0 and 1 half-waves, 2,044 and 1,022 Hz: 856 and 1,712 T as written.
pub const FLAG_ZERO: f64 = 3_500_000.0 / 4088.0;
pub const FLAG_ONE: f64 = 3_500_000.0 / 2044.0;

/// The bytes' 0 and 1 half-waves, 3,100 and 1,550 Hz: 564 and 1,129 T as written.
pub const ZERO: f64 = 564.5;
pub const ONE: f64 = 1129.0;

/// The leader's pair: `LD B,9Ch`, two edge calls behind `16h` delays (`CALL FEB4h`), counted from
/// the code.
///
/// The edge routine is back in the loop 73 T after the read that saw an edge, and a call behind
/// the `16h` delay is 402 T to its first read. To the next pair's first read, behind a pair that
/// counted: `JR NC`, `LD A,C2h`, `CP B`, `JR NC`, `DEC H`, `JR NZ` taken, `LD B,9Ch`, the two
/// calls and `LD A,16h`, 65 T, then the delay. To its second's: `RET NC` and `LD A,16h`, 12 T.
/// No pair is unchecked and nothing waits: the first pair's first read comes 448 T behind
/// `LD-START`'s read of the level, at no edge.
pub const LEADER: Count = Count { first: 540.0, second: 463.0, from: 0x9C };
/// `LD A,C2h; CP B`: a pair whose count ends here or lower is too short, and the 32 are counted
/// again (`LD H,20h`), as they are behind a pair that ran the counter out.
pub const LEADER_CP: u8 = 0xC2;
/// `LD H,20h`: the pairs the leader counts before the sync loop.
pub const LEADER_PAIRS: usize = 32;

/// The sync loop's first read from the read that saw the edge in front, in its three places.
///
/// Straight out of the leader (`DEC H; JR NZ` not taken, `LD B,C9h`, `CALL FEB8h`); behind a pulse
/// it took for pilot (`LD A,B; CP D4h; JR NC` taken, `LD B,C9h` again); and for the second sync
/// pulse (`JR NC` not taken, `CALL FEB8h`).
pub const SYNC_FROM_LEADER: f64 = 518.0;
pub const SYNC_BEHIND_PILOT: f64 = 512.0;
pub const SYNC_SECOND: f64 = 500.0;
/// `B` at each pulse of the sync loop; one whose count ends at [`SYNC_PILOT`] or above is pilot.
pub const SYNC_FROM: u8 = 0xC9;
pub const SYNC_PILOT: u8 = 0xD4;

/// A block flag's bit: `LD B,B0h`, two edge calls behind `16h` delays with `NOP; NOP` between,
/// a 1 above `CP CBh`.
///
/// To the next bit's first read: `RET NC`, `LD A,CBh`, `CP B`, `RR L`, `LD B,B0h`, `JP NC`, `LD
/// A,16h`, the call: 65 T and the delay.
pub const FLAG: Count = Count { first: 516.0, second: 488.0, from: 0xB0 };
/// The flag's first bit's first read, from the second sync pulse's: `JR NC`, the border mask,
/// `LD H,00h; LD B,B0h; LD L,10h`, `LD A,16h` and the call, 72 T and the delay.
pub const FLAG_FIRST: f64 = 523.0;
/// `LD A,CBh; CP B`: a flag bit whose count ends above this is a 1, in both flag loops.
pub const FLAG_CP: u8 = 0xCB;
/// A block's flag as written, five bits from the top: `LD L,10h`, `RR L` a bit until the `10h`
/// drops out, compared with `58h`: 1 1 0 1 0 first to last.
pub const FLAG_BITS: u8 = 5;
pub const FLAG_VALUE: u8 = 0xD0;

/// A stretch flag's bit: the block flag's loop with one `NOP`, 4 T less to the second edge.
pub const STRETCH_FLAG: Count = Count { first: 516.0, second: 484.0, from: 0xB0 };
/// Its first bit: `LD B,B2h`, a 15-turn delay (`LD A,FFh; AND 0Fh`), its first read 621 T behind
/// the last byte's second edge, through the store, the entry's page written to `7FFDh` and `LD
/// L,40h`.
pub const STRETCH_FLAG_FIRST: Count = Count { first: 621.0, second: 484.0, from: 0xB2 };
/// A stretch's flag as written, seven bits from the top: `LD L,40h`, `RR L` until the `40h` drops
/// out, compared with `5Ah`: 1 0 1 1 0 1 0 first to last.
pub const STRETCH_FLAG_BITS: u8 = 7;
pub const STRETCH_FLAG_VALUE: u8 = 0xB4;

/// A bit inside a byte: `LD B,D0h`, the first edge behind a `0Dh` delay (`LD A,0Dh; CALL FEBAh`),
/// the second through the loading-screen effect at `FD00h`, a 1 above `CP E3h`.
///
/// To the next bit's first read: `RET NC`, `LD A,E3h`, `CP B`, `RL L`, `LD B,D0h`, `JP NC`, `LD
/// A,0Dh`, the call, 65 T and the delay. To the second edge's: `RET NC`, `LD A,0Dh` and `CALL
/// (FE22h)`, 29 T, then the effect's state, each ending `LD A,n; JP FEBAh` with `n` chosen to even
/// them: 232 T to the first read in the state every bit of Block 1 and of Block 2's own bytes runs
/// (`(82FFh)` still 0), 227 to 230 in the states the stretches run through, 222 or 230 in the
/// last.
pub const DATA: Count = Count { first: 372.0, second: 334.0, from: 0xD0 };
/// `LD A,E3h; CP B`: a data bit whose count ends above this is a 1.
pub const DATA_CP: u8 = 0xE3;
/// A byte's first bit behind a store: `LD B,D2h`, a `0Bh` delay, its first read 485 T behind the
/// last bit's second edge.
pub const DATA_BYTE: Count = Count { first: 485.0, from: 0xD2, ..DATA };
/// The first data byte's first bit, behind the flag's compare, `LD IY,FF50h` and a `0Bh` delay.
pub const DATA_FIRST_BYTE: Count = Count { first: 416.0, from: 0xD2, ..DATA };
/// A stretch's first bit, behind its flag's compare and the table's work with a one-turn delay.
pub const DATA_STRETCH_FIRST: Count = Count { first: 362.0, from: 0xD2, ..DATA };
/// The check byte's first bit behind the table's end, with a `07h` delay.
pub const DATA_TAIL_FIRST: Count = Count { first: 494.0, from: 0xD2, ..DATA };
/// The second edge's first read in each state of the loading-screen effect, the one the figures
/// use last.
pub const DATA_SECONDS: [f64; 5] = [324.0, 329.0, 332.0, 333.0, 334.0];

/// The key the first byte of a call is stored by, and the step to the next byte's.
pub const KEY: u8 = 0x5A;
pub const KEY_STEP: u8 = 0x35;

/// ZetaLoad's lock and flag loop, as one scheme: the lock for `framing::lock`, with the flag
/// loop's windows behind the sync, read by the lock's merged-sync forms and the pilot test.
pub const ZETA: Scheme = Scheme {
    pilot: PILOT,
    sync1: SYNC,
    sync2: SYNC,
    zero: FLAG_ZERO,
    one: FLAG_ONE,
    read: READ,
    // The leader's and sync loop's other work comes to the ROM's own figures (895 T a leader pair, 458
    // and 464 T a sync pulse) from 73 T out of an edge and 54 T a read against the ROM's 78 and 59.
    leader_c: 895.0,
    // No pair is unchecked: the first pair's first read follows `LD-START`'s read of the level at no
    // edge, so this is every other pair's.
    leader_first_c: 895.0,
    // A pair is pilot from 39 reads to 99, 3,001 to 6,241 T, a pilot half from 1,501 to 3,120 T.
    leader_too_few: 38.0,
    leader_most: 99.0,
    // 32 pairs lock: 63 to 66 half-waves with an edge of their own, since the reads spent waiting for
    // the pilot's first edge count in the first pair, which comes out short where that edge was
    // already past or a count ran out waiting, and the pairs are counted again behind it.
    leader_pairs: LEADER_PAIRS,
    sync_c: 458.0,
    sync_from_leader_c: 464.0,
    sync_most_reads: 10.0,
    sync_timeout_reads: 54.0,
    sync2_c: 500.0,
    sync2_share: 53.0,
    // A flag bit's pair is a 0 to 2,354 T inside the flag and 2,361 at its first bit, a 1 from 2,408
    // and 2,415. The threshold lies in the middle of the band every position shares.
    one_above: 2381.0,
    // The loop is out past 5,162 T at a flag bit.
    bit_most: 79.0,
    bit_c: 896.0,
    bit_c_byte: 896.0,
    bit_c_first_byte: 896.0,
    bit_c_flag: 903.0,
    pairs_per_byte: 8,
    second_half_most: 2311.0,
    // No ROM headers and no ROM checksum: the check is the routine's ([`crate::loaders::zeta`]).
    headers: false,
    // The saver writes about 1,610 pilot half-waves.
    pilot_halves: 1616,
    checksum: false,
    whole_bytes: true,
};

/// ZetaLoad's data loop: the bytes behind a flag, read by [`ZETA`]'s lock.
///
/// A 1 pair reads from 54 T on at every position. A stretch's first bit reads a 0 to 1,506 T and the
/// loop is out past 3,018, the check byte's a 0 to 1,638 and out past 3,150. The scheme has one figure
/// for a read's first byte (`bit_c_first_byte`), so a stretch's first bit and the check byte's take
/// the first data byte's. The shortest 0 pair read alone is 426 T; the loop's cycle, 706 T, is what a
/// run of them sustains.
pub const ZETA_DATA: Scheme = Scheme {
    zero: ZERO,
    one: ONE,
    // The positions' bands do not share a threshold, 69 T lying between the first data byte's and a
    // byte's first bit's: it is the middle of the mid-byte band every state of the loading-screen effect
    // shares, 1,617 to 1,663 T, and reads the saver's 1,129 and 2,258 T pairs wherever they fall.
    one_above: 1641.0,
    bit_most: 47.0,
    // A 0 pair reads to 1,624 T inside a byte, and the loop is out past 3,136.
    bit_c: 598.0,
    // At a byte's first bit a 0 reads to 1,629 T and the loop is out past 3,141 (counted from `D2h`,
    // behind the store's longer way round).
    bit_c_byte: 603.0,
    // At the first data byte's first bit a 0 reads to 1,560 T and the loop is out past 3,072.
    bit_c_first_byte: 603.0,
    bit_c_flag: 534.0,
    second_half_most: 1524.0,
    ..ZETA
};

/// The names of a part's two groups, as the files in circulation carry them.
pub const GROUP_1: &str = "ZetaLoad Block 1";
pub const GROUP_2: &str = "ZetaLoad Block 2";

/// Block 1's bytes on tape: the `DE + 1` of the routine's own call, `LD IX,FF21h; LD DE,00AFh`,
/// which is no byte of the BASIC block in the clear, so it is the routine's constant here.
///
/// The last of them is read with `DE` at 0 and not stored, and the XOR of all of them must be 0.
pub const BLOCK_1_LEN: usize = 0xAF + 1;

/// Where Block 1 keeps its table: the byte the routine's `LD IY,FF50h` reads from Block 1's store
/// at `FF21h`.
pub const TABLE_AT: usize = 0x2F;

/// What the routine asks of the next pilot, read off the blocks before it ([`asks`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Ask {
    /// Block 1, the routine's first call.
    Block1,
    /// Block 2, called for by Block 1's code: `len` bytes stored, then a stretch of each of
    /// `stretches` bytes behind a flag, then the check byte.
    Block2 { len: usize, stretches: Vec<usize> },
}

/// What the routine asks of the next pilot, by the blocks read since its BASIC loader, the last
/// standard block among `blocks` carrying the signature (or since the start where `from_start`,
/// for a recording that begins past that block): Block 1 while no part has begun; behind a Block
/// 1 read whole, Block 2 at the length the `LD IX,nn; LD DE,nn; CALL nn` in its decrypted bytes
/// gives, with the stretches the table at byte [`TABLE_AT`] names; behind Block 2, nothing: the
/// game's own blocks are the row's. `None` too where the walk cannot go on: Block 1 not read or
/// not whole, no call in it, or a table that runs off it.
pub(crate) fn asks(blocks: &[Block], from_start: bool) -> Option<Ask> {
    let named = |b: &Block| proof::standard(b).is_some_and(|d| recognise(d) == Some(Signature::Zeta));
    let start = match blocks.iter().rposition(named) {
        Some(i) => i + 1,
        None if from_start => 0,
        None => return None,
    };
    let group = |b: &Block| match &b.body {
        Body::GroupStart { name } if name == GROUP_1 || name == GROUP_2 => Some(name == GROUP_2),
        _ => None,
    };
    let Some(k) = blocks[start..].iter().rposition(|b| group(b).is_some()) else { return Some(Ask::Block1) };
    let k = start + k;
    if group(&blocks[k]) == Some(true) {
        return None;
    }
    let block_1 = blocks[k + 1..].iter().take_while(|b| !matches!(b.body, Body::GroupEnd)).find_map(|b| {
        match &b.body {
            Body::PureData { data, used_bits: 8, .. } if data.len() == BLOCK_1_LEN => Some(data),
            _ => None,
        }
    })?;
    let plain = decrypt(&block_1[..BLOCK_1_LEN - 1]);
    let len = call_length(&plain)?;
    let stretches = table(&plain)?;
    Some(Ask::Block2 { len, stretches })
}

/// `bytes` as the routine stores them, each `(byte XOR key) XOR FFh`, the key [`KEY`] at the
/// first and [`KEY_STEP`] more a byte.
pub fn decrypt(bytes: &[u8]) -> Vec<u8> {
    let mut key = KEY;
    bytes
        .iter()
        .map(|&b| {
            let p = (b ^ key) ^ 0xFF;
            key = key.wrapping_add(KEY_STEP);
            p
        })
        .collect()
}

/// The bytes the routine stores at the call Block 1's code makes for Block 2, `LD IX,nn; LD
/// DE,nn; CALL nn`: `DE + 1`; `None` where the code holds no such call.
pub fn call_length(plain: &[u8]) -> Option<usize> {
    plain
        .windows(8)
        .find(|w| w[0] == 0xDD && w[1] == 0x21 && w[4] == 0x11 && w[7] == 0xCD)
        .map(|w| usize::from(u16::from_le_bytes([w[5], w[6]])) + 1)
}

/// The stretches the table at [`TABLE_AT`] of Block 1's decrypted bytes names, each `DE + 1` bytes.
///
/// Five bytes an entry: the 128K page, `DE` and `IX`, a page of 0 the end. `None` where the table
/// runs off the bytes before its end.
pub fn table(plain: &[u8]) -> Option<Vec<usize>> {
    let mut at = TABLE_AT;
    let mut lens = Vec::new();
    loop {
        let e = plain.get(at..at + 5)?;
        if e[0] == 0 {
            return Some(lens);
        }
        lens.push(usize::from(u16::from_le_bytes([e[1], e[2]])) + 1);
        at += 5;
    }
}

/// The reading of the part the routine asks for (`ask`) at the next pilot from `from`, and
/// whether it read whole: every block of bytes at its length, every flag read as the routine
/// compares it, and the check byte behind Block 2's table.
pub(crate) fn part(pulses: &[Pulse], from: usize, ask: &Ask, cancel: &AtomicBool) -> Option<(Reading, bool)> {
    // The lock is [`ZETA`]'s through `framing`.
    let lock = next_lock(pulses, from, &ZETA, cancel)?;
    // The flag is read bit by bit with the flag loop's windows and refused where it is not the routine's,
    // since the routine reads no block there.
    let (flag_bits, flag_end) = read_bits(pulses, lock.bits, usize::from(FLAG_BITS), lock.pilot_half, &ZETA)?;
    if value(&flag_bits) != FLAG_VALUE >> (8 - FLAG_BITS) {
        return None;
    }
    let (len, stretches, name) = match ask {
        Ask::Block1 => (BLOCK_1_LEN, &[][..], GROUP_1),
        Ask::Block2 { len, stretches } => (*len, stretches.as_slice(), GROUP_2),
    };
    let sync = lock.bits.saturating_sub(2);
    let t = |x: f64| x as u16;
    // Written as the files in circulation are: a group, the pilot as a Pure Tone at the saver's half, the
    // sync pair as a Pulse Sequence, the flag as Pure Data of its bits, the bytes as Pure Data, and
    // Block 2's stretches and check byte inside its group. The group starts where the Pure Tone does, at
    // `tone`: at `lock`, behind a break, the pulses in front would be the pause's as well.
    let mut blocks: Vec<(Body, Range<usize>)> = vec![
        (Body::GroupStart { name: name.into() }, lock.tone..lock.tone),
        (
            Body::PureTone {
                pulse_len: t(PILOT),
                count: lock.pilot_pulses.min(usize::from(u16::MAX)) as u16,
            },
            lock.tone..sync,
        ),
        (Body::PulseSeq { pulses: vec![t(SYNC), t(SYNC)] }, sync..lock.bits),
        (flag_block(FLAG_VALUE, FLAG_BITS), lock.bits..flag_end),
    ];
    // What follows the flag, in order: each block of bytes as read, and each stretch's flag.
    let mut pieces: Vec<Piece> = Vec::new();
    let mut whole_bytes: Vec<u8> = Vec::new();
    let mut at = flag_end;
    let mut complete = false;
    let mut cut;
    // A block short of its length, or a flag that reads wrong or not whole, ends the reading
    // (`Reading::cut`).
    'walk: {
        // The bytes are read at the length asked with the data loop's. Block 2 runs on into the
        // first stretch's flag or the check byte, and each stretch into the next flag or the check
        // byte, with no gap; Block 1 and the check byte close.
        let first = bytes_at(pulses, at, len, !matches!(ask, Ask::Block1), lock.pilot_half);
        at = first.end;
        whole_bytes.extend(first.whole());
        cut = first.short;
        pieces.push(Piece::Bytes(first));
        if cut {
            break 'walk;
        }
        if matches!(ask, Ask::Block1) {
            complete = true;
            break 'walk;
        }
        // Behind Block 2 come each entry's seven-bit flag and stretch, then the check byte.
        for &n in stretches {
            let Some((bits, after)) =
                read_bits(pulses, at, usize::from(STRETCH_FLAG_BITS), lock.pilot_half, &ZETA)
            else {
                cut = true;
                break 'walk;
            };
            if value(&bits) != STRETCH_FLAG_VALUE >> (8 - STRETCH_FLAG_BITS) {
                cut = true;
                break 'walk;
            }
            pieces.push(Piece::Flag(at..after));
            let stretch = bytes_at(pulses, after, n, true, lock.pilot_half);
            at = stretch.end;
            whole_bytes.extend(stretch.whole());
            cut = stretch.short;
            pieces.push(Piece::Bytes(stretch));
            if cut {
                break 'walk;
            }
        }
        let tail = bytes_at(pulses, at, 1, false, lock.pilot_half);
        at = tail.end;
        whole_bytes.extend(tail.whole());
        cut = tail.short;
        complete = !cut;
        pieces.push(Piece::Bytes(tail));
    }
    // The routine's check: Block 1's over its own bytes, Block 2's over its bytes, its stretches and the
    // check byte. It is the XOR `H`, which must be 0; the flags enter it nowhere.
    let checked = complete && proof::xor_ok(&whole_bytes);
    let mut findings = Vec::new();
    let last = pieces.iter().rposition(|p| matches!(p, Piece::Bytes(_)));
    for (n, piece) in pieces.into_iter().enumerate() {
        let block = blocks.len();
        match piece {
            Piece::Flag(range) => blocks.push((flag_block(STRETCH_FLAG_VALUE, STRETCH_FLAG_BITS), range)),
            Piece::Bytes(b) => {
                // `ReadBy` on each block of bytes is the routine's check, said to fail on the last of them.
                findings.push(Finding::ReadBy { block, loader: Loader::Zeta, checked: Some(checked) });
                if !checked && Some(n) == last {
                    findings.push(Finding::BadChecksum { block });
                }
                if b.asymmetric > 0 {
                    findings.push(Finding::Asymmetric { block, bits: b.asymmetric });
                }
                if !b.near.is_empty() {
                    findings.push(Finding::NearThreshold { block, bits: b.near });
                }
                if b.drag {
                    findings.push(Finding::Drag { block });
                }
                let body = Body::PureData {
                    zero: t(ZERO),
                    one: t(ONE),
                    used_bits: b.used_bits,
                    pause: 0,
                    data: b.data,
                };
                blocks.push((body, b.start..b.end));
            }
        }
    }
    blocks.push((Body::GroupEnd, at..at));
    let reading = Reading {
        scheme: ZETA,
        blocks,
        findings,
        lock: lock.lock,
        bits_from: lock.lock,
        end: at,
        bits_end: at,
        pilot_half: lock.pilot_half,
        cut,
        asks: None,
        stage: None,
    };
    Some((reading, complete))
}

/// What a part holds behind its flag, in order.
enum Piece {
    /// A stretch's flag, its pulses.
    Flag(Range<usize>),
    /// A block of bytes as read.
    Bytes(Bytes),
}

/// A block of bytes as read ([`part`]).
struct Bytes {
    start: usize,
    end: usize,
    data: Vec<u8>,
    used_bits: u8,
    short: bool,
    asymmetric: usize,
    /// Its bits read near the threshold ([`Finding::NearThreshold`]).
    near: Vec<u32>,
    drag: bool,
}

impl Bytes {
    /// Its whole bytes, which the routine's check is over.
    fn whole(&self) -> &[u8] {
        &self.data[..self.data.len() - usize::from(self.used_bits < 8)]
    }
}

/// `n` bytes from pulse `at` by the data loop at the speed `pilot_half` measures, or as many as
/// read before the bits stopped, the bits past the last whole byte kept as a byte filled out
/// with 0s; `runs_on` as [`read_asked`] has it.
fn bytes_at(pulses: &[Pulse], at: usize, n: usize, runs_on: bool, pilot_half: f64) -> Bytes {
    let read = read_asked(pulses, at, n, runs_on, pilot_half, &ZETA_DATA);
    let mut data = read.bytes;
    let (mut used_bits, mut end) = (8, read.end);
    if let Some((last, bits, after)) = read.remainder {
        data.push(last);
        used_bits = bits;
        end = after;
    }
    Bytes {
        start: at,
        end,
        data,
        used_bits,
        short: read.short,
        asymmetric: read.asymmetric.len(),
        near: read.near,
        drag: read.drag,
    }
}

/// `bits` as a value, the first bit highest.
fn value(bits: &[bool]) -> u8 {
    bits.iter().fold(0u8, |v, &b| v << 1 | u8::from(b))
}

/// A flag as written: Pure Data of `bits` bits from the top of `value`, at the flag loop's
/// halves.
fn flag_block(value: u8, bits: u8) -> Body {
    Body::PureData {
        zero: FLAG_ZERO as u16,
        one: FLAG_ONE as u16,
        used_bits: bits,
        pause: 0,
        data: vec![value],
    }
}
