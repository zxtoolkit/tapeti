// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The loaders a tape loads with: the ROM's, and each custom loader whose blocks the decoder
//! reads, as a timing scheme ([`Scheme`]) and what in its BASIC loader names it.
//!
//! The ROM loads a tape's first blocks, and a custom loader's BASIC program carries its name or
//! its own code. So the decoder reads standard blocks until one carries a loader's signature
//! ([`recognise`]), then reads each pilot both ways, by that loader's scheme and by the ROM's,
//! keeping the reading that ranks higher ([`crate::entry::decode_pulses`]). Most loaders' blocks
//! carry no check the decoder can make and rank below any standard block whose checksum holds
//! ([`crate::proof::standard`]); a loader whose blocks end in the ROM's checksum, as Paul Owens'
//! do, ranks by it as standard blocks do ([`Scheme::checksum`], `crate::combine`).

pub mod biturbo;
pub mod bleepload;
pub mod dinaload;
pub mod edge;
pub mod softlock;
pub mod speedlock;
pub mod zeta;

use crate::framing::{Scheme, LEADER_PAIRS, ROM};
use tapeti_core::types::Body;

/// A loader the decoder reads blocks by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loader {
    /// The 48K ROM's `LD-BYTES`: standard blocks.
    Rom,
    /// The Alkatraz Protection System's turbo loader.
    Alkatraz,
    /// The Paul Owens Protection System's turbo loader.
    PaulOwens,
    /// Power-Load's turbo loader, in either of its releases' speeds.
    PowerLoad,
    /// The Search Loader, which Activision's releases, Gremlin's and Hewson's load with: one stream
    /// behind one pilot, the loader printing as it loads.
    SearchLoader,
    /// The Injectaload Loading System's turbo loader.
    Injectaload,
    /// The Excelerator Loader: Injectaload's routine with other border colours.
    Excelerator,
    /// SpeedLock, whose blocks come behind a clicking train (versions 1 to 3) or a composite
    /// lead-in and its tones (4 to 7), a marker in place of a flag byte, and may chain sub-blocks
    /// behind mid-syncs; read by its own reader ([`speedlock`]).
    SpeedLock,
    /// BleepLoad, Firebird's loader: ROM-timed sub-blocks behind a leader of 100 pairs, each at a
    /// length its loader's code sets, in groups ([`bleepload`]).
    Bleepload,
    /// ZetaLoad, Ramsoft's loader: two blocks behind a leader of 32 pairs, each a five-bit flag at
    /// the ROM's speed and bytes at twice it, the second walking a table of stretches behind
    /// seven-bit flags to a check byte, read by its own reader ([`zeta`]); then the game's own
    /// turbo blocks at the same speed behind the ROM's pilot ([`ZETA_BODY`]).
    Zeta,
    /// Softlock: one stream behind one pilot, a first block and then sub-blocks each behind four
    /// bytes that say where it goes and how long it is, as a walk the first block carries reads
    /// them ([`softlock::Walk`]), the bits least significant first ([`SOFTLOCK`]).
    Softlock,
    /// Biturbo, G.B. Max's loader of the Italian tape magazines: each program a part header whose
    /// code calls one of two routines for each block of the part ([`BITURBO`]).
    Biturbo,
    /// Dinaload, and Poliload, the same routine: Dinamic's loaders, ROM-timed sub-blocks behind a
    /// leader of one pair, each at the length the loader's code asks ([`DINALOAD`], [`dinaload`]).
    Dinaload,
    /// Edge, The Edge's loader: two blocks behind a leader of 60 pairs, at the lengths its
    /// routine's table gives, no flag and the parity byte last ([`EDGE`], [`edge`]).
    Edge,
    /// G.B. Max's loader of the plain kind, as TOSEC tags the tapes that carry it: the ROM's
    /// `LD-BYTES` copied to `FF4D` with a quicker edge routine and its own bit loop ([`GB_MAX`]),
    /// not Biturbo's routines.
    GbMax,
}

impl Loader {
    /// Every loader, the ROM's first.
    pub const ALL: [Loader; 15] = [
        Loader::Rom,
        Loader::Alkatraz,
        Loader::PaulOwens,
        Loader::PowerLoad,
        Loader::SearchLoader,
        Loader::Injectaload,
        Loader::Excelerator,
        Loader::SpeedLock,
        Loader::Bleepload,
        Loader::Zeta,
        Loader::Softlock,
        Loader::Biturbo,
        Loader::Dinaload,
        Loader::Edge,
        Loader::GbMax,
    ];

