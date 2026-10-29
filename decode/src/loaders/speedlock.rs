// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! SpeedLock's timings and the facts of its format.
//!
//! The clicking train (SpeedLock 1 to 3), the composite lead-in and its tones (4 to 7), the
//! marker, the mid-sync between sub-blocks, the data's two speeds, the keys and the sub-block
//! table.
//!
//! Every SpeedLock loop times a pair of edges with one counter across both edge calls, a read
//! every 54 T ([`READ`]), so every bound is a pair's sum and how a pair splits between its halves
//! moves none. Each loop's counters and compares are its loader's code; the T-states of the work
//! around its edge calls are read off one of its bounds, and the others follow from them
//! (`tests/common/speedlock.rs` runs each loop at every phase). The data loops' code is not
//! known here, so their threshold and run-out are stand-ins ([`SCHEMES`]).
//!
//! The reader (`part`) reads SpeedLock's parts: a clicking train (`lock`, SpeedLock 1 to 3) or a
//! composite lead-in and its tones (`leads`, 4 to 7), the marker behind it, the bytes at either
//! speed, and each sub-block chained behind a mid-sync, as one reading of a group of blocks in
//! the form Taper writes them, which the core's decrypt presets and group parity check read by
//! the group's name ([`group_name`]). Only the signal decides what reads a part; the version in
//! the name is output (`name_parts`). A composite part's sub-blocks are also walked as its
//! loader walks them, by the table Block 1 carries ([`Walk`]), with the key the bytes themselves
//! give; the keys go in the group's name ([`keyed_name`]).

use crate::entry::{ms, rom_reading, Finding, Reading};
use crate::fallback::{signal, PILOT_PACE, TONE_RUN, TONE_SPREAD};
use crate::framing::{next_block, read_bits, read_from, Scheme, Speed, ROM};
use crate::loaders::Loader;
use crate::proof::{self, Proof};
use crate::pulses::Pulse;
use std::ops::{Range, RangeInclusive};
use std::sync::atomic::{AtomicBool, Ordering};
use tapeti_core::bits::decrypt_bytes;
use tapeti_core::types::{Block, Body};

/// The T-states of one read of the EAR bit: the ROM's `LD-SAMPLE` without its BREAK test (`RET
/// NC`, 5 T), so each of the loops' bounds is a band 54 T wide.
pub const READ: f64 = 54.0;

/// A pair of edges timed by one counter: `B` from [`Count::from`], one read every [`READ`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Count {
    /// From the read that saw the edge in front to the first read for the pair's first edge.
    pub first: f64,
    /// From the read that saw the pair's first edge to the first read for its second.
    pub second: f64,
    /// `B` at the pair's start; the counter runs out past `FFh`.
    pub from: u8,
}

impl Count {
    /// The loop's other work for a pair: both delays, less a read each.
    pub const fn c(&self) -> f64 {
        self.first + self.second - 2.0 * READ
    }

    /// The longest pair whose count ends at `b` or lower at every phase; one a T-state longer
    /// ends above `b` at some phase.
    pub const fn to(&self, b: u8) -> f64 {
        self.c() + READ * (b - self.from) as f64
    }

    /// The longest pair read before the counter runs out.
    pub const fn most(&self) -> f64 {
        self.to(0xFF)
    }

    /// The shortest pair, split evenly, whose first edge every phase sees before its second
    /// passes: shorter, two edges fall between two reads and the loop sees neither.
    pub const fn least(&self) -> f64 {
        self.first + READ
    }
}

/// The burst's pilot half-wave, and the composite lead-in's: the ROM's.
pub const PILOT: f64 = 2168.0;

/// The halves a burst holds, as the loaders' train tables count them: each table byte `H` is a
/// burst of `256 - H` halves (`INC H; JR NZ`).
pub const BURST: RangeInclusive<usize> = 210..=232;

/// The pair behind a burst: `B` from `60h`, two edge calls behind `16h` delays.
///
/// The second call is the ROM's `LD-EDGE-2` falling into `LD-EDGE-1`, 468 T less the BREAK test's
/// 5; the first is read off the longest click, 4,952 T.
pub const CLICK: Count = Count { first: 547.0, second: 463.0, from: 0x60 };

/// `LD A,ABh; CP B`: where a click's sync ends and the train's end begins.
///
/// A pair whose count ends here or lower, to 4,952 T, is a click's sync, and the next burst
/// follows; a longer one, to where the counter runs out at 9,488 T, is the train's end, and the
/// marker follows. Past that the load fails.
pub const CLICK_CP: u8 = 0xAB;

/// A click's sync pair as it is written: two halves of 715 T.
pub const CLICK_HALF: f64 = 715.0;

/// The train's end pair as it is written: two halves of 3,153 T (555 Hz). No loader asks for
/// that tone; it reads any pair between the click's bound and the counter's.
pub const END_HALF: f64 = 3153.0;

/// A marker: shifted into `L` from a seed (`RL L` a bit) until the seed's bit carries out, then
/// compared with one value; any other resets the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marker {
    pub seed: u8,
    pub value: u8,
}

impl Marker {
    /// The bits it takes: one shift for each place between the seed's bit and the carry.
    pub const fn width(self) -> u32 {
        self.seed.leading_zeros() + 1
    }
}

/// The markers the loaders compare: `1Dh` at 5 bits (seed `08h`), `3Ah` at 6 (`04h`), `74h` and
/// `7Ch` at 7 (`02h`). A marker is read whole at its width: `11111` is no marker, though it
/// opens `7Ch`'s seven bits.
pub const MARKERS: [Marker; 4] = [
    Marker { seed: 0x08, value: 0x1D },
    Marker { seed: 0x04, value: 0x3A },
    Marker { seed: 0x02, value: 0x74 },
    Marker { seed: 0x02, value: 0x7C },
];

/// The mid-sync's pair, in front of each chained sub-block: `B` from `B3h`, two edge calls behind
/// `0Ch` and `0Eh` delays.
///
/// Their sum is read off the longest 0 (2,763 T), the first off the shortest 0 read at every
/// phase (410 T).
pub const MID_SYNC: Count = Count { first: 356.0, second: 355.0, from: 0xB3 };

/// A mid-sync pair whose count ends above this is a 1.
///
/// A 0 is a pair to 2,763 T, a 1 one from there to where the counter runs out at 4,707 T. A
/// SpeedLock 1 to 5 data 1, a 2,258 T pair, reads as a 0 here up to 22% slow.
pub const MID_SYNC_CP: u8 = 0xDB;

/// The mid-sync's bits: `07 FF` and the top five of `00` ([`MID_SYNC_LEN`]).
pub const MID_SYNC_BYTES: [u8; 3] = [0x07, 0xFF, 0x00];

/// The mid-sync's length in bits.
pub const MID_SYNC_LEN: usize = 21;

/// The mid-sync's halves as they are written: 875 T a 0, 1,750 T a 1.
pub const MID_SYNC_HALVES: (f64, f64) = (875.0, 1750.0);

/// One of the composite train's tones: `LD B,(HL)`, the edge pair, `LD A,(HL); CP B`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub count: Count,
    /// A pair whose count ends here or lower is too short, and the loader goes back to the
    /// lead-in, as it does where the counter runs out.
    pub cp: u8,
    /// Each half as it is written.
    pub half: f64,
}

impl Tone {
    /// The shortest pair taken at every phase: both its edges seen, and its count past the
    /// compare. A compare one read above the start asks nothing, since a pair takes two reads.
    pub const fn least(&self) -> f64 {
        let seen = self.count.least();
        if self.cp - self.count.from < 2 {
            return seen;
        }
        let past = self.count.to(self.cp) + READ;
        if past > seen {
            past
        } else {
            seen
        }
    }
}

/// The tones' edge pair: the second call the clicking train's, the first read off the shortest
/// last tone (606 T).
const TONE: Count = Count { first: 552.0, second: 463.0, from: 0 };

/// The first tone's, behind the lead-in's one edge more: read off its shortest pair (583 T).
const TONE_FIRST: Count = Count { first: 529.0, ..TONE };

const fn tone(count: Count, from: u8, cp: u8, half: f64) -> Tone {
    Tone { count: Count { from, ..count }, cp, half }
}

/// The SpeedLock 4 to 7 loaders' tones (`LD E,07h`): 2,450 Hz, 1,225 Hz, three of 815 Hz,
/// 1,225 Hz and 2,450 Hz, the pairs 583 to 2,072, 1,825 to 3,337, 3,229 to 4,849 T, and 606 to
/// 1,933 T for the last.
pub const TONES: [Tone; 7] = [
    tone(TONE_FIRST, 0xE9, 0xEA, 714.0),
    tone(TONE, 0xD2, 0xE2, 1429.0),
    tone(TONE, 0xB6, 0xE0, 2147.0),
    tone(TONE, 0xB6, 0xE0, 2147.0),
    tone(TONE, 0xB6, 0xE0, 2147.0),
    tone(TONE, 0xD2, 0xE2, 1429.0),
    tone(TONE, 0xEC, 0xED, 714.0),
];

/// The early SpeedLock 4 loader's five (`LD E,05h`): the same entries without two of the 815 Hz
/// tones. Its fifth tone's pairs lie apart from the long train's fifth, so no train is both.
pub const SHORT_TONES: [Tone; 5] = [TONES[0], TONES[1], TONES[2], TONES[5], TONES[6]];

/// The composite lead-in's pair: `LD B,9Ch`, the tones' edge pair. No bound gives the work around
/// its first call, which is taken as the tones'.
pub const LEADER: Count = Count { from: 0x9C, ..TONE };

