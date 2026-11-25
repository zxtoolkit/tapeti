// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! SpeedLock's timings, the facts of its format and the reader of its parts.
//!
//! Every loop times a pair of edges with one counter across both edge calls, a read every 54 T
//! ([`READ`]), so every bound is a pair's sum and a pair's split between halves moves none.
//! Counters and compares are the loader's code; the work around the edge calls is counted from the
//! code or read off one bound, as each constant says (`tests/common/speedlock.rs` runs each loop).
//! The composite data loops are not counted, so their threshold and run-out are stand-ins ([`SCHEMES`]).
//!
//! `part` reads a train (1 to 3) or a lead-in (4 to 7) as one group of blocks in Taper's form; only
//! the signal decides what reads a part, the version in the name is output.

use crate::entry::{ms_of_tstates, rom_reading, Finding, Reading};
use crate::fallback::{signal, PILOT_PACE, TONE_RUN, TONE_SPREAD};
use crate::framing::{next_block_by, read_asked, read_bits, read_from, RawBlock, Scheme, Speed, ROM};
use crate::loaders::Loader;
use crate::proof::{self, Proof};
use crate::pulses::Pulse;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use tapeti_core::bits::decrypt_bytes;
use tapeti_core::types::{Block, Body, RomTimings};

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

/// The pair behind a burst: `B` from `60h`, two edge calls behind `16h` delays, counted from the
/// code read off releases' memory.
///
/// The edge routine is back in the loop 84 T after the read that saw an edge, as in the data loop
/// ([`CLICKING`]), and each call takes 384 T to its first read (the `CALL`, the `16h` delay, `AND
/// A`, `INC B`, `RET Z`, `LD A,7Fh`). To the first edge's: the burst's compare, `INC H`, `LD
/// B,60h`, `LD A,16h`, 50 T. To the second's: `JR NC`, `LD A,16h`, 14 T.
pub const CLICK: Count = Count { first: 518.0, second: 482.0, from: 0x60 };

/// A burst's half-wave: `B` from `C4h`, one edge call behind a `16h` delay, counted from the
/// code read off releases' memory.
///
/// To its first read, behind the half in front: the edge routine's 84 T, `JR NC`, `LD A,CDh`,
/// `CP B`, `JR NC`, `INC H`, `JR NZ` taken, `LD B,C4h` and `LD A,16h`, 55 T, and the call's 384
/// ([`CLICK`]). The loop counts a half as pilot from 1,009 T to where the counter runs out at
/// 3,655 T, whatever the burst's pace; one of 955 T or less is too short ([`BURST_CP`]).
pub const BURST_HALF: Half = Half { first: 523.0, from: 0xC4 };

/// `LD A,CDh; CP B`: a burst's half whose count ends here or lower is too short, and the loop
/// looks for a click's sync again.
pub const BURST_CP: u8 = 0xCD;

/// One edge timed by a counter: `B` from [`Half::from`], one read every [`READ`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Half {
    /// From the read that saw the edge in front to the first read for this one.
    pub first: f64,
    /// `B` at the half's start; the counter runs out past `FFh`.
    pub from: u8,
}

impl Half {
    /// The longest half whose count ends at `b` or lower at every phase; one a T-state longer
    /// ends above `b` at some phase.
    pub const fn to(&self, b: u8) -> f64 {
        self.first - READ + READ * (b - self.from) as f64
    }

    /// The longest half read before the counter runs out.
    pub const fn most(&self) -> f64 {
        self.to(0xFF)
    }
}

/// `LD A,ABh; CP B`: where a click's sync ends and the train's end begins.
///
/// A pair whose count ends here or lower, to 4,942 T, is a click's sync, and the next burst
/// follows; a longer one, to where the counter runs out at 9,478 T, is the train's end, and the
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

/// The markers the loaders compare, each a release's loader's `LD L` and `CP L`.
///
/// `1Dh` at 5 bits (seed `08h`), `3Ah` at 6 (`04h`), `74h`, `76h`, `78h`, `7Ah`, `7Bh` and `7Ch` at
/// 7 (`02h`), and `CBh` at 8 (`01h`). A marker is read whole at its width: `11111` is no marker,
/// though it opens `7Ch`'s seven bits. A marker no loader compares is no marker either, however
/// close: the bits of a tape whose marker is one only a bit off do not load. The width says
/// nothing of the version: SpeedLock 1's loaders compare `1Dh`, `3Ah`, `74h`, `76h` and `7Ch`.
pub const MARKERS: [Marker; 9] = [
    Marker { seed: 0x08, value: 0x1D },
    Marker { seed: 0x04, value: 0x3A },
    Marker { seed: 0x02, value: 0x74 },
    Marker { seed: 0x02, value: 0x76 },
    Marker { seed: 0x02, value: 0x78 },
    Marker { seed: 0x02, value: 0x7A },
    Marker { seed: 0x02, value: 0x7B },
    Marker { seed: 0x02, value: 0x7C },
    Marker { seed: 0x01, value: 0xCB },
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

/// The tones' edge pair: the second call the ROM's `LD-EDGE-2` falling into `LD-EDGE-1`, 468 T
/// less the BREAK test's 5, the first read off the shortest last tone (606 T).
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

/// The composite parts' bytes' two speeds' schemes: 3,100 and 1,550 Hz (564.5 and 1,129 T,
/// SpeedLock 4 and 5) and 2,450 and 1,225 Hz (714.3 and 1,428.6 T, SpeedLock 6 and 7).
///
/// The composite loaders' data loops are not counted here, so both bounds of a bit are stand-ins:
/// a pair is a 1 above the midpoint of the saver's 0 and 1 pairs, and the loop runs out as far
/// above the 1 pair as that midpoint lies below it, said in reads with no other work. Their loop
/// is not the clicking loaders' ([`CLICKING`]): a SpeedLock 4 release's counts from `B2h` to
/// `CP D0h`. The lock's fields are the ROM's and read nothing: a part's lock is the lead-in's. No
/// ROM checksum, whole bytes only or ROM headers: a composite block's parity is one byte over all
/// its sub-blocks.
pub const SCHEMES: [Scheme; 2] = [data(564.5, 1129.0), data(714.3, 1428.6)];

/// The clicking parts' bytes' scheme (SpeedLock 1 to 3): 3,100 and 1,550 Hz, read by the
/// loaders' data loop as its code counts it.
///
/// `B` from `C4h`, two edge calls behind `0Ch` and `0Eh` delays. The marker loop is the same loop
/// counted from `B0h` against `C3h`, its first bit up to 7 T later, and runs out at 4,881 T, which
/// no marker's pair comes near. None of its blocks is a ROM header, and its check is the part's
/// (`part_check`), not the ROM's.
pub const CLICKING: Scheme = Scheme {
    // A 1 where the count ends past `D7h`: a 0 pair reads to 1,641 T at every phase, a 1 pair from
    // 1,695 T. The threshold, the mid-byte band's middle, lies inside every position's band of both
    // loops in both forms, 1,648 to 1,690 T.
    one_above: 1668.0,
    // The loop runs out past 3,801 T, a byte's first bit a T-state or two later, so a mid-sync's 1
    // pair, 3,500 T, is a bit to it: its loader ends a sub-block by the length its table gives.
    bit_most: 59.0,
    // The releases that decrypt as they store take 2 T more at a byte's first bit and 6 T less at
    // the first byte's.
    bit_c: 615.0,
    bit_c_byte: 616.0,
    bit_c_first_byte: 616.0,
    bit_c_flag: 616.0,
    ..data(564.5, 1129.0)
};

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

/// What the parts read so far, `blocks`, say of the next: the walk a composite part takes
/// ([`walk_from`]), and the count a clicking part's bursts hold and the marker it compares
/// ([`count_from`], [`marker_from`]); and the ROM blocks looked for behind parts' bytes so far.
#[derive(Clone, Debug, Default)]
pub(crate) struct Ahead {
    pub walk: Option<Walk>,
    pub count: Option<usize>,
    pub marker: Option<Marker>,
    pub behind: Behind,
}

/// [`Ahead`] of `blocks` and what the decode said of them, `findings`, with the ROM blocks a
/// decode of the same pulses looked for behind parts' bytes so far, `behind`.
pub(crate) fn ahead(blocks: &[Block], findings: &[Finding], behind: &Behind) -> Ahead {
    Ahead {
        walk: walk_from(blocks),
        count: count_from(blocks, findings),
        marker: marker_from(blocks, findings),
        behind: behind.clone(),
    }
}

/// The ROM's block behind where a part's bytes end, by that pulse, as [`rom_between`] looks for
/// it, kept over one decode of the same pulses.
///
/// A part is looked for from every block in front of it, the ROM's leader included, and read
/// whole each time, framing by framing; behind a part whose sub-blocks end with no mid-sync, the
/// search runs from the same pulse every time and reads the same blocks behind the bursts of a
/// train. What it finds depends on that pulse alone.
#[derive(Clone, Debug, Default)]
pub(crate) struct Behind(Rc<RefCell<HashMap<usize, Option<RawBlock>>>>);

/// Where the last part of the program `blocks` end in starts: its group's start; `None` past a
/// ROM header, which begins another program.
fn last_group(blocks: &[Block]) -> Option<usize> {
    let header =
        |b: &Block| matches!(&b.body, Body::Standard { data, .. } if data.len() == 19 && data[0] == 0x00);
    let group = |b: &Block| matches!(&b.body, Body::GroupStart { name } if parse_group_name(name).is_some());
    let start = blocks.iter().rposition(|b| header(b) || group(b))?;
    (!header(&blocks[start])).then_some(start)
}

/// The blocks of the last part of the program `blocks` end in, from its group's start, where the
/// decode said its check held on every block of data it checks (`findings`); `None` past a ROM
/// header, which begins another program, or where the part proved nothing.
///
/// What a part hands the next, the count its last burst held and the marker it compared, is the
/// loader's only where the part is the loader's: a part whose check fails was read under a framing
/// or a marker that may be none the loader took (a burst that lost a half, a marker read a bit off
/// through a lost lobe), and carried, it would keep the next part from the framing and marker that
/// are its own.
fn last_part<'b>(blocks: &'b [Block], findings: &[Finding]) -> Option<&'b [Block]> {
    let start = last_group(blocks)?;
    let end = blocks[start..]
        .iter()
        .position(|b| matches!(b.body, Body::GroupEnd))
        .map_or(blocks.len(), |e| start + e);
    let mut checks = findings.iter().filter_map(|f| match f {
        Finding::ReadBy { block, loader: Loader::SpeedLock, checked: Some(holds) }
            if (start..end).contains(block) =>
        {
            Some(*holds)
        }
        _ => None,
    });
    let first = checks.next()?;
    (first && checks.all(|holds| holds)).then(|| &blocks[start..])
}