    /// The schemes its blocks are read by: one for most loaders, one for each speed where the
    /// releases of one loader read at more than one and nothing ahead of the blocks says which.
    pub fn schemes(self) -> &'static [Scheme] {
        match self {
            Loader::Rom => std::slice::from_ref(&ROM),
            Loader::Alkatraz => std::slice::from_ref(&ALKATRAZ),
            Loader::PaulOwens => std::slice::from_ref(&PAUL_OWENS),
            Loader::PowerLoad => &POWER_LOAD,
            Loader::SearchLoader => std::slice::from_ref(&SEARCH_LOADER),
            Loader::Injectaload => std::slice::from_ref(&INJECTALOAD),
            Loader::Excelerator => std::slice::from_ref(&EXCELERATOR),
            Loader::SpeedLock => &speedlock::SCHEMES,
            Loader::Bleepload => std::slice::from_ref(&BLEEPLOAD),
            Loader::Zeta => std::slice::from_ref(&ZETA_BODY),
            Loader::Softlock => &SOFTLOCK,
            Loader::Biturbo => &BITURBO,
            Loader::Dinaload => std::slice::from_ref(&DINALOAD),
            Loader::Edge => std::slice::from_ref(&EDGE),
            Loader::GbMax => std::slice::from_ref(&GB_MAX),
        }
    }

    /// Its first scheme ([`Loader::schemes`]), the only one but for Power-Load's, SpeedLock's,
    /// Softlock's and Biturbo's.
    pub fn scheme(self) -> &'static Scheme {
        &self.schemes()[0]
    }

    /// The name to ask for it by.
    pub fn name(self) -> &'static str {
        match self {
            Loader::Rom => "rom",
            Loader::Alkatraz => "alkatraz",
            Loader::PaulOwens => "paul-owens",
            Loader::PowerLoad => "power-load",
            Loader::SearchLoader => "search-loader",
            Loader::Injectaload => "injectaload",
            Loader::Excelerator => "excelerator",
            Loader::SpeedLock => "speedlock",
            Loader::Bleepload => "bleepload",
            Loader::Zeta => "zeta",
            Loader::Softlock => "softlock",
            Loader::Biturbo => "biturbo",
            Loader::Dinaload => "dinaload",
            Loader::Edge => "edge",
            Loader::GbMax => "gbmax",
        }
    }

    /// The loader [`Loader::name`] names.
    pub fn by_name(name: &str) -> Option<Loader> {
        Self::ALL.into_iter().find(|l| l.name() == name)
    }

    /// What to call it where a person reads it.
    pub fn title(self) -> &'static str {
        match self {
            Loader::Rom => "ROM loader",
            Loader::Alkatraz => "Alkatraz loader",
            Loader::PaulOwens => "Paul Owens Protection System",
            Loader::PowerLoad => "Power-Load",
            Loader::SearchLoader => "Search Loader",
            Loader::Injectaload => "Injectaload loader",
            Loader::Excelerator => "The Excelerator Loader",
            Loader::SpeedLock => "SpeedLock",
            Loader::Bleepload => "BleepLoad",
            Loader::Zeta => "ZetaLoad",
            Loader::Softlock => "Softlock",
            Loader::Biturbo => "Biturbo",
            Loader::Dinaload => "Dinaload",
            Loader::Edge => "Edge",
            Loader::GbMax => "G.B. Max",
        }
    }

    /// What it reads, in a sentence.
    pub fn about(self) -> &'static str {
        match self {
            Loader::Rom => "Standard blocks, read as the Spectrum's ROM reads them; anything else is kept as raw signal.",
            Loader::Alkatraz => {
                "The Alkatraz Protection System's turbo blocks, at 3,100 and 1,550 Hz behind the ROM's pilot and sync, \
                 read with its loader's windows. Recognised by its BASIC loader: the text it prints, or the code \
                 Alkatraz 2's opens with. Its blocks carry no checksum."
            }
            Loader::PaulOwens => {
                "The Paul Owens Protection System's turbo blocks, at 2,380 and 1,100 Hz behind the ROM's pilot \
                 and sync, read with its loader's windows. Recognised by the text its BASIC loader carries. \
                 Its blocks end in the ROM's checksum."
            }
            Loader::PowerLoad => {
                "Power-Load's turbo blocks behind its pilot and sync, their bits at the ROM's speed or, on \
                 most releases, twice it, read with its loader's windows at whichever speed reads; each a \
                 stream of parts with no pause between. Recognised by the text its BASIC loader carries. Its \
                 blocks carry no checksum."
            }
            Loader::SearchLoader => {
                "The Search Loader's stream, one behind each pilot with the ROM's bits, each byte nine to \
                 thirteen of them, read with its loader's windows; as Activision's, Gremlin's and Hewson's \
                 releases load. Recognised by the code its BASIC loader carries. Its stream carries no \
                 checksum the decoder can make."
            }
            Loader::Injectaload => {
                "The Injectaload Loading System's turbo blocks, at 3,006 and 1,503 Hz behind the ROM's pilot and \
                 sync, nine bits to a byte, read with its loader's windows. Recognised by the text its BASIC \
                 loader prints."
            }
            Loader::Excelerator => {
                "The Excelerator Loader's turbo blocks, Injectaload's at 3,006 and 1,503 Hz, read with its own \
                 loader's windows, a little wider. Recognised by the text its BASIC loader prints."
            }
            Loader::SpeedLock => {
                "SpeedLock's blocks behind a clicking train (versions 1 to 3) or a composite lead-in and its tones \
                 (4 to 7), their bytes at 3,100 and 1,550 Hz or 2,450 and 1,225 Hz behind a marker, each block and \
                 each sub-block chained behind a mid-sync read with its loader's windows and checked as the loader \
                 checks it; written as Taper writes them, a group a block. Recognised by the text or code its BASIC \
                 loader carries, or by the train itself, which nothing else writes."
            }
            Loader::Bleepload => {
                "BleepLoad's sub-blocks, at the ROM's timings behind a leader of 100 pairs, each read at the length \
                 its loader's code sets, group 1 as the chain that code walks and each group behind it to its \
                 end; written in groups. Recognised by the text its loader block prints. Its sub-blocks end in \
                 the ROM's checksum."
            }
            Loader::Zeta => {
                "ZetaLoad's two blocks, each behind a leader of 32 pairs and a sync pair at 2,450 Hz: a flag of \
                 five bits at the ROM's speed, then bytes at 3,100 and 1,550 Hz, the second block going on through \
                 the stretches its table names, each behind a seven-bit flag, to a check byte; read with its \
                 loader's windows at the lengths its code asks and checked as the loader checks them; written in \
                 two groups. Behind them the game's own turbo blocks at the same speed behind the ROM's pilot and \
                 sync, each ending in the ROM's checksum. Recognised by the text its BASIC loader prints."
            }
            Loader::Softlock => {
                "Softlock's stream, one behind the ROM's pilot and a sync pair at 2,450 Hz, its bits at 2,600 and \
                 1,300 Hz: a first block at the length its loader's code gives, then sub-blocks each behind four \
                 bytes saying where it loads and how long it is, with no pilot or sync between, followed as the \
                 code the first block carries loads them, to the title's own code; read with its loader's \
                 windows and checked as its saver folds each block to 0, written in one group. Recognised by the \
                 text its BASIC loader prints and the numbers behind it."
            }
            Loader::Biturbo => {
                "Biturbo's blocks, G.B. Max's loader of the Italian tape magazines: each program a part header \
                 whose code loads the blocks behind it, read as the calls that code makes, each at the length it \
                 asks through the routine it calls, at 3,600 and 2,100 Hz or 2,500 and 1,355 Hz behind the ROM's \
                 pilot and sync, with its loader's windows; each ends in the ROM's check byte. Behind a part's \
                 blocks the ROM reads again, so a menu's blocks between the parts are the ROM's or measured. \
                 Recognised by the texts its part headers carry."
            }
            Loader::Dinaload => {
                "Dinaload's and Poliload's sub-blocks, Dinamic's loaders: the ROM's timings behind a leader of one \
                 pair, a few hundred of 131 bytes or a few thousand of 36 or 37, each read at the length the \
                 loader's code asks, in groups where the saver's tone puts a group's first; each ends in the \
                 ROM's checksum. Recognised by the code its loader block carries, Dinaload's once that block has \
                 decrypted itself."
            }
            Loader::Edge => {
                "Edge's blocks, The Edge's loader: 550 / 1,100 T behind a leader of 60 pairs and no flag, each at \
                 the length the loader's table asks, read with its loader's windows and ending in the parity byte \
                 the loader checks; behind them the game's own blocks are the ROM's. Recognised by the code its \
                 BASIC loader carries."
            }
            Loader::GbMax => {
                "G.B. Max's turbo blocks of the plain kind, as on Edigamma's tape magazines: 566 / 1,133 T \
                 behind the ROM's pilot and both sync pulses at 714 T, each a flag, the bytes and the ROM's \
                 checksum, read with its loader's windows. Recognised by the routine its BASIC loader \
                 carries, the ROM's own copied with a quicker edge routine; Biturbo's blocks are another \
                 loader's."
            }
        }
    }

    /// Whether its blocks end in the ROM's checksum ([`Scheme::checksum`]), as the ROM's and Paul
    /// Owens' do. Injectaload's and Excelerator's checksum is over eight bits of each nine, so
    /// theirs is not one.
    pub fn checksum(self) -> bool {
        self.scheme().checksum
    }

    /// The block a reading of `data` by this loader's first scheme is written as ([`Loader::block_at`]).
    pub fn block(self, data: Vec<u8>, pilot_pulses: usize, used_bits: u8) -> Body {
        self.block_at(self.scheme(), data, pilot_pulses, used_bits)
    }

    /// The block a reading of `data` by this loader's `scheme` is written as: the ROM's a standard
    /// block, a turbo loader's a Turbo Speed block at the scheme's saver's timings, each to the whole
    /// T-state under it, with the pilot's pulses as counted and the bits of its last byte as read,
    /// every bit as it plays, eight to a byte. The whole T-states are the scheme's floored, not
    /// rounded, as the files in circulation carry them: Alkatraz's 564.5 T is written 564, Paul
    /// Owens' 1,590.9 T 1,590, Power-Load's 714.3, 426.8 and 853.7 T 714, 426 and 853.
    pub fn block_at(self, scheme: &Scheme, data: Vec<u8>, pilot_pulses: usize, used_bits: u8) -> Body {
        if self == Loader::Rom {
            return Body::Standard { pause: 0, data };
        }
        let t = |x: f64| x as u16;
        Body::Turbo {
            pilot: t(scheme.pilot),
            sync1: t(scheme.sync1),
            sync2: t(scheme.sync2),
            zero: t(scheme.zero),
            one: t(scheme.one),
            pilot_len: pilot_pulses.min(usize::from(u16::MAX)) as u16,
            used_bits,
            pause: 0,
            data,
        }
    }
}