/// `CP C2h`: a lead-in pair whose count ends here or lower starts the count again, so a glitch
/// in the lead-in passes and the halves behind it are counted afresh.
pub const LEADER_CP: u8 = 0xC2;

/// `LD E,20h`: the pairs the lead-in counts, then one edge more, 65 halves behind the edge in
/// front of the count.
pub const LEADER_PAIRS: usize = 32;

/// The bytes' two speeds' schemes: 3,100 and 1,550 Hz (564.5 and 1,129 T, SpeedLock 1 to 5) and
/// 2,450 and 1,225 Hz (714.3 and 1,428.6 T, SpeedLock 6 and 7).
///
/// The data loops' code is not known here, so both bounds of a bit are stand-ins: a pair is a 1
/// above the midpoint of the saver's 0 and 1 pairs, and the loop runs out as far above the 1
/// pair as that midpoint lies below it, said in reads with no other work. The lock's fields are
/// the ROM's and read nothing: a part's lock is the train's or the lead-in's. Neither carries the
/// ROM's checksum, whole bytes only or ROM headers: a clicking block's bytes XOR to 0, but a
/// composite block's parity is one byte over all its sub-blocks.
pub const SCHEMES: [Scheme; 2] = [data(564.5, 1129.0), data(714.3, 1428.6)];

const fn data(zero: f64, one: f64) -> Scheme {
    Scheme {
        pilot: PILOT,
        zero,
        one,
        read: READ,
        one_above: zero + one,
        bit_most: (3.0 * one - zero) / READ,
        bit_c: 0.0,
        bit_c_byte: 0.0,
        bit_c_first_byte: 0.0,
        bit_c_flag: 0.0,
        pairs_per_byte: 8,
        second_half_most: 1.35 * one,
        headers: false,
        checksum: false,
        whole_bytes: false,
        ..ROM
    }
}

/// A key the loaders store a byte by, `LD A,key; XOR L; ADD A,add`: a byte in memory is
/// `(byte XOR xor) + add`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub xor: u8,
    pub add: u8,
}

/// The keys the loaders store bytes by: `98h`, `0Bh` (SpeedLock 2 and 3), `C1h`, `11h` (4 to 7),
/// `EEh`, `11h` (5 and 6) and `43h`, `77h` (5).
///
/// A 2-byte sub-block that decrypts to `LD A,kk` and loads over the store's `LD A,key` makes `kk`
/// the key for every sub-block behind it.
pub const KEYS: [Key; 4] = [
    Key { xor: 0x98, add: 0x0B },
    Key { xor: 0xC1, add: 0x11 },
    Key { xor: 0xEE, add: 0x11 },
    Key { xor: 0x43, add: 0x77 },
];

/// The bytes of Block 1 that hold the first call: `DD 21 nn nn` (`LD IX`, where it loads) and
/// `11 nn nn` (`LD DE`, its length).
pub const OPENING: usize = 0x11;

/// The sub-block table's first entry where it is the usual one: 768 bytes to `8000h`, page `10h`.
pub const TABLE_FIRST: [u8; 5] = [0x00, 0x80, 0xFF, 0x02, 0x10];

/// Where the table lies in Block 1 otherwise: at `23h` (the 171- and 196-byte loaders) or `61h`
/// (the longer ones), told by a page byte there.
pub const TABLE_AT: [usize; 2] = [0x23, 0x61];

/// The page bytes a table entry carries.
pub const TABLE_PAGES: RangeInclusive<u8> = 0x10..=0x17;

/// A table entry: where the sub-block loads (2 bytes), its length less one (2 bytes) and its page;
/// a length of 0 ends the table.
pub const TABLE_ENTRY: usize = 5;

/// The last load, `LD DE,000Eh`: 15 bytes, and 4 on the releases that re-key.
pub const EPILOGUE: [usize; 2] = [15, 4];

/// Where Block 1 loads for SpeedLock 5 and 6: `BEC5h`, or `FEC5h` where the first call's load
/// position lies above `C000h`.
pub const BLOCK_1_AT: [u16; 2] = [0xBEC5, 0xFEC5];

/// Where SpeedLock 7's BASIC loader puts Block 1, summed from its code.
///
/// Behind each `ADD HL,DE` (`19h`) an `LD BC,nn` (`01h`) or `LD DE,nn` (`11h`) adds its operand,
/// and an `ADD HL,DE` with `PUSH DE` (`D5h`) behind it ends the sum; `None` where `code` holds no
/// such ending.
pub fn load_address(code: &[u8]) -> Option<u16> {
    let mut sum: u16 = 0;
    let mut i = 0;
    loop {
        i += code[i..].iter().position(|&b| b == 0x19)? + 1;
        match code.get(i)? {
            0x01 | 0x11 => {
                sum = sum.wrapping_add(u16::from_le_bytes([*code.get(i + 1)?, *code.get(i + 2)?]));
                i += 3;
            }
            0xD5 => return Some(sum),
            _ => i += 1,
        }
    }
}

/// Where Block 1 loads, as far as the tape says: the memory a sub-block writes runs from there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loads {
    /// Not known: no sub-block lands on the table.
    Unknown,
    /// At one of [`BLOCK_1_AT`], by the first call's side of `C000h`: SpeedLock 5 and 6.
    Fixed,
    /// Where the BASIC loader's code puts it ([`load_address`]): SpeedLock 7.
    At(u16),
}

/// The sub-blocks Block 2 holds as Block 1 says: the walk its loader makes through its table.
///
/// Block 1 is decrypted into an image, the loader's memory from where Block 1 loads up, under a
/// key from [`KEYS`]. The reader decrypts only to walk: the bytes are written as they play, and the
/// keys go in the group's name ([`keyed_name`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Walk {
    image: Vec<u8>,
    base: Option<u16>,
    /// Where the table lies in the image, and the next entry to read while the table has not
    /// ended.
    table: usize,
    entry: Option<usize>,
    /// The sub-block the loader calls for next: where it loads and its length. The first call is the
    /// first sub-block; `None` where it is read to where its bits stop, as is a first sub-block of
    /// no known call.
    call: Option<(u16, usize)>,
    /// How many sub-blocks have loaded.
    loaded: usize,
    /// Each key with the ordinal, from 1, of the first sub-block stored by it.
    keys: Vec<(usize, Key)>,
}

impl Walk {
    /// The walk Block 1's bytes `block` give, loading at `loads`; `None` where no key makes its
    /// opening or its table appear.
    pub fn of(block: &[u8], loads: Loads) -> Option<Walk> {
        KEYS.iter().find_map(|&key| {
            let image = decrypt_bytes(block, key.xor, key.add);
            let call = Self::opening(&image);
            let signed = image.windows(TABLE_FIRST.len()).position(|w| w == TABLE_FIRST);
            // The key is the one that makes the image's opening hold the first call (`LD IX,position`
            // and `LD DE,length - 1` within its first [`OPENING`] bytes) or the table's usual first
            // entry appear ([`TABLE_FIRST`]).
            if call.is_none() && signed.is_none() {
                return None;
            }
            // The table is [`TABLE_FIRST`], else [`TABLE_AT`] by a page byte.
            let table = signed.or_else(|| {
                TABLE_AT.into_iter().find(|&at| image.get(at + 4).is_some_and(|p| TABLE_PAGES.contains(p)))
            });
            let base = match loads {
                Loads::Unknown => None,
                Loads::Fixed => call.map(|(pos, _)| BLOCK_1_AT[usize::from(pos > 0xC000)]),
                Loads::At(at) => Some(at),
            };
            Some(Walk {
                image,
                base,
                table: table.unwrap_or(0),
                entry: table.map(|_| 0),
                call,
                loaded: 0,
                keys: vec![(1, key)],
            })
        })
    }

    /// The first call in `image`'s first [`OPENING`] bytes: `LD IX,nn` (`DD 21`) where the
    /// sub-block loads and `LD DE,nn` (`11`) its length less one, in either order.
    fn opening(image: &[u8]) -> Option<(u16, usize)> {
        let head = &image[..image.len().min(OPENING)];
        let ix = head.windows(2).position(|w| w == [0xDD, 0x21])?;
        let pos = u16::from_le_bytes([*image.get(ix + 2)?, *image.get(ix + 3)?]);
        let de = (0..head.len()).filter(|&i| !(ix..ix + 4).contains(&i)).find(|&i| head[i] == 0x11)?;
        let len = u16::from_le_bytes([*image.get(de + 1)?, *image.get(de + 2)?]);
        Some((pos, usize::from(len) + 1))
    }

    /// The length of the sub-block the loader calls for next, where the walk knows it.
    pub fn expect(&self) -> Option<usize> {
        self.call.map(|(_, n)| n)
    }

    /// The key the next sub-block is stored by.
    pub fn key(&self) -> Key {
        self.keys.last().expect("the first key").1
    }

    /// Each key with the ordinal of the first sub-block stored by it.
    pub fn keys(&self) -> &[(usize, Key)] {
        &self.keys
    }

    /// Where Block 1 loads, where known.
    pub fn base(&self) -> Option<u16> {
        self.base
    }

