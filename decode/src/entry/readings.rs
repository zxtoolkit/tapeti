// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! What a loader reads at one lock ([`Reading`]): the ROM's, a turbo loader's by its scheme, a
//! loader's whose code asks for what it loads, one by timings measured from the block's own
//! pulses; and which of two readings of one pilot prevails, the ROM's or the loader in force's
//! ([`by_loader`]).

use super::{Finding, Loaders};
use crate::framing::{
    measure, next_block, next_block_before, pilot_run_at, RawBlock, Scheme, BYTE_PULSES, LEADER_PAIRS,
    ONE_PAIR_LEAST, ROM, ZERO_PAIR_MOST,
};
use crate::loaders::{
    biturbo, bleepload, dinaload, edge, softlock, speedlock, zeta, Loader, BLEEPLOAD, DINALOAD, EDGE,
};
use crate::proof::{self, Proof};
use crate::pulses::Pulse;
use std::sync::atomic::AtomicBool;
use tapeti_core::types::{Block, Body, RomTimings};

/// Where the loader in force reads: the pulses from `search`, read where a header in front asked
/// for `asked` bytes, behind `blocks`, the blocks read so far, whose code a loader's asks are read
/// from.
pub(super) struct At<'a> {
    pub(super) pulses: &'a [Pulse],
    pub(super) search: usize,
    pub(super) asked: Option<usize>,
    /// The loaders the decode reads with: the ones the tape names, or one named for it.
    pub(super) loaders: Loaders,
    pub(super) blocks: &'a [Block],
    /// What the SpeedLock parts read so far say of the next (`speedlock::ahead`).
    pub(super) ahead: &'a speedlock::Ahead,
    pub(super) cancel: &'a AtomicBool,
}

/// What the loader in force read at a search, and what it says of what follows.
pub(super) struct InForce {
    pub(super) reading: Option<Reading>,
    /// Whether it is a SpeedLock part, which puts SpeedLock in force.
    pub(super) train: bool,
    /// Whether it is a BleepLoad or Dinaload sub-block inside its group.
    pub(super) sub_block: bool,
}

impl InForce {
    /// `reading`, which is neither a SpeedLock part nor a sub-block.
    fn of(reading: Option<Reading>) -> InForce {
        InForce { reading, train: false, sub_block: false }
    }
}

/// What `loader`, the loader in force, reads at `at`, past any reading of more bytes than a
/// standard block holds.
///
/// A standard block holds at most `STANDARD_MOST` bytes, so a reading of more by the ROM's loop,
/// such as one through SpeedLock's mid-syncs, is no block: its signal stays raw and the search
/// goes on behind it.
pub(super) fn next_reading(at: &At, loader: Loader) -> InForce {
    let mut search = at.search;
    loop {
        let found = in_force(&At { search, ..*at }, loader);
        match &found.reading {
            Some(r) if r.blocks.iter().any(|(b, _)| oversize(b)) => search = r.bits_end.max(search + 1),
            _ => return found,
        }
    }
}

/// What `loader` reads at `at`: the ROM's reading of the pilot there and the loader's own, of which
/// [`by_loader`] keeps the one that prevails, the loader's read as its code asks where it asks.
fn in_force(at: &At, loader: Loader) -> InForce {
    match loader {
        Loader::Rom => at.rom_in_force(at.rom(), at.loaders == Loaders::Recognised),
        Loader::SpeedLock => InForce::of(at.speedlock(at.rom())),
        Loader::Bleepload => at.bleepload(at.rom()),
        Loader::Zeta => InForce::of(at.zeta()),
        Loader::Softlock => InForce::of(at.softlock()),
        Loader::Biturbo => at.biturbo(),
        Loader::Edge => at.edge(),
        Loader::Dinaload => at.dinaload(),
        l => InForce::of(at.prevailing(at.own(l), None)),
    }
}