/// Alkatraz's scheme: the ROM's pilot and sync, bits at 3,100 and 1,550 Hz, read by the ROM's
/// sampling loop with other constants in its bit loop alone.
///
/// The bit loop counts from `0xD7` and decides a pair at `CP 0xE4` (`Loop::ALKATRAZ` in
/// `tests/common/rom.rs`): a 0 pair reads to 1,655 T at every phase, a 1 pair from 1,721 T, the
/// loop runs out past 3,221 T, and the threshold lies inside every position's band, 1,662 to
/// 1,687 T. The second byte's first bit is not told apart from a later byte's and is taken as
/// it. The read period and the leader and sync loops' constants are the ROM's (`..ROM`): the
/// loader's pilot, first and second sync bounds at every phase are the ROM's own within 2 T. No
/// ROM headers: an Alkatraz block whose first byte is 0x00 is as long as its bits run.
pub const ALKATRAZ: Scheme = Scheme {
    pilot: 2168.0,
    sync1: 667.0,
    sync2: 735.0,
    zero: 564.5,
    one: 1129.0,
    one_above: 1675.0,
    bit_most: 40.0,
    bit_c: 888.0,
    bit_c_byte: 895.0,
    bit_c_first_byte: 895.0,
    bit_c_flag: 861.0,
    second_half_most: 1524.0,
    headers: false,
    checksum: false,
    whole_bytes: false,
    ..ROM
};

/// Paul Owens' scheme: the ROM's, with bits at 2,380 and 1,100 Hz and its threshold three reads lower.
///
/// The routine is the ROM's `LD-BYTES` with the bit loop's threshold at `CP C8h` where the ROM's has
/// `CBh` (`Loop::PAUL_OWENS` in `tests/common/rom.rs`), so every window is the ROM's but a bit's,
/// 177 T lower: a 0 pair reads to 2,301 T at a byte's first bit, a 1 from 2,375 T, and the threshold,
/// 2,333 T, lies inside every position's band, 2,316 to 2,360 T. Its blocks are a standard
/// block's bytes, the flag and the ROM's checksum included (`..ROM`), but no ROM headers.
pub const PAUL_OWENS: Scheme =
    Scheme { zero: 735.3, one: 1590.9, one_above: 2333.0, second_half_most: 2148.0, headers: false, ..ROM };

/// Power-Load's schemes: its releases' two speeds, the ROM's and twice it, read by one routine with
/// two sets of constants.
///
/// The routine (`Loop::POWER_LOAD` and `Loop::POWER_LOAD_FAST` in `tests/common/rom.rs`) is the
/// ROM's `LD-BYTES` at 58 T a read with no flag check, no verify and no checksum. Its stream reads
/// on behind one pilot into the next part the loader's table asks for, whose first bit has a few
/// dozen T-states of the table's work in front that neither scheme counts. Nothing ahead of the
/// blocks says which speed a release reads at, so both schemes read each pilot
/// (`crate::entry::readings::own_reading`), and a block the ROM and the slow scheme read alike is the ROM's:
/// only the checksum the stream lacks tells them apart. No ROM headers.
pub const POWER_LOAD: [Scheme; 2] = [
    Scheme {
        sync1: 714.29,
        sync2: 714.29,
        read: 58.0,
        sync2_c: 504.0,
        // At the ROM's speed the leader and sync windows are the ROM's within a T-state; the threshold
        // lies inside every position's band, 2,466 to 2,504 T.
        one_above: 2483.0,
        bit_c_byte: 880.0,
        bit_c_first_byte: 890.0,
        headers: false,
        checksum: false,
        ..ROM
    },
    Scheme {
        sync1: 714.29,
        sync2: 714.29,
        zero: 426.83,
        one: 853.66,
        read: 58.0,
        leader_c: 543.0,
        leader_first_c: 509.0,
        sync_c: 282.0,
        sync_from_leader_c: 288.0,
        sync2_c: 328.0,
        // At twice the ROM's speed, as most releases load, the threshold lies inside every position's
        // band, 1,244 to 1,282 T.
        one_above: 1261.0,
        bit_most: 30.0,
        bit_c: 536.0,
        bit_c_byte: 528.0,
        bit_c_first_byte: 538.0,
        bit_c_flag: 548.0,
        second_half_most: 1152.0,
        headers: false,
        checksum: false,
        ..ROM
    },
];

/// The Search Loader's scheme: the ROM's bits behind the ROM's pilot and both sync pulses at 735 T,
/// read by a loader of its own whose windows lie within a read of the ROM's.
///
/// Counted from the loader at `F884`, read off a release's memory. The lock counts as the ROM's does
/// but with no second's wait in front, then throws one pair away. A byte is nine to thirteen pairs
/// (`tests/searchloader.rs` writes them), with a character of the loader's text printed between some
/// in room the saver leaves, so where a byte begins depends on its bits and the scheme reads every
/// pair alike, a stream of bits as it plays. No checksum and no ROM headers.
pub const SEARCH_LOADER: Scheme = Scheme {
    sync1: 735.0,
    sync2: 735.0,
    // The edge routine (`F8FC`) delays by `LD A,19h` turns of `DEC A; JP NZ`, 361 T against the ROM's
    // 358, with a 59 T sampling loop that never tests BREAK and a way out that leaves the border alone,
    // 80 T against the ROM's 105.
    leader_c: 851.0,
    // From the read that saw an edge to the next first read the lock takes 523 T behind a leader pair,
    // 489 T behind the pair it does not check, 501 T into the sync loop, 495 T behind more pilot and
    // 476 T for the second sync pulse.
    leader_first_c: 817.0,
    sync_c: 436.0,
    sync_from_leader_c: 442.0,
    sync2_c: 476.0,
    // Each pair counts from `B0h` against `CP CBh`, as the ROM's; the threshold lies inside every
    // position's band, 2,461 to 2,503 T.
    one_above: 2480.0,
    // Other work is 864 T inside a byte, 851 T at its first bit and up to 868 T at the stream's first two.
    bit_c: 864.0,
    bit_c_byte: 864.0,
    bit_c_first_byte: 864.0,
    bit_c_flag: 864.0,
    headers: false,
    checksum: false,
    whole_bytes: false,
    ..ROM
};