    /// Walks on behind the sub-block whose whole bytes, as they play, are `bytes`: stores them
    /// into the image where the call it answered lands and it is as long as the call said, takes
    /// a re-key, and reads the next entry.
    pub fn loaded(&mut self, bytes: &[u8]) {
        let key = self.key();
        let plain = decrypt_bytes(bytes, key.xor, key.add);
        // A sub-block whose bytes land on the image is stored into it at any length, so a table it
        // extends is walked on.
        if let (Some((pos, len)), Some(base)) = (self.call, self.base) {
            if plain.len() == len {
                for (k, &b) in plain.iter().enumerate() {
                    let at = (usize::from(pos) + k).checked_sub(usize::from(base));
                    if let Some(slot) = at.and_then(|i| self.image.get_mut(i)) {
                        *slot = b;
                    }
                }
            }
        }
        self.loaded += 1;
        // A two-byte sub-block that decrypts to `LD A,kk` loads over the store's `LD A,key`, below
        // Block 1, and `kk` is the key from the next sub-block on.
        if let [0x3E, kk] = plain[..] {
            self.keys.push((self.loaded + 1, Key { xor: kk, ..key }));
        }
        // The table gives each sub-block behind the first call, five bytes an entry
        // ([`TABLE_ENTRY`]), until a length of 0; the sub-block behind that is the epilogue
        // ([`EPILOGUE`] bytes), read to where its bits stop.
        self.call = self.entry.and_then(|e| {
            let at = self.table + TABLE_ENTRY * e;
            let entry = self.image.get(at..at + TABLE_ENTRY)?;
            let len = u16::from_le_bytes([entry[2], entry[3]]);
            (len != 0).then(|| (u16::from_le_bytes([entry[0], entry[1]]), usize::from(len) + 1))
        });
        self.entry = self.call.and(self.entry.map(|e| e + 1));
    }
}

/// The walk the parts read so far, `blocks`, give the next composite part: that of the last
/// SpeedLock group where it holds one block of data, Block 1 of a part to come; `None` where it
/// holds a chain, which spent the walk, or no key fits.
///
/// Block 1 loads at a fixed address for SpeedLock 5 and 6 ([`Loads::Fixed`]) and where the
/// BASIC loader's code says for 7 ([`load_address`] over the last standard block of data in
/// front of the part); the version is the part's own as it read ([`read_composite`]).
pub(crate) fn walk_from(blocks: &[Block]) -> Option<Walk> {
    let name = |b: &Block| match &b.body {
        Body::GroupStart { name } => parse_group_name(name).map(|(v, _)| v),
        _ => None,
    };
    let start = blocks.iter().rposition(|b| name(b).is_some())?;
    let version = name(&blocks[start])?;
    let data: Vec<&[u8]> = blocks[start + 1..]
        .iter()
        .take_while(|b| !matches!(b.body, Body::GroupEnd))
        .filter_map(|b| match &b.body {
            Body::PureData { data, used_bits, .. } => Some(&data[..data.len() - usize::from(*used_bits < 8)]),
            _ => None,
        })
        .collect();
    let [block] = data[..] else { return None };
    let loads = match version {
        5 | 6 => Loads::Fixed,
        7 => blocks[..start]
            .iter()
            .rev()
            .find_map(|b| match &b.body {
                Body::Standard { data, .. } if data.len() > 2 && data[0] == 0xFF => {
                    Some(&data[1..data.len() - 1])
                }
                _ => None,
            })
            .and_then(load_address)
            .map_or(Loads::Unknown, Loads::At),
        _ => Loads::Unknown,
    };
    Walk::of(block, loads)
}

/// The pair Taper writes between the composite lead-in and its tones: the ROM's sync halves.
///
/// What the loaders make of it is not known. By the lead-in's loop as its code is known here
/// ([`LEADER`], [`LEADER_CP`], [`LEADER_PAIRS`] and one edge more), neither a lead-in pair nor
/// the first tone takes it with the tones behind it in step. So the reader takes the tones where
/// they lie inside their bounds, with or without a pair in front of them, and writes the pair
/// where one was there (`leads`).
pub const SYNC_HALVES: [f64; 2] = [667.0, 735.0];

/// The fewest half-waves of pilot a composite lead-in holds: the pairs its loop counts.
///
/// The one edge more behind them ([`LEADER_PAIRS`]) is not counted, since what it waits for
/// where a pair lies in front of the tones is not known ([`SYNC_HALVES`]). Behind a pause the
/// pilot's first half has no edge of its own, so a lead-in of 65 halves as written is the least.
pub const LEAD_LEAST: usize = 2 * LEADER_PAIRS;

/// The most pulses a glitch in a composite lead-in holds, between two runs of its pilot.
///
/// The loaders count the lead-in again behind a bad pair, so they take a glitch anywhere with
/// enough of the lead-in behind it, and the reader joins the runs either side of one so that the
/// lead-in is written whole. The only bound is from above: a glitch holds fewer pulses than any
/// block puts between its pilot's end and the next run of pilot, so that no block is taken for
/// one. The fewest is a ROM block of no data: its sync pair, its flag and checksum (34 halves)
/// and its pause.
pub const GLITCH_MOST: usize = 34;

/// The marker behind the composite tones: `3Ah` at 6 bits, which Taper reads as SpeedLock 4 to
/// 7's fixed marker and every release's loader compares.
pub const COMPOSITE_MARKER: Marker = MARKERS[1];

/// The most pulses a pause between two blocks holds as a player leaves it: none, one level, or
/// the 1 ms opening and the rest.
const PAUSE_PULSES: usize = 2;

/// The fewest half-waves a run of pilot is a burst at.
///
/// The loaders' tables count 210 or more, but a dropout can break a burst the tape held whole
/// and what is left must still be a tone, so the count is the shortest tone the crate takes
/// anywhere ([`TONE_RUN`]). A train is a train only with a click pair behind every burst but the
/// last, an end pair inside its loop's bounds behind that, and a whole marker behind the end
/// pair; a lone burst is a ROM block's pilot.
pub const BURST_LEAST: usize = TONE_RUN;

/// A clicking train as read from the signal.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Train {
    /// Each burst's half-waves, a click pair between every two.
    pub bursts: Vec<Range<usize>>,
    /// The end pair's two pulses.
    pub end: Range<usize>,
    /// Half a pilot pair: the mean over the first burst's halves.
    pub pilot_half: f64,
}

impl Train {
    /// The first pulse of its first burst.
    fn lock(&self) -> usize {
        self.bursts[0].start
    }
}

/// The burst of pilot from pulse `i`: half-waves within [`PILOT_PACE`] of `pace`, or, with no
/// pace yet, of the first pair's, where the ROM's leader loop takes that pair as pilot;
/// [`BURST_LEAST`] of them or more. A quiet pulse ends it.
fn burst_at(pulses: &[Pulse], i: usize, pace: Option<f64>) -> Option<Range<usize>> {
    let half = |k: usize| pulses.get(k).filter(|p| signal(p)).map(|p| p.tstates);
    let pace = match pace {
        Some(p) => p,
        None => {
            let pair = half(i)? + half(i + 1)?;
            if !ROM.leader_pair(pair, false) {
                return None;
            }
            pair / 2.0
        }
    };
    let mut k = i;
    while half(k).is_some_and(|t| (t - pace).abs() <= PILOT_PACE * pace) {
        k += 1;
    }
    (k - i >= BURST_LEAST).then_some(i..k)
}

/// The mean half-wave of the pulses `r`.
fn mean(pulses: &[Pulse], r: &Range<usize>) -> f64 {
    pulses[r.clone()].iter().map(|p| p.tstates).sum::<f64>() / r.len() as f64
}

/// The next clicking train from pulse `from` on whose first burst starts before `until`: its
/// framings, the likeliest first, or none before `until` or `cancel`.
///
/// A burst is a run of pilot at the train's pace, the first burst's mean; the pair behind it is
/// a click's sync or the train's end by its loop's bounds ([`CLICK`], [`CLICK_CP`]) at the
/// train's speed, and a click's sync has the next burst behind it. The run ends at the first
/// half past the pace's window, which an edge the recording moved into the end pair's first half
/// can put one half early or late, so the end pair is also framed one half either side of the run's
/// end where that pair lies inside the end's bounds; the marker behind it says which framing is
/// the tape's ([`part`]). Behind two bursts or more, a click-length pair with no burst behind it is
/// the end as well: a closing pair the recording shortened, which a loader fed it would wait on for
/// a burst, but which the saver wrote as the end. A lone burst stays no train: that is a ROM
/// block's pilot and sync.
pub(crate) fn lock(pulses: &[Pulse], from: usize, until: usize, cancel: &AtomicBool) -> Option<Vec<Train>> {
    let until = until.min(pulses.len());
    let mut i = from;
    while i < until {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Some(first) = burst_at(pulses, i, None) else {
            i += 1;
            continue;
        };
        let pilot_half = mean(pulses, &first);
        let mut bursts = vec![first];
        let framings = loop {
            let k = bursts.last().expect("a burst").end;
            let Some(s) = pair(pulses, k) else { break Vec::new() };
            let speed = Speed(pilot_half / PILOT);
            if is_end(s, speed) {
                break framed(pulses, &bursts, pilot_half, false);
            }
            if !is_click(s, speed) {
                break Vec::new();
            }
            match burst_at(pulses, k + 2, Some(pilot_half)) {
                Some(b) => bursts.push(b),
                None => break framed(pulses, &bursts, pilot_half, true),
            }
        };
        if !framings.is_empty() {
            return Some(framings);
        }
        i = bursts.last().expect("a burst").end.max(i + 1);
    }
    None
}

/// The pair of pulses at `k` and `k + 1`, where both are signal.
fn pair(pulses: &[Pulse], k: usize) -> Option<f64> {
    match (pulses.get(k), pulses.get(k + 1)) {
        (Some(a), Some(b)) if signal(a) && signal(b) => Some(a.tstates + b.tstates),
        _ => None,
    }
}