impl At<'_> {
    /// The ROM's reading here, read as a header in front asked, if one did: a loader's ask is not the
    /// ROM's.
    fn rom(&self) -> Option<RawBlock> {
        next_block(self.pulses, self.search, self.asked, &ROM, self.cancel)
    }

    /// The loader in force's own reading here ([`own_reading`]).
    fn own(&self, loader: Loader) -> Option<Reading> {
        own_reading(self.pulses, self.search, loader, self.cancel, self.ahead)
    }

    /// Of the ROM's reading `rom` and the loader's `own`, the one that prevails ([`by_loader`]).
    fn by_loader(&self, rom: Option<RawBlock>, own: Option<Reading>, ask: Option<Ask>) -> Option<Reading> {
        by_loader(self.pulses, rom, own, self.asked, ask)
    }

    /// Of the ROM's reading here and the loader's `own`, the one that prevails ([`by_loader`]), the
    /// ROM's looked for no further than a block of it that could.
    ///
    /// A ROM block whose tone begins behind the loader's lock and at or behind its bits never
    /// prevails (`by_loader`'s order, 1), so the ROM's search stops where no tone can begin in front
    /// of them ([`next_block_before`]). Searched on to its next block, it would read every block
    /// the loader reads in front of that once for each of them.
    fn prevailing(&self, own: Option<Reading>, ask: Option<Ask>) -> Option<Reading> {
        let rom = match &own {
            Some(t) => {
                let before = (t.lock + 1).max(t.bits_from);
                next_block_before(self.pulses, self.search, before, self.asked, &ROM, self.cancel)
            }
            None => self.rom(),
        };
        by_loader(self.pulses, rom, own, self.asked, ask)
    }

    /// What the ROM in force reads ([`rom_in_force`]), a SpeedLock part looked for where
    /// `recognised`.
    fn rom_in_force(&self, rom: Option<RawBlock>, recognised: bool) -> InForce {
        let (reading, train) =
            rom_in_force(self.pulses, self.search, rom, self.asked, recognised, self.cancel, self.ahead);
        InForce { reading, train, sub_block: false }
    }

    /// SpeedLock's part, or a turbo block behind its parts.
    fn speedlock(&self, rom: Option<RawBlock>) -> Option<Reading> {
        let part = self.own(Loader::SpeedLock);
        // SpeedLock's reader is no scheme, and a release's code loads more than its parts:
        // the turbo blocks behind them (a 128K release's levels) are read by timings
        // measured from them where the ROM's lock and bytes come before any part's.
        let measured = rom
            .as_ref()
            .filter(|b| measurable(b, self.asked))
            .filter(|b| part.as_ref().is_none_or(|p| bytes_from(b) <= p.lock))
            .and_then(|b| measured_reading(self.pulses, b, self.search, self.cancel));
        self.by_loader(rom, measured.or(part), None)
    }

    /// BleepLoad's sub-block, read at the length its loader asks where its walk goes on, and
    /// whether it is inside its group.
    fn bleepload(&self, rom: Option<RawBlock>) -> InForce {
        let ask = bleepload::asks(self.blocks);
        let (pulses, search, cancel) = (self.pulses, self.search, self.cancel);
        let own = next_block(pulses, search, ask.as_ref().map(bleepload::Ask::len), &BLEEPLOAD, cancel);
        // A group looked for behind a group's end is there where the sub-block read at
        // the reader's length opens one; else nothing asked for the block, and both read
        // it again as a block of its own length.
        let opened = own.as_ref().is_some_and(|b| bleepload::opens_group(&b.data));
        let (rom, own, ask) = match ask {
            Some(a) if a.probe() && !opened => (
                next_block(pulses, search, None, &ROM, cancel),
                next_block(pulses, search, None, &BLEEPLOAD, cancel),
                None,
            ),
            ask => (rom, own, ask),
        };
        let asks = ask.as_ref().zip(own.as_ref()).map(|(a, b)| Ask::of(a.len(), b, &BLEEPLOAD));
        let found = self.by_loader(rom, own.map(|b| bleepload_reading(b, ask.as_ref())), asks);
        // Inside its group only where the loader's reading prevailed: a ROM block in an
        // asked sub-block's place stands behind the group's end.
        let sub_block = ask.is_some() && found.as_ref().is_some_and(|r| read_by(r, Loader::Bleepload));
        InForce { reading: found, train: false, sub_block }
    }

    /// ZetaLoad's part, read as its routine asks, or the pilot read by the row.
    fn zeta(&self) -> Option<Reading> {
        let ask = zeta::asks(self.blocks, self.loaders == Loaders::Only(Loader::Zeta));
        let part = ask.as_ref().and_then(|a| zeta::part(self.pulses, self.search, a, self.cancel));
        // Where the routine reads no part at the pilot (its flag is not the routine's: a
        // later side's own blocks, or a Block 2 whose flag misread) the pilot is read by
        // the row, as the pilots behind a part are.
        match part {
            Some((t, whole)) => {
                let ask = Ask::of_part(&t, whole, &zeta::ZETA_DATA);
                self.prevailing(Some(t), Some(ask))
            }
            None => self.prevailing(self.own(Loader::Zeta), None),
        }
    }

    /// Softlock's stream, read as its copy loads it, or the pilot read by the row.
    fn softlock(&self) -> Option<Reading> {
        let ask = softlock::asks(self.blocks, self.loaders == Loaders::Only(Loader::Softlock));
        let part = ask.as_ref().and_then(|a| softlock::part(self.pulses, self.search, a, self.cancel));
        // Where the copy loads no stream at the pilot (its first block's bytes at 5B00
        // are not the walk) the pilot is read by the row, as the pilots behind a part are.
        match part {
            Some((t, whole)) => {
                let ask = Ask::of_part(&t, whole, &t.scheme);
                self.prevailing(Some(t), Some(ask))
            }
            None => self.prevailing(self.own(Loader::Softlock), None),
        }
    }

    /// Biturbo's block, read as a part header's code calls it, or behind a part as the ROM in
    /// force or the rows read it.
    fn biturbo(&self) -> InForce {
        match biturbo::asks(self.blocks) {
            // Behind a part the menu's blocks are the ROM's or measured, as the ROM in force reads
            // them, and the next part header names the loader again; under the forced pick the rows
            // read them, as behind a part cut short at a block, whose blocks behind are its saver's.
            None if self.loaders == Loaders::Recognised && !biturbo::cut(self.blocks) => {
                self.rom_in_force(self.rom(), true)
            }
            None => InForce::of(self.prevailing(self.own(Loader::Biturbo), None)),
            // BITURBO II's bits lie just past the ROM's threshold, so the ROM reads a clean
            // block of its byte for byte and proves it; the call's is the loader's all the
            // same, by its timing.
            Some(call) => {
                let own = next_block(self.pulses, self.search, Some(call.len()), call.scheme(), self.cancel)
                    .map(|b| as_saved(self.pulses, self.search, b, call.scheme(), self.cancel));
                let ask = own.as_ref().map(|b| Ask::of(call.len(), b, call.scheme()));
                InForce::of(self.prevailing(own.map(|b| biturbo_reading(b, &call)), ask))
            }
        }
    }

    /// Edge's block, read as its routine's table asks, or behind the table as the ROM in force or
    /// the row reads it.
    fn edge(&self) -> InForce {
        match edge::asks(self.blocks) {
            // Behind the table's last block the game loads through the ROM: the ROM in force reads
            // what follows under the default, the row under the forced pick and behind a part cut
            // short at a block, whose blocks behind are still the routine's saver's.
            None if self.loaders == Loaders::Recognised && !edge::cut(self.blocks) => {
                self.rom_in_force(self.rom(), true)
            }
            None => InForce::of(self.prevailing(self.own(Loader::Edge), None)),
            // The ROM reads every pair of the block as a 0 bit, bytes of 0x00 that prove
            // nothing; the entry's is the loader's at the same pilot.
            Some(len) => {
                let own = next_block(self.pulses, self.search, Some(len), &EDGE, self.cancel);
                let ask = own.as_ref().map(|b| Ask::of(len, b, &EDGE));
                InForce::of(self.prevailing(own.map(|b| edge_reading(b, len)), ask))
            }
        }
    }

    /// Dinaload's sub-block, read at the length its loader block asks, and whether it is inside
    /// its group.
    fn dinaload(&self) -> InForce {
        let stream = dinaload::in_force(self.blocks);
        // The sub-block at the length the loader block asks; with no loader block in
        // the recording (a second side under the forced pick) each pilot read to where
        // its bits stop, as the row reads it, grouped all the same.
        let found = match stream {
            Some(s) => {
                let own = dinaload::next_sub_block(self.pulses, self.search, s.len, self.cancel);
                let ask = own.as_ref().map(|&(_, whole)| Ask { len: s.len, whole, scheme: DINALOAD });
                let own = own.map(|(b, whole)| dinaload_reading(b, s, whole, self.blocks));
                self.prevailing(own, ask)
            }
            None => {
                let own = self.own(Loader::Dinaload).map(|r| grouped(r, dinaload::GROUPS[0], self.blocks));
                self.prevailing(own, None)
            }
        };
        let sub_block = found.as_ref().is_some_and(|r| read_by(r, Loader::Dinaload));
        InForce { reading: found, train: false, sub_block }
    }
}