/// The marker the last clicking part of the program `blocks` end in was read with: the Pulse
/// Sequence behind its end pair; `None` past a ROM header, behind a composite part or behind a
/// part whose check failed (`findings`, [`last_part`]).
///
/// A clicking loader shifts the marker into `L` and compares it with one `CP` in the routine that
/// loads every part of its program, so each part behind the first carries the first's marker
/// ([`read_clicking`]).
pub(crate) fn marker_from(blocks: &[Block], findings: &[Finding]) -> Option<Marker> {
    let part = last_part(blocks, findings)?;
    let end = part
        .iter()
        .position(|b| matches!(&b.body, Body::PulseSeq { pulses } if pulses[..] == [END_HALF as u16; 2]))?;
    let Body::PulseSeq { pulses } = &part.get(end + 1)?.body else { return None };
    let threshold = (CLICKING.zero + CLICKING.one) / 2.0;
    let bits: Vec<bool> = pulses.chunks(2).map(|p| f64::from(p[0]) > threshold).collect();
    let value = bits.iter().fold(0u8, |v, &b| v << 1 | u8::from(b));
    MARKERS.iter().copied().find(|m| m.width() as usize == bits.len() && m.value == value)
}

/// The halves of the last burst the loader counted in the last clicking part of the program
/// `blocks` end in: the Pure Tone in front of its end pair, where a click lies in front of that
/// and its count is even; `None` past a ROM header, which begins another program, behind a
/// composite part or behind a part whose check failed (`findings`, [`last_part`]).
///
/// The first burst is the loader's lock, taken at any length; behind every click it counts the
/// halves of one burst by `LD H,n` (or the table's entry) and then times the pair. Each part of a
/// program is loaded by one routine, so a one-count loader's bursts behind a click hold its one
/// count in every part ([`read_clicking`]). No loader's count is odd ([`Train::even`]).
pub(crate) fn count_from(blocks: &[Block], findings: &[Finding]) -> Option<usize> {
    let part = last_part(blocks, findings)?;
    let train: Vec<&Body> = part[1..]
        .iter()
        .map(|b| &b.body)
        .take_while(|b| !matches!(b, Body::GroupEnd))
        .take_while(|b| !matches!(b, Body::PulseSeq { pulses } if pulses[..] == [END_HALF as u16; 2]))
        .collect();
    let last = train.iter().rposition(|b| matches!(b, Body::PureTone { .. }))?;
    let clicked = train[..last]
        .iter()
        .any(|b| matches!(b, Body::PulseSeq { pulses } if pulses[..] == [CLICK_HALF as u16; 2]));
    let ended = part[1 + train.len()..].first().is_some_and(|b| matches!(&b.body, Body::PulseSeq { .. }));
    match train[last] {
        Body::PureTone { count, .. } if clicked && ended && count % 2 == 0 => Some(usize::from(*count)),
        _ => None,
    }
}