/// Whether a pair of `t` T-states behind a burst is a click's sync at `speed`: its count ends at
/// [`CLICK_CP`] or lower, both its edges seen.
fn is_click(t: f64, speed: Speed) -> bool {
    t >= speed.of(CLICK.least()) && t <= speed.of(CLICK.to(CLICK_CP))
}

/// Whether a pair of `t` T-states behind a burst is the train's end at `speed`: its count ends
/// above [`CLICK_CP`] before the counter runs out.
fn is_end(t: f64, speed: Speed) -> bool {
    t > speed.of(CLICK.to(CLICK_CP)) && t <= speed.of(CLICK.most())
}

/// The framings of a train of `bursts` whose last run ends at a pair that is the end
/// ([`lock`]): the end pair at the run's end, then one half late and one half early where the
/// pair there lies inside the end's bounds; with `clicked`, the pair at the run's end measures
/// as a click with no burst behind it, the end behind two bursts or more.
fn framed(pulses: &[Pulse], bursts: &[Range<usize>], pilot_half: f64, clicked: bool) -> Vec<Train> {
    let speed = Speed(pilot_half / PILOT);
    let k = bursts.last().expect("a burst").end;
    let last = bursts.len() - 1;
    let at = |j: usize| {
        let mut bursts = bursts.to_vec();
        bursts[last].end = j;
        if j < bursts[last].start + BURST_LEAST {
            return None;
        }
        Some(Train { bursts, end: j..j + 2, pilot_half })
    };
    let end_at = |j: usize| pair(pulses, j).is_some_and(|s| is_end(s, speed)).then(|| at(j)).flatten();
    // Behind two bursts or more, a click-length pair with no burst behind it is the end as well: a
    // closing pair the recording shortened, which a loader fed it would wait on for a burst, but
    // which the saver wrote as the end. A lone burst stays no train: that is a ROM block's pilot and sync.
    if clicked {
        return (bursts.len() >= 2).then(|| at(k)).flatten().into_iter().collect();
    }
    // An edge the recording moved into the end pair's first half can put the run's end one half early
    // or late, so the end pair is also framed one half either side of it where that pair lies inside
    // the end's bounds; the marker behind it says which framing is the tape's ([`part`]).
    [Some(k), Some(k + 1), k.checked_sub(1)].into_iter().flatten().filter_map(end_at).collect()
}

/// A composite lead-in and its tones as read from the signal.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Lead {
    /// The lead-in's runs of pilot, a glitch between every two ([`GLITCH_MOST`]).
    pub runs: Vec<Range<usize>>,
    /// The pulses between the lead-in's last run and the tones: where they are odd in number, the
    /// first is a pilot half the run let go of; two behind that are the pair in front of the tones.
    pub between: Range<usize>,
    /// The tones' pulses.
    pub tones: Range<usize>,
    /// Whether the tones are the seven ([`TONES`]) or the five ([`SHORT_TONES`]).
    pub long: bool,
    /// Half a pilot pair: the mean over the first run's halves.
    pub pilot_half: f64,
}

impl Lead {
    /// The first pulse of its first run.
    fn lock(&self) -> usize {
        self.runs[0].start
    }

    /// Its tones' table.
    fn table(&self) -> &'static [Tone] {
        if self.long {
            &TONES
        } else {
            &SHORT_TONES
        }
    }
}

/// The order the pulses between a lead-in and its tones are tried in ([`Lead::between`]): the
/// pair Taper writes, none, and either behind a half the run let go of, as an edge the recording
/// moved into the last pilot half puts it outside the run's pace.
const BETWEEN: [usize; 4] = [2, 0, 3, 1];

/// The runs of a composite lead-in from pulse `i`, a glitch of [`GLITCH_MOST`] pulses or fewer
/// between every two, all signal, each run a burst ([`burst_at`]) at the first run's pace; and
/// that pace. Its halves may be fewer than a lead-in's ([`LEAD_LEAST`]).
fn lead_in_at(pulses: &[Pulse], i: usize) -> Option<(Vec<Range<usize>>, f64)> {
    let first = burst_at(pulses, i, None)?;
    let pilot_half = mean(pulses, &first);
    let mut runs = vec![first];
    loop {
        let k = runs.last().expect("a run").end;
        let next = (k + 1..=k + GLITCH_MOST)
            .take_while(|&j| pulses.get(j - 1).is_some_and(signal))
            .find_map(|j| burst_at(pulses, j, Some(pilot_half)));
        match next {
            Some(run) => runs.push(run),
            None => return Some((runs, pilot_half)),
        }
    }
}

/// Whether the tones from pulse `p` are the seven ([`TONES`]) or the five ([`SHORT_TONES`]) at
/// `speed`, each pair inside its loop's bounds; `None` where neither. No pulses read as both,
/// since the two fifth tones' pairs lie apart.
fn tones_at(pulses: &[Pulse], p: usize, speed: Speed) -> Option<bool> {
    let fits = |table: &[Tone]| {
        table.iter().enumerate().all(|(t, tone)| {
            pair(pulses, p + 2 * t)
                .is_some_and(|s| s >= speed.of(tone.least()) && s <= speed.of(tone.count.most()))
        })
    };
    [(true, &TONES[..]), (false, &SHORT_TONES[..])].into_iter().find(|(_, t)| fits(t)).map(|(long, _)| long)
}

/// The next composite lead-in from pulse `from` on whose first run starts before `until`, with
/// its tones: its framings in the order [`BETWEEN`] tries them, or none before `until` or
/// `cancel`.
///
/// A lead-in is runs of pilot, [`LEAD_LEAST`] halves or more between them, glitches aside; the
/// tones are read at the lead-in's speed by their loops' bounds ([`TONES`]). A ROM block's pilot
/// is such a run: its flag's bits behind its sync are no train of tones, and the marker behind
/// the tones must read whole as well ([`part`]).
pub(crate) fn leads(pulses: &[Pulse], from: usize, until: usize, cancel: &AtomicBool) -> Option<Vec<Lead>> {
    let until = until.min(pulses.len());
    let mut i = from;
    while i < until {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Some((runs, pilot_half)) = lead_in_at(pulses, i) else {
            i += 1;
            continue;
        };
        let k = runs.last().expect("a run").end;
        if runs.iter().map(ExactSizeIterator::len).sum::<usize>() >= LEAD_LEAST {
            let speed = Speed(pilot_half / PILOT);
            let framings: Vec<Lead> = BETWEEN
                .iter()
                .filter(|&&n| pulses.get(k..k + n).is_some_and(|b| b.iter().all(signal)))
                .filter_map(|&n| {
                    let long = tones_at(pulses, k + n, speed)?;
                    let len = 2 * if long { TONES.len() } else { SHORT_TONES.len() };
                    let tones = k + n..k + n + len;
                    Some(Lead { runs: runs.clone(), between: k..k + n, tones, long, pilot_half })
                })
                .collect();
            if !framings.is_empty() {
                return Some(framings);
            }
        }
        i = k.max(i + 1);
    }
    None
}

/// The order the marker is read in where more than one width reads whole: the usual width, 6
/// bits (most releases compare `3Ah`), then the two of 7, then 5. The constants nest (`11101`
/// opens `111010`, which opens `1110100`), so a 6-bit marker reads whole at 5 bits too and at 7
/// where the first data bit is 0, each framing the bytes a bit off; the block's check decides
/// between them ([`part`]).
const MARKER_ORDER: [Marker; 4] = [MARKERS[1], MARKERS[2], MARKERS[3], MARKERS[0]];

/// The markers of `markers` that read whole from pulse `at` on by `scheme`'s data loop at
/// `pilot_half`'s speed, in their order, each with the pulse its bits end at.
fn markers_at(
    pulses: &[Pulse],
    at: usize,
    pilot_half: f64,
    scheme: &Scheme,
    markers: &[Marker],
) -> Vec<(Marker, usize)> {
    markers
        .iter()
        .filter_map(|m| {
            let (bits, after) = read_bits(pulses, at, m.width() as usize, pilot_half, scheme)?;
            let value = bits.iter().fold(0u8, |v, &b| v << 1 | u8::from(b));
            (value == m.value).then_some((*m, after))
        })
        .collect()
}

/// The mid-sync's bits, first first ([`MID_SYNC_BYTES`]).
fn mid_sync_bits() -> impl Iterator<Item = bool> {
    MID_SYNC_BYTES.iter().flat_map(|&b| (0..8).map(move |k| b >> (7 - k) & 1 == 1)).take(MID_SYNC_LEN)
}

/// Where the mid-sync's 21 bits end if they begin at pulse `p`, read by its loop's bounds at
/// `speed` ([`MID_SYNC`], [`MID_SYNC_CP`]); `None` where a pair lies outside them or reads
/// the wrong bit ([`MID_SYNC_BYTES`]).
pub(crate) fn mid_sync_at(pulses: &[Pulse], p: usize, speed: Speed) -> Option<usize> {
    mid_sync_from(pulses, p, speed, None)
}

/// [`mid_sync_at`], the first half `first` T-states long where it is not a pulse of its own: one
/// that rose out of a pause with no edge of its own, `p` then the first pair's second half.
fn mid_sync_from(pulses: &[Pulse], p: usize, speed: Speed, first: Option<f64>) -> Option<usize> {
    let (least, zero_to, most) =
        (speed.of(MID_SYNC.least()), speed.of(MID_SYNC.to(MID_SYNC_CP)), speed.of(MID_SYNC.most()));
    let p = p.checked_sub(usize::from(first.is_some()))?;
    for (i, one) in mid_sync_bits().enumerate() {
        let s = match (i, first) {
            (0, Some(h)) => h + pulses.get(p + 1).filter(|q| signal(q))?.tstates,
            _ => pair(pulses, p + 2 * i)?,
        };
        if s < least || s > most || (s > zero_to) != one {
            return None;
        }
    }
    Some(p + 2 * MID_SYNC_LEN)
}