/// What a loader read at one lock: one block, or the blocks of a part a loader reads as one (a
/// train, a marker, its bytes and what chains behind them), each with the pulses of its signal.
///
/// The entry loop pushes the blocks as they are, their findings moved along to their place, and
/// goes on from `end`.
pub(crate) struct Reading {
    /// The scheme whose lock found it, and whose timings a loader's block is written at.
    pub scheme: Scheme,
    /// Each block with the pulses of its signal: the first and the one after the last. A block
    /// with no signal of its own, such as a group's start, has an empty range where it lies.
    pub blocks: Vec<(Body, std::ops::Range<usize>)>,
    /// What was found of them, each numbered from this reading's first block.
    pub findings: Vec<Finding>,
    /// The first pulse of the tone the lock locked on ([`RawBlock::tone`]).
    pub lock: usize,
    /// The first pulse of its first block's bits, behind its sync ([`bytes_from`]); a part's
    /// lock, whose reader reads its tones and marker before any byte.
    pub bits_from: usize,
    /// The pulse after the last whole byte: where the next block is looked for.
    pub end: usize,
    /// Where the bits stop: past `end` where they ran on past the length asked for.
    pub bits_end: usize,
    /// Half a pilot pair, the mean of those the lock measured.
    pub pilot_half: f64,
    /// Whether the bits stopped short of the block's end ([`Loss::Rest`](super::Loss::Rest)).
    pub cut: bool,
    /// The length a ROM header among its blocks asks the next block for ([`proof::asks`]).
    pub asks: Option<usize>,
    /// Where a decryption stage or other signal its loader reads starts in front of it: the
    /// pulses from there to its first block are raw signal whatever they hold, since its loader
    /// may count their edges.
    pub stage: Option<usize>,
}

impl Reading {
    /// The first pulse of its signal.
    pub fn start(&self) -> usize {
        self.blocks.first().map_or(self.end, |(_, signal)| signal.start)
    }

    /// The bytes of its first block of data, if it holds one.
    pub fn image(&self) -> Option<&[u8]> {
        self.blocks.iter().find_map(|(body, _)| proof::image_of(body))
    }

    /// Counts one pulse more in the pilot of its first block that counts its pilot's pulses,
    /// behind any group or loop start: the pilot's first half, which rises out of the pause in
    /// front at the pause's level and has no edge of its own. A part's first burst lies outside
    /// any loop for this: inside one, that half would be counted once a pass.
    pub fn add_pilot_pulse(&mut self) {
        for (body, _) in &mut self.blocks {
            match body {
                Body::Turbo { pilot_len: count, .. } | Body::PureTone { count, .. } => {
                    *count = count.saturating_add(1);
                    return;
                }
                Body::GroupStart { .. } | Body::LoopStart { .. } => {}
                _ => return,
            }
        }
    }
}

/// How `b` was read, as findings about block 0: what every loader's reading says of its block.
fn how_read(b: &RawBlock) -> Vec<Finding> {
    let mut findings = Vec::new();
    if b.merged_sync {
        findings.push(Finding::MergedSync { block: 0 });
    }
    if b.short_leader {
        findings.push(Finding::ShortLeader { block: 0, checksum: false });
    }
    if b.asymmetric > 0 {
        findings.push(Finding::Asymmetric { block: 0, bits: b.asymmetric, disputed: b.disputed });
    }
    if !b.near.is_empty() {
        findings.push(Finding::NearThreshold { block: 0, bits: b.near.clone(), disputed: false });
    }
    if b.lost_lobes > 0 {
        findings.push(Finding::LostLobe { block: 0, checksum: false, disputed: b.disputed });
    }
    findings
}

/// The ROM's reading `b`, read where a header in front asked for `expected` bytes, as a standard
/// block with what its bytes say: a last byte filled out, a copier's stray zero, a checksum that
/// fails, a block shorter than asked. Without a header to say how long it is, a block ends where
/// its bits stop, and a wrong checksum says they stopped before the saver's did; so do bits that
/// stop inside a byte.
pub(crate) fn rom_reading(b: RawBlock, expected: Option<usize>) -> Reading {
    let mut findings = how_read(&b);
    if b.used_bits < 8 {
        let completes = proof::xor_ok(&b.data);
        findings.push(Finding::PartialFinalByte { block: 0, used_bits: b.used_bits, completes });
    }
    if b.stray_zero {
        findings.push(Finding::StrayZero { block: 0 });
    }
    let bad = proof::of(&b.data) == Proof::None;
    if bad {
        findings.push(Finding::BadChecksum { block: 0 });
    }
    if b.short {
        findings.push(Finding::Short { block: 0, expected: expected.unwrap_or(0), read: b.data.len() });
    }
    Reading {
        scheme: ROM,
        findings,
        lock: b.tone,
        bits_from: bytes_from(&b),
        end: b.end,
        bits_end: b.bits_end,
        pilot_half: b.pilot_half,
        cut: b.short || b.used_bits < 8 || expected.is_none() && bad,
        asks: proof::asks(&b.data),
        stage: None,
        blocks: vec![(Loader::Rom.block_at(&ROM, b.data, b.pilot_pulses, b.used_bits), b.tone..b.end)],
    }
}

/// `loader`'s reading `b` by `scheme`, as the block it is written at ([`Loader::block_at`]). A
/// turbo loader's block ends where its bits stop, and says how many of its last byte's bits it
/// holds; nothing says it stopped short, and nothing asks for the next. Where its loader checks
/// the ROM's checksum, the whole bytes say whether it holds ([`Finding::ReadBy`]).
fn turbo_reading(b: RawBlock, loader: Loader, scheme: &Scheme) -> Reading {
    let mut findings = how_read(&b);
    let whole = &b.data[..b.data.len() - usize::from(b.used_bits < 8)];
    let checked = scheme.checksum.then(|| proof::of(whole) != Proof::None);
    findings.push(Finding::ReadBy { block: 0, loader, checked });
    if checked == Some(false) {
        findings.push(Finding::BadChecksum { block: 0 });
    }
    Reading {
        scheme: *scheme,
        findings,
        lock: b.tone,
        bits_from: bytes_from(&b),
        end: b.end,
        bits_end: b.bits_end,
        pilot_half: b.pilot_half,
        cut: false,
        asks: None,
        stage: None,
        blocks: vec![(loader.block_at(scheme, b.data, b.pilot_pulses, b.used_bits), b.tone..b.end)],
    }
}