/// Injectaload's scheme: the ROM's pilot and sync, bits at 3,006 and 1,503 Hz, read by a copy of the
/// ROM's `LD-BYTES` at `FF10` whose edge routine (`FF96`) is shorter.
///
/// The routine's delays and counters are `Loop::INJECTALOAD`'s in `tests/common/rom.rs`, counted
/// as Alessandro Grussu's page of loading schemes lists the code. The flag is not compared, and the
/// bytes, flag included, XOR to zero; in memory each is stored with the count still to load folded in
/// by an XOR, while the block written holds the bytes as they play. No ROM headers.
pub const INJECTALOAD: Scheme = Scheme {
    pilot: 2168.0,
    sync1: 667.0,
    sync2: 735.0,
    zero: 582.0,
    one: 1164.0,
    // The sampling loop takes 58 T a read.
    read: 58.0,
    leader_c: 746.0,
    leader_first_c: 712.0,
    leader_too_few: 42.0,
    leader_most: 99.0,
    leader_pairs: LEADER_PAIRS,
    sync_c: 380.0,
    sync_from_leader_c: 386.0,
    sync_most_reads: 10.0,
    sync_timeout_reads: 54.0,
    sync2_c: 426.0,
    sync2_share: 53.0,
    // A bit pair counts from `CDh`, from `CEh` at a byte's first but the flag's, a 1 above `CP DDh`; the
    // threshold lies inside every position's band, 1,712 to 1,732 T.
    one_above: 1722.0,
    bit_most: 50.0,
    bit_c: 746.0,
    bit_c_byte: 784.0,
    bit_c_first_byte: 752.0,
    bit_c_flag: 758.0,
    // Behind its eighth bit each byte has a ninth pair, which the loop reads as a bit inside a byte and
    // throws away, its time running out included: on tape a 0.
    pairs_per_byte: 9,
    second_half_most: 1571.0,
    headers: false,
    pilot_halves: ROM.pilot_halves,
    checksum: false,
    whole_bytes: false,
};

/// Excelerator's scheme: Injectaload's routine with its border written twice, 9 T more an edge.
///
/// At the same address, the edge routine writes the border twice on the way out where
/// Injectaload's takes it from `R`, 9 T more behind every edge and nothing else. So every figure
/// of other work is Injectaload's and 9 T an edge more: a 0 pair reads to 1,692 T, a 1 pair from
/// 1,788 T, and the threshold lies inside every position's band, 1,730 to 1,750 T: 1,740. Its saver
/// is Injectaload's.
pub const EXCELERATOR: Scheme = Scheme {
    leader_c: 764.0,
    leader_first_c: 730.0,
    sync_c: 389.0,
    sync_from_leader_c: 395.0,
    sync2_c: 435.0,
    one_above: 1740.0,
    bit_c: 764.0,
    bit_c_byte: 802.0,
    bit_c_first_byte: 770.0,
    bit_c_flag: 776.0,
    ..INJECTALOAD
};

/// BleepLoad's scheme: the ROM's timings, read by a copy of the ROM's `LD-BYTES` whose leader
/// loop counts 100 pairs and whose sampling loop takes 58 T.
///
/// The routine (`Loop::BLEEPLOAD` in `tests/common/rom.rs`) is read off a release's memory:
/// `LD-BYTES` with no second's wait, the ROM's counters in every loop, the flag not compared and no
/// parity verdict, though the saver writes the ROM's parity byte, whole bytes and nothing behind
/// them. So every window is the ROM's less a T a read and 2 T an edge. No ROM headers: its blocks
/// are the sub-blocks of a part, each read at the length the loader's own code sets ([`bleepload`]).
pub const BLEEPLOAD: Scheme = Scheme {
    // A `NOP` where the ROM's sampling loop tests BREAK.
    read: 58.0,
    // `XOR 24h` for `CPL` on the way out of an edge, 3 T more.
    leader_c: 901.0,
    leader_first_c: 864.0,
    // `LD H,64h; DEC H` for the ROM's `INC H` from 0: the lock is a first edge, one pair it does not
    // time and 100 timed pairs.
    leader_pairs: 100,
    sync_c: 461.0,
    sync_from_leader_c: 467.0,
    sync2_c: 507.0,
    // A 0 pair reads to 2,461 T at a data byte's first bit and a 1 from 2,532 T at the flag's; the
    // threshold lies inside every position's band, 2,474 to 2,520 T.
    one_above: 2500.0,
    bit_c: 896.0,
    bit_c_byte: 895.0,
    bit_c_first_byte: 898.0,
    bit_c_flag: 908.0,
    headers: false,
    // The saver writes a pilot of about 250 half-waves (243 to 254 across releases), under 256; the
    // tone it writes between groups, a pilot with no sync and a pause behind it, is no sub-block's.
    pilot_halves: 256,
    ..ROM
};

/// The scheme of the turbo blocks a ZetaLoad release's game loads behind its two blocks.
///
/// The ROM's pilot and sync, bits at 3,100 and 1,550 Hz, read by a copy of the ROM's `LD-BYTES` with
/// no wait, no untimed pair and no delay behind an edge. The routine (`Loop::ZETA_BODY` in
/// `tests/common/rom.rs`) is read off a release's memory once its game has run. The flag is compared
/// with the page byte the caller passes and the parity in `H` is the verdict, as the ROM's. No pair
/// is unchecked. Its saver writes the ROM's parity byte and whole bytes, and no ROM headers.
pub const ZETA_BODY: Scheme = Scheme {
    zero: 564.5,
    one: 1129.0,
    // The edge routine is `AND A; INC B; RET Z; LD A,7Fh; IN A,(FEh); RRA; NOP; XOR C; AND 20h; JR Z`:
    // 58 T a read, 31 T into its first read and 77 T out of a read that saw an edge.
    read: 58.0,
    // A leader of 256 pairs counted from `90h` with a pair too short at `CP BFh`; a failed pair or a
    // sync search that runs out counts again at once. A pilot half reads from 1,486 to 3,312 T.
    leader_c: 187.0,
    // The first pair's first read follows `LD-START`'s read of the level at no edge, so this is every
    // other pair's, and the lock takes 511 to 514 half-waves by where that read fell against the
    // pilot's first edge.
    leader_first_c: 187.0,
    leader_too_few: 47.0,
    leader_most: 111.0,
    // The sync loop counts from `C3h` against `D4h`; a first sync pulse reads to 1,032 T.
    sync_c: 104.0,
    sync_from_leader_c: 110.0,
    sync_most_reads: 16.0,
    sync_timeout_reads: 60.0,
    sync2_c: 150.0,
    sync2_share: 59.0,
    // A bit pair counts from `C0h`, from `C2h` at a byte's first but the flag's, a 1 above `CP DBh`: a 0
    // pair reads to 1,745 T at a byte's first bit and a 1 from 1,821 T at the flag's; the threshold lies
    // inside every position's band, 1,763 to 1,803 T.
    one_above: 1783.0,
    bit_most: 63.0,
    bit_c: 180.0,
    bit_c_byte: 179.0,
    bit_c_first_byte: 183.0,
    bit_c_flag: 197.0,
    second_half_most: 1524.0,
    headers: false,
    // The saver writes a pilot of about 4,350 half-waves.
    pilot_halves: 4350,
    ..ROM
};

/// Softlock's schemes: its copy of the ROM's `LD-BYTES` at `FF00`, whose own edge routine has a
/// shorter delay, and the same copy where its leader and sync loops call the ROM's edge routine.
///
/// The routine (`Loop::SOFTLOCK` and `Loop::SOFTLOCK_ROM_LOCK` in `tests/common/rom.rs`) is read
/// off releases' memory once the BASIC loader's code has put it there: `LD-BYTES` with the ROM's
/// second's wait, counters and sampling loop, 59 T a read. Behind the first block the walk calls the
/// copy at `FF70`, past its lock, so the stream runs on with no pilot. The bytes are read here as
/// they play, the ROM's way.
pub const SOFTLOCK: [Scheme; 2] = [
    SOFTLOCK_OWN,
    // In this form the lock is the ROM's to the T-state. A third, whose own edge routine cycles the border
    // colour, has that lock and reads its bits 28 T a pair later, within a read of it, and is read by it.
    Scheme {
        leader_c: ROM.leader_c,
        leader_first_c: ROM.leader_first_c,
        sync_c: ROM.sync_c,
        sync_from_leader_c: ROM.sync_from_leader_c,
        sync2_c: ROM.sync2_c,
        ..SOFTLOCK_OWN
    },
];