/// Whether the 21 pairs from `p` to `after`, which read as a mid-sync, lie nearer the mid-sync's
/// written length ([`MID_SYNC_HALVES`]) than the length `scheme`'s saver writes the same bits at,
/// at `speed`.
///
/// At SpeedLock 6 and 7's speed a data 0 pair lies inside the mid-sync loop's 0 and a data 1
/// inside its 1, so the bits alone cannot tell a mid-sync from data that holds its bits at a
/// byte's start; their lengths, 875 and 1,750 T a half against 714 and 1,429, can.
fn nearer_mid_sync(pulses: &[Pulse], p: usize, after: usize, speed: Speed, scheme: &Scheme) -> bool {
    let measured: f64 = pulses[p..after].iter().map(|q| q.tstates).sum();
    let (zero, one) = MID_SYNC_HALVES;
    let written =
        |z: f64, o: f64| speed.of(mid_sync_bits().map(|b| 2.0 * if b { o } else { z }).sum::<f64>());
    let off = |t: f64| (measured / t).ln().abs();
    off(written(zero, one)) < off(written(scheme.zero, scheme.one))
}

/// The bytes of a block or sub-block as read.
#[derive(Clone, Debug, PartialEq)]
struct Chunk {
    /// Its bytes, the last holding `used_bits` bits read from the tape.
    data: Vec<u8>,
    used_bits: u8,
    /// The pulse after its bits.
    end: usize,
    /// The mid-sync's pulses behind it, where one chains the next sub-block.
    mid_sync: Option<Range<usize>>,
    /// How many of its bits were read through asymmetric halves ([`Finding::Asymmetric`]).
    asymmetric: usize,
    /// Whether it was read at the speed of its own bits ([`Finding::Drag`]).
    drag: bool,
}

impl Chunk {
    /// Its whole bytes, which its loader's check is over.
    fn whole(&self) -> &[u8] {
        &self.data[..self.data.len() - usize::from(self.used_bits < 8)]
    }

    /// Whether the loader's check holds: the whole bytes XOR to 0. Bits behind them are never
    /// cut and never fail it: releases carry a few behind the bytes their loader checks.
    fn checked(&self) -> bool {
        !self.whole().is_empty() && proof::xor_ok(self.whole())
    }

    /// Its bits as `scheme`'s saver writes them at `speed`, against how long they measure from
    /// pulse `at`: how far apart, as the log of the ratio.
    fn off(&self, pulses: &[Pulse], at: usize, scheme: &Scheme, speed: Speed) -> f64 {
        let measured: f64 = pulses[at..self.end].iter().map(|p| p.tstates).sum();
        let last = self.data.len() - 1;
        let saved: f64 = self
            .data
            .iter()
            .enumerate()
            .flat_map(|(i, &b)| {
                (0..if i == last { self.used_bits } else { 8 }).map(move |k| b >> (7 - k) & 1)
            })
            .map(|bit| 2.0 * if bit == 1 { scheme.one } else { scheme.zero })
            .sum();
        (measured / speed.of(saved)).ln().abs()
    }
}

/// The bytes from pulse `at` on by `scheme`'s data loop at `pilot_half`'s speed, to where its
/// bits stop or a mid-sync begins; `None` where no bit reads.
///
/// Where the loader's table says the sub-block is `expect` bytes, the mid-sync is looked for
/// where those bytes end, and a pair at a time up to a byte on from there, as a glitch the
/// recording added inside the bytes moves it; found there, it ends the sub-block, the pairs the
/// table did not count as a remainder. Otherwise, or where the table is not borne out, the
/// signal alone says: at SpeedLock 1 to 5's speed a mid-sync's first five bits are 0 pairs the
/// data loop reads as bits, and its first 1 pair runs that loop out; so where the bits stop, the
/// mid-sync is looked for ten pulses back, then a pair further either way, as a glitch the loop
/// folded into a half moves it. Whole pairs only: at a coarse sample rate the mid-sync's bits also
/// read whole from a half-wave into it, since its loop's bounds are wide, and that framing puts
/// the next sub-block's bits a half out. At 6 and 7's the data loop reads the mid-sync's bits as
/// bits and goes on, so where none is found there, it is looked for where each whole byte read
/// ends, and taken where its length is the mid-sync's rather than the data's
/// ([`nearer_mid_sync`]).
fn chunk_at(
    pulses: &[Pulse],
    at: usize,
    pilot_half: f64,
    scheme: &Scheme,
    expect: Option<usize>,
) -> Option<Chunk> {
    let speed = Speed(pilot_half / PILOT);
    let sync_at = |p: usize| {
        mid_sync_at(pulses, p, speed)
            .filter(|&after| nearer_mid_sync(pulses, p, after, speed, scheme))
            .map(|after| p..after)
    };
    // Where the loader's table says the sub-block is `expect` bytes, the mid-sync is looked for where
    // those bytes end and a pair at a time up to a byte on, as a glitch the recording added inside the
    // bytes moves it; found there, it ends the sub-block, the pairs the table did not count a remainder.
    let told = expect.and_then(|n| (0..8).map(|k| at + 16 * n + 2 * k).find_map(sync_at));
    let mut read = read_from(pulses, at, told.as_ref().map(|s| s.start), pilot_half, scheme);
    let stop = read.remainder.map_or(read.end, |(_, _, after)| after);
    let by_table = told.is_some();
    // Otherwise, or where the table is not borne out, the signal says. By the composite parts'
    // stand-in at SpeedLock 4 and 5's speed ([`SCHEMES`]) a mid-sync's first five bits are 0 pairs the
    // data loop reads as bits and its first 1 pair runs that loop out.
    let mid_sync = told.or_else(|| {
        // So the mid-sync is looked for ten pulses back from where the bits stop, then a pair further
        // either way, as a glitch the loop folded into a half moves it.
        [10, 12, 8, 14]
            .into_iter()
            .filter_map(|back| stop.checked_sub(back))
            .filter(|&p| p >= at)
            .find_map(|p| mid_sync_at(pulses, p, speed).map(|after| p..after))
            // The clicking loaders' data loop ([`CLICKING`]) and 6 and 7's read the mid-sync's bits as
            // bits and go on, so where none is found there it is looked for where each whole byte read
            // ends, and taken where its length is the mid-sync's rather than the data's.
            .or_else(|| {
                (1..=read.bytes.len()).map(|n| at + 16 * n).take_while(|&p| p < stop).find_map(sync_at)
            })
    });
    if let (Some(sync), false) = (&mid_sync, by_table) {
        read = read_from(pulses, at, Some(sync.start), pilot_half, scheme);
    }
    let mut data = read.bytes;
    let mut used_bits = 8;
    let mut end = read.end;
    if let Some((last, n, after)) = read.remainder {
        data.push(last);
        used_bits = n;
        end = after;
    }
    if data.is_empty() {
        return None;
    }
    Some(Chunk { data, used_bits, end, mid_sync, asymmetric: read.asymmetric, drag: read.drag })
}

/// What a part holds behind its marker, in order.
enum Piece {
    /// A block's or sub-block's bytes from pulse `at`, and the pause behind them in milliseconds
    /// where a ROM block follows inside the part.
    Bytes { at: usize, chunk: Chunk, pause: u16 },
    /// A mid-sync's pulses, its first half folded into the pause in front where `folded`.
    MidSync { pulses: Range<usize>, folded: bool },
    /// A ROM block between two sub-blocks, as the ROM read it, and the pause behind it in
    /// milliseconds.
    Rom { reading: Box<Reading>, pause: u16 },
}

/// The pieces of a part from its first block's bytes `first`, from pulse `at`, on: each sub-block
/// chained behind a mid-sync, and where a block's bits stop with no mid-sync behind them, a ROM
/// block with a mid-sync behind it ([`rom_between`]), the sub-blocks going on behind that. With a
/// `walk`, each sub-block is read at the length the loader's table gives it ([`chunk_at`]) and
/// the walk goes on behind it; a ROM block is no sub-block of the table.
fn chain_from(
    pulses: &[Pulse],
    at: usize,
    first: Chunk,
    pilot_half: f64,
    scheme: &Scheme,
    cancel: &AtomicBool,
    walk: &mut Option<Walk>,
) -> Vec<Piece> {
    let mut out = Vec::new();
    let (mut at, mut chunk) = (at, first);
    loop {
        let sync = chunk.mid_sync.clone();
        let end = chunk.end;
        if let Some(w) = walk.as_mut() {
            w.loaded(chunk.whole());
        }
        out.push(Piece::Bytes { at, chunk, pause: 0 });
        let next = match sync {
            Some(s) => {
                out.push(Piece::MidSync { pulses: s.clone(), folded: false });
                s.end
            }
            None => {
                let Some((before, reading, after, sync, folded)) =
                    rom_between(pulses, end, pilot_half, cancel)
                else {
                    break;
                };
                if let Some(Piece::Bytes { pause, .. }) = out.last_mut() {
                    *pause = before;
                }
                out.push(Piece::Rom { reading: Box::new(reading), pause: after });
                out.push(Piece::MidSync { pulses: sync.clone(), folded });
                sync.end
            }
        };
        match chunk_at(pulses, next, pilot_half, scheme, walk.as_ref().and_then(Walk::expect)) {
            Some(c) => (at, chunk) = (next, c),
            None => break,
        }
    }
    out
}