/// BleepLoad's reading `b` of a sub-block its loader asked for (`ask`), or of a block of its own
/// length where nothing asked: a turbo block at the ROM's timings ([`turbo_reading`]), with its
/// group's start in front where it is a group's first and its end behind where the group ends
/// there ([`bleepload::Ask::closes`]). A sub-block short of the length asked stopped short
/// ([`Loss::Rest`](super::Loss::Rest)).
fn bleepload_reading(b: RawBlock, ask: Option<&bleepload::Ask>) -> Reading {
    let Some(ask) = ask else { return turbo_reading(b, Loader::Bleepload, &BLEEPLOAD) };
    let short = b.short;
    let closes = short || b.used_bits < 8 || ask.closes(&b.data);
    let (first, group) = (ask.first(), ask.group());
    let mut r = turbo_reading(b, Loader::Bleepload, &BLEEPLOAD);
    r.cut = short;
    let (start, end) = (r.start(), r.end);
    if first {
        for f in &mut r.findings {
            if let Some(k) = f.block_mut() {
                *k += 1;
            }
        }
        r.blocks.insert(0, (Body::GroupStart { name: format!("{}{group}", bleepload::GROUP) }, start..start));
    }
    if closes {
        r.blocks.push((Body::GroupEnd, end..end));
    }
    r
}

/// What the ROM in force reads from `search`, `rom` being its own reading of the pulses there,
/// read where a header in front asked for `asked` bytes; and whether it is a SpeedLock part,
/// which puts SpeedLock in force.
///
/// While the tape names its loaders (`recognised`), what the ROM leaves in front of its bytes
/// is tried for a SpeedLock part, and a block its own lock read whose bits are a loader's two
/// classes is read again by timings measured from them (`measured_reading`); the two readings
/// of one pilot go through `by_loader`. A composite part's lead-in is a pilot the ROM locks on
/// as well, so a part is looked for up to where the ROM's bytes begin, and one whose lock lies
/// inside the ROM's leader is the same pilot (`rom_over_part`).
fn rom_in_force(
    pulses: &[Pulse],
    mut search: usize,
    mut rom: Option<RawBlock>,
    asked: Option<usize>,
    recognised: bool,
    cancel: &AtomicBool,
    ahead: &speedlock::Ahead,
) -> (Option<Reading>, bool) {
    loop {
        let until = rom.as_ref().map_or(pulses.len(), bytes_from);
        let heard = match recognised.then(|| speedlock::part(pulses, search, until, true, cancel, ahead)) {
            Some(Ok(p))
                if rom
                    .as_ref()
                    .is_none_or(|r| p.reading.lock < r.tone || !rom_over_part(r, asked, p.clicked)) =>
            {
                return (Some(p.reading), true)
            }
            Some(Err(heard)) => heard,
            _ => speedlock::Heard::default(),
        };
        // A part passed over whose marker read whole, its check failing, is a part all the same, and is
        // said lost wherever its signal stays raw (`speedlock::heard`).
        if let Some(b) = rom.as_ref() {
            // Where the ROM's reading runs into it, the ROM read the false starts, the clicks or the
            // lead-in in front as pilot and the part's tones, marker or bytes as its own.
            let into = |to: Option<usize>| to.is_some_and(|to| to > b.tone);
            // The proof the ROM's reading needs to stand over the part it runs into.
            let least = if into(heard.to) {
                // Past chance behind a train's end pair or a lead-in's tones, as the ROM's reading
                // prevails over any loader's whose check does not hold (`by_loader`, 6): its reading
                // of a part's bits checks out by chance one time in 256.
                Some(Proof::Verified)
            } else if into(heard.clicked_to) {
                // The checksum alone behind a train whose end is a pair of a click's length: a ROM block's
                // pilot with a pair its sync loop takes as more pilot, a burst's count behind that and the
                // block's own sync pair is such a train to every pulse, and a Spectrum loads the block.
                Some(Proof::Checksum)
            } else {
                None
            };
            // A reading that does not stand over the part (`rom_over_failing_part`) is no block
            // either: its signal stays raw, as it does where the ROM's leader does not lock there, and
            // the search goes on behind it.
            if least.is_some_and(|least| !rom_over_failing_part(b, asked, least)) {
                search = b.end.max(search + 1);
                rom = next_block(pulses, search, asked, &ROM, cancel);
                continue;
            }
        }
        let measured = rom
            .as_ref()
            .filter(|b| recognised && measurable(b, asked))
            .and_then(|b| measured_reading(pulses, b, search, cancel));
        return (by_loader(pulses, rom, measured, asked, None), false);
    }
}

/// Dinaload's reading `b` of a sub-block its loader block asked for (`stream`), `whole` at the
/// length asked or cut by the recording's end: a turbo block at the ROM's timings
/// ([`turbo_reading`]) with the parity's verdict, in its group ([`grouped`]). A sub-block cut by
/// the recording's end stopped short ([`Loss::Rest`](super::Loss::Rest)).
fn dinaload_reading(b: RawBlock, stream: dinaload::Stream, whole: bool, blocks: &[Block]) -> Reading {
    let read = b.data.len();
    let mut r = turbo_reading(b, Loader::Dinaload, &DINALOAD);
    if !whole {
        r.findings.push(Finding::Short { block: 0, expected: stream.len, read });
        r.cut = true;
    }
    grouped(r, dinaload::group_stem(stream.signature), blocks)
}

/// Edge's reading `b` of the block its routine's table asked `len` bytes for: a turbo block at
/// the saver's timings with the parity's verdict ([`turbo_reading`]). A block short of its entry
/// is the tape's shorter block, written as read, and stopped short
/// ([`Loss::Rest`](super::Loss::Rest)): the part ends with it.
fn edge_reading(b: RawBlock, len: usize) -> Reading {
    let short = b.short || b.used_bits < 8;
    let read = b.data.len();
    let mut r = turbo_reading(b, Loader::Edge, &EDGE);
    if short {
        r.findings.push(Finding::Short { block: 0, expected: len, read });
        r.cut = true;
    }
    r
}