/// Softlock's copy with its own edge routine throughout ([`SOFTLOCK`]).
const SOFTLOCK_OWN: Scheme = Scheme {
    pilot: 2165.0,
    sync1: 714.0,
    sync2: 714.0,
    zero: 673.0,
    one: 1346.0,
    // The edge routine (`FF91`) delays by `LD A,11h` where the ROM's has `16h`, 80 T less behind every
    // edge.
    leader_c: 735.0,
    leader_first_c: 701.0,
    // A pilot half reads to 3,274 T and a first sync pulse to 968 T.
    sync_c: 378.0,
    sync_from_leader_c: 384.0,
    sync2_c: 425.0,
    // A 0 pair reads to 1,964 T at a byte's first bit and a 1 from 2,038 T at the flag's. The threshold
    // lies inside every position's band and inside each band the walk's work in front of a byte's first
    // bit puts the stream in (`tests/softlock.rs`), in every form: 1,996 to 1,999 T.
    one_above: 1998.0,
    // The loop runs out past 7,982 T.
    bit_most: 123.0,
    // A bit pair counts from `84h`, from `86h` at a byte's first but the flag's, a 1 above `CP 99h`,
    // shifted into `L` from `80h` with `RR L`, so that the first bit read is the byte's lowest and the
    // byte stored the mirror of the byte as it plays.
    bit_c: 728.0,
    bit_c_byte: 725.0,
    bit_c_first_byte: 729.0,
    bit_c_flag: 740.0,
    second_half_most: 1817.0,
    // No ROM headers, and the saver writes bits behind the last byte the loader reads.
    headers: false,
    // The saver writes about 8,300 pilot half-waves (7,944 to 8,300 across releases).
    pilot_halves: 8300,
    // The flag is compared, and the parity kept in `H` is acted on by nothing, since every way out returns
    // to the walk at `5B00` the routine pushes in place of `SA/LD-RET`.
    checksum: false,
    whole_bytes: false,
    ..ROM
};

/// Biturbo's schemes: the routine a part header of types 1 and 2 copies to `FF4B`, and BITURBO II at
/// `FE00`, which a header of type 3 copies, in its two forms.
///
/// The routines (`Loop::BITURBO`, `Loop::BITURBO_II` and `Loop::BITURBO_III` in
/// `tests/common/rom.rs`) are read off releases' memory, each as its part header's code leaves it.
/// Every block is a flag, the bytes and the ROM's check byte, which both routines keep in `H` (the
/// first acts on nothing, BITURBO II on its parity), whole bytes and nothing behind them. No ROM
/// headers: a part's blocks are the calls its header's code makes.
pub const BITURBO: [Scheme; 3] = [
    Scheme {
        pilot: 2165.0,
        sync1: 714.0,
        sync2: 714.0,
        zero: 486.0,
        one: 833.0,
        // The first routine is `LD-BYTES` with an edge routine 149 T quicker behind every edge, `LD A,0Dh`
        // for the ROM's delay and no BREAK test.
        read: 54.0,
        // The second's wait and the ROM's counters in the lock; a first sync pulse reads to 854 T.
        leader_c: 607.0,
        leader_first_c: 573.0,
        sync_c: 314.0,
        sync_from_leader_c: 320.0,
        sync2_c: 356.0,
        // Its releases write the border three other ways on the way out of an edge, up to 9 T more, 18 T a
        // pair, within a read: the threshold lies inside every position's band in each, 1,278 to 1,302 T.
        one_above: 1290.0,
        // A bit pair counts from `D0h`, from `D2h` at a byte's first but the flag's, a 1 above `CP DCh`: a 0
        // pair reads to 1,248 T inside a byte and a 1 from 1,314 T at the first data byte's first bit, the
        // loop runs out past 3,138 T.
        bit_most: 47.0,
        bit_c: 600.0,
        bit_c_byte: 600.0,
        bit_c_first_byte: 611.0,
        bit_c_flag: 612.0,
        second_half_most: 1124.0,
        headers: false,
        // The saver writes about 8,350 pilot half-waves on the earliest releases and 3,050 to 3,370
        // later.
        pilot_halves: 8400,
        ..ROM
    },
    BITURBO_II,
    // The routine that prints `BITURBO III` has a border routine 41 T shorter behind every edge, 82 T a
    // pair, over a read: a scheme of its own, every figure 41 T an edge less and the threshold 2,039 T,
    // inside 2,030 to 2,048 T.
    Scheme {
        leader_c: 949.0,
        leader_first_c: 915.0,
        sync_c: 485.0,
        sync_from_leader_c: 491.0,
        sync2_c: 532.0,
        one_above: 2039.0,
        bit_c: 673.0,
        bit_c_byte: 673.0,
        bit_c_first_byte: 673.0,
        bit_c_flag: 644.0,
        ..BITURBO_II
    },
];

/// BITURBO II's scheme ([`BITURBO`]).
///
/// It locks through an edge routine of the ROM's delay and sampling loop, its bits through one of 54 T
/// a read with no delay before a pair's first edge and `LD A,10h` before its second, a pair from
/// `B0h` against `CP C9h`; behind every edge it calls a border routine, 68 T more than the ROM's way
/// out, and between a byte's bits it draws a count of what is left to load, which moves a bit by up
/// to 12 T (`tests/biturbo.rs`). So a first sync pulse reads to 1,116 T, a 0 pair to 2,101 T and a 1
/// from 2,166 T, the loop run out past 4,992 T; the threshold, 2,122 T, lies inside every position's
/// band in every state of the drawing, 2,113 to 2,130 T.
const BITURBO_II: Scheme = Scheme {
    pilot: 2165.0,
    sync1: 714.0,
    sync2: 714.0,
    zero: 700.0,
    one: 1291.0,
    leader_c: 1031.0,
    leader_first_c: 997.0,
    sync_c: 526.0,
    sync_from_leader_c: 532.0,
    sync2_c: 573.0,
    one_above: 2122.0,
    // The bit loop's 79 reads are given in the lock's reads they last, the scheme counting every window
    // in one period.
    bit_most: 79.0 * 54.0 / 59.0,
    bit_c: 755.0,
    bit_c_byte: 755.0,
    bit_c_first_byte: 755.0,
    bit_c_flag: 726.0,
    second_half_most: 1742.0,
    headers: false,
    // The saver writes 3,230 to 3,320 pilot half-waves for this routine's blocks.
    pilot_halves: 3400,
    ..ROM
};