/// A ROM block in a part behind bytes whose bits end at pulse `end`, with a mid-sync behind it:
/// the pause in front of it, the ROM's reading of it, the pause behind it in milliseconds, the
/// mid-sync's pulses, and whether its first half rose out of the pause.
///
/// A release that loads a block by the ROM between two sub-blocks resumes the sub-blocks at the
/// next mid-sync; Tapeti reads every pilot by the ROM as well, so the ROM block is read as it
/// would be anywhere, taken only whole under its checksum, a pause apart from the bytes in front
/// and from the mid-sync behind. Each pause is a pause as a player leaves it ([`PAUSE_PULSES`]),
/// the half behind it rising out of it at its level with no edge of its own: the pilot's first,
/// which is counted out of the pause in front, and the mid-sync's first, taken as written where
/// the mid-sync reads so.
fn rom_between(
    pulses: &[Pulse],
    end: usize,
    pilot_half: f64,
    cancel: &AtomicBool,
) -> Option<(u16, Reading, u16, Range<usize>, bool)> {
    let b = next_block(pulses, end, None, &ROM, cancel)?;
    if b.tone > end + PAUSE_PULSES || proof::of(&b.data) == Proof::None || b.used_bits < 8 {
        return None;
    }
    let length = |r: Range<usize>| pulses[r].iter().map(|p| p.tstates).sum::<f64>();
    let mut before = length(end..b.tone);
    let rises = pulses.get(b.tone.wrapping_sub(1)).is_some_and(|p| p.tstates > ROM.pilot_pulse_most());
    // The half behind a pause rises out of it at its level with no edge of its own: the pilot's
    // first, counted out of the pause in front.
    if b.tone > end && rises {
        before -= b.pilot_half;
    }
    let speed = Speed(pilot_half / PILOT);
    // The mid-sync's first half is the other that rises so, taken as written where the mid-sync
    // reads so.
    let half = speed.of(MID_SYNC_HALVES.0);
    let (q, after, folded) = (b.end + 1..=b.end + PAUSE_PULSES)
        .find_map(|q| mid_sync_from(pulses, q, speed, Some(half)).map(|after| (q, after, true)))
        .or_else(|| {
            (b.end..=b.end + PAUSE_PULSES)
                .find_map(|q| mid_sync_at(pulses, q, speed).map(|after| (q, after, false)))
        })?;
    let pause = length(b.end..q) - if folded { half } else { 0.0 };
    let reading = rom_reading(b, None);
    let ms = |t: f64| ms(t.max(0.0)).min(u64::from(u16::MAX)) as u16;
    Some((ms(before), reading, ms(pause), q..after, folded))
}

/// A decryption stage in front of a part, as its sound says: the version's name alone
/// ([`name_parts`]), since no loader reads the stage. It is kept as raw signal from where it
/// starts to the part whatever it holds ([`Reading::stage`]): SpeedLock 5's loader counts its
/// edges and resets the machine where it hears too few, and one tone with brief breaks is no
/// burst shaped like a block, which would otherwise play as a pause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// One tone, however often it stops and starts: every run within [`TONE_SPREAD`] of the first.
    Tone,
    /// Tones that change pitch, each held: the pitch jumps between them.
    Beeps,
    /// Sweeping tones (the format's waves): the pitch moves further than a tone's spread without
    /// a jump (`sweep_in`).
    Waves,
}

/// Where a sweep starts in `front`, if it holds one: a run of [`TONE_RUN`] signal halves or more,
/// each within [`TONE_SPREAD`] of the one before, whose longest and shortest lie further apart than
/// that spread. A tone holds within the spread, and beeps jump beyond it between two tones; only a
/// sweep moves beyond it without a jump.
fn sweep_in(front: &[Pulse]) -> Option<usize> {
    let gradual = |a: &Pulse, b: &Pulse| {
        signal(a) && signal(b) && a.tstates.max(b.tstates) <= a.tstates.min(b.tstates) * TONE_SPREAD
    };
    let mut start = 0;
    for k in 1..=front.len() {
        if k < front.len() && gradual(&front[k - 1], &front[k]) {
            continue;
        }
        let run = &front[start..k];
        if run.len() >= TONE_RUN {
            let (lo, hi) = run
                .iter()
                .fold((f64::INFINITY, 0.0f64), |(lo, hi), p| (lo.min(p.tstates), hi.max(p.tstates)));
            if hi > lo * TONE_SPREAD {
                return Some(start);
            }
        }
        start = k;
    }
    None
}

/// The decryption stage in the signal in front of a part, `front`, if it holds one: a sweep
/// (`sweep_in`), or a run of [`TONE_RUN`] half-waves alike within [`TONE_SPREAD`], none quiet, at
/// some pace other than the part's pilot, which a ROM pilot that did not read is at; whether it
/// sweeps, every such run is at one pace, or they change; and where in `front` the first starts.
fn stage_of(front: &[Pulse], pilot_half: f64) -> Option<(Stage, usize)> {
    let paces: Vec<(usize, f64)> = front
        .windows(TONE_RUN)
        .enumerate()
        .filter_map(|(at, run)| {
            let (lo, hi) = run
                .iter()
                .fold((f64::INFINITY, 0.0f64), |(lo, hi), p| (lo.min(p.tstates), hi.max(p.tstates)));
            let mean = run.iter().map(|p| p.tstates).sum::<f64>() / run.len() as f64;
            (run.iter().all(signal)
                && hi <= lo * TONE_SPREAD
                && (mean - pilot_half).abs() > PILOT_PACE * pilot_half)
                .then_some((at, mean))
        })
        .collect();
    let sweep = sweep_in(front);
    let start = match (paces.first(), sweep) {
        (Some(&(at, _)), Some(s)) => at.min(s),
        (Some(&(at, _)), None) => at,
        (None, Some(s)) => s,
        (None, None) => return None,
    };
    if sweep.is_some() {
        return Some((Stage::Waves, start));
    }
    let first = paces[0].1;
    let alike = paces.iter().all(|&(_, p)| p.max(first) <= p.min(first) * TONE_SPREAD);
    Some((if alike { Stage::Tone } else { Stage::Beeps }, start))
}

/// Whether `pulses`, a segment no reader took, hold a clicking train ([`lock`]) or a composite
/// lead-in and its tones ([`leads`]) with a marker read whole behind it: a SpeedLock part was heard
/// there and its bytes did not read, which the decode says of the segment
/// ([`crate::entry::Loss::Train`]). The marker is asked for as the loader asks for it: a ROM pilot
/// that hiss broke into pieces is bursts behind click-length pairs too, and only the marker tells
/// the saver's train from it.
pub(crate) fn heard(pulses: &[Pulse]) -> bool {
    let never = AtomicBool::new(false);
    let train = lock(pulses, 0, pulses.len(), &never).is_some_and(|trains| {
        trains
            .iter()
            .any(|t| !markers_at(pulses, t.end.end, t.pilot_half, &SCHEMES[0], &MARKER_ORDER).is_empty())
    });
    train
        || leads(pulses, 0, pulses.len(), &never).is_some_and(|leads| {
            leads.iter().any(|l| {
                SCHEMES.iter().any(|s| {
                    !markers_at(pulses, l.tones.end, l.pilot_half, s, &[COMPOSITE_MARKER]).is_empty()
                })
            })
        })
}

/// The next part from pulse `from` on whose train or lead-in starts before `until`, as one
/// reading of the group of blocks it is written as, or none; with `proven`, only a part whose
/// check holds, as a part found where no signature named the loader is taken.
///
/// Whichever of a clicking train ([`lock`]) and a composite lead-in ([`leads`]) starts first is
/// read; a lock that reads no part is passed over. A clicking part is read as [`read_clicking`]
/// says, a composite one as [`read_composite`] says. Each is written as Taper writes it: a group
/// named for the version the signal says ([`group_name`]) and numbered once the decode is whole
/// ([`name_parts`]), holding the train or the lead-in and tones, the marker as a Pulse Sequence
/// at the data's halves, the bytes as Pure Data at the data loop's nominals, each mid-sync a Pulse
/// Sequence at its written halves, and a ROM block between sub-blocks as a standard block.
pub(crate) fn part(
    pulses: &[Pulse],
    from: usize,
    until: usize,
    proven: bool,
    cancel: &AtomicBool,
    walk: Option<&Walk>,
) -> Option<Reading> {
    let mut i = from;
    let mut trains: Option<Vec<Train>> = None;
    let mut composite: Option<Vec<Lead>> = None;
    loop {
        if trains.as_ref().is_none_or(|t| t[0].lock() < i) {
            trains = lock(pulses, i, until, cancel);
        }
        if composite.as_ref().is_none_or(|l| l[0].lock() < i) {
            composite = leads(pulses, i, until, cancel);
        }
        let first = |t: &Option<Vec<Train>>| t.as_ref().map_or(usize::MAX, |t| t[0].lock());
        let lead = |l: &Option<Vec<Lead>>| l.as_ref().map_or(usize::MAX, |l| l[0].lock());
        if trains.is_none() && composite.is_none() {
            return None;
        }
        if first(&trains) <= lead(&composite) {
            let framings = trains.take().expect("a train");
            if let Some(reading) = read_clicking(pulses, &framings, from, proven, cancel) {
                return Some(reading);
            }
            i = framings[0].end.start.max(i + 1);
        } else {
            let framings = composite.take().expect("a lead-in");
            if let Some(reading) = read_composite(pulses, &framings, from, proven, cancel, walk) {
                return Some(reading);
            }
            i = framings[0].tones.start.max(i + 1);
        }
    }
}