/// `r`, a Dinaload sub-block's reading, with its group's start in front where it opens one
/// ([`dinaload::opens_group`]), named `stem` and the next number across the tape, behind the end
/// of a group still open; as it is otherwise.
fn grouped(mut r: Reading, stem: &str, blocks: &[Block]) -> Reading {
    let pilot = r.blocks.iter().find_map(|(body, _)| match body {
        Body::Turbo { pilot_len, .. } => Some(usize::from(*pilot_len)),
        _ => None,
    });
    if !pilot.is_some_and(|p| dinaload::opens_group(p, blocks)) {
        return r;
    }
    let start = r.start();
    let mut front = Vec::new();
    if dinaload::open_group(blocks) {
        front.push((Body::GroupEnd, start..start));
    }
    front.push((Body::GroupStart { name: format!("{stem}{}", dinaload::groups(blocks) + 1) }, start..start));
    for f in &mut r.findings {
        if let Some(k) = f.block_mut() {
            *k += front.len();
        }
    }
    front.extend(r.blocks);
    r.blocks = front;
    r
}

/// The block a loader's code asked `b`'s length of, read by `scheme` from `search`, as its saver
/// wrote it: where the bits ran on past that length ([`RawBlock::bits_end`]), the same lock read
/// to where they stop, if that is a longer block of the same first bytes whose check byte holds
/// over all of it; else `b`.
///
/// A routine that checks nothing of its own, as Biturbo's first does, loads the bytes its call
/// counts and returns, and the tape plays on through whatever the saver wrote behind them. The
/// check byte is the saver's, written at the end of the block it saved, so it is what says where
/// that block ends.
fn as_saved(pulses: &[Pulse], search: usize, b: RawBlock, scheme: &Scheme, cancel: &AtomicBool) -> RawBlock {
    if b.short || b.used_bits < 8 || b.bits_end <= b.end {
        return b;
    }
    match next_block(pulses, search, None, scheme, cancel) {
        Some(on)
            if on.tone == b.tone
                && on.used_bits == 8
                && on.data.len() > b.data.len()
                && on.data.starts_with(&b.data)
                && proof::xor_ok(&on.data) =>
        {
            on
        }
        _ => b,
    }
}

/// Biturbo's reading `b` of the block a part header's code asked for (`ask`): a turbo block at
/// its routine's saver's timings with the check byte's verdict ([`turbo_reading`]). A block
/// short of the length asked is the tape's shorter block, written as read, and stopped short
/// ([`Loss::Rest`](super::Loss::Rest)): the part ends with it.
fn biturbo_reading(b: RawBlock, ask: &biturbo::Ask) -> Reading {
    let short = b.short || b.used_bits < 8;
    let read = b.data.len();
    let mut r = turbo_reading(b, Loader::Biturbo, ask.scheme());
    if short {
        r.findings.push(Finding::Short { block: 0, expected: ask.len(), read });
        r.cut = true;
    }
    r
}

/// The reading of the pulses from `search` by timings measured from `b`, the ROM's reading of a
/// block behind a pilot its own lock took; `None` where `b`'s bits are not a loader's two
/// classes the ROM reads as one ([`measure`]).
///
/// The same pilot is read once more by the ROM's loop at the measured pace
/// ([`crate::framing::Measured::scheme`]) and written at the measurement: each length to the whole
/// T-state under it, as [`Loader::block_at`] writes a scheme's, the sync pair in the order the ROM's
/// sync loop reads it in step ([`crate::framing::Measured::written_sync`]), the pilot's pulses as
/// counted and the bits of its last byte as read. Nothing says it stopped short or asks for the
/// next.
fn measured_reading(pulses: &[Pulse], b: &RawBlock, search: usize, cancel: &AtomicBool) -> Option<Reading> {
    let m = measure(pulses, b)?;
    let scheme = m.scheme();
    // The timings are `b`'s, so only a reading of `b`'s pilot is written at them: the scheme's leader,
    // the ROM's, locks where the ROM's did, a pulse either way under hiss. A lock in front, on a short
    // leader the ROM's passed over, is another block's, and the pilot is then read from the ROM's lock.
    let on_pilot = |r: &RawBlock| (b.tone..bytes_from(b)).contains(&r.tone) && !r.short_leader;
    let (from, read) = [search, b.tone].into_iter().find_map(|from| {
        next_block(pulses, from, None, &scheme, cancel).filter(on_pilot).map(|r| (from, r))
    })?;
    let alike = |o: &RawBlock| o.tone == read.tone && o.data == read.data && o.used_bits == read.used_bits;
    // Each scheme of every loader but the ROM's and SpeedLock's, whose reader is no scheme, reads the
    // same pilot, and the first to read the same bytes is named ([`Finding::Measured`]).
    let matches =
        Loader::ALL.into_iter().filter(|l| !matches!(l, Loader::Rom | Loader::SpeedLock)).find(|l| {
            l.schemes().iter().any(|s| next_block(pulses, from, None, s, cancel).is_some_and(|o| alike(&o)))
        });
    let mut findings = how_read(&read);
    findings.push(Finding::Measured { block: 0, matches });
    let t = |x: f64| x as u16;
    let signal = read.tone..read.end;
    let bits_from = bytes_from(&read);
    let (sync1, sync2) = m.written_sync();
    let body = Body::Turbo {
        pilot: t(m.pilot),
        sync1: t(sync1),
        sync2: t(sync2),
        zero: t(m.zero),
        one: t(m.one),
        pilot_len: read.pilot_pulses.min(usize::from(u16::MAX)) as u16,
        used_bits: read.used_bits,
        pause: 0,
        data: read.data,
    };
    Some(Reading {
        scheme,
        findings,
        lock: read.tone,
        bits_from,
        end: read.end,
        bits_end: read.bits_end,
        pilot_half: read.pilot_half,
        cut: false,
        asks: None,
        stage: None,
        blocks: vec![(body, signal)],
    })
}