/// Dinaload's scheme, which Poliload's releases share: the ROM's timings, read by a copy of the
/// ROM's `LD-BYTES` whose wait is one `DJNZ` pass and whose leader is one pair.
///
/// The routine (`Loop::DINALOAD` in `tests/common/rom.rs`) is read off releases' memory once their
/// loader block has decrypted itself ([`dinaload::plain`]), and is the same on every Dinaload and
/// Poliload release but for its addresses: `LD-BYTES` with every other instruction the ROM's or of
/// its T-states, the edge routine, the counters, the flag compared with `FFh` and the parity the
/// verdict. So every window is the ROM's: a first sync pulse to 1,048 T, a 0 pair to 2,478 T, a 1
/// from 2,552 T. No ROM headers: its blocks are the sub-blocks of a stream, each at the length the
/// loader's code asks ([`dinaload::stream`]), whole bytes and the ROM's parity byte behind them.
pub const DINALOAD: Scheme = Scheme {
    // The leader pair's own work is 10 T more.
    leader_first_c: 871.0,
    // `LD HL,0001h` for the second's `0415h`, and `LD HL,FF00h` in front of `LD-LEADER`, so `INC H` ends
    // the leader after one pair behind the unchecked one: the lock takes four pilot half-waves at every
    // phase, the edge the search finds and the pair and a half the wait and the unchecked pair cover.
    leader_pairs: 1,
    // Its saver writes 11 to 23 pilot half-waves in front of a sub-block and a data block's pilot in
    // front of each group's first.
    headers: false,
    ..ROM
};

/// Edge's scheme: the ROM's pilot and sync, bits at 3,182 and 1,591 Hz, read by a copy of the
/// ROM's `LD-BYTES` whose leader is 60 pairs and whose bit loop has no flag.
///
/// The routine (`Loop::EDGE` in `tests/common/rom.rs`) is the code its BASIC loader copies to
/// `FF00`, the same on every release but for its table and its last jump ([`edge`]), calling the
/// ROM's own edge routines: every read the ROM's 59 T, the search, the unchecked pair and the
/// counters of the leader and sync loops the ROM's, and no flag: every byte read is data, the last
/// the parity the routine checks. Its saver writes whole bytes and the parity byte last, and no ROM
/// headers.
pub const EDGE: Scheme = Scheme {
    zero: 550.0,
    one: 1100.0,
    // The wait is 80,642 T in place of the ROM's second.
    leader_first_c: 875.0,
    // `framing` models no wait, so the lock is whole on 121 pilot half-waves behind a pause, 122 where
    // the pilot follows a block's last bit, where the routine needs 156 to 158 by the `B` it is called
    // with, the wait taking some 37: this scheme reads more than the loader, never less.
    leader_pairs: 60,
    // A bit pair counts from `B0h` (`B2h` at a byte's first but the first's) with a 1 above `CP BDh`: a 0
    // pair reads to 1,620 T at a byte's first bit from the second on and a 1 from 1,728 T at the first's;
    // the threshold lies inside every position's band, 1,669 to 1,679 T.
    one_above: 1674.0,
    bit_c: 890.0,
    bit_c_byte: 853.0,
    bit_c_first_byte: 853.0,
    bit_c_flag: 902.0,
    second_half_most: 1485.0,
    headers: false,
    pilot_halves: 250,
    ..ROM
};

/// G.B. Max's scheme of the plain kind: a copy of the ROM's `LD-BYTES` at `FF4D` whose edge routine
/// is 87 T quicker behind every edge and whose bit loop counts from `D2h` against `CP E1h`.
///
/// The routine (`Loop::GB_MAX` in `tests/common/rom.rs`) is the code the BASIC loader's REM copies
/// to `FF4D` ([`GB_MAX_EDGE`], [`GB_MAX_COMPARE`]); the second's wait, the leader's 256 pairs and
/// the sync loop's counters are the ROM's, 59 T a read. Every block is a flag, compared with the
/// caller's, the bytes and the ROM's checksum, which the routine keeps and acts on nothing by: whole
/// bytes and nothing behind them. No ROM headers: its blocks start with flag `0x00`.
pub const GB_MAX: Scheme = Scheme {
    pilot: 2165.0,
    sync1: 714.0,
    sync2: 714.0,
    zero: 566.0,
    one: 1133.0,
    // The edge routine delays by `LD A,0Fh` where the ROM's has `16h` and pushes `AF` round `AND B` on
    // the way out, 87 T less behind every edge.
    leader_c: 721.0,
    leader_first_c: 687.0,
    // A first sync pulse reads to 961 T.
    sync_c: 371.0,
    sync_from_leader_c: 377.0,
    sync2_c: 418.0,
    // The threshold lies in the middle of the mid-byte bits' band, 1,599 to 1,658 T, and inside every
    // position's. A recording stretches the 1 bits up to 1,421 T a half, which the threshold still reads
    // as 1s.
    one_above: 1628.0,
    // A bit pair counts from `D2h`, from `D4h` at a byte's first but the flag's, a 1 above `CP E1h`: a 0
    // pair reads to 1,596 T and a 1 from 1,658 T, the loop runs out past 3,366 T, and a tape to 1.346 slow.
    bit_most: 45.0,
    bit_c: 714.0,
    bit_c_byte: 711.0,
    bit_c_first_byte: 715.0,
    bit_c_flag: 726.0,
    second_half_most: 1529.0,
    headers: false,
    // The saver writes some 8,100 pilot half-waves.
    pilot_halves: 8200,
    ..ROM
};

/// What in a block named the loader in force: one loader may be named more than one way, by the
/// releases of its BASIC loader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signature {
    /// The text the Alkatraz Protection System's BASIC loader prints.
    Alkatraz,
    /// Alkatraz 2's BASIC loader, which prints none: the code its first line opens with. Its
    /// blocks are Alkatraz's, read by the same scheme.
    Alkatraz2,
    /// The text the Paul Owens Protection System's BASIC program carries.
    PaulOwens,
    /// The texts Power-Load's BASIC program carries.
    PowerLoad,
    /// The code the Search Loader's BASIC program carries.
    SearchLoader,
    /// The text both of Injectaload's BASIC programs print.
    Injectaload,
    /// The texts Excelerator's two BASIC programs print, one each.
    Excelerator,
    /// What SpeedLock's BASIC loaders carry: the two texts versions 1 and 2 print, or the code
    /// version 7's opens with.
    SpeedLock,
    /// A SpeedLock train read whole in the signal, a clicking one or a composite lead-in and its
    /// tones, with a check that holds behind it: what the loader's saver alone writes, in front of
    /// blocks whose BASIC loader carries no text or code (`speedlock::part`).
    SpeedLockTrain,
    /// The two texts BleepLoad's loader block prints, `Loading` and `Block ?`.
    Bleepload,
    /// The text ZetaLoad's BASIC loader prints.
    Zeta,
    /// The text Softlock's BASIC loader prints and the numbers its next statement hides.
    Softlock,
    /// The texts Biturbo's part headers carry.
    Biturbo,
    /// Dinaload's loader block: the routine and the getter of a 128-byte buffer it carries, once
    /// decrypted ([`dinaload::stream`]).
    Dinaload,
    /// Poliload's loader block: the same routine, the getter's buffer 32 bytes. Its blocks are
    /// read by Dinaload's scheme.
    Poliload,
    /// The routine Edge's BASIC loader carries: its lock and its bit loop's compare ([`edge::routine`]).
    Edge,
    /// The routine G.B. Max's BASIC loader carries in its REM: its edge routine and its bit loop's
    /// compare ([`gb_max_routine`]).
    GbMax,
}

impl Signature {
    /// The loader it names.
    pub fn loader(self) -> Loader {
        match self {
            Signature::Alkatraz | Signature::Alkatraz2 => Loader::Alkatraz,
            Signature::PaulOwens => Loader::PaulOwens,
            Signature::PowerLoad => Loader::PowerLoad,
            Signature::SearchLoader => Loader::SearchLoader,
            Signature::Injectaload => Loader::Injectaload,
            Signature::Excelerator => Loader::Excelerator,
            Signature::SpeedLock | Signature::SpeedLockTrain => Loader::SpeedLock,
            Signature::Bleepload => Loader::Bleepload,
            Signature::Zeta => Loader::Zeta,
            Signature::Softlock => Loader::Softlock,
            Signature::Biturbo => Loader::Biturbo,
            Signature::Dinaload | Signature::Poliload => Loader::Dinaload,
            Signature::Edge => Loader::Edge,
            Signature::GbMax => Loader::GbMax,
        }
    }