/// The clicking part behind one of `framings` of a train, or none where no marker reads whole or
/// no byte follows.
///
/// Each framing of the train ([`lock`]) and each marker that reads whole behind its end pair
/// ([`markers_at`]) frames the first block's bytes a bit or a half-wave apart, and one of them is
/// the tape's: the one under which those bytes XOR to 0; failing every check, the one under which
/// the bytes before a mid-sync are whole; and among what is left, the first in [`MARKER_ORDER`],
/// the usual marker first, since a damaged block under it is far likelier than one under the
/// widest, which reads whole behind it wherever the data's first bit is 0. The sub-blocks behind
/// are read on from there ([`chain_from`]); each block's whole bytes XOR to 0 or its check is said
/// to fail. The train is written as Pure Tone blocks of the bursts' counted halves, the first burst
/// outside any loop (the entry loop counts its first half out of the pause into the first tone it
/// finds), the bursts behind it in a Loop where their counts repeat with a period of 1, 2 or 4 for
/// two cycles or more, each click and the end pair a Pulse Sequence at the written halves
/// ([`CLICK_HALF`], [`END_HALF`]). The version is 3 where tone runs lie in front ([`stage_of`]), 2
/// where a block chains, 1 otherwise.
fn read_clicking(
    pulses: &[Pulse],
    framings: &[Train],
    from: usize,
    proven: bool,
    cancel: &AtomicBool,
) -> Option<Reading> {
    let scheme = &SCHEMES[0];
    // Each framing and marker that reads: the train, the marker and where its bits end, the
    // first block, and its order among them.
    let mut candidates: Vec<(&Train, Marker, usize, Chunk)> = Vec::new();
    for train in framings {
        for (marker, after) in markers_at(pulses, train.end.end, train.pilot_half, scheme, &MARKER_ORDER) {
            if let Some(chunk) = chunk_at(pulses, after, train.pilot_half, scheme, None) {
                candidates.push((train, marker, after, chunk));
            }
        }
    }
    let (train, marker, marker_end, first) = candidates
        .into_iter()
        .enumerate()
        .max_by_key(|(n, (_, _, _, c))| {
            (c.checked(), c.mid_sync.is_some() && c.used_bits == 8, usize::MAX - n)
        })?
        .1;
    if proven && !first.checked() {
        return None;
    }
    let pieces = chain_from(pulses, marker_end, first, train.pilot_half, scheme, cancel, &mut None);
    let chains = pieces.iter().filter(|p| matches!(p, Piece::Bytes { .. })).count() > 1;
    let lock = train.lock();
    let stage = stage_of(&pulses[from..lock], train.pilot_half);
    let version = if stage.is_some() {
        3
    } else if chains {
        2
    } else {
        1
    };
    let mut blocks = vec![(Body::GroupStart { name: group_name(version, 0) }, lock..lock)];
    blocks.extend(train_blocks(train));
    blocks.push((marker_block(marker, scheme), train.end.end..marker_end));
    let mut reading = written(blocks, pieces, scheme, None, lock, train.pilot_half);
    reading.stage = stage.map(|(_, at)| from + at);
    Some(reading)
}

/// The composite part behind one of `framings` of a lead-in, or none where no marker reads whole
/// or no byte follows.
///
/// The bytes are read at both speeds ([`SCHEMES`]), the marker ([`COMPOSITE_MARKER`]) with them,
/// and of the readings the one prevails whose check holds, then whose bits lie nearest the length
/// its own saver writes them at, as [`Loader::schemes`] readings are weighed: SpeedLock 6 and 7's
/// bits run SpeedLock 1 to 5's loop out at the first 1, but 4 and 5's read the same bytes by 6 and
/// 7's loop. The check is the loader's: one parity byte at the end of the last sub-block over all
/// of them, so every block of data the part holds is checked by it. The sub-blocks are walked by
/// `walk`, the table the part's Block 1 gave, where there is one ([`chain_from`]). The lead-in is
/// written as a Pure Tone of each run's halves, each glitch between them a Pulse Sequence as
/// measured, then the pair in front of the tones where one was there and the tones at their
/// written halves as one Pulse Sequence. The version is told by the speed and the stage in front
/// ([`stage_of`]): 5 at 1 to 5's speed behind one tone or sweeping tones, 4 behind beeps that
/// change pitch or none,
/// 6 at 6 and 7's speed behind either, 7 behind none. The group's name carries the keys the bytes
/// are stored by ([`keyed_name`]): a part of one block's own, where a key fits its bytes as Block
/// 1's ([`Walk::of`]), else the walk's.
fn read_composite(
    pulses: &[Pulse],
    framings: &[Lead],
    from: usize,
    proven: bool,
    cancel: &AtomicBool,
    walk: Option<&Walk>,
) -> Option<Reading> {
    struct Candidate<'a> {
        lead: &'a Lead,
        scheme: &'static Scheme,
        marker_end: usize,
        pieces: Vec<Piece>,
        checked: bool,
        off: f64,
        walk: Option<Walk>,
    }
    let mut candidates = Vec::new();
    for lead in framings {
        let speed = Speed(lead.pilot_half / PILOT);
        for scheme in &SCHEMES {
            let markers = markers_at(pulses, lead.tones.end, lead.pilot_half, scheme, &[COMPOSITE_MARKER]);
            let Some(&(_, marker_end)) = markers.first() else { continue };
            let mut walk = walk.cloned();
            let expect = walk.as_ref().and_then(Walk::expect);
            let Some(first) = chunk_at(pulses, marker_end, lead.pilot_half, scheme, expect) else { continue };
            let pieces = chain_from(pulses, marker_end, first, lead.pilot_half, scheme, cancel, &mut walk);
            let chunks = || {
                pieces.iter().filter_map(|p| match p {
                    Piece::Bytes { at, chunk, .. } => Some((*at, chunk)),
                    _ => None,
                })
            };
            let whole: Vec<u8> = chunks().flat_map(|(_, c)| c.whole().iter().copied()).collect();
            let checked = !whole.is_empty() && proof::xor_ok(&whole);
            let off = chunks().map(|(at, c)| c.off(pulses, at, scheme, speed)).sum::<f64>();
            candidates.push(Candidate { lead, scheme, marker_end, pieces, checked, off, walk });
        }
    }
    // The reading prevails whose check holds, then whose bits lie nearest the length its own saver
    // writes them at, as [`Loader::schemes`] readings are weighed; a tie goes to the earlier.
    let best = candidates.into_iter().reduce(|a, b| {
        let better = (b.checked && !a.checked) || (b.checked == a.checked && b.off < a.off);
        if better {
            b
        } else {
            a
        }
    })?;
    if proven && !best.checked {
        return None;
    }
    let Candidate { lead, scheme, marker_end, pieces, checked, walk, .. } = best;
    let lock = lead.lock();
    let stage = stage_of(&pulses[from..lock], lead.pilot_half);
    let slow = std::ptr::eq(scheme, &SCHEMES[0]);
    // At 1 to 5's speed the version is 5 where Block 1 or `walk` carries a table ([`Walk::of`]) and 4
    // for a Block 1 that carries none (4's loader walks none); a later part no Block 1 read ahead of
    // is told by the stage in front ([`stage_of`]), 5 behind one tone or sweeping tones, else 4.
    let version = match (slow, stage) {
        (true, Some((Stage::Tone | Stage::Waves, _))) => 5,
        (true, _) => 4,
        // At 6 and 7's speed it is 6 behind a stage, 7 behind none.
        (false, Some(_)) => 6,
        (false, None) => 7,
    };
    // The group's name carries the keys ([`keyed_name`]): a one-block part's own where a key fits its
    // bytes as Block 1's, else the walk's.
    let data: Vec<&Chunk> = pieces
        .iter()
        .filter_map(|p| match p {
            Piece::Bytes { chunk, .. } => Some(chunk),
            _ => None,
        })
        .collect();
    let own = match data[..] {
        [block] => Walk::of(block.whole(), Loads::Unknown),
        _ => None,
    };
    let keys = own.or(walk).map(|w| w.keys().to_vec()).unwrap_or_default();
    let mut blocks = vec![(Body::GroupStart { name: keyed_name(version, 0, &keys) }, lock..lock)];
    blocks.extend(lead_blocks(pulses, lead));
    blocks.push((marker_block(COMPOSITE_MARKER, scheme), lead.tones.end..marker_end));
    let mut reading = written(blocks, pieces, scheme, Some(checked), lock, lead.pilot_half);
    reading.stage = stage.map(|(_, at)| from + at);
    Some(reading)
}

/// Pulse Sequence halves for `bits` at `zero` and `one` T-states a half.
fn halves(bits: impl IntoIterator<Item = bool>, zero: f64, one: f64) -> Vec<u16> {
    bits.into_iter().flat_map(|b| [if b { one } else { zero }; 2]).map(|h| h as u16).collect()
}

/// The marker `m` as written: a Pulse Sequence at `scheme`'s halves.
fn marker_block(m: Marker, scheme: &Scheme) -> Body {
    let bits = (0..m.width()).rev().map(|k| m.value >> k & 1 == 1);
    Body::PulseSeq { pulses: halves(bits, scheme.zero, scheme.one) }
}