/// The loader in force's reading of the pulses from `from`: by its one scheme, the prevailing one
/// of its schemes' readings ([`Loader::schemes`]), or for SpeedLock its part reader
/// (`speedlock::part`) given `ahead`, what the parts before it say of it.
///
/// At different pilots the earlier prevails. At one pilot a scheme misreads another's bits, so
/// the reading prevails whose bits, at the speed its pilot measures, lie nearest the length its
/// own scheme's saver writes; a tie, which only a stream almost all of 1 bits comes near, goes to
/// the first scheme.
fn own_reading(
    pulses: &[Pulse],
    from: usize,
    loader: Loader,
    cancel: &AtomicBool,
    ahead: &speedlock::Ahead,
) -> Option<Reading> {
    if loader == Loader::SpeedLock {
        return speedlock::part(pulses, from, pulses.len(), false, cancel, ahead).ok().map(|p| p.reading);
    }
    // A scheme misreads another's bits as 0s where its windows hold both of the other's pairs under
    // its threshold (Power-Load's slow scheme in the fast one's bits) or runs out at the other's first
    // 1 bit where its loop is shorter (the fast scheme in the slow one's): not the length its saver writes.
    let off = |b: &RawBlock, scheme: &Scheme| {
        let (sum, count) = bit_pairs(pulses, b);
        let saved = 2.0 * b.pilot_half / scheme.pilot * (count[1] * scheme.one + count[0] * scheme.zero);
        ((sum[0] + sum[1]) / saved).ln().abs()
    };
    let rank = |(b, scheme): &(RawBlock, &Scheme)| (std::cmp::Reverse(b.tone), -off(b, scheme));
    let schemes = loader.schemes();
    let prevailing = |before: usize| {
        schemes
            .iter()
            .filter_map(|scheme| {
                next_block_before(pulses, from, before, None, scheme, cancel).map(|b| (b, scheme))
            })
            .reduce(|a, b| if rank(&b) > rank(&a) { b } else { a })
    };
    // A block whose tone begins behind that of one another scheme read never prevails, so of several
    // schemes each is searched no further than a reach behind `from`: on to its next block, one that
    // reads none near would read every block the others read in front of that once for each of them.
    let mut reach = if schemes.len() > 1 { usize::from(RomTimings::PILOT_HEADER) } else { usize::MAX };
    loop {
        let before = from.saturating_add(reach);
        let found = prevailing(before);
        if found.is_some() || before >= pulses.len() {
            return found.map(|(b, scheme)| turbo_reading(b, loader, scheme));
        }
        // From as many pulses as a header's whole pilot, twice as far each time none reads a block.
        reach = reach.saturating_mul(2);
    }
}

/// The pairs of the bits of `b`'s whole bytes, summed and counted for 0 bits and for 1 bits.
///
/// A byte's eight pairs are the last sixteen pulses before the next byte's, so a reading's
/// whole bytes hold their bits in the pulses before their end.
fn bit_pairs(pulses: &[Pulse], b: &RawBlock) -> ([f64; 2], [f64; 2]) {
    let whole = &b.data[..b.data.len() - usize::from(b.used_bits < 8)];
    let end = if b.used_bits < 8 { b.end.saturating_sub(2 * usize::from(b.used_bits)) } else { b.end };
    let from = end.saturating_sub(whole.len() * 16);
    let bits = whole.iter().flat_map(|&v| (0..8).map(move |k| v >> (7 - k) & 1 == 1));
    let (mut sum, mut count) = ([0.0; 2], [0.0; 2]);
    for (pair, one) in pulses[from..end].chunks(2).zip(bits) {
        sum[usize::from(one)] += pair.iter().map(|p| p.tstates).sum::<f64>();
        count[usize::from(one)] += 1.0;
    }
    (sum, count)
}

/// What a loader's code asked of a pilot, where it asked: a length, whether its reading is whole at
/// it, and the scheme its saver writes the bits by.
#[derive(Clone, Copy, Debug)]
struct Ask {
    /// The bytes asked, flag and check byte included.
    len: usize,
    /// Whether the loader's reading holds them all, its last byte whole.
    whole: bool,
    /// The scheme of the bits asked for: a part's reading carries its lock's, whose bits may be
    /// another's (ZetaLoad's data loop).
    scheme: Scheme,
}

impl Ask {
    /// What a loader's code asked of `b`, `len` bytes by `scheme`, where `b` is its reading of them.
    fn of(len: usize, b: &RawBlock, scheme: &Scheme) -> Ask {
        Ask { len, whole: b.data.len() >= len && !b.short && b.used_bits == 8, scheme: *scheme }
    }

    /// A part's ask: the length of its first block of data, whether the part is whole, and the
    /// scheme of its bits.
    fn of_part(t: &Reading, whole: bool, scheme: &Scheme) -> Ask {
        Ask { len: t.image().map_or(0, <[u8]>::len), whole, scheme: *scheme }
    }
}

/// Whose saver wrote the bits of the ROM's reading of a pilot a loader read too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Saver {
    /// The loader's, by their length or shape ([`saved_by`]).
    Loader,
    /// The ROM's.
    Rom,
    /// Neither can be told: the loader's saver writes the ROM's bits.
    Neither,
}

/// Whose saver wrote the bits of `rom`, the ROM's reading of a pilot `own` read too.
fn saver(pulses: &[Pulse], rom: &RawBlock, own: &Scheme) -> Saver {
    if own.zero == ROM.zero && own.one == ROM.one {
        Saver::Neither
    } else if saved_by(pulses, rom, own) {
        Saver::Loader
    } else {
        Saver::Rom
    }
}

/// Whether the ROM reads `scheme`'s bits to the same bytes: its 0 pair under the ROM's threshold
/// band at every position ([`ZERO_PAIR_MOST`]) and its 1 pair over it ([`ONE_PAIR_LEAST`]).
fn rom_reads(scheme: &Scheme) -> bool {
    2.0 * scheme.zero <= ZERO_PAIR_MOST && 2.0 * scheme.one >= ONE_PAIR_LEAST
}

/// What `t`'s first block of data proves by its loader's own check, as the merge ranks it: nothing
/// where the check fails, its loader makes none, or a gap or a last byte filled out stands in it.
fn own_proof(t: &Reading) -> Proof {
    let Some(i) = t.blocks.iter().position(|(body, _)| proof::image_of(body).is_some()) else {
        return Proof::None;
    };
    let (loader, checked) = t
        .findings
        .iter()
        .find_map(|f| match f {
            Finding::ReadBy { block, loader, checked } if *block == i => Some((*loader, *checked)),
            _ => None,
        })
        .unwrap_or((Loader::Rom, None));
    let (data, used_bits) = match &t.blocks[i].0 {
        Body::Turbo { data, used_bits, .. } | Body::PureData { data, used_bits, .. } => (data, *used_bits),
        _ => return Proof::None,
    };
    if checked != Some(true) {
        return Proof::None;
    }
    let partial = used_bits < 8;
    let whole = &data[..data.len() - usize::from(partial)];
    let proof = if loader == Loader::Dinaload { proof::of(whole) } else { proof::of_checked(whole) };
    if partial {
        proof::filled_out(proof)
    } else {
        proof
    }
}