    /// What to call it where a person reads it.
    pub fn title(self) -> &'static str {
        match self {
            Signature::Alkatraz2 => "Alkatraz 2 loader",
            Signature::SpeedLock => "SpeedLock loader",
            Signature::SpeedLockTrain => "SpeedLock train",
            Signature::Poliload => "Poliload",
            other => other.loader().title(),
        }
    }
}

/// The texts a loader's BASIC program block carries, how far into the block (its flag counted)
/// each may start, and what it names.
///
/// Where each sits: Alkatraz's at 0x13 from 1986 on and at 0x1B in its first year, inside the
/// first BASIC line; Paul Owens' at 0x527 of a 3,872-byte program, the space between its words the
/// block graphic `0x80`; Power-Load's two at 0xF and 0x3F; Injectaload's at 0x10, and
/// Excelerator's at 0x82 in its first program and 0x7A in the second, each in a REM; ZetaLoad's
/// at 0x40 of its 771-byte program. The Search
/// Loader's text is at no one place, so its entries are the code that prints it, copying the ROM's
/// character set from `3D00` in one of two forms, 91 to 179 bytes into the program.
const TEXTS: [(&[u8], usize, Signature); 10] = [
    (b"ALKATRAZ PROTECTION SYSTEM", 0x40, Signature::Alkatraz),
    (b"PAUL OWENS\x80PROTECTION SYSTEM", 0x540, Signature::PaulOwens),
    (b"(HEY! LOOK BILL, ANOTHER PIRATE)", 0x40, Signature::PowerLoad),
    (b"POWER-LOAD48", 0x40, Signature::PowerLoad),
    (&[0xED, 0xB8, 0x21, 0x00, 0x3D, 0xED, 0x5B], 0xC0, Signature::SearchLoader),
    (&[0xD3, 0xFE, 0x06, 0x03, 0x21, 0x00, 0x3D], 0xC0, Signature::SearchLoader),
    (b"Injectaload Loading System", 0x40, Signature::Injectaload),
    (b"The Excelerator Loader", 0x90, Signature::Excelerator),
    (b"The Excelerator System", 0x90, Signature::Excelerator),
    (b"Zeta Load -", 0x50, Signature::Zeta),
];

/// What SpeedLock's BASIC loaders carry, flag counted: the text SpeedLock 1's and 2's print, with
/// a second text 0x1B behind its start (SpeedLock 2's program is 0x6EC bytes with the first at
/// 0x6A; SpeedLock 1's carries it elsewhere, so it is looked for across a BASIC program's
/// length, 0x1000), or SpeedLock 7's code, `DI` at 0x3C and `XOR A; OUT (FEh),A` at 0x49.
const SPEEDLOCK_TEXTS: (&[u8], &[u8], usize, usize) =
    (b"Protected by SPEEDLOCK", b"SPEEDLOCK Protection System", 0x1B, 0x1000);

/// SpeedLock 7's code in its BASIC loader, each piece at its offset from the flag.
const SPEEDLOCK_7_CODE: [(usize, &[u8]); 2] = [(0x3C, &[0xF3]), (0x49, &[0xAF, 0xD3, 0xFE])];

/// What BleepLoad's loader block carries, flag counted: the texts its routine prints, `Loading`
/// starting within the first 0x190 bytes of its 514 (at 0x16B to 0x176 across releases) and
/// `Block ?` 0x19 behind it. The block is machine code, so its window is its own, deeper than a
/// BASIC program's.
const BLEEPLOAD_TEXTS: (&[u8], &[u8], usize, usize) = (b"Loading", b"Block ?", 0x19, 0x190);

/// What Softlock's BASIC loader carries, each piece at its offset from the flag: `LOADING` inside
/// the text its first statement prints, and the `POKE` behind it, its first operand listed as
/// 23613 with 20107 stored and its second `,0` up to the marker of the number it hides.
const SOFTLOCK_CODE: [(usize, &[u8]); 2] = [
    (0x42, b"LOADING"),
    (0x55, &[b'2', b'3', b'6', b'1', b'3', 0x0E, 0x00, 0x00, 0x8B, 0x4E, 0x00, b',', b'0', 0x0E]),
];

/// What Biturbo's part headers carry, flag counted: `G.B. MAX` starting within the first 0x60 bytes
/// of a block longer than 0x122 (at 0x49 of a 300- or 330-byte header, 0x58 of the earliest
/// ones), in the text behind the line's `RANDOMIZE USR`, which the interpreter never reaches; or,
/// on the headers that copy BITURBO II, the texts it prints, `BITURBO II` (or `BITURBO III`) at
/// 0x130 and `BITURBO ` at 0x160.
const BITURBO_TEXT: (&[u8], usize, usize) = (b"G.B. MAX", 0x60, 0x122);
const BITURBO_II_TEXTS: [(usize, &[u8]); 2] = [(0x130, b"BITURBO II"), (0x160, b"BITURBO ")];

/// G.B. Max's edge routine, from its offset `0x91` in the routine to its end.
///
/// `LD A,0Fh` and the delay loop, the ROM's sampling loop, and the way out with `PUSH AF; AND B`
/// round the border's `AND 07h`; no address in it, so the same wherever the routine sits.
pub const GB_MAX_EDGE: [u8; 33] = [
    0x3E, 0x0F, 0x3D, 0x20, 0xFD, 0xA7, 0x04, 0xC8, 0x3E, 0x7F, 0xDB, 0xFE, 0x1F, 0xD0, 0xA9, 0xE6, 0x20,
    0x28, 0xF3, 0x79, 0x2F, 0x4F, 0xF5, 0xA0, 0xE6, 0x07, 0xF6, 0x08, 0xD3, 0xFE, 0xF1, 0x37, 0xC9,
];
/// Where [`GB_MAX_EDGE`] lies in the routine.
pub const GB_MAX_EDGE_AT: usize = 0x91;
/// The bit loop's compare, `LD A,E1h; CP B; RL L; LD B,D2h`, which tells the routine from any other
/// copy of the ROM's with the same edge routine.
pub const GB_MAX_COMPARE: [u8; 7] = [0x3E, 0xE1, 0xB8, 0xCB, 0x15, 0x06, 0xD2];
/// Where [`GB_MAX_COMPARE`] lies in the routine.
pub const GB_MAX_COMPARE_AT: usize = 0x78;

/// Where G.B. Max's routine starts in the standard block `data` (flag and checksum included).
///
/// [`GB_MAX_EDGE`] anywhere in it, at [`GB_MAX_EDGE_AT`] of the routine, with [`GB_MAX_COMPARE`]
/// at [`GB_MAX_COMPARE_AT`]. The BASIC loader carries it in a REM, `0x80` bytes into its program,
/// and copies it to `FF4D`.
pub fn gb_max_routine(data: &[u8]) -> Option<usize> {
    data.windows(GB_MAX_EDGE.len())
        .enumerate()
        .filter(|(_, w)| *w == GB_MAX_EDGE)
        .filter_map(|(i, _)| i.checked_sub(GB_MAX_EDGE_AT))
        .find(|&start| data.get(start + GB_MAX_COMPARE_AT..).is_some_and(|d| d.starts_with(&GB_MAX_COMPARE)))
}