/// The reading of a part whose group start, train or lead-in and marker are `blocks`, `pieces`
/// behind them: each block of data Pure Data at `scheme`'s nominals, read by SpeedLock with its
/// check, each mid-sync a Pulse Sequence, each ROM block as the ROM read it, then the group's end.
/// `part_check` is the check of every block of data where the part has one check over them all,
/// which is said to fail on the last; without it each block is checked on its own.
fn written(
    mut blocks: Vec<(Body, Range<usize>)>,
    pieces: Vec<Piece>,
    scheme: &'static Scheme,
    part_check: Option<bool>,
    lock: usize,
    pilot_half: f64,
) -> Reading {
    let mut findings = Vec::new();
    let mut end = blocks.last().map_or(lock, |(_, r)| r.end);
    let last_bytes = pieces.iter().rposition(|p| matches!(p, Piece::Bytes { .. }));
    for (n, piece) in pieces.into_iter().enumerate() {
        let block = blocks.len();
        match piece {
            Piece::Bytes { at, chunk, pause } => {
                let checked = part_check.unwrap_or_else(|| chunk.checked());
                findings.push(Finding::ReadBy { block, loader: Loader::SpeedLock, checked: Some(checked) });
                if !checked && (part_check.is_none() || Some(n) == last_bytes) {
                    findings.push(Finding::BadChecksum { block });
                }
                if chunk.asymmetric > 0 {
                    findings.push(Finding::Asymmetric { block, bits: chunk.asymmetric });
                }
                if chunk.drag {
                    findings.push(Finding::Drag { block });
                }
                let body = Body::PureData {
                    zero: scheme.zero as u16,
                    one: scheme.one as u16,
                    used_bits: chunk.used_bits,
                    pause,
                    data: chunk.data,
                };
                blocks.push((body, at..chunk.end));
                end = chunk.end;
            }
            Piece::MidSync { pulses: sync, folded } => {
                let (zero, one) = MID_SYNC_HALVES;
                let start = sync.start - usize::from(folded);
                blocks.push((Body::PulseSeq { pulses: halves(mid_sync_bits(), zero, one) }, start..sync.end));
                end = sync.end;
            }
            Piece::Rom { reading, pause } => {
                for mut f in reading.findings {
                    if let Some(b) = f.block_mut() {
                        *b += block;
                    }
                    findings.push(f);
                }
                for (mut body, r) in reading.blocks {
                    if let Body::Standard { pause: p, .. } = &mut body {
                        *p = pause;
                    }
                    end = r.end;
                    blocks.push((body, r));
                }
            }
        }
    }
    blocks.push((Body::GroupEnd, end..end));
    Reading {
        scheme: *scheme,
        blocks,
        findings,
        lock,
        end,
        bits_end: end,
        pilot_half,
        cut: false,
        asks: None,
        stage: None,
    }
}

/// The train's blocks as [`read_clicking`] writes them, each with its pulses.
///
/// The first burst is a Pure Tone outside any loop, since the entry loop counts its first half out
/// of the pause into the first tone it finds. The bursts behind it are a Loop where their counts
/// repeat with a period of 1, 2 or 4 for two cycles or more; each click and the end pair is a Pulse
/// Sequence at the written halves ([`CLICK_HALF`], [`END_HALF`]).
fn train_blocks(train: &Train) -> Vec<(Body, Range<usize>)> {
    let tone = |b: &Range<usize>| {
        (
            Body::PureTone { pulse_len: PILOT as u16, count: b.len().min(usize::from(u16::MAX)) as u16 },
            b.clone(),
        )
    };
    let click =
        |b: &Range<usize>| (Body::PulseSeq { pulses: vec![CLICK_HALF as u16; 2] }, b.start - 2..b.start);
    let mut out = vec![tone(&train.bursts[0])];
    let rest = &train.bursts[1..];
    let counts: Vec<usize> = rest.iter().map(ExactSizeIterator::len).collect();
    let period = [1, 2, 4]
        .into_iter()
        .find(|&p| rest.len() >= 2 * p && counts.iter().enumerate().all(|(i, &c)| c == counts[i % p]));
    let flat = match period {
        Some(p) => {
            let cycles = rest.len() / p;
            let start = rest[0].start - 2;
            out.push((Body::LoopStart { count: cycles.min(usize::from(u16::MAX)) as u16 }, start..start));
            for b in &rest[..p] {
                out.push(click(b));
                out.push(tone(b));
            }
            let close = rest[cycles * p - 1].end;
            out.push((Body::LoopEnd, close..close));
            &rest[cycles * p..]
        }
        None => rest,
    };
    for b in flat {
        out.push(click(b));
        out.push(tone(b));
    }
    out.push((Body::PulseSeq { pulses: vec![END_HALF as u16; 2] }, train.end.clone()));
    out
}

/// The lead-in's and tones' blocks as [`read_composite`] writes them, each with its pulses: a
/// Pure Tone a run, a pilot half the last run let go of counted into it; each glitch a Pulse
/// Sequence as measured; the pair in front of the tones ([`SYNC_HALVES`]) where one was there and
/// the tones at their written halves, one Pulse Sequence.
fn lead_blocks(pulses: &[Pulse], lead: &Lead) -> Vec<(Body, Range<usize>)> {
    let odd = lead.between.len() % 2;
    let last = lead.runs.len() - 1;
    let mut out = Vec::new();
    for (n, run) in lead.runs.iter().enumerate() {
        if n > 0 {
            let glitch = lead.runs[n - 1].end..run.start;
            let halves = pulses[glitch.clone()].iter().map(|p| p.tstates.round().clamp(1.0, 65535.0) as u16);
            out.push((Body::PulseSeq { pulses: halves.collect() }, glitch));
        }
        let run = if n == last { run.start..run.end + odd } else { run.clone() };
        let count = run.len().min(usize::from(u16::MAX)) as u16;
        out.push((Body::PureTone { pulse_len: PILOT as u16, count }, run));
    }
    let mut seq: Vec<u16> =
        if lead.between.len() >= 2 { SYNC_HALVES.iter().map(|&h| h as u16).collect() } else { Vec::new() };
    seq.extend(lead.table().iter().flat_map(|t| [t.half as u16; 2]));
    out.push((Body::PulseSeq { pulses: seq }, lead.between.start + odd..lead.tones.end));
    out
}

/// The group's name for part `number` of `version`, as Taper names them: what the core's
/// decrypt presets and group parity check read.
pub fn group_name(version: u8, number: usize) -> String {
    format!("SpeedLock {version} block {number}")
}

/// [`group_name`] with the keys the part's bytes are stored by, as the core's decrypt presets read
/// them.
///
/// Each key is from the sub-block whose ordinal it carries ([`Walk::keys`]): `SpeedLock 7 block 2
/// (XOR C1, ADD 11)`, and behind a re-key `(XOR C1, ADD 11; from 5: XOR 5A, ADD 11)`.
pub fn keyed_name(version: u8, number: usize, keys: &[(usize, Key)]) -> String {
    let name = group_name(version, number);
    let Some(((_, first), rest)) = keys.split_first() else { return name };
    let key = |k: &Key| format!("XOR {:02X}, ADD {:02X}", k.xor, k.add);
    let mut segments = vec![key(first)];
    segments.extend(rest.iter().map(|(from, k)| format!("from {from}: {}", key(k))));
    format!("{name} ({})", segments.join("; "))
}

/// The version and number a group name [`group_name`] or [`keyed_name`] wrote carries.
pub fn parse_group_name(name: &str) -> Option<(u8, usize)> {
    let (version, number, _) = split_group_name(name)?;
    Some((version, number))
}

/// The version, the number and what follows the number (the keys, or nothing) of a group name
/// [`group_name`] or [`keyed_name`] wrote.
fn split_group_name(name: &str) -> Option<(u8, usize, &str)> {
    let rest = name.strip_prefix("SpeedLock ")?;
    let (version, rest) = rest.split_once(" block ")?;
    let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    Some((version.parse().ok()?, rest[..digits].parse().ok()?, &rest[digits..]))
}

/// Of the versions of one kind of part, the one a tape is named for where its parts say more than
/// one, as a rank: the clicking parts' (1 to 3) and the composite parts' at each speed (4 and 5,
/// 6 and 7) are three kinds, and within each the version a stage or a chain names prevails, 3
/// over 2 over 1, 5 over 4, 6 over 7.
fn prevails(version: u8) -> (u8, u8) {
    match version {
        1..=3 => (0, version),
        4 | 5 => (1, version),
        6 => (2, 1),
        _ => (2, 0),
    }
}

/// Names the parts of a decode, `blocks`: every group [`part`] wrote, numbered in order from 1,
/// and those of one kind all of one version ([`prevails`]), each keeping its keys. The parts of
/// one tape load by one loader, and a release's loader that chains a block, or plays a stage, is
/// the same loader in front of its blocks that do neither.
pub(crate) fn name_parts(blocks: &mut [Block]) {
    let split = |b: &Block| match &b.body {
        Body::GroupStart { name } => split_group_name(name).map(|(v, _, keys)| (v, keys.to_string())),
        _ => None,
    };
    let versions: Vec<u8> = blocks.iter().filter_map(|b| split(b).map(|(v, _)| v)).collect();
    let top =
        |kind: u8| versions.iter().copied().filter(|&v| prevails(v).0 == kind).max_by_key(|&v| prevails(v).1);
    let mut number = 0;
    for b in blocks {
        if let Some((v, keys)) = split(b) {
            number += 1;
            let v = top(prevails(v).0).unwrap_or(v);
            b.body = Body::GroupStart { name: format!("{}{keys}", group_name(v, number)) };
        }
    }
}