/// Of the ROM's reading `rom`, read where a header in front asked for `expected` bytes, and the
/// loader in force's reading `own` of the pulses from one place, the one that prevails; `ask` what
/// the loader's code asked of the pilot, where it asked.
///
/// One order for every loader, whose facts are its inputs: its steps, 0 to 6, are numbered in
/// the body, each on the branch that takes it.
fn by_loader(
    pulses: &[Pulse],
    rom: Option<RawBlock>,
    own: Option<Reading>,
    expected: Option<usize>,
    ask: Option<Ask>,
) -> Option<Reading> {
    // 0. A ROM reading no standard block holds never prevails over another.
    let rom = rom.filter(|r| r.data.len() <= STANDARD_MOST || own.is_none());
    let (r, t) = match (rom, own) {
        (None, None) => return None,
        (Some(r), None) => return Some(rom_reading(r, expected)),
        (None, Some(t)) => return Some(t),
        (Some(r), Some(t)) => (r, t),
    };
    // 1. At different pilots the earlier prevails: the loader's where its bits begin at or before
    // the ROM's lock. A lock on the same tone that counts fewer leader pairs, or that a click broke
    // the ROM's leader in front of, is the same pilot.
    if t.lock < r.tone && t.bits_from <= r.tone {
        return Some(t);
    }
    // The ROM's where its bytes begin at or before the loader's lock. A lock inside the ROM's leader
    // is the same pilot: a tone running straight into the pilot, as a decryption stage can, is
    // leader to the ROM's loop, whose window is wider than the pilot's own.
    if r.tone < t.lock && bytes_from(&r) <= t.lock {
        return Some(rom_reading(r, expected));
    }
    let proof = rom_proof(&r, expected);
    // A header the ROM honours, as Alkatraz's and Excelerator's program headers, named with control
    // codes, are.
    let honoured = r.used_bits == 8 && proof::asks(&r.data).is_some();
    // 2. A header the ROM honours, or a block answering the ROM header in front ([`Proof::Answer`]),
    // is the ROM's: the ROM is what loads it.
    if honoured || proof >= Proof::Answer {
        return Some(rom_reading(r, expected));
    }
    // 3. A part whose check holds is the loader's.
    if checked_part(&t) {
        return Some(t);
    }
    // The ROM reads a loader's bits as one value repeated, none of whose pairs times its loop out:
    // its reading proves nothing, and reads on past nothing.
    let repeated = r.data.windows(2).all(|w| w[0] == w[1]);
    // A loader's reading that ran out at the next block's pilot ended with its block, and the ROM's
    // byte read into that pilot counts for nothing.
    let at_pilot = || {
        (t.end..(t.end + BYTE_PULSES).min(pulses.len()))
            .any(|k| pilot_run_at(pulses, k, t.pilot_half, &t.scheme))
    };
    // A measured scheme's bit loop times out sooner than the ROM's below the ROM's speed
    // (`measured_reading`), so the ROM reads a trailing pair or two past it wherever the signal
    // runs on: only a ROM reading longer by more than a byte has read on past where its bits ran out.
    let measured = t.findings.iter().any(|f| matches!(f, Finding::Measured { .. }));
    let slack = if measured { BYTE_PULSES } else { 0 };
    let runs_on = || r.end > t.end + slack && !repeated && !at_pilot();
    if let Some(ask) = ask {
        let saver = saver(pulses, &r, &ask.scheme);
        let proves = proof >= Proof::Checksum;
        // Longer than the ask by more than one value repeated: a checksum holds over any even count
        // of one value, so the 1 bits a sub-block runs on into, read as bytes of `FFh`, are no
        // block the ROM read past the ask.
        let past = r.data.get(ask.len..).unwrap_or_default();
        let longer = !past.is_empty() && !(past.len() >= 2 && past.windows(2).all(|w| w[0] == w[1]));
        let roms = if ask.whole {
            // 4. A block the loader's code asked for, read whole, is the loader's by its timing, also
            // where its saver wrote it longer than the code asks. The timing says whose saver wrote the
            // bits only where the ROM reads them to the same bytes: a faster scheme's it reads as 0s.
            let ends = !r.short;
            // It is the ROM's where the ROM's reading proves itself at the ROM's saver's timings or,
            // the savers writing the same bits, past the ask (a standard block the game loads in its
            // place), or is longer and ends as a block ends where the loader's check proves nothing.
            saver != Saver::Loader
                && (proves && (saver == Saver::Rom || longer)
                    || own_proof(&t) < Proof::Checksum && longer && ends && rom_reads(&ask.scheme))
        } else {
            // 5. One cut short of the ask is the loader's unless the ROM's reading proves itself and
            // its saver is not the loader's, or runs on past the cut where the ROM reads the scheme's
            // bits to the same bytes, keeping the cut reading's bytes; where it does not, it reads 0s.
            proves && saver != Saver::Loader || rom_reads(&ask.scheme) && runs_on()
        };
        if roms {
            return Some(rom_reading(r, expected));
        }
        return Some(t);
    }
    // 6. Where nothing asked. Here the loader read the ROM's very bytes, more than one value, under a
    // checksum that holds, as Injectaload's windows, which hold the ROM's pairs, do.
    let alike = proof > Proof::None && !repeated && t.image().is_some_and(|d| d.starts_with(&r.data));
    // A measured scheme (`measured_reading`) is fitted to the bits it reads, so the timing does not
    // tell its saver from the ROM's: where the ROM reads a block past chance, as it can where the
    // measured 1 bits lie over the bottom of its band, the block is the ROM's.
    if measured && proof >= Proof::Verified {
        return Some(rom_reading(r, expected));
    }
    // Where both read the same bytes the timing decides (`saved_by`), or a loader's whole lock on
    // fewer leader pairs than the ROM's, as BleepLoad's, where the ROM's reading stands behind a short
    // leader: the ROM's `LD-LEADER` would not have locked there, so the ROM is not what loads it.
    let fewer = r.short_leader && t.scheme.leader_pairs < LEADER_PAIRS && whole_lock(&t);
    if alike && (fewer || saved_by(pulses, &r, &t.scheme)) {
        return Some(t);
    }
    // Otherwise the ROM's prevails where its bytes prove themselves past chance, which a turbo
    // loader's never do, are the loader's very bytes, or read on past where the loader's ran out
    // (Alkatraz's at a ROM block's first 1 bit) and are neither repeated nor run into a pilot.
    if proof >= Proof::Verified || alike || runs_on() {
        Some(rom_reading(r, expected))
    } else {
        // The loader's prevails, since it is what is loading the tape.
        Some(t)
    }
}

/// Whether the ROM's reading `b`, read where a header in front asked for `expected` bytes, may be
/// read again by timings measured from it ([`measured_reading`]): the ROM's own lock, whole, its
/// sync loop's own sync pair, and no header asking for the block, which makes it the ROM's
/// whatever it holds, answered or failed.
fn measurable(b: &RawBlock, expected: Option<usize>) -> bool {
    expected.is_none() && !b.short_leader && b.sync.is_some()
}