/// The opening of Alkatraz 2's BASIC loader, whose program block carries no text, flag counted,
/// either side of the byte that differs from release to release.
///
/// Line 10, its length 2,048 so the line runs past the program's end: `RANDOMIZE USR` with
/// 35345 listed and 23775 stored, then `:REM`, a pad byte and, at 23775, code the REM hides:
/// `DI`, `LD SP,23755`, `LD C,key`, `LD HL,23795`, `LD DE,1152` and the loop that XORs those
/// bytes with the key, up to its `JR NZ`, whose displacement is the first byte decrypted. The key
/// is the byte between the two.
const ALKATRAZ_2_OPENING: (&[u8], &[u8]) = (
    &[
        0xFF, 0x00, 0x0A, 0x00, 0x08, 0xF9, 0xC0, b'3', b'5', b'3', b'4', b'5', 0x0E, 0x00, 0x00, 0xDF, 0x5C,
        0x00, 0x3A, 0xEA, 0x2A, 0xF3, 0x31, 0xCB, 0x5C, 0x0E,
    ],
    &[0x21, 0xF3, 0x5C, 0x11, 0x80, 0x04, 0x79, 0xAE, 0x77, 0x23, 0x1B, 0x7A, 0xB3, 0x20],
);

/// The signature a standard block of `data` (flag and checksum included) carries, if any.
///
/// A text the loader's BASIC program prints, or for the Search Loader a few bytes of its code, near the
/// program block's start (`TEXTS`) names a loader; the same text inside a game's code, far into a long
/// block, names nothing. A block two texts match is named by the first in the
/// table. The loaders `TEXTS` does not cover are named by the texts, code and routines the other
/// constants and the [`Signature`] variants describe. Timing cannot name a loader: SpeedLock 1 and 2
/// load Alkatraz's bit timings through another loop.
pub fn recognise(data: &[u8]) -> Option<Signature> {
    let printed = TEXTS.iter().find(|(text, within, _)| {
        let head = &data[..data.len().min(within + text.len())];
        head.windows(text.len()).any(|w| w == *text)
    });
    if let Some(&(_, _, signature)) = printed {
        return Some(signature);
    }
    let paired = |(first, second, apart, within): (&[u8], &[u8], usize, usize)| {
        let head = &data[..data.len().min(within + first.len())];
        head.windows(first.len())
            .enumerate()
            .any(|(i, w)| w == first && data.get(i + apart..).is_some_and(|d| d.starts_with(second)))
    };
    let placed = |pieces: &[(usize, &[u8])]| {
        pieces.iter().all(|(at, code)| data.get(*at..).is_some_and(|d| d.starts_with(code)))
    };
    let speedlock = paired(SPEEDLOCK_TEXTS) || placed(&SPEEDLOCK_7_CODE);
    if speedlock {
        return Some(Signature::SpeedLock);
    }
    if paired(BLEEPLOAD_TEXTS) {
        return Some(Signature::Bleepload);
    }
    if placed(&SOFTLOCK_CODE) {
        return Some(Signature::Softlock);
    }
    // In front of Biturbo's text, which G.B. Max's plain loader may carry too: the routine is 40
    // bytes Biturbo's routines do not hold.
    if gb_max_routine(data).is_some() {
        return Some(Signature::GbMax);
    }
    let (text, within, longer) = BITURBO_TEXT;
    let head = &data[..data.len().min(within + text.len())];
    if (data.len() > longer && head.windows(text.len()).any(|w| w == text)) || placed(&BITURBO_II_TEXTS) {
        return Some(Signature::Biturbo);
    }
    let (before, after) = ALKATRAZ_2_OPENING;
    let opens =
        data.starts_with(before) && data.get(before.len() + 1..).is_some_and(|d| d.starts_with(after));
    if opens {
        return Some(Signature::Alkatraz2);
    }
    if edge::routine(data).is_some() {
        return Some(Signature::Edge);
    }
    dinaload::stream(data).map(|s| s.signature)
}

/// Which loader a decode reads with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Loaders {
    /// The ROM's until a standard block carries a loader's signature, then that loader until a
    /// ROM header is read, or another signature ([`recognise`]).
    #[default]
    Recognised,
    /// This one, from the first block to the last, and no signature looked for. The ROM's alone
    /// reads what the ROM reads and keeps the rest as raw signal; a turbo loader's reads a
    /// recording that starts past its BASIC loader, such as a tape's second side.
    Only(Loader),
}

impl Loaders {
    /// Every way of reading the apps offer, the default first, then one loader each in
    /// [`Loader::ALL`]'s order. A position in this list is how the browser's wire names a choice.
    pub fn all() -> Vec<Loaders> {
        std::iter::once(Loaders::Recognised).chain(Loader::ALL.into_iter().map(Loaders::Only)).collect()
    }

    /// What to call it where a person chooses it.
    pub fn title(self) -> &'static str {
        match self {
            Loaders::Recognised => "Loaders recognised on the tape",
            Loaders::Only(Loader::Rom) => "ROM loader only",
            Loaders::Only(loader) => loader.title(),
        }
    }

    /// What it reads, in a sentence or two.
    pub fn about(self) -> String {
        match self {
            Loaders::Recognised => {
                "Standard blocks, read as the Spectrum's ROM reads them; from a block that names a custom \
                 loader, that loader's blocks by its own timings, until a ROM header: Alkatraz, Paul Owens, \
                 Power-Load, the Search Loader, Injectaload, Excelerator, SpeedLock, whose clicking train or \
                 composite lead-in names it where its BASIC loader does not, BleepLoad, each sub-block at the \
                 length its loader's code asks, ZetaLoad, its two blocks as its routine asks for them and \
                 the game's own blocks behind, Softlock, one stream of sub-blocks as the code its first \
                 block carries loads them, Biturbo, each part's blocks as the calls its header's code \
                 makes, Dinaload, with Poliload, each sub-block at the length its loader block asks behind \
                 a leader of one pair, Edge, its blocks at the lengths its routine's table asks behind a \
                 leader of 60 pairs, and G.B. Max's plain loader, named by the routine its BASIC loader \
                 carries; and a turbo block no loader names, \
                 behind a pilot the ROM locks on, by timings measured from its own pulses. What none of these \
                 reads is kept as raw signal."
                    .into()
            }
            Loaders::Only(Loader::Rom) => {
                "Standard blocks, read as the Spectrum's ROM reads them; anything else is kept as raw signal, \
                 and no custom loader is looked for."
                    .into()
            }
            Loaders::Only(loader) => format!(
                "{} Read from the first block on, for a recording that starts past the tape's BASIC loader, \
                 such as its second side; the standard blocks between its blocks are read as the ROM reads them.",
                loader.about()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_ways_to_read_starts_with_the_default_and_names_every_loader() {
        let all = Loaders::all();
        assert_eq!(all[0], Loaders::Recognised);
        assert_eq!(all.len(), 1 + Loader::ALL.len());
        for (i, loader) in Loader::ALL.into_iter().enumerate() {
            assert_eq!(all[i + 1], Loaders::Only(loader));
            assert_eq!(Loader::by_name(loader.name()), Some(loader));
        }
        let titles: Vec<_> = all.iter().map(|l| l.title()).collect();
        assert_eq!(titles.len(), titles.iter().collect::<std::collections::HashSet<_>>().len(), "{titles:?}");
        assert!(all.iter().all(|l| !l.about().is_empty()));
    }
}