/// The walk the parts read so far, `blocks`, give the next composite part: that of the last
/// SpeedLock group of the program they end in where it holds one block of data, Block 1 of a part
/// to come; `None` where it holds a chain, which spent the walk, where no key fits, or past a ROM
/// header, which begins another program with its own Block 1 ([`last_group`]).
///
/// Block 1 loads at a fixed address for SpeedLock 5 and 6 ([`Loads::Fixed`]) and where the
/// BASIC loader's code says for 7 ([`load_address`] over the last standard block of data in
/// front of the part); the version is the part's own as it read ([`read_composite`]).
pub(crate) fn walk_from(blocks: &[Block]) -> Option<Walk> {
    let name = |b: &Block| match &b.body {
        Body::GroupStart { name } => parse_group_name(name).map(|(v, _)| v),
        _ => None,
    };
    let start = last_group(blocks)?;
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

/// The most half-waves a burst behind a click holds: a loader counts it in one byte ([`BURST`]),
/// 256 from an `H` of 0.
pub const BURST_MOST: usize = 256;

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

    /// Whether its last burst, behind a click, holds an even count of halves, as every loader's
    /// counts are ([`read_clicking`]).
    fn even(&self) -> bool {
        self.bursts.len() >= 2 && self.bursts.last().is_some_and(|b| b.len() % 2 == 0)
    }

    /// Whether its end is a pair of a click's length, taken as the end for having no burst behind
    /// it ([`framed`]), not one inside the end's bounds.
    fn clicked(&self, pulses: &[Pulse]) -> bool {
        pair(pulses, self.end.start).is_none_or(|s| !is_end(s, Speed(self.pilot_half / PILOT)))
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

/// A burst of a clicking train from pulse `i`: pairs of half-waves within [`PILOT_PACE`] of
/// twice `pace`, or, with no pace yet, of the first pair, where the ROM's leader loop takes that
/// pair as pilot, every half one the burst loop counts ([`BURST_HALF`]) and nearer the pilot's
/// half than the end pair's ([`END_HALF`]), and single halves within it of `pace`;
/// [`BURST_LEAST`] halves or more.
///
/// A burst is framed by pairs and closed by the loop's bounds because the recording moves edges
/// that the loop, which takes any half from 1,009 T to its timeout, does not mind; half by half at
/// the pace, the train breaks inside a burst or at a click.
fn train_burst(pulses: &[Pulse], i: usize, pace: Option<f64>) -> Option<Range<usize>> {
    let half = |k: usize| pulses.get(k).filter(|p| signal(p)).map(|p| p.tstates);
    let pace = match pace {
        Some(p) => p,
        None => {
            let pair = pair(pulses, i)?;
            if !ROM.leader_pair(pair, false) {
                return None;
            }
            pair / 2.0
        }
    };
    let speed = Speed(pace / PILOT);
    let short = speed.of(BURST_HALF.to(BURST_CP));
    let longest = speed.of((PILOT + END_HALF) / 2.0);
    let counted = |k: usize| half(k).is_some_and(|t| t > short && t <= longest);
    let at_pace = |t: f64, of: f64| (t - of).abs() <= PILOT_PACE * of;
    let mut k = i;
    loop {
        // One kind of edge late parts every pair's halves without moving their sum.
        if counted(k) && counted(k + 1) && pair(pulses, k).is_some_and(|t| at_pace(t, 2.0 * pace)) {
            k += 2;
        } else if half(k).is_some_and(|t| at_pace(t, pace)) {
            // A tape's low-frequency loss leaves the baseline behind a click's two short halves,
            // shortening the pair in front of them and lengthening the half behind.
            k += 1;
        } else {
            break;
        }
    }
    // Every marker starts with a 1, whose half the loop counts, so an end pair never closes a burst.
    // One or two halves the loop counts, none over the pace's window, close the burst where one it
    // takes as too short, a click's first, follows.
    let closing = |n: usize| {
        (k..k + n).all(|j| counted(j) && half(j).is_some_and(|t| t <= (1.0 + PILOT_PACE) * pace))
            && half(k + n).is_some_and(|t| t <= short)
    };
    // The same loss can lengthen a click's first half past what the loop counts and shorten its
    // second (`1096 496`); taken into the burst, that pairs the second with the first pilot half
    // behind as the click, framing every burst a half late.
    let click = 2.0 * speed.of(CLICK_HALF);
    let off = |n: usize| pair(pulses, k + n).map_or(f64::INFINITY, |t| (t - click).abs());
    // The first burst is then one half long and the last one half short of the saver's even counts.
    // A closing is taken only where the pair behind it is nearer the click as written
    // ([`CLICK_HALF`]) than the pair behind the run.
    k += [0, 1, 2]
        .into_iter()
        .filter(|&n| n == 0 || closing(n))
        .min_by(|&a, &b| off(a).total_cmp(&off(b)))
        .unwrap_or(0);
    (k - i >= BURST_LEAST).then_some(i..k)
}

/// The mean half-wave of the pulses `r`.
fn mean(pulses: &[Pulse], r: &Range<usize>) -> f64 {
    pulses[r.clone()].iter().map(|p| p.tstates).sum::<f64>() / r.len() as f64
}

/// The next clicking train from pulse `from` on whose first burst starts before `until`: its
/// framings, the likeliest first, or none before `until` or `cancel`.
///
/// A burst is a run of pilot at the train's pace, the first burst's mean ([`train_burst`]); the
/// pair behind it is a click's sync or the train's end by its loop's bounds ([`CLICK`],
/// [`CLICK_CP`]) at the train's speed, and a click's sync has the next burst behind it.
pub(crate) fn lock(pulses: &[Pulse], from: usize, until: usize, cancel: &AtomicBool) -> Option<Vec<Train>> {
    let until = until.min(pulses.len());
    let mut i = from;
    while i < until {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Some(first) = train_burst(pulses, i, None) else {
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
            match train_burst(pulses, k + 2, Some(pilot_half)) {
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
/// as a click with no burst behind it, the end behind two bursts or more, the last one a loader
/// counts ([`BURST_MOST`]).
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
    // closing pair the recording shortened, which a loader fed it would wait on for a burst, but which
    // the saver wrote as the end. A lone burst stays no train: that is a ROM block's pilot and sync.
    if clicked {
        // So does a last burst of more halves than a loader counts: a ROM block's pilot behind a pair
        // of a click's length that parted it, whole as the ROM's leader takes it, and the block's sync,
        // whose bits read as a marker wherever a 0's pair comes out under the data loop's threshold.
        let counted = bursts.len() >= 2 && bursts[last].len() <= BURST_MOST;
        return counted.then(|| at(k)).flatten().into_iter().collect();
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

/// The order the marker is read in where more than one width reads whole, behind a train whose
/// bursts are of many counts: 6 bits first, then 5, then the rest ([`marker_order`]). The
/// constants nest (`11101` opens `111010`, which opens `1110100`), so a 6-bit marker reads whole at
/// 5 bits too and at 7 where the first data bit is 0, each framing the bytes a bit off; the block's
/// check decides between them ([`part`]). `76h` opens with `1Dh`'s five bits and `10`, so a 5-bit
/// tape whose data opens so reads whole at 7 too, two bits late. `CBh` opens with none of the
/// others, and the other 7-bit constants with none of the shorter ones.
const MARKER_ORDER: [Marker; 9] = [
    MARKERS[1], MARKERS[0], MARKERS[8], MARKERS[2], MARKERS[7], MARKERS[4], MARKERS[5], MARKERS[6],
    MARKERS[3],
];

/// [`MARKER_ORDER`] behind a train whose bursts are mostly of one count: the markers of 7 bits
/// first.
const ONE_COUNT_ORDER: [Marker; 9] = [
    MARKERS[2], MARKERS[7], MARKERS[4], MARKERS[5], MARKERS[6], MARKERS[3], MARKERS[1], MARKERS[0],
    MARKERS[8],
];

/// The order a clicking part's marker is read in, by its train: the 7-bit markers first where its
/// bursts are mostly of one count, more than half of them alike the one in front, else the 6-bit
/// one ([`ONE_COUNT_ORDER`], [`MARKER_ORDER`]).
///
/// Each loader that times every burst by one count compares a marker of 7 bits (`74h`, `78h`,
/// `7Ah`, `7Bh`), and each that walks a table of counts one of 6 or fewer, or `CBh`; their trains
/// are bursts all alike or none alike. MakeTZX picks the width from the train the same way, by how
/// many bursts are alike the one in front. Where the bits read whole at both widths and the check
/// holds under both, as a block a bit late does half the time, this is what decides.
fn marker_order(train: &Train) -> &'static [Marker] {
    // The first burst's first half can rise out of the pause in front with no edge of its own, and
    // that burst then reads one half short of the saver's count.
    let alike = (train.bursts.windows(2).enumerate())
        .filter(|(k, w)| w[0].len() == w[1].len() || *k == 0 && w[0].len() + 1 == w[1].len())
        .count();
    // A damaged block under the width its loader compares is far likelier than one under another,
    // which reads whole behind it wherever the data's first bit is 0.
    if 2 * alike > train.bursts.len() - 1 {
        &ONE_COUNT_ORDER
    } else {
        &MARKER_ORDER
    }
}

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
    /// The pairs of its bits read through asymmetric halves ([`Finding::Asymmetric`]), each by its
    /// longer half's first pulse and whether that half is the pair's first.
    asymmetric: Vec<(usize, bool)>,
    /// Its bits read near the threshold ([`Finding::NearThreshold`]).
    near: Vec<u32>,
    /// Whether a half-wave of it was read split where a lobe was lost ([`Finding::LostLobe`]).
    restored: bool,
}

impl Chunk {
    /// Its whole bytes, which its loader's check is over.
    fn whole(&self) -> &[u8] {
        &self.data[..self.data.len() - usize::from(self.used_bits < 8)]
    }

    /// Whether the loader's check holds over the whole bytes ([`check_holds`]). Bits behind them
    /// are never cut and never fail it: releases carry a few behind the bytes their loader checks.
    fn checked(&self) -> bool {
        check_holds(self.whole(), 0, TRAILING_MOST)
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
/// `expect` is the sub-block's length in bytes where the loader's table says it.
fn chunk_at(
    pulses: &[Pulse],
    at: usize,
    pilot_half: f64,
    scheme: &Scheme,
    expect: Option<usize>,
) -> Option<Chunk> {
    let speed = Speed(pilot_half / PILOT);
    // Whole pairs only: at a coarse sample rate the mid-sync's bits also read whole from a half-wave
    // into it, its loop's bounds being wide, and that framing puts the next sub-block's bits a half
    // out.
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
    Some(Chunk {
        data,
        used_bits,
        end,
        mid_sync,
        asymmetric: read.asymmetric,
        near: read.near,
        restored: false,
    })
}

/// What a part holds behind its marker, in order.
enum Piece {
    /// A block's or sub-block's bytes from pulse `at`, and the pause behind them in milliseconds
    /// where a ROM block follows inside the part.
    Bytes { at: usize, chunk: Chunk, pause: u16 },
    /// Bytes the saver wrote behind those its loader's code loads ([`first_call`]), from pulse `at`:
    /// no check covers them, and the loader is looking for the next train while they play.
    Trailing { at: usize, chunk: Chunk, pause: u16 },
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
#[allow(clippy::too_many_arguments)]
fn chain_from(
    pulses: &[Pulse],
    at: usize,
    first: Chunk,
    pilot_half: f64,
    scheme: &Scheme,
    cancel: &AtomicBool,
    walk: &mut Option<Walk>,
    behind: &Behind,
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
                    rom_between(pulses, end, pilot_half, cancel, behind)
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
/// next mid-sync. The ROM block is read as it would be anywhere.
fn rom_between(
    pulses: &[Pulse],
    end: usize,
    pilot_half: f64,
    cancel: &AtomicBool,
    behind: &Behind,
) -> Option<(u16, Reading, u16, Range<usize>, bool)> {
    // The ROM's leader is looked for no further than twice `RomTimings::PILOT_HEADER` pulses behind
    // the pause: a block that locks further on has no tone reaching back into it.
    let until = end + PAUSE_PULSES + 2 * usize::from(RomTimings::PILOT_HEADER);
    let b = behind
        .0
        .borrow_mut()
        .entry(end)
        .or_insert_with(|| next_block_by(pulses, end, until, None, &ROM, cancel))
        .clone()?;
    // The block is taken only whole under its checksum, a pause apart from the bytes in front and
    // from the mid-sync behind. Each pause is a pause as a player leaves it ([`PAUSE_PULSES`]).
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
    let ms = |t: f64| ms_of_tstates(t.max(0.0)).min(u64::from(u16::MAX)) as u16;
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
/// that spread once an eighth of the run is left off either end. A tone holds within the spread,
/// and beeps jump beyond it between two tones; only a sweep moves beyond it without a jump. A
/// beep's last half, where silence or a longer pulse follows, can come out just under the spread
/// longer than the rest and would make a stage of beeps a sweep. A sweep's middle lies further
/// apart than that by far, so its ends are not needed; the first is left off as the last is, since
/// it meets a silence too.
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
            let trim = run.len() / 8;
            let (lo, hi) = run[trim..run.len() - trim]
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
/// the saver's train from it. Each train and each lead-in is asked, as [`part`] goes on past one
/// whose marker does not read: false starts in front of a train are bursts behind end pairs, a
/// train to [`lock`] with no marker behind it.
pub(crate) fn heard(pulses: &[Pulse]) -> bool {
    let never = AtomicBool::new(false);
    let mut i = 0;
    while let Some(trains) = lock(pulses, i, pulses.len(), &never) {
        if trains
            .iter()
            .any(|t| !markers_at(pulses, t.end.end, t.pilot_half, &CLICKING, &MARKER_ORDER).is_empty())
        {
            return true;
        }
        i = trains[0].end.start.max(i + 1);
    }
    i = 0;
    while let Some(leads) = leads(pulses, i, pulses.len(), &never) {
        if leads.iter().any(|l| {
            SCHEMES
                .iter()
                .any(|s| !markers_at(pulses, l.tones.end, l.pilot_half, s, &[COMPOSITE_MARKER]).is_empty())
        }) {
            return true;
        }
        i = leads[0].tones.start.max(i + 1);
    }
    false
}

/// The next part from pulse `from` on whose train or lead-in starts before `until`, as one
/// reading of the group of blocks it is written as ([`Found`]); with `proven`, only a part whose
/// check holds, as a part found where no signature named the loader is taken. Where it reads none, the parts
/// it passed over whose marker read whole with bytes behind it, each a part whose check failed
/// ([`Heard`]): [`heard`] says it of the signal that holds one.
///
/// Whichever of a clicking train ([`lock`]) and a composite lead-in ([`leads`]) starts first is
/// read, as [`read_clicking`] or [`read_composite`] says; a lock that reads no part is passed over.
/// The group is named for the version the signal says ([`group_name`]) and numbered once the decode
/// is whole ([`name_parts`]).
pub(crate) fn part(
    pulses: &[Pulse],
    from: usize,
    until: usize,
    proven: bool,
    cancel: &AtomicBool,
    ahead: &Ahead,
) -> Result<Found, Heard> {
    // Where the next train and the next lead-in are looked for from. A train that reads no part moves
    // the first past its end pair, but not the second: a glitch of a click's length in a composite
    // lead-in frames the runs either side as a train ([`lock`]), and the lead-in starts where it does.
    let (mut i, mut j) = (from, from);
    // Where the signal that may hold the next part's stage starts ([`stage_of`]): behind whatever was
    // passed over. A train or a lead-in passed over, its marker and bytes with it, is a part that did
    // not read or proved nothing: sixteen of its bits alike run [`TONE_RUN`] at one pace, but are no tone.
    let mut front = from;
    // The parts passed over that were heard ([`Passed`]).
    let mut heard = Heard::default();
    let mut trains: Option<Vec<Train>> = None;
    let mut composite: Option<Vec<Lead>> = None;
    // Where a run of trains passed over starts, and where the last one's end pair ends.
    let mut false_starts: Option<(usize, usize)> = None;
    loop {
        if trains.as_ref().is_none_or(|t| t[0].lock() < i) {
            trains = lock(pulses, i, until, cancel);
        }
        if composite.as_ref().is_none_or(|l| l[0].lock() < j) {
            composite = leads(pulses, j, until, cancel);
        }
        let first = |t: &Option<Vec<Train>>| t.as_ref().map_or(usize::MAX, |t| t[0].lock());
        let lead = |l: &Option<Vec<Lead>>| l.as_ref().map_or(usize::MAX, |l| l[0].lock());
        if trains.is_none() && composite.is_none() {
            return Err(heard);
        }
        if first(&trains) <= lead(&composite) {
            let framings = trains.take().expect("a train");
            let lock = framings[0].lock();
            // Trains passed over, each but the first straight behind the end pair of the one in
            // front, and the part's train straight behind the last, are false starts its loader reads:
            // at each end pair it reads a marker, runs out on the burst behind and searches again.
            let behind = false_starts.filter(|&(_, end)| (end..=end + 1).contains(&lock)).map(|(at, _)| at);
            match read_clicking(pulses, &framings, front, proven, cancel, ahead) {
                Ok(mut found) => {
                    // They are kept as raw signal in front of the part ([`Reading::stage`]), since as
                    // a pause they would play as silence, which its search does not take as it takes
                    // them.
                    if let Some(at) = behind {
                        found.reading.stage = Some(found.reading.stage.map_or(at, |s| s.min(at)));
                    }
                    return Ok(found);
                }
                Err(passed) => front = passed.behind(front, &mut heard),
            }
            false_starts = Some((behind.unwrap_or(lock), framings[0].end.end));
            i = framings[0].end.start.max(i + 1);
            j = j.max(lock);
        } else {
            false_starts = None;
            let framings = composite.take().expect("a lead-in");
            match read_composite(pulses, &framings, front, proven, cancel, ahead.walk.as_ref(), &ahead.behind)
            {
                Ok(reading) => return Ok(Found { reading, clicked: false }),
                Err(passed) => front = passed.behind(front, &mut heard),
            }
            j = framings[0].tones.start.max(j + 1);
            i = i.max(j);
        }
    }
}

/// A part [`part`] read, and whether it lies behind a train whose end is a pair of a click's
/// length ([`Train::clicked`]), as [`Heard`] says of the parts passed over.
pub(crate) struct Found {
    pub reading: Reading,
    pub clicked: bool,
}

/// The parts [`part`] passed over whose marker read whole with bytes behind it, their checks
/// failing: how far the signal holds one.
///
/// Those behind a train whose end is a pair of a click's length ([`Train::clicked`]) are kept
/// apart: a ROM block whose pilot holds a pair its sync loop takes as more pilot, with a burst's
/// count behind it, is such a train too, its own sync pair the end.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Heard {
    /// The pulse after the last one behind a train's end pair inside its loop's bounds or behind
    /// a composite lead-in's tones.
    pub to: Option<usize>,
    /// The pulse after the last one behind a train whose end is a pair of a click's length.
    pub clicked_to: Option<usize>,
}

/// What a reader read of a part it passed over: the pulse after it, whether a marker read whole
/// with bytes behind it, which is a part whose check failed ([`heard`]), not signal that only
/// looked like a train or a lead-in, and whether its train's end is a pair of a click's length
/// ([`Train::clicked`]).
struct Passed {
    end: usize,
    heard: bool,
    clicked: bool,
}

impl Passed {
    /// `front`, where the next part's stage may start, with this part passed over too; `heard`
    /// takes it in where it was heard.
    fn behind(&self, front: usize, heard: &mut Heard) -> usize {
        if self.heard {
            let to = if self.clicked { &mut heard.clicked_to } else { &mut heard.to };
            *to = (*to).max(Some(self.end));
        }
        front.max(self.end)
    }
}

/// The clicking part behind one of `framings` of a train; where no marker reads whole or no byte
/// follows, or with `proven` where the part proves nothing, what was read of it.
///
/// Each framing of the train ([`lock`]) and each marker that reads whole behind its end pair
/// ([`markers_at`]) frames the first block's bytes a bit or a half-wave apart, and the sub-blocks
/// are read on from there ([`chain_from`]); [`clicking_choice`] picks the one that is the tape's.
/// The signal from `from` to the train is where a stage would lie ([`stage_of`]).
fn read_clicking(
    pulses: &[Pulse],
    framings: &[Train],
    from: usize,
    proven: bool,
    cancel: &AtomicBool,
    ahead: &Ahead,
) -> Result<Found, Passed> {
    let scheme = &CLICKING;
    let train_end = framings.iter().map(|t| t.end.end).max().expect("a framing");
    // A one-count loader counts every burst behind a click by one `LD H,n` and loads every part of
    // its program through one routine, so a framing whose last burst does not hold `ahead.count`
    // ([`count_from`]), the halves the program's last clicking part was read with, is none its loader takes.
    let holds = |t: &Train| t.bursts.len() >= 2 && t.bursts.last().map(ExactSizeIterator::len) == ahead.count;
    let framings: Vec<&Train> = if framings.iter().any(holds) {
        // The others lie a half either side of the one that holds it, at odd counts, and are not tried
        // even where it reads nothing: a count is carried only from a part whose check held, so it is
        // the loader's.
        framings.iter().filter(|t| holds(t)).collect()
    } else {
        // Where none holds it, as behind a table of counts or another loader, all are tried; the
        // loaders' counts are even, so a framing a half off never holds another part's by chance.
        framings.iter().collect()
    };
    // Where `ahead.marker`, the one the program's last clicking part was read with
    // ([`marker_from`]), reads whole behind one of the framings left, no other is read: the loader
    // compares the same marker for every part.
    let carried = ahead.marker.filter(|&m| {
        framings.iter().any(|t| !markers_at(pulses, t.end.end, t.pilot_half, scheme, &[m]).is_empty())
    });
    let Choice { train, mut marker, marker_end, mut pieces, checked, own } =
        clicking_choice(pulses, &framings, carried, scheme, cancel, &ahead.behind).ok_or(Passed {
            end: train_end,
            heard: false,
            clicked: false,
        })?;
    let mut checked = checked;
    let mut marker_end = marker_end;
    // Where the check fails under the one chosen, [`restore_lobe`] reads the part again, behind the
    // same framing and under any marker it allows: the markers nest, so a lost bit can put the bytes
    // in front of it back in step under a narrower one, which a whole first sub-block then chose.
    if !checked {
        if let Some((restored, (m, end))) = restore_lobe(pulses, &pieces, train, |split| {
            // The split pulses lie at other places from the first split on, all behind the marker. The
            // check must come out clean at the end of the bytes: on a part that fails for another
            // reason, each place it may come out clean is one more chance in 256 that a split makes it hold.
            clicking_choice(split, &framings, carried, scheme, cancel, &Behind::default())
                .filter(|c| c.checked && part_check(&c.pieces, 0) && c.train.end.end == train.end.end)
                .map(|c| (c.pieces, (c.marker, c.marker_end)))
        }) {
            pieces = restored;
            (marker, marker_end) = (m, end);
            checked = true;
        }
    }
    if proven && !checked && !own {
        let end = pieces_end(&pieces).unwrap_or(marker_end);
        return Err(Passed { end, heard: true, clicked: train.clicked(pulses) });
    }
    let chains = pieces.iter().filter(|p| matches!(p, Piece::Bytes { .. })).count() > 1;
    let lock = train.lock();
    let stage = stage_of(&pulses[from.min(lock)..lock], train.pilot_half);
    // The version is 3 where tone runs lie in front ([`stage_of`]), 2 where a block chains, 1
    // otherwise.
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
    // A framing with an odd count is chosen only where no other framing reads, and then said to fail
    // on every block.
    let check = if train.even() { Check::Each { part: checked } } else { Check::One(false) };
    let mut reading = written(blocks, pieces, scheme, check, lock, train.pilot_half);
    reading.stage = stage.map(|(_, at)| from.min(lock) + at);
    Ok(Found { reading, clicked: train.clicked(pulses) })
}

/// What a clicking part is read as under one framing of its train and one marker
/// ([`read_clicking`]).
struct Choice<'t> {
    train: &'t Train,
    marker: Marker,
    /// The pulse after the marker's bits.
    marker_end: usize,
    pieces: Vec<Piece>,
    /// Whether the part's check holds ([`part_check`]).
    checked: bool,
    /// Whether the first block's own check holds.
    own: bool,
}

/// The framing and marker a clicking part is read under, of `framings`, and of the markers
/// `carried` alone where it is given ([`read_clicking`]).
fn clicking_choice<'t>(
    pulses: &[Pulse],
    framings: &[&'t Train],
    carried: Option<Marker>,
    scheme: &Scheme,
    cancel: &AtomicBool,
    behind: &Behind,
) -> Option<Choice<'t>> {
    // Each framing and marker that reads: the train, the marker and where its bits end, the
    // pieces behind it, and whether the part's check holds over them, whether the first block's
    // own does, and whether its bytes before a mid-sync are whole; in their order.
    let mut candidates = Vec::new();
    for &train in framings {
        // The markers nest, so another width reads whole wherever the data's first bit allows, and a
        // check that fails under both, or holds under both as a block a bit off does half the time,
        // would leave the width to the train's order.
        let order = carried.as_ref().map_or_else(|| marker_order(train), std::slice::from_ref);
        for (marker, after) in markers_at(pulses, train.end.end, train.pilot_half, scheme, order) {
            if let Some(first) = chunk_at(pulses, after, train.pilot_half, scheme, None) {
                let whole = first.mid_sync.is_some() && first.used_bits == 8;
                let mut pieces =
                    chain_from(pulses, after, first, train.pilot_half, scheme, cancel, &mut None, behind);
                first_call(pulses, after, &mut pieces, train.pilot_half, scheme);
                // A framing no loader takes proves nothing, whatever its check says.
                let own = matches!(&pieces[0], Piece::Bytes { chunk, .. } if chunk.checked()) && train.even();
                // A framing whose last burst holds an odd count ([`Train::even`]) is an end pair framed
                // a half off or a burst that lost a half; its marker can still read whole, and a check
                // over bytes a bit off holds about half the time, so its check counts as failing.
                let checked = part_check(&pieces, TRAILING_MOST) && train.even();
                candidates.push((train, marker, after, pieces, (checked, own, whole)));
            }
        }
    }
    // The tape's is the one under which the part's check holds ([`part_check`]); failing every
    // check, the one whose first block's bytes before a mid-sync are whole; then the first in the
    // train's order ([`marker_order`]).
    let (train, marker, marker_end, pieces, (checked, own, _)) =
        candidates.into_iter().enumerate().max_by_key(|(n, (.., key))| (*key, usize::MAX - n))?.1;
    Some(Choice { train, marker, marker_end, pieces, checked, own })
}

/// The pieces of a part whose check fails, read again with every half-wave split that is too long
/// to be one half, where that makes the check hold; `read` reads the part from the pulses split,
/// the pieces where its check holds and what else it read them under.
///
/// A lobe the signal loses takes its two edges with it, and the three half-waves around it merge
/// into one: a whole bit and a half of the bit beside it, which the bit loop pairs with the other
/// half into one bit, so the part reads one bit short from there and its check fails. A Spectrum
/// fed the recording loses the bit as the bit loop does, so this reads what the saver wrote, not
/// what the loader would have read.
fn restore_lobe<T>(
    pulses: &[Pulse],
    pieces: &[Piece],
    train: &Train,
    read: impl Fn(&[Pulse]) -> Option<(Vec<Piece>, T)>,
) -> Option<(Vec<Piece>, T)> {
    let speed = Speed(train.pilot_half / PILOT);
    let (zero, one) = (speed.of(CLICKING.zero), speed.of(CLICKING.one));
    let kind = |t: f64| if (t - zero).abs() <= (t - one).abs() { zero } else { one };
    // The three halves pulse `p` merged, the first of its pair or not.
    let halves = |p: usize, first: bool| -> Option<[f64; 3]> {
        let t = pulses[p].tstates;
        // The merged half's partner: the half behind where it begins the pair, in front where it ends it.
        let ends_a_bit = !first;
        let partner = if ends_a_bit { p.checked_sub(1) } else { Some(p + 1) };
        let side = kind(partner.and_then(|k| pulses.get(k))?.tstates);
        // The bit merged into it is whichever kind's two halves, with the half of the kind its
        // partner is, sum nearest its length, within a 0 half of it; it is split into those three
        // halves, each in proportion.
        let bit = [zero, one]
            .into_iter()
            .map(|b| (b, (side + 2.0 * b - t).abs()))
            .filter(|&(_, off)| off <= zero)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(b, _)| b)?;
        // With the pair's first half, the merged half ends the bit that half begins and holds a whole
        // bit behind it; with its second, it holds a whole bit and begins the bit that half ends.
        Some(if ends_a_bit { [side, bit, bit] } else { [bit, bit, side] })
    };
    // Such a half is longer than any one half the saver writes: over a 1's half by more than half a
    // 0's, midway to the shortest merge, three 0 halves.
    let longest = one + zero / 2.0;
    let splits: Vec<(usize, [f64; 3])> = pieces
        .iter()
        .filter_map(|p| match p {
            Piece::Bytes { at, chunk, .. } => Some((*at, chunk.end)),
            _ => None,
        })
        // The bit loop takes the halves of a block of data in pairs from its first, so a half's
        // place in its pair is where it lies from there.
        .flat_map(|(at, end)| (at..end.min(pulses.len())).map(move |p| (p, (p - at) % 2 == 0)))
        .filter(|&(p, _)| pulses[p].tstates > longest)
        .filter_map(|(p, first)| Some((p, halves(p, first)?)))
        .collect();
    if splits.is_empty() {
        return None;
    }
    // Every such half of the part's blocks of data is split at once and the part read again, once
    // under each marker that reads whole: about one chance in 256 for each that the check holds by
    // chance. So it counts only clean at the bytes' end ([`read_clicking`]), and the merge ranks it lower.
    let (mut found, with) = read(&split_at(pulses, &splits))?;
    for &(p, _) in &splits {
        for piece in &mut found {
            piece.unsplit(p);
        }
    }
    Some((found, with))
}

/// `pulses` with each pulse `p` of `splits`, in order, split into three of its halves in
/// proportion, its length kept.
fn split_at(pulses: &[Pulse], splits: &[(usize, [f64; 3])]) -> Vec<Pulse> {
    let mut out = Vec::with_capacity(pulses.len() + 2 * splits.len());
    let mut from = 0;
    for &(p, halves) in splits {
        let whole = pulses[p];
        let sum: f64 = halves.iter().sum();
        let next_start = pulses.get(p + 1).map_or(whole.start + 1.0, |q| q.start);
        out.extend_from_slice(&pulses[from..p]);
        let mut done = 0.0;
        for h in halves {
            let share = h / sum;
            out.push(Pulse {
                tstates: whole.tstates * share,
                start: whole.start + (next_start - whole.start) * done,
                quiet: whole.quiet,
            });
            done += share;
        }
        from = p + 1;
    }
    out.extend_from_slice(&pulses[from..]);
    out
}

/// Where pulse `i` of pulses whose pulse `p` was split into three ([`split_at`]) lies in the
/// pulses as they are: a pulse inside the split one is the one behind it.
fn unsplit(i: usize, p: usize) -> usize {
    match i {
        _ if i <= p => i,
        _ if i <= p + 2 => p + 1,
        _ => i - 2,
    }
}

impl Piece {
    /// The piece read from pulses whose pulse `p` was split into three, in the pulses as they are,
    /// a block of data holding `p` said to be read split.
    fn unsplit(&mut self, p: usize) {
        let range = |r: &mut Range<usize>| *r = unsplit(r.start, p)..unsplit(r.end, p);
        match self {
            Piece::Bytes { at, chunk, .. } => {
                chunk.restored |= (*at..chunk.end).contains(&p);
                *at = unsplit(*at, p);
                chunk.end = unsplit(chunk.end, p);
                chunk.mid_sync.as_mut().map(range);
                for (k, _) in &mut chunk.asymmetric {
                    *k = unsplit(*k, p);
                }
            }
            Piece::Trailing { at, chunk, .. } => {
                *at = unsplit(*at, p);
                chunk.end = unsplit(chunk.end, p);
            }
            Piece::MidSync { pulses, .. } => range(pulses),
            Piece::Rom { reading, .. } => {
                let range = |r: &mut Range<usize>| *r = unsplit(r.start, p)..unsplit(r.end, p);
                for (_, r) in &mut reading.blocks {
                    range(r);
                }
                reading.lock = unsplit(reading.lock, p);
                reading.end = unsplit(reading.end, p);
                reading.bits_end = unsplit(reading.bits_end, p);
                reading.stage = reading.stage.map(|s| unsplit(s, p));
            }
        }
    }
}

/// Whether a part's check holds over its `pieces`: over the whole bytes of all its blocks of data,
/// one parity carried from the first to the last as its loader keeps it ([`check_holds`]). A ROM block
/// between two of them is loaded by the ROM, under its own checksum.
///
/// The bytes a saver wrote past those its loader checks lie in the last block of data: the bytes
/// behind a mid-sync are a sub-block the loader asked for. So the check comes out clean inside
/// that block, and a chain cut a byte or two into its last sub-block fails it. `trailing` is the
/// most whole bytes taken to lie behind those checked ([`TRAILING_MOST`], or none).
fn part_check(pieces: &[Piece], trailing: usize) -> bool {
    let blocks: Vec<&[u8]> = pieces
        .iter()
        .filter_map(|p| match p {
            Piece::Bytes { chunk, .. } => Some(chunk.whole()),
            _ => None,
        })
        .collect();
    let in_front = blocks.split_last().map_or(0, |(_, front)| front.iter().map(|b| b.len()).sum());
    check_holds(&blocks.concat(), in_front, trailing)
}

/// The bytes on tape of the first part of a program SpeedLock 1 loads, its check byte included.
///
/// The loader's first call is `LD IX,8000h; LD DE,0014h`, into a copy of `LD-BYTES` whose loop
/// stores a byte and counts `DE` down for each it reads, and takes the byte it reads when `DE`
/// runs out as the check: 20 bytes and the check byte. Read off releases' loaders, decrypted in
/// memory, since their BASIC block carries them under an `LD A,R` key, each by its `LD IX`, `LD DE`
/// and `CALL` list. The calls behind the first are each game's own, and so is the marker, `1Dh` at
/// 5 bits or `3Ah` at 6.
pub const FIRST_CALL: usize = 21;

/// The 20 bytes the first call loads ([`FIRST_CALL`]): code of SpeedLock 1's own, the same on every
/// release, so the block that opens with them is the first call's.
pub const FIRST_CALL_CODE: [u8; FIRST_CALL - 1] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0x2A, 0x5D, 0x5C, 0x7E, 0xCD, 0x7D, 0x00, 0xD0, 0xCD, 0x74, 0x00, 0x18, 0xF7,
    0xFF, 0xFF, 0xFF,
];

/// The first block of a clicking part, `pieces` read from pulse `at`, ended where SpeedLock 1's
/// first call ends it ([`FIRST_CALL`]) where it is that call's block.
///
/// It is where the block opens with the call's code ([`FIRST_CALL_CODE`]) and runs on past the
/// check byte, and the check holds there; the bytes behind are then [`Piece::Trailing`]. Releases
/// carry bytes the saver wrote behind the part, 7 or 32, which the loader never reads: it is
/// looking for the next train while they play. Taken into the block they leave its check failing
/// on bytes no check covers ([`TRAILING_MOST`]), an intact part read as broken. Where the check
/// does not hold over the 21, the block is left as read, a damaged first part.
fn first_call(pulses: &[Pulse], at: usize, pieces: &mut Vec<Piece>, pilot_half: f64, scheme: &Scheme) {
    let Some(Piece::Bytes { chunk, .. }) = pieces.first() else { return };
    let whole = chunk.whole();
    // The code is asked for, not only the check: a later part read as the first, where a damaged
    // one in front stayed raw signal, can open with 21 bytes of `00`, whose check holds.
    if chunk.mid_sync.is_some()
        || whole.len() <= FIRST_CALL
        || whole[..FIRST_CALL - 1] != FIRST_CALL_CODE
        || !proof::xor_ok(&whole[..FIRST_CALL])
    {
        return;
    }
    // The pulse the 21 bytes end at, read again as the loader reads them: the chunk goes on
    // behind them with no gap.
    let head = read_asked(pulses, at, FIRST_CALL, true, pilot_half, scheme);
    if head.bytes[..] != whole[..FIRST_CALL] {
        return;
    }
    let Piece::Bytes { chunk, pause, .. } = pieces.remove(0) else { return };
    let split = 8 * FIRST_CALL as u32;
    let (asymmetric, asymmetric_behind) = chunk.asymmetric.iter().partition(|(p, _)| *p < head.end);
    let (near, near_behind): (Vec<u32>, Vec<u32>) = chunk.near.iter().partition(|&&b| b < split);
    let first = Chunk {
        data: chunk.data[..FIRST_CALL].to_vec(),
        used_bits: 8,
        end: head.end,
        mid_sync: None,
        asymmetric,
        near,
        restored: false,
    };
    let behind = Chunk {
        data: chunk.data[FIRST_CALL..].to_vec(),
        used_bits: chunk.used_bits,
        end: chunk.end,
        mid_sync: None,
        asymmetric: asymmetric_behind,
        near: near_behind.into_iter().map(|b| b - split).collect(),
        restored: false,
    };
    pieces.insert(0, Piece::Bytes { at, chunk: first, pause: 0 });
    pieces.insert(1, Piece::Trailing { at: head.end, chunk: behind, pause });
}

/// The most whole bytes a block or part holds behind the last of them its loader's check is clean
/// at: the bytes its saver writes past those the loader loads and checks.
///
/// The loader loads as many bytes as its code or table says and checks those; releases carry a
/// byte or two more, and a few bits, behind them. MakeTZX takes a SpeedLock block as checking out
/// where its XOR came out clean less than three bytes before its end.
pub const TRAILING_MOST: usize = 2;

/// Whether a SpeedLock loader's check holds over `whole`, a block's or a part's whole bytes: their
/// XOR comes out 0 at their end, or at most `trailing` bytes before it ([`TRAILING_MOST`]), past
/// the first `in_front` bytes.
fn check_holds(whole: &[u8], in_front: usize, trailing: usize) -> bool {
    let mut x = 0;
    let mut clean = None;
    for (k, &b) in whole.iter().enumerate() {
        x ^= b;
        if x == 0 {
            clean = Some(k + 1);
        }
    }
    clean.is_some_and(|n| n > in_front && whole.len() - n <= trailing)
}

/// The composite part behind one of `framings` of a lead-in; where no marker reads whole or no
/// byte follows, or with `proven` where the part's check fails, what was read of it.
///
/// The bytes are read at both speeds ([`SCHEMES`]) with the marker ([`COMPOSITE_MARKER`]), and
/// `walk` is the table the part's Block 1 gave ([`chain_from`]). The signal from `from` to the
/// lead-in is where a stage would lie ([`stage_of`]).
fn read_composite(
    pulses: &[Pulse],
    framings: &[Lead],
    from: usize,
    proven: bool,
    cancel: &AtomicBool,
    walk: Option<&Walk>,
    behind: &Behind,
) -> Result<Reading, Passed> {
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
        // The bytes are read at both speeds: SpeedLock 6 and 7's bits run the slow scheme's loop out at
        // the first 1, but 4 and 5's read the same bytes by 6 and 7's loop.
        for scheme in &SCHEMES {
            let markers = markers_at(pulses, lead.tones.end, lead.pilot_half, scheme, &[COMPOSITE_MARKER]);
            let Some(&(_, marker_end)) = markers.first() else { continue };
            let mut walk = walk.cloned();
            let expect = walk.as_ref().and_then(Walk::expect);
            let Some(first) = chunk_at(pulses, marker_end, lead.pilot_half, scheme, expect) else { continue };
            let pieces =
                chain_from(pulses, marker_end, first, lead.pilot_half, scheme, cancel, &mut walk, behind);
            let chunks = || {
                pieces.iter().filter_map(|p| match p {
                    Piece::Bytes { at, chunk, .. } => Some((*at, chunk)),
                    _ => None,
                })
            };
            // The check is one parity byte at the end of the last sub-block over all of them.
            let checked = part_check(&pieces, TRAILING_MOST);
            let off = chunks().map(|(at, c)| c.off(pulses, at, scheme, speed)).sum::<f64>();
            candidates.push(Candidate { lead, scheme, marker_end, pieces, checked, off, walk });
        }
    }
    // The reading prevails whose check holds, then whose bits lie nearest the length its own saver
    // writes them at, as [`Loader::schemes`] readings are weighed; a tie goes to the earlier.
    let tones_end = framings.iter().map(|l| l.tones.end).max().expect("a framing");
    let best = candidates
        .into_iter()
        .reduce(|a, b| {
            let better = (b.checked && !a.checked) || (b.checked == a.checked && b.off < a.off);
            if better {
                b
            } else {
                a
            }
        })
        .ok_or(Passed { end: tones_end, heard: false, clicked: false })?;
    if proven && !best.checked {
        let end = pieces_end(&best.pieces).unwrap_or(best.marker_end);
        return Err(Passed { end, heard: true, clicked: false });
    }
    let Candidate { lead, scheme, marker_end, pieces, checked, walk, .. } = best;
    let lock = lead.lock();
    let stage = stage_of(&pulses[from.min(lock)..lock], lead.pilot_half);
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
    let slow = std::ptr::eq(scheme, &SCHEMES[0]);
    let version = match (slow, stage) {
        // At 1 to 5's speed the version is 5 where Block 1 or `walk` carries a table ([`Walk::of`]).
        (true, _) if own.is_some() || walk.is_some() => 5,
        // And 4 for a Block 1 that carries none (4's loader walks none) and proves itself.
        (true, _) if data.len() == 1 && checked => 4,
        // A later part no Block 1 read ahead of is told by the stage in front ([`stage_of`]), 5 behind
        // one tone or sweeping tones, else 4, and so is a block whose check fails: bytes cut short or
        // read wrong carry no table where the loader's do.
        (true, Some((Stage::Tone | Stage::Waves, _))) => 5,
        (true, _) => 4,
        // At 6 and 7's speed it is 6 behind a stage, 7 behind none.
        (false, Some(_)) => 6,
        (false, None) => 7,
    };
    // The group's name carries the keys ([`keyed_name`]): a one-block part's own where a key fits its
    // bytes as Block 1's, else the walk's.
    let keys = own.or(walk).map(|w| w.keys().to_vec()).unwrap_or_default();
    let mut blocks = vec![(Body::GroupStart { name: keyed_name(version, 0, &keys) }, lock..lock)];
    blocks.extend(lead_blocks(pulses, lead));
    blocks.push((marker_block(COMPOSITE_MARKER, scheme), lead.tones.end..marker_end));
    let mut reading = written(blocks, pieces, scheme, Check::One(checked), lock, lead.pilot_half);
    reading.stage = stage.map(|(_, at)| from.min(lock) + at);
    Ok(reading)
}

/// The pulse after the last of `pieces`, where there is one.
fn pieces_end(pieces: &[Piece]) -> Option<usize> {
    pieces.last().map(|p| match p {
        Piece::Bytes { chunk, .. } | Piece::Trailing { chunk, .. } => chunk.end,
        Piece::MidSync { pulses, .. } => pulses.end,
        Piece::Rom { reading, .. } => reading.end,
    })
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

/// What a part's check says of its blocks of data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Check {
    /// A composite part's: one check over them all, which holds or fails for every one and is said
    /// to fail on the last.
    One(bool),
    /// A clicking part's: its loader's one check over them all where that holds, and otherwise each
    /// block's own, over its whole bytes alone, as a release whose every block carries a parity
    /// byte of its own holds under both.
    Each { part: bool },
}

/// The reading of a part whose group start, train or lead-in and marker are `blocks`, `pieces`
/// behind them: each block of data Pure Data at `scheme`'s nominals, read by SpeedLock with its
/// check, each mid-sync a Pulse Sequence, each ROM block as the ROM read it, then the group's end.
/// `check` is what the part's check says of each ([`Check`]).
fn written(
    mut blocks: Vec<(Body, Range<usize>)>,
    pieces: Vec<Piece>,
    scheme: &'static Scheme,
    check: Check,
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
                let checked = match check {
                    Check::One(holds) => holds,
                    Check::Each { part } => part || chunk.checked(),
                };
                findings.push(Finding::ReadBy { block, loader: Loader::SpeedLock, checked: Some(checked) });
                if !checked && (matches!(check, Check::Each { .. }) || Some(n) == last_bytes) {
                    findings.push(Finding::BadChecksum { block });
                }
                if !chunk.asymmetric.is_empty() {
                    findings.push(Finding::Asymmetric {
                        block,
                        bits: chunk.asymmetric.len(),
                        disputed: false,
                    });
                }
                if !chunk.near.is_empty() {
                    findings.push(Finding::NearThreshold { block, bits: chunk.near, disputed: false });
                }
                if chunk.restored {
                    findings.push(Finding::LostLobe { block, checksum: false, disputed: false });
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
            Piece::Trailing { at, chunk, pause } => {
                findings.push(Finding::ReadBy { block, loader: Loader::SpeedLock, checked: None });
                if !chunk.near.is_empty() {
                    findings.push(Finding::NearThreshold { block, bits: chunk.near, disputed: false });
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
        bits_from: lock,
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

/// Of the versions of one kind of part, the one a program is named for where its parts say more
/// than one, as a rank: the clicking parts' (1 to 3) and the composite parts' at each speed (4 and
/// 5, 6 and 7) are three kinds, and within each the version a stage, a chain or a table names
/// prevails, 3 over 2 over 1, 5 over 4, 6 over 7.
fn prevails(version: u8) -> (u8, u8) {
    match version {
        1..=3 => (0, version),
        4 | 5 => (1, version),
        6 => (2, 1),
        _ => (2, 0),
    }
}

/// Names the parts of a decode, `blocks`: every group [`part`] wrote, numbered in order from 1
/// across the tape as Taper numbers them, and those of one kind in one program all of one version
/// ([`prevails`]), each keeping its keys. A program runs from one ROM header ([`Proof::Header`])
/// to the next: its parts load by one loader, and a release's loader that chains a block, plays a
/// stage or walks a table is the same loader in front of its blocks that do none of it. A tape of
/// several programs (a compilation, or a side whose 48K and 128K programs load apart) may carry
/// as many versions. Of the composite parts at 1 to 5's speed, a Block 1 that read (a part of one
/// block of data whose check held, as the decode says in `findings`) names its program by the
/// table it carries or not ([`read_composite`]), over what a later part's stage says; one whose
/// check failed names it no more than any other part does.
pub(crate) fn name_parts(blocks: &mut [Block], findings: &[Finding]) {
    let split = |b: &Block| match &b.body {
        Body::GroupStart { name } => split_group_name(name).map(|(v, _, keys)| (v, keys.to_string())),
        _ => None,
    };
    let programs: Vec<usize> = blocks
        .iter()
        .scan(0, |program, b| {
            *program += usize::from(proof::standard(b).is_some_and(|d| proof::of(d) == Proof::Header));
            Some(*program)
        })
        .collect();
    let held = |k: usize| {
        findings.iter().any(|f| match f {
            Finding::ReadBy { block, loader: Loader::SpeedLock, checked } => {
                *block == k && *checked == Some(true)
            }
            _ => false,
        })
    };
    // Each part's program, version and whether it holds one block of data and that block's check held.
    let versions: Vec<(usize, u8, bool)> = blocks
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            let (v, _) = split(b)?;
            let data: Vec<usize> = (i + 1..blocks.len())
                .take_while(|&k| !matches!(blocks[k].body, Body::GroupEnd))
                .filter(|&k| matches!(blocks[k].body, Body::PureData { .. }))
                .collect();
            Some((programs[i], v, matches!(data[..], [k] if held(k))))
        })
        .collect();
    let top = |program: usize, kind: u8| {
        let of = |block_1: bool| {
            versions
                .iter()
                .filter(|&&(p, v, one)| p == program && prevails(v).0 == kind && (one || !block_1))
                .map(|&(_, v, _)| v)
                .max_by_key(|&v| prevails(v).1)
        };
        if kind == prevails(4).0 {
            of(true).or_else(|| of(false))
        } else {
            of(false)
        }
    };
    let mut number = 0;
    for (b, &program) in blocks.iter_mut().zip(&programs) {
        if let Some((v, keys)) = split(b) {
            number += 1;
            let v = top(program, prevails(v).0).unwrap_or(v);
            b.body = Body::GroupStart { name: format!("{}{keys}", group_name(v, number)) };
        }
    }
}