/// The most bytes a standard block holds, flag and checksum included: its length is 16 bits.
const STANDARD_MOST: usize = 0xFFFF;

/// Whether `body` is a standard block of more bytes than one holds ([`STANDARD_MOST`]).
fn oversize(body: &Body) -> bool {
    matches!(body, Body::Standard { data, .. } if data.len() > STANDARD_MOST)
}

/// Where the ROM's bytes begin in its reading `r`: behind its sync pair, or a merged form's as
/// many pulses before its end as its bytes take.
pub(crate) fn bytes_from(r: &RawBlock) -> usize {
    r.sync.map_or(r.end.saturating_sub(16 * r.data.len()), |(_, second)| second + 1)
}

/// How far the ROM's reading `r` proves itself, read where a header in front asked for `expected`
/// bytes: a last byte filled out with 0s proves nothing ([`proof::filled_out`]).
fn rom_proof(r: &RawBlock, expected: Option<usize>) -> Proof {
    let proof = match expected {
        Some(n) => proof::answering(&r.data, n),
        None => proof::of(&r.data),
    };
    if r.used_bits < 8 {
        proof::filled_out(proof)
    } else {
        proof
    }
}

/// Whether the ROM's reading `r`, read where a header in front asked for `expected` bytes,
/// prevails over a SpeedLock part read at the same pilot whose check holds: a part's lock lies
/// inside the ROM's leader, before its bytes begin, where a composite part's lead-in, the ROM's
/// own pilot, puts it.
///
/// The part is its lead-in or train, its tones, its marker and its bytes read whole under its
/// loader's check, which no ROM block's bits make; the ROM's reading of them is the bits of one
/// or more sub-blocks and the mid-syncs between run together, under a checksum that holds by
/// chance where it holds, however long. So the part prevails unless the ROM's reading answers the
/// header in front ([`Proof::Answer`]) or is a header the ROM honours ([`proof::asks`]).
fn rom_over_part(r: &RawBlock, expected: Option<usize>, clicked: bool) -> bool {
    let honoured = r.used_bits == 8 && proof::asks(&r.data).is_some();
    // Behind a train whose end is a pair of a click's length (`clicked`) the ROM's reading prevails
    // on its checksum, as it stands there over a part whose check fails (`rom_over_failing_part`):
    // such a train is a ROM block's pilot and sync as well.
    let least = if clicked { Proof::Checksum } else { Proof::Answer };
    // The part's check, which holds where it comes out clean at any of its last bytes under any
    // marker that reads whole, holds by chance over a ROM block's bits far more often than the
    // ROM's checksum does over a clicking part's, which it reads as 0s.
    rom_proof(r, expected) >= least || honoured
}

/// Whether the ROM's reading `r`, read where a header in front asked for `expected` bytes, stands
/// over a SpeedLock part passed over at the same signal, whose marker read whole and whose check
/// failed: where it proves itself as far as `least` or is a header the ROM honours
/// ([`proof::asks`]). `rom_in_force` sets `least` by what the part was heard behind.
fn rom_over_failing_part(r: &RawBlock, expected: Option<usize>, least: Proof) -> bool {
    let honoured = r.used_bits == 8 && proof::asks(&r.data).is_some();
    rom_proof(r, expected) >= least || honoured
}

/// Whether `loader` read a block of `t` ([`Finding::ReadBy`]).
fn read_by(t: &Reading, loader: Loader) -> bool {
    t.findings.iter().any(|f| matches!(f, Finding::ReadBy { loader: l, .. } if *l == loader))
}

/// Whether the lock of `t`'s loader took its leader whole: no block of it stands on a short
/// leader ([`Finding::ShortLeader`]).
fn whole_lock(t: &Reading) -> bool {
    !t.findings.iter().any(|f| matches!(f, Finding::ShortLeader { .. }))
}

/// Whether `t` is a SpeedLock part, a ZetaLoad part or a Softlock stream, a group its reader read
/// as one, whose check holds: the check its reader asks of a part where nothing named the loader,
/// on its first block of data (a Softlock stream's first block, which folds to 0 on its own). A
/// block ZetaLoad's or Softlock's row read behind its parts is no part, whatever the ROM's parity
/// says of it.
fn checked_part(t: &Reading) -> bool {
    let part = t.blocks.first().is_some_and(|(body, _)| matches!(body, Body::GroupStart { .. }));
    part && t.findings.iter().find_map(|f| match f {
        Finding::ReadBy { loader: Loader::SpeedLock | Loader::Zeta | Loader::Softlock, checked, .. } => {
            Some(*checked == Some(true))
        }
        _ => None,
    }) == Some(true)
}

/// Whether `rom`'s bits are nearer what `own`'s saver writes for them than what the ROM's does.
///
/// The ROM reads a block whose 0 is under its threshold and whose 1 over it whatever the saver's
/// speed, and so does a loader whose threshold lies between them too, so the bytes do not tell such a
/// loader's block from a ROM block; the timing does, two ways. The bits' length at the speed
/// `rom`'s pilot measures, which wow across a long block moves (8% over a block of 1 bits, where
/// Paul Owens' pair is 7% under the ROM's); and, where the two savers' 1 bits are not the same
/// share of their 0 bits, the bits' shape, a 1 bit's pair against a 0 bit's over the block, which
/// no speed moves but treble loss does (Paul Owens' 1 is 2.16 of its 0, the ROM's 2.0). Either
/// saying the loader's is enough.
fn saved_by(pulses: &[Pulse], rom: &RawBlock, own: &Scheme) -> bool {
    if rom.used_bits < 8 || rom.end < rom.data.len() * 16 {
        return false;
    }
    let (sum, count) = bit_pairs(pulses, rom);
    let nearer = |measured: f64, a: f64, b: f64| (measured - a).abs() < (measured - b).abs();
    let length = |s: &Scheme| 2.0 * rom.pilot_half / s.pilot * (count[1] * s.one + count[0] * s.zero);
    let shape = |s: &Scheme| s.one / s.zero;
    let by_length = nearer(sum[0] + sum[1], length(own), length(&ROM));
    let by_shape = shape(own) != shape(&ROM)
        && count[0] > 0.0
        && count[1] > 0.0
        && nearer((sum[1] / count[1]) / (sum[0] / count[0]), shape(own), shape(&ROM));
    by_length || by_shape
}
