// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The readings of one recording: one kept, the others merged into it.
//!
//! A stereo capture's two heads sit a few samples apart, drifting along the tape, so a sync
//! half-wave of about eight samples at 44.1 kHz can cancel in the mix where either channel
//! alone reads it; sampled audio is also read on the zero line and on the tracked baseline
//! ([`Baseline`]) for a worn tape whose baseline wanders. No statistic says beforehand which reading
//! is best, so each is decoded, one kept ([`select`]) and the rest merged in ([`merge`]); a block
//! none of them reads whole is joined ([`join`]) or voted byte by byte ([`vote`]). A decode is judged by its
//! verified bytes, not its block count: the shape score names the incumbent, ties going to the
//! first, and the selection moves off it only to a decode that delivers every image the incumbent
//! does plus more verified bytes (a header adds a name, which is no loaded material), then more
//! bytes read by a turbo loader, which weigh as a standard block's where its own check holds (`checked`).

use crate::entry::{Decoded, Extent, Finding, Loss, PilotHeard};
use crate::loaders::Loader;
use crate::proof::{self, asks, header_shaped, image, standard, Proof};
use crate::readers::Channel;
use crate::waveform::edges::Baseline;
use std::collections::BTreeSet;
use std::ops::Range;
use tapeti_core::audio::TSTATES_PER_SEC;
use tapeti_core::types::{Block, Body, RomTimings};

/// The block that answers the ROM header at `i` ([`Proof::Answer`]): its next block of bytes,
/// pauses and raw signal between the two not counting.
fn answered(blocks: &[Block], i: usize) -> Option<&Block> {
    let len = standard(&blocks[i]).and_then(asks)?;
    let leg = blocks[i + 1..].iter().find(|b| standard(b).is_some())?;
    (proof::answering(standard(leg)?, len) == Proof::Answer).then_some(leg)
}

/// Whether a ROM header in `d` asks for a block no block answers, where the recording holds the
/// time for that block behind it.
///
/// A recording that ends just behind the next program's header, cut there, holds no block for
/// it, and nothing read again finds one. The time asked is the least the saver's block can take:
/// its pilot, its sync pair and every bit a 0, on a tape at the fastest speed the leader loop
/// takes (`framing::Speed`, 0.78).
pub(crate) fn expects_a_block(d: &Decoded) -> bool {
    const FASTEST: f64 = 0.78;
    (0..d.blocks.len()).any(|i| {
        let Some(len) = standard(&d.blocks[i]).and_then(asks) else { return false };
        if answered(&d.blocks, i).is_some() {
            return false;
        }
        let next = (i + 1..d.blocks.len()).find(|&j| standard(&d.blocks[j]).is_some());
        let until = next.map_or_else(|| d.extents.last().map_or(0.0, |e| e.end), |j| d.extents[j].start);
        let held = (until - d.extents[i].signal_end) * f64::from(TSTATES_PER_SEC) / f64::from(d.rate_hz);
        let least = f64::from(RomTimings::PILOT_DATA) * f64::from(RomTimings::PILOT)
            + f64::from(RomTimings::SYNC1)
            + f64::from(RomTimings::SYNC2)
            + (len * 8) as f64 * 2.0 * f64::from(RomTimings::ZERO);
        held >= FASTEST * least
    })
}

/// What a loader's own check proves of block `i`, from `checks` as [`checks_of`] lists them;
/// `None` past its end, as for a reading weighed by its bytes alone.
fn check_at(checks: &[Option<Proof>], i: usize) -> Option<Proof> {
    checks.get(i).copied().flatten()
}

/// Block `i`, whose bytes alone prove it as loaded material: a standard block at
/// [`Proof::Verified`], or a loader's block whose own check proves as much (`checks`). A header
/// is a name, no loaded material, and counts with the program it heads.
fn verified<'a>(blocks: &'a [Block], checks: &[Option<Proof>], i: usize) -> Option<&'a [u8]> {
    let b = &blocks[i];
    match standard(b) {
        Some(d) => (proof::of(d) == Proof::Verified).then_some(d),
        None => read(b).filter(|_| check_at(checks, i) == Some(Proof::Verified)),
    }
}

/// A turbo loader's block: bytes read whole by its loop, which carry no check the decoder can
/// make ([`proof::standard`]) unless the loader makes one of its own ([`checked`]).
fn read(b: &Block) -> Option<&[u8]> {
    match &b.body {
        Body::Turbo { data, .. } | Body::PureData { data, .. } => Some(data),
        _ => None,
    }
}

/// Block `i`, a loader's block that stands on its reading alone: its loader makes no check, or
/// the check proves nothing (`checks`).
fn read_at<'a>(blocks: &'a [Block], checks: &[Option<Proof>], i: usize) -> Option<&'a [u8]> {
    read(&blocks[i]).filter(|_| check_at(checks, i).is_none_or(|p| p < Proof::Checksum))
}

/// What the bytes of block `i` of `d`, a turbo loader's, prove where its loader makes a check of
/// its own ([`Finding::ReadBy`]): [`proof::of_checked`] over its whole bytes where the check holds,
/// no more than [`Proof::Trivial`] where its bits stopped inside a byte ([`proof::filled_out`]), as
/// a standard block's last byte filled out proves nothing, and [`Proof::None`] where it fails.
/// `None` for a standard block, and for a turbo block of a loader whose blocks carry no check,
/// whose bytes are never asked for a proof. A Dinaload sub-block is the standard block its bytes
/// are, flag included ([`proof::of`]): its routine compares the flag with the ROM's `FFh` and
/// takes the ROM's parity as its verdict, so a sub-block of 36 bytes whose check holds is past
/// chance as a ROM block of 36 is, not the `OTHER_FLAG_LEAST` a loader whose first byte is
/// anything needs.
fn checked(d: &Decoded, i: usize) -> Option<Proof> {
    let (data, used_bits) = match &d.blocks[i].body {
        Body::Turbo { data, used_bits, .. } | Body::PureData { data, used_bits, .. } => (data, *used_bits),
        _ => return None,
    };
    let (loader, holds) = d.findings.iter().find_map(|f| match f {
        Finding::ReadBy { block, loader, checked } if *block == i => Some((*loader, *checked)),
        _ => None,
    })?;
    if !holds? {
        return Some(Proof::None);
    }
    let partial = used_bits < 8;
    let whole = &data[..data.len() - usize::from(partial)];
    let proof = if loader == Loader::Dinaload { proof::of(whole) } else { proof::of_checked(whole) };
    Some(if partial { proof::filled_out(proof) } else { proof })
}

/// What a loader's own check proves of each block of `d`, by index ([`checked`]).
fn checks_of(d: &Decoded) -> Vec<Option<Proof>> {
    (0..d.blocks.len()).map(|i| checked(d, i)).collect()
}

/// The header that heads the pair at `i`, and the block answering it.
fn program_at(blocks: &[Block], i: usize) -> Option<(&[u8], &Block)> {
    let leg = answered(blocks, i)?;
    Some((standard(&blocks[i]).expect("a pair's header has bytes"), leg))
}

/// What a decode delivers: the programs it proves, its verified bytes, and the bytes a turbo
/// loader read, each counted once; its loader's blocks weighed by their bytes alone.
///
/// A program is its header's bytes, counted once with the bytes of the block answering it, so
/// a second copy adds nothing. A verified block no header answers counts once for its bytes,
/// and so does a turbo loader's block, among the read bytes.
pub fn delivered(blocks: &[Block]) -> (usize, usize, usize) {
    delivered_by(blocks, &[])
}

/// [`delivered`], with each loader's block weighed by what its own check proves (`checks`,
/// [`checks_of`]): a block whose check proves it among the verified bytes, the rest among the
/// read bytes.
fn delivered_by(blocks: &[Block], checks: &[Option<Proof>]) -> (usize, usize, usize) {
    let mut programs: std::collections::BTreeMap<&[u8], usize> = std::collections::BTreeMap::new();
    let mut answered: BTreeSet<&[u8]> = BTreeSet::new();
    for i in 0..blocks.len() {
        if let Some((header, leg)) = program_at(blocks, i) {
            let verified = standard(leg).filter(|d| proof::of(d) == Proof::Verified);
            programs.entry(header).or_insert(verified.map_or(0, <[u8]>::len));
            answered.extend(standard(leg));
        }
    }
    let unanswered: BTreeSet<&[u8]> = (0..blocks.len())
        .filter_map(|i| verified(blocks, checks, i))
        .filter(|d| !answered.contains(d))
        .collect();
    let read: BTreeSet<&[u8]> = (0..blocks.len()).filter_map(|i| read_at(blocks, checks, i)).collect();
    (
        programs.len(),
        programs.values().sum::<usize>() + unanswered.iter().map(|d| d.len()).sum::<usize>(),
        read.iter().map(|d| d.len()).sum(),
    )
}

/// Every image [`delivered`] counts: each verified block, and the header of each program.
fn images<'a>(blocks: &'a [Block], checks: &[Option<Proof>]) -> BTreeSet<&'a [u8]> {
    let mut out: BTreeSet<&[u8]> = (0..blocks.len()).filter_map(|i| verified(blocks, checks, i)).collect();
    out.extend((0..blocks.len()).filter_map(|i| program_at(blocks, i)).map(|(header, _)| header));
    out
}

/// The shape of a decode: blocks that check out and headers that are answered, then payload.
///
/// A block counts at [`Proof::Checksum`] or better; a header counts when it is shaped like one
/// whose next block is as long as it declares and one of the two checks out. A turbo loader's
/// block counts as read, with its bytes.
pub fn shape(blocks: &[Block]) -> (usize, usize) {
    shape_by(blocks, &[])
}

/// [`shape`], with each loader's block whose own check holds (`checks`) counted as the standard
/// block its bytes are.
fn shape_by(blocks: &[Block], checks: &[Option<Proof>]) -> (usize, usize) {
    let (mut count, mut bytes, mut pairs) = (0, 0, 0);
    let mut pending = None;
    for (i, b) in blocks.iter().enumerate() {
        if let Some(d) = read(b) {
            count += 1;
            bytes += match check_at(checks, i) {
                Some(p) if p >= Proof::Checksum => d.len() - 2,
                _ => d.len(),
            };
            continue;
        }
        let Some(data) = standard(b) else { continue };
        let checks = proof::of(data) >= Proof::Checksum;
        // A one-bit slip keeps a checksum good about half the time while spoiling the declared
        // length, and lies in one of the two.
        match header_shaped(data) {
            // Without the pairing, a channel that reads pilot tones and headers as runs of 0xFF
            // would outscore one that reads every block whole.
            Some(len) => pending = Some((len, checks)),
            None => {
                // Two fragments that both fail pair nothing: a long block cut at its runs of 1 bits
                // leaves fragments whose lengths its content sets, and among them one under a 0x00
                // byte whose bytes 12 and 13 give the next fragment's length, as often as it repeats.
                if pending
                    .take()
                    .is_some_and(|(len, header_checks)| len == data.len() && (header_checks || checks))
                {
                    pairs += 1;
                }
            }
        }
        if checks {
            count += 1;
            bytes += data.len() - 2;
        }
    }
    (count + pairs, bytes)
}

/// Which of `decodes`, in the order they were read, to keep, each weighed by its bytes alone.
///
/// The shape names the incumbent, the earliest on a tie. The selection is, among the decodes that
/// deliver every image the incumbent does, the one with the most verified bytes, then the most
/// bytes a turbo loader read, then the most programs, then the incumbent, then the best shape,
/// then the earliest.
pub fn select(decodes: &[&[Block]]) -> usize {
    let views: Vec<(&[Block], &[Option<Proof>])> = decodes.iter().map(|&d| (d, &[][..])).collect();
    select_by(&views)
}

/// [`select`] among `views`, each a decode's blocks with what its loaders' own checks prove of
/// them ([`checks_of`]).
fn select_by(views: &[(&[Block], &[Option<Proof>])]) -> usize {
    let n = views.len();
    let shapes: Vec<_> = views.iter().map(|&(d, c)| shape_by(d, c)).collect();
    let incumbent = (0..n).max_by_key(|&i| (shapes[i], std::cmp::Reverse(i))).expect("a decode to pick from");
    let held = images(views[incumbent].0, views[incumbent].1);
    (0..n)
        .filter(|&i| held.is_subset(&images(views[i].0, views[i].1)))
        .max_by_key(|&i| {
            let (programs, bytes, read) = delivered_by(views[i].0, views[i].1);
            (bytes, read, programs, i == incumbent, shapes[i], std::cmp::Reverse(i))
        })
        .expect("the incumbent delivers all of itself")
}

/// A reading's blocks as the selection weighs them ([`witnessed`]), with what their loaders' own
/// checks prove of them ([`checks_of`]).
type View<'a> = (std::borrow::Cow<'a, [Block]>, Vec<Option<Proof>>);

/// Which of `readings` to keep, in the order they were read, `None` for one that failed.
///
/// [`select`] among those that read a block, each weighed by `told_apart` against what the
/// others read at its place, and otherwise the first that did not fail: a reading of no block
/// at all read nothing, so keeping it on a tie would drop every block the others read (a worn
/// tape whose short lobes no longer cross zero reads nothing on the zero line, where the tracked baseline
/// reads the header with its checksum wrong).
pub fn select_reading(readings: &[Option<&Decoded>]) -> usize {
    let read: Vec<usize> =
        (0..readings.len()).filter(|&i| readings[i].is_some_and(|d| !d.blocks.is_empty())).collect();
    if read.is_empty() {
        return readings.iter().position(Option::is_some).unwrap_or(0);
    }
    let views: Vec<View<'_>> = read
        .iter()
        .map(|&i| {
            let d = readings[i].expect("a reading that read");
            let others = readings.iter().enumerate().filter(move |&(k, _)| k != i).filter_map(|(_, r)| *r);
            (witnessed(d, others), checks_of(d))
        })
        .collect();
    let views: Vec<(&[Block], &[Option<Proof>])> = views.iter().map(|(v, c)| (&v[..], &c[..])).collect();
    read[select_by(&views)]
}

/// The blocks of `d`, each block that checks out weighed as a failed reading of it in one of
/// `others` that the checksum cannot tell it from ([`select_reading`]).
///
/// A block whose last byte the decode filled out proves nothing ([`proof::filled_out`]): it is
/// weighed with the bits it did not read set, under which the checksum the 0s complete fails; and
/// so does one whose bits a gap took ([`Finding::Dropout`]), weighed with the first of them set.
fn witnessed<'a, 'b>(
    d: &'a Decoded,
    others: impl Iterator<Item = &'b Decoded> + Clone,
) -> std::borrow::Cow<'a, [Block]> {
    let mut out = std::borrow::Cow::Borrowed(&d.blocks[..]);
    for i in 0..d.blocks.len() {
        let proves = match standard(&d.blocks[i]) {
            Some(data) => proof::of(data),
            None => checked(d, i).unwrap_or(Proof::None),
        };
        let Some(data) = image(&d.blocks[i]).map(<[u8]>::to_vec) else { continue };
        let read = d.findings.iter().find_map(|f| match f {
            Finding::PartialFinalByte { block, used_bits, .. } if *block == i => Some(*used_bits),
            _ => None,
        });
        if let Some(read) = read {
            if let Some(data) = image_mut(&mut out.to_mut()[i]) {
                *data.last_mut().expect("a byte to fill out") |= 0xFF >> read;
            }
            continue;
        }
        if let Some(lost) = d.lost(i) {
            // One of the gap's bits set, under which a checksum the 0s complete fails.
            if proof::xor_ok(&data) {
                if let Some(data) = image_mut(&mut out.to_mut()[i]) {
                    data[lost.start / 8] |= 0x80 >> (lost.start % 8);
                }
            }
            continue;
        }
        if proves < Proof::Checksum {
            continue;
        }
        let span = d.extents[i];
        // The place first: every block of every other reading is asked, and a tape of thousands
        // of sub-blocks pays for each proof taken before it.
        let against = others.clone().find_map(|r| {
            (0..r.blocks.len()).filter(|&k| overlap(&r.extents[k], &span)).find_map(|k| {
                image(&r.blocks[k]).filter(|failed| {
                    r.proof_of(k, proof::of(failed)) < Proof::Checksum && !told_apart(failed, &data)
                })
            })
        });
        if let Some(failed) = against {
            if let Some(data) = image_mut(&mut out.to_mut()[i]) {
                *data = failed.to_vec();
            }
        }
    }
    out
}

/// The bytes of a block of data, to change them ([`image`]).
fn image_mut(b: &mut Block) -> Option<&mut Vec<u8>> {
    match &mut b.body {
        Body::Standard { data, .. } | Body::Turbo { data, .. } | Body::PureData { data, .. } => Some(data),
        _ => None,
    }
}

/// Where a reading merged into the one kept came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// One of a stereo recording's mix and two channels.
    Channel(Channel),
    /// One channel's reading on the zero line or on its tracked baseline.
    Baseline(Baseline),
    /// The decode through the band-pass ([`crate::entry::tape_band`]).
    BandPass,
    /// Two readings of one block, the start of one and the end of the other ([`join`]).
    Joined,
}

/// What a segment of a reading holds, from nothing up: the one ladder every merge climbs.
///
/// Silence, then signal that proves nothing (raw signal, a checksum that fails, a block
/// [`Proof::Trivial`]), then a block a turbo loader read whole, whose bytes carry no check the
/// decoder can make ([`proof::standard`]) or whose check fails, then a block by its [`Proof`]
/// from [`Proof::Checksum`] up, a turbo loader's block whose own check holds among them
/// ([`checked`]). At one rank the fields below break the tie in the order they are declared, the
/// first to differ deciding, and where all agree the reading kept prevails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Silence,
    Unproven,
    /// A turbo loader's block read whole: two readings of it are told apart by the fields alone.
    Read {
        /// False for the reading that read every bit the two differ in near the threshold, where
        /// the other read every one clear of it ([`Finding::NearThreshold`], `clear_in_dispute`).
        clear: bool,
        /// Fewer bits read through halves no saver writes ([`Finding::Asymmetric`]), each where a
        /// lobe was lost and the bits behind it may be one out.
        asymmetric: std::cmp::Reverse<usize>,
        /// Read by the peak slicer rather than the fade slicer ([`Finding::FadeSlicer`]).
        peak: bool,
        /// How many readings alike.
        alike: usize,
    },
    /// A block by its proof, then read whole; `clear`, `asymmetric`, `peak` and `alike` are as for `Read`. A checksum
    /// is blind to one bit wrong in two bytes and holds by chance over a reading a bit out one time
    /// in 256, so the fields tell apart two readings that both check out.
    Proven {
        proof: Proof,
        /// Read with no half-wave split where a lobe was lost ([`Finding::LostLobe`],
        /// `framing/lobe.rs`). A split is kept where it makes the loader's check hold, which it does
        /// by chance one time in 256 on a block that fails for another reason; a reading that needed
        /// no split needed no chance.
        unsplit: bool,
        /// The ROM's own sync pair, over a form of it where the two readings differ in most of
        /// their bytes ([`Finding::MergedSync`]).
        /// The forms: a sync pair merged into a neighbour or past the ROM's window (`framing/merged.rs`).
        rom_sync: bool,
        clear: bool,
        asymmetric: std::cmp::Reverse<usize>,
        peak: bool,
        alike: usize,
    },
}

impl Rank {
    /// The rank of a reading that read the bits in dispute near the threshold, the other reading
    /// having read each clear of it (`clear_in_dispute`).
    fn near(self) -> Rank {
        match self {
            Rank::Read { asymmetric, peak, alike, .. } => {
                Rank::Read { clear: false, asymmetric, peak, alike }
            }
            Rank::Proven { proof, unsplit, rom_sync, asymmetric, peak, alike, .. } => {
                Rank::Proven { proof, unsplit, rom_sync, clear: false, asymmetric, peak, alike }
            }
            rank => rank,
        }
    }
}

/// How far apart, in samples, two readings of one boundary may lie: where one decode ends a block
/// and another starts the next.
const POSITION_TOL: f64 = 1000.0;

/// Merges into `base`, the reading kept, each unit of `donors` that ranks higher on the
/// `Rank` ladder than what `base` holds at its place.
///
/// A unit is a block or a part (`unit_at`), ranked against the run of `base`'s blocks at its place
/// (`run_at`). Nothing a donor failed to read enters. Donors are asked in order, unit by unit,
/// against `base` as merged so far, and each block placed is reported ([`Finding::FromChannel`],
/// [`Finding::FromBaseline`], or [`Finding::BothChannels`] where readings alike decided).
pub fn merge(base: &mut Decoded, donors: &[(Source, &Decoded)]) {
    if donors.is_empty() {
        return;
    }
    let kept = base.clone();
    let readings: Vec<&Decoded> = std::iter::once(&kept).chain(donors.iter().map(|&(_, d)| d)).collect();
    for &(source, donor) in donors {
        let mut j = 0;
        while j < donor.blocks.len() {
            let unit = unit_at(donor, j);
            j = unit.end;
            // Where `base` holds a part over the same segment, the donor's is merged block of data by
            // block of data, a sub-block with no block of data at its place entering inside the group
            // with the mid-sync in front of it (`Within::Lacked`).
            if unit.len() > 1 && part_at(base, &span_of(donor, &unit)).is_some() {
                // Block of data by block of data, each against what `base` holds at its place as
                // merged so far: a block of data of its own, or none, where its chain ended or
                // where a block of its own read long over a lost mid-sync was replaced.
                let data: Vec<usize> = unit.clone().filter(|&k| image(&donor.blocks[k]).is_some()).collect();
                for (n, &k) in data.iter().enumerate() {
                    let (_, run) = run_at(base, &donor.extents[k], Within::Block);
                    if n == 0 || run.clone().any(|i| image(&base.blocks[i]).is_some()) {
                        merge_unit(base, source, donor, k..k + 1, &readings, Within::Block);
                    } else {
                        merge_unit(base, source, donor, data[n - 1] + 1..k + 1, &readings, Within::Lacked);
                    }
                }
            } else {
                // A part ranks by the best of its blocks of data and enters whole, framing and data.
                merge_unit(base, source, donor, unit, &readings, Within::Whole);
            }
        }
    }
    // Where no reading read a block, a pilot one of them heard is the tape's, as whole as any
    // heard it.
    let heard = donors
        .iter()
        .flat_map(|(_, d)| &d.findings)
        .filter_map(|f| match f {
            Finding::NoBlock { pilot, .. } => Some(*pilot),
            _ => None,
        })
        .max();
    for f in &mut base.findings {
        if let Finding::NoBlock { pilot, .. } = f {
            *pilot = (*pilot).max(heard.unwrap_or(PilotHeard::None));
        }
    }
    // SpeedLock's parts are named again as one decode's.
    crate::loaders::speedlock::name_parts(&mut base.blocks, &base.findings);
}

/// The blocks of `d` that are read as one: from a group's start at `j` to its end, the part a
/// loader read as a unit, or block `j` alone.
fn unit_at(d: &Decoded, j: usize) -> Range<usize> {
    if !matches!(d.blocks[j].body, Body::GroupStart { .. }) {
        return j..j + 1;
    }
    let end = (j + 1..d.blocks.len()).find(|&k| matches!(d.blocks[k].body, Body::GroupEnd));
    j..end.map_or(d.blocks.len(), |k| k + 1)
}

/// The group of `d`'s blocks that block `i` lies in, its start and end included, if any.
fn group_around(d: &Decoded, i: usize) -> Option<Range<usize>> {
    let start = (0..=i).rev().find(|&k| matches!(d.blocks[k].body, Body::GroupStart { .. }))?;
    Some(unit_at(d, start)).filter(|unit| i < unit.end)
}

/// Where `d`'s blocks `unit` lie: from the first's start to the last end among them, their signal
/// ending with the last of theirs.
fn span_of(d: &Decoded, unit: &Range<usize>) -> Extent {
    let last = |f: fn(&Extent) -> f64| unit.clone().map(|k| f(&d.extents[k])).fold(f64::MIN, f64::max);
    Extent { start: d.extents[unit.start].start, signal_end: last(|e| e.signal_end), end: last(|e| e.end) }
}

/// The part `base` holds, a group of blocks, whose signal overlaps `span`, if any: its blocks from
/// the group's start to its end.
fn part_at(base: &Decoded, span: &Extent) -> Option<Range<usize>> {
    (0..base.blocks.len())
        .filter(|&k| matches!(base.blocks[k].body, Body::GroupStart { .. }))
        .map(|k| unit_at(base, k))
        .find(|unit| overlap(&span_of(base, unit), span))
}

/// How a unit of a donor meets `base` in [`merge`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Within {
    /// A block, or a whole part, ranked against the run of `base` at its place.
    Whole,
    /// A block of data of a part `base` holds too, ranked against `base`'s block of the same
    /// segment rather than against the whole part.
    Block,
    /// A block of data of a part `base` holds too, with the framing in front of it, where `base`
    /// holds no block of data at its place: its chain ended there, or its block over the segment
    /// was read long over a lost mid-sync and has been replaced. It enters inside the group, the
    /// group's end moved behind it where the chain had ended.
    Lacked,
}

/// Where the part `unit` of `d` sits on the `Rank` ladder: where the best of its blocks of data
/// does.
fn part_rank(d: &Decoded, unit: &Range<usize>, readings: &[&Decoded]) -> Rank {
    unit.clone().filter_map(|k| rank_at(d, k, readings)).max().unwrap_or(Rank::Unproven)
}

/// Merges `donor`'s blocks `unit` into `base`, as [`merge`] says: one block, a whole part, or a
/// block of data of a part `base` holds too, alone or with the framing in front of it (`within`).
fn merge_unit(
    base: &mut Decoded,
    source: Source,
    donor: &Decoded,
    unit: Range<usize>,
    readings: &[&Decoded],
    within: Within,
) {
    let j = unit.start;
    let part = unit.len() > 1;
    let span = span_of(donor, &unit);
    let joined: Option<Vec<u8>> = part
        .then(|| unit.clone().filter_map(|k| image(&donor.blocks[k])).flatten().copied().collect::<Vec<u8>>())
        .filter(|d| !d.is_empty());
    let data: Option<&[u8]> = if part { joined.as_deref() } else { image(&donor.blocks[j]) };
    let raw = !part && matches!(donor.blocks[j].body, Body::Csw { .. } | Body::Direct { .. });
    // Raw signal enters from another channel only: a stereo recording can hold a segment, such as a
    // custom loader's data, on one track alone, while one channel's two baselines read the same samples.
    if data.is_none() && !(raw && matches!(source, Source::Channel(_))) {
        return;
    }
    let (before, run) = run_at(base, &span, within);
    // An overrun is said of the block in front, the donor's own reading of its tail, where `base`
    // read that block to its own end; it goes only behind that block taken from the donor.
    let taken = |b: usize| {
        base.findings.iter().any(|f| match (f, source) {
            (Finding::FromChannel { block, channel }, Source::Channel(c)) => *block == b && *channel == c,
            (Finding::FromBaseline { block, baseline }, Source::Baseline(a)) => *block == b && *baseline == a,
            (Finding::BandPass { block }, Source::BandPass) => *block == b,
            _ => false,
        })
    };
    if donor.findings.contains(&Finding::Overrun { block: j }) && !before.is_some_and(taken) {
        return;
    }
    let mut there = match data {
        None => Rank::Unproven,
        Some(_) if part => part_rank(donor, &unit, readings),
        Some(_) if read(&donor.blocks[j]).is_some() => turbo_rank(donor, j, readings),
        Some(d) => {
            // Ranked there between `base`'s neighbouring blocks of data.
            let front = base.blocks[..run.start].iter().rev().find_map(standard);
            let behind = base.blocks[run.end..].iter().find_map(standard);
            let proof = donor.proof_of(j, proof::between(front, d, behind));
            if proof >= Proof::Checksum {
                rank_of(donor, j, proof, readings)
            } else if read_on_over_short(base, &run, donor, j, front) {
                read_rank(donor, j, readings)
            } else {
                return;
            }
        }
    };
    let mut here = run.clone().filter_map(|i| rank_at(base, i, readings)).max().unwrap_or_else(|| {
        let pause_into = before.is_some_and(|b| {
            pause_of(&base.blocks[b]).is_some_and(|p| p > 0) && base.extents[b].end > span.start
        });
        let pieces = &base.blocks[run.clone()];
        let signal = pieces.iter().any(|b| matches!(b.body, Body::Csw { .. } | Body::Direct { .. }));
        if !signal && (pause_into || pieces.iter().any(is_pause)) {
            Rank::Silence
        } else {
            Rank::Unproven
        }
    });
    let single = (run.len() == 1).then(|| image(&base.blocks[run.start])).flatten();
    if let (Rank::Proven { rom_sync, .. }, Some(d), Some(b)) = (&mut here, data, single) {
        // A form of the sync risks a reading out of step, which differs from the true one in
        // nearly every byte; two readings that differ in a few have the same start, and their
        // syncs say nothing about which is right.
        let differ = d.iter().zip(b).filter(|(x, y)| x != y).count();
        if d.len() != b.len() || 2 * differ <= d.len() {
            *rom_sync = matches!(there, Rank::Proven { rom_sync: true, .. });
        }
    }
    // The bits the two readings differ in are judged first, by which read them clear of the threshold.
    if let (false, Some(d), Some(b)) = (part, data, single) {
        match clear_in_dispute(base, run.start, b, donor, j, d) {
            Some(true) => here = here.near(),
            Some(false) => there = there.near(),
            None => {}
        }
    }
    // A part is never the same block read otherwise: at one rank the part `base` holds stands.
    let (tie, by_votes) = match (here, there) {
        _ if part => (false, false),
        (
            Rank::Proven { proof: a, unsplit: w, rom_sync: s, clear: m, asymmetric: u, peak: o, .. },
            Rank::Proven { proof: b, unsplit: x, rom_sync: t, clear: n, asymmetric: v, peak: p, .. },
        ) if a == b => (true, w == x && s == t && m == n && u == v && o == p),
        (
            Rank::Read { clear: m, asymmetric: u, peak: o, .. },
            Rank::Read { clear: n, asymmetric: v, peak: p, .. },
        ) => (true, m == n && u == v && o == p),
        _ => (false, false),
    };
    // A block measured from the same bits, where the ROM was in force, gives way to a named
    // loader's that ranks as high or higher: the measured scheme is fitted to whatever bits it
    // reads, and says nothing of whose saver wrote them either.
    let measured =
        |i: usize| base.findings.iter().any(|f| matches!(f, Finding::Measured { block, .. } if *block == i));
    let loaders =
        |i: usize| donor.findings.iter().any(|f| matches!(f, Finding::ReadBy { block, .. } if *block == i));
    let same = single.is_some_and(|b| data == Some(b)) && read(&donor.blocks[j]).is_some();
    // The very bytes read by the loader in force and by the ROM are the loader's: the ROM also reads
    // bits of its own shape, as Paul Owens' are, in a reading that never saw the signature, and
    // nothing in its reading says whose saver wrote them.
    let by_loader = same
        && (tie && standard(&base.blocks[run.start]).is_some()
            || measured(run.start) && loaders(j) && there >= here);
    let by_votes = by_votes && !by_loader;
    // Where `base` read on into an overrun starting inside the donor's signal, the donor's tail
    // replaces it whole, overrun included, when it ranks higher or ties with a copier's stray
    // zero the saver writes into the header's own block.
    let takes_overrun = tie
        && single.is_some_and(|b| data == Some(b))
        && run.end < base.blocks.len()
        && base.findings.contains(&Finding::Overrun { block: run.end })
        && base.extents[run.end].start < span.signal_end
        && (there > here || donor.findings.contains(&Finding::StrayZero { block: j }));
    // A read of the run that proves nothing, if any: what the block entering must be told from.
    let failed_here = || run.clone().next().and_then(|i| image(&base.blocks[i]).map(|b| (i, b)));
    // Over a lower rank: raw signal only over silence between blocks; a block past chance, or a
    // turbo loader's, where its bytes tell it from a read of the run that proves nothing
    // (`told_apart`). At one rank: only the same block read otherwise, as many bytes long.
    let enters = by_loader
        || (there > here || takes_overrun)
            && match there {
                Rank::Unproven => here == Rank::Silence && before.is_some() && run.end < base.blocks.len(),
                Rank::Proven { .. } | Rank::Read { .. } if tie => {
                    takes_overrun
                        || by_loader
                        || single.is_some_and(|b| data.is_some_and(|d| d.len() == b.len() && d != b))
                }
                Rank::Proven { proof, .. } => {
                    proof >= Proof::Verified
                        && failed_here().is_none_or(|(i, failed)| {
                            base.proof_of(i, proof::of(failed)) >= Proof::Checksum
                                || data.is_some_and(|d| told_apart(failed, d))
                        })
                }
                Rank::Read { .. } => {
                    failed_here().is_none_or(|(_, failed)| data.is_some_and(|d| told_apart(failed, d)))
                }
                Rank::Silence => false,
            };
    if !enters {
        return;
    }
    let tie = tie && !takes_overrun;
    // The base's overrun behind the block it replaces is that reading's own tail, read on past
    // the length where its bits slipped; where it starts inside this block's signal, it goes with
    // the block.
    let run = match run.end {
        k if !tie
            && k < base.blocks.len()
            && base.findings.contains(&Finding::Overrun { block: k })
            && base.extents[k].start < span.signal_end =>
        {
            run.start..k + 1
        }
        _ => run,
    };
    // Raw signal the run holds beyond this block's own segment stays raw signal where it is
    // shaped like a block, or some other reading starts a block of bytes in it; otherwise it
    // plays as the pause.
    let tol = POSITION_TOL.min((span.signal_end - span.start) / 4.0);
    let raw = |k: usize| matches!(base.blocks[k].body, Body::Csw { .. });
    let holds = |e: &Extent| {
        readings.iter().any(|r| {
            (0..r.blocks.len()).any(|k| {
                let start = r.extents[k].start;
                image(&r.blocks[k]).is_some() && e.start <= start && start < e.signal_end
            })
        })
    };
    let signal = |piece: Option<(Block, Extent, bool)>| {
        piece.filter(|(_, e, shaped)| *shaped || holds(e)).map(|(b, e, _)| (b, e))
    };
    let head = Some(run.start)
        .filter(|&k| !tie && k < run.end && raw(k) && base.extents[k].start + tol < span.start)
        .and_then(|k| signal(cut(&base.blocks[k], base.extents[k], base.rate_hz, ..span.start)));
    let tail = run
        .clone()
        .rev()
        .find(|&k| !is_pause(&base.blocks[k]))
        .filter(|&k| !tie && raw(k) && base.extents[k].signal_end > span.signal_end + tol)
        .and_then(|k| signal(cut(&base.blocks[k], base.extents[k], base.rate_hz, span.signal_end..)));
    let at = run.start + usize::from(head.is_some());
    let with: Vec<(Block, Extent)> = if tie {
        // The block kept, read otherwise: with the donor's bytes, and as the donor's block where
        // the loader's prevails over the ROM's.
        let mut block = if by_loader { donor.blocks[j].clone() } else { base.blocks[at].clone() };
        if let (true, Some(pause), Some(kept)) =
            (by_loader, pause_of(&base.blocks[at]), pause_mut(&mut block))
        {
            *kept = pause;
        }
        if let (Some(bytes), Some(d)) = (image_mut(&mut block), data) {
            *bytes = d.to_vec();
        }
        vec![(block, base.extents[at])]
    } else {
        let mut with: Vec<(Block, Extent)> =
            unit.clone().map(|k| (donor.blocks[k].clone(), donor.extents[k])).collect();
        // The last block that plays a pause takes the one the segment leaves, as a block alone does.
        let last = with.iter().rposition(|(b, _)| pause_of(b).is_some()).unwrap_or(0);
        let (block, extent) = &mut with[last];
        if tail.is_some() {
            // The raw signal behind it starts where its signal ends.
            if let Some(pause) = pause_mut(block) {
                *pause = 0;
            }
            extent.end = extent.signal_end;
        } else {
            match run.clone().next_back().filter(|&k| !is_pause(&base.blocks[k])) {
                Some(k) => {
                    let end = base.extents[k].end.max(span.signal_end);
                    if let Some(pause) = pause_mut(block) {
                        *pause = ms(end - span.signal_end, base.rate_hz);
                    }
                    extent.end = end;
                }
                // Into silence it comes as the donor has it, its pause ending where `base`'s next
                // block starts, so that nothing after it moves.
                None => {
                    if let Some(next) = base.extents.get(run.end).map(|e| e.start.max(span.signal_end)) {
                        if next < span.end {
                            if let Some(pause) = pause_mut(block) {
                                *pause = ms(next - span.signal_end, base.rate_hz);
                            }
                            extent.end = next;
                        }
                    }
                }
            }
        }
        with
    };
    let start = with[0].1.start;
    if let (false, Some(b)) = (tie, before) {
        end_pause_at(base, b, head.as_ref().map_or(start, |h| h.1.start));
    }
    if !tie && run.clone().all(|k| is_pause(&base.blocks[k])) {
        // Put into the pause behind `before`, or before the first block, it is the block whose
        // pilot `base` heard there and did not read.
        base.findings
            .retain(|f| !matches!(f, Finding::Lost { block, what: Loss::Pilot, .. } if *block == before));
    }
    // The first block of a recording `base` read none of leaves it a lead-in again, up to that
    // block, its pulses those `base` heard in the whole of it.
    for f in &mut base.findings {
        if let Finding::NoBlock { pulses, .. } = *f {
            let ms = (start.max(0.0) / f64::from(base.rate_hz) * 1000.0).round() as u64;
            *f = Finding::LeadIn { ms, pulses };
        }
    }
    let pieces = (head.is_some(), tail.is_some());
    let behind = at + with.len();
    let with_end = with.last().map_or(start, |(_, e)| e.signal_end);
    splice_into(base, run, head.into_iter().chain(with).chain(tail).collect());
    let mut at = at;
    if let (Within::Lacked, Some(ge)) =
        (within, before.filter(|&b| matches!(base.blocks[b].body, Body::GroupEnd)))
    {
        // `base`'s chain ended in front: its group's end moves behind the sub-block put in, to
        // where its signal ends, and the blocks between come forward one place.
        let block = base.blocks.remove(ge);
        base.extents.remove(ge);
        for f in &mut base.findings {
            if let Some(b) = f.block_mut() {
                if *b == ge {
                    *b = behind - 1;
                } else if *b > ge && *b < behind {
                    *b -= 1;
                }
            }
        }
        base.blocks.insert(behind - 1, block);
        base.extents.insert(behind - 1, Extent { start: with_end, signal_end: with_end, end: with_end });
        at -= 1;
    }
    if pieces.0 {
        base.findings.push(Finding::RawSignal { block: at - 1 });
    }
    if pieces.1 {
        base.findings.push(Finding::RawSignal { block: behind });
    }
    for f in &donor.findings {
        let said = matches!(
            f,
            Finding::RawSignal { .. }
                | Finding::MergedSync { .. }
                | Finding::FadeSlicer { .. }
                | Finding::ShortLeader { .. }
                | Finding::Overrun { .. }
                | Finding::StrayZero { .. }
                | Finding::PartialFinalByte { .. }
                | Finding::Asymmetric { .. }
                | Finding::NearThreshold { .. }
                | Finding::LostLobe { .. }
                | Finding::Drag { .. }
                | Finding::Loader { .. }
                | Finding::ReadBy { .. }
                | Finding::Measured { .. }
                | Finding::BadChecksum { .. }
                | Finding::Dropout { .. }
        );
        let about = f.block().filter(|k| unit.contains(k));
        if let (true, Some(k)) = (said, about) {
            let mut f = f.clone();
            *f.block_mut().expect("about a block") = at + (k - unit.start);
            base.findings.push(f);
        }
    }
    // A block alone is reported as placed; of a part, each block of data.
    let placed = unit.clone().filter(|&k| !part || image(&donor.blocks[k]).is_some());
    for k in placed {
        let block = at + (k - unit.start);
        base.findings.push(match source {
            _ if by_votes => Finding::BothChannels { block },
            Source::Channel(channel) => Finding::FromChannel { block, channel },
            Source::Baseline(baseline) => Finding::FromBaseline { block, baseline },
            Source::BandPass => Finding::BandPass { block },
            Source::Joined => Finding::Joined { block },
        });
    }
}

/// Reads again, byte by byte, each block of `base` that the header in front asks for and that
/// proves nothing, and each block a turbo loader read, unless its loader's own check holds (`checked`).
///
/// Such a block's checksum fails, holds over what a misread leaves, or holds only by the last
/// byte the decode filled out (which then has no vote).
/// A byte is taken from a majority of `readings` in step there, three at least
/// (`by_majority`), since two readings can share a wrong byte where both tracks carry the
/// tape's own defects. `readings` are those the decode was kept and merged from, not `base`; a
/// block replaced is reported ([`Finding::Voted`]).
pub fn vote(base: &mut Decoded, readings: &[&Decoded]) {
    for i in 0..base.blocks.len() {
        let Some(data) = image(&base.blocks[i]) else { continue };
        let check = checked(base, i);
        let asked = if read(&base.blocks[i]).is_some() {
            // A turbo loader's block has no check to fail, and the majority is the most a stereo
            // recording can say of it: it is voted on wherever the readings hold it, to the length the
            // one kept read; one whose own check holds is left as a standard block that checks out is.
            if check.is_some_and(|p| p >= Proof::Checksum) {
                continue;
            }
            data.len()
        } else {
            let Some(asked) = base.blocks[..i].iter().rev().find_map(standard).and_then(asks) else {
                continue;
            };
            if data.len() != asked || base.proof_of(i, proof::of(data)) >= Proof::Checksum {
                continue;
            }
            asked
        };
        let span = base.extents[i];
        // A byte a gap took any bit of is no reading of it.
        let at: Vec<Vec<Option<u8>>> = readings
            .iter()
            .filter_map(|r| {
                (0..r.blocks.len()).filter(|&k| overlap(&r.extents[k], &span)).find_map(|k| {
                    let d = image(&r.blocks[k])?;
                    let d = if r.filled_out(k) { &d[..d.len() - 1] } else { d };
                    let lost = r.lost(k).map_or(0..0, |l| l.start / 8..l.end.div_ceil(8));
                    Some(d.iter().enumerate().map(|(b, &v)| (!lost.contains(&b)).then_some(v)).collect())
                })
            })
            .collect();
        // A standard block is replaced only where the result answers the header (`Proof::Answer`),
        // a turbo loader's wherever the majority differs, and, for a loader with a check, only where
        // it holds over the bytes voted (`proof::of_checked`).
        let answers = |v: &Vec<u8>| match check {
            Some(_) => proof::xor_ok(v) && proof::of_checked(v) >= Proof::Checksum,
            None => read(&base.blocks[i]).is_some() || proof::answering(v, asked) >= Proof::Answer,
        };
        let Some(voted) = by_majority(&at, asked).filter(answers).filter(|v| v != data) else {
            continue;
        };
        if let Some(data) = image_mut(&mut base.blocks[i]) {
            *data = voted;
        }
        // What was said of the block's bytes and how they were read is said of none of them now;
        // what its pause holds stays, and so does the loader that read it, its check now holding
        // where it makes one, or the timings it was measured by.
        base.findings.retain(|f| {
            f.block() != Some(i)
                || matches!(
                    f,
                    Finding::Collapsed { .. }
                        | Finding::Lost { what: Loss::Pilot, .. }
                        | Finding::ReadBy { .. }
                        | Finding::Measured { .. }
                )
        });
        for f in &mut base.findings {
            if let Finding::ReadBy { block, checked: Some(holds), .. } = f {
                if *block == i {
                    *holds = true;
                }
            }
        }
        base.findings.push(Finding::Voted { block: i, readings: at.len() });
    }
}

/// Which channel of a stereo recording each of the readings [`join`] is given heard.
///
/// Only another channel is a second hearing of the tape: one channel's two baselines read the same
/// samples, and the one that reads further into a dropout reads the hole's edge, a 1 there as
/// readily as a 0.
#[derive(Clone, Copy)]
pub struct Heard<'a> {
    /// One per reading, in order.
    pub channels: &'a [Channel],
    /// The channel the decode was kept from.
    pub kept: Channel,
}

impl Heard<'_> {
    /// The channel `reading`, one of `readings`, heard.
    fn of(&self, readings: &[&Decoded], reading: &Decoded) -> Option<Channel> {
        let k = readings.iter().position(|r| std::ptr::eq(*r, reading))?;
        self.channels.get(k).copied()
    }

    /// The channel block `i` of `base` was read from: the one it was taken from, else the one kept.
    fn channel_of(&self, base: &Decoded, i: usize) -> Channel {
        base.findings
            .iter()
            .find_map(|f| match *f {
                Finding::FromChannel { block, channel } if block == i => Some(channel),
                _ => None,
            })
            .unwrap_or(self.kept)
    }
}

/// The fewest bits two readings joined must agree over in a row, where the one hands over to the
/// other ([`join`]): eight bytes.
const JOIN_LEAST: usize = 64;

/// Joins each block of `base` that proves nothing from the start of one of `readings` and the end
/// of another ([`Finding::Joined`]).
///
/// A start is a reading's bits up to where they stop or a gap took them, an end the bits behind
/// such a gap or all of them (`ends_of`); `in_step` puts an end in step with a start and `joined`
/// hands over between them. Where exactly one join proves itself the block is that join's; where
/// none does, `narrow` shrinks the gap, `heard` saying which channel each reading heard.
pub fn join(base: &mut Decoded, readings: &[&Decoded], heard: Option<Heard<'_>>) {
    let mut i = 0;
    while i < base.blocks.len() {
        let Some(data) = standard(&base.blocks[i]) else {
            i += 1;
            continue;
        };
        let asked = base.blocks[..i].iter().rev().find_map(standard).and_then(asks);
        // A join proves itself where it answers the header in front, if one asks for the block
        // (`Proof::Answer`), else where it is past chance (`Proof::Verified`).
        let proves = |bytes: &[u8]| match asked {
            Some(n) => proof::answering(bytes, n) == Proof::Answer,
            None => proof::of(bytes) >= Proof::Verified,
        };
        let proven = match asked {
            Some(n) => base.proof_of(i, proof::answering(data, n)) == Proof::Answer,
            None => base.proof_of(i, proof::of(data)) >= Proof::Checksum,
        };
        if proven {
            i += 1;
            continue;
        }
        let span = base.extents[i];
        // Each reading's block at its place: the reading, the block, its start and its end.
        let pieces: Vec<(&Decoded, usize, Vec<bool>, Option<End>)> = readings
            .iter()
            .filter_map(|&r| {
                let k = (0..r.blocks.len())
                    .find(|&k| overlap(&r.extents[k], &span) && standard(&r.blocks[k]).is_some())?;
                let (start, end) = ends_of(r, k, asked)?;
                Some((r, k, start, end))
            })
            .collect();
        let windows: Vec<Option<Windows>> = pieces
            .iter()
            .map(|(.., e)| e.as_ref().filter(|e| e.at.is_none()).map(|e| windows(&e.bits)))
            .collect();
        let mut joins: Vec<(Vec<u8>, usize)> = Vec::new();
        for (a, (_, _, start, _)) in pieces.iter().enumerate() {
            for (b, (.., end)) in pieces.iter().enumerate() {
                let Some(end) = end.as_ref().filter(|_| a != b) else { continue };
                let shifts = match (end.at, &windows[b]) {
                    (Some(at), _) => vec![at as isize],
                    (None, Some(w)) => in_step(start, w),
                    (None, None) => continue,
                };
                // In step where the two agree last before the start stops (behind it the start went
                // wrong): at a shift where the block's content repeats, or before the end slipped,
                // they agree earlier.
                let mut best: Vec<(usize, Vec<u8>)> = Vec::new();
                for shift in shifts {
                    let Some((run, bytes)) = joined(start, &end.bits, shift, asked) else { continue };
                    match best.first().map(|(r, _)| *r) {
                        Some(r) if r > run => {}
                        Some(r) if r == run => best.push((run, bytes)),
                        _ => best = vec![(run, bytes)],
                    }
                }
                let [(_, bytes)] = &best[..] else { continue };
                if proves(bytes) && !joins.iter().any(|(j, _)| j == bytes) {
                    joins.push((bytes.clone(), b));
                }
            }
        }
        let [(bytes, b)] = &joins[..] else {
            // Where no join proves the block, its gap narrows to the bits no reading of another
            // channel read; without `heard`, the readings of one channel, none narrows.
            if let Some(heard) = &heard {
                let own = heard.channel_of(base, i);
                let others: Vec<_> =
                    pieces.iter().filter(|(r, ..)| heard.of(readings, r) != Some(own)).collect();
                narrow(base, i, &others);
            }
            i += 1;
            continue;
        };
        let (r, k, ..) = pieces[*b];
        let mut donor = r.clone();
        if let Some(d) = image_mut(&mut donor.blocks[k]) {
            *d = bytes.clone();
        }
        donor.findings.retain(|f| {
            f.block() != Some(k)
                || !matches!(
                    f,
                    Finding::BadChecksum { .. }
                        | Finding::PartialFinalByte { .. }
                        | Finding::Dropout { .. }
                        | Finding::Short { .. }
                        | Finding::NearThreshold { .. }
                )
        });
        // It enters as the block of the reading whose end it took, as a block that proves itself
        // enters from any reading (`merge`).
        merge_unit(base, Source::Joined, &donor, k..k + 1, readings, Within::Whole);
        let at = (0..base.blocks.len()).find(|&j| standard(&base.blocks[j]) == Some(&bytes[..]));
        i = at.map_or(i + 1, |j| j + 1);
    }
}

/// Narrows the gap in block `i` of `base` to the bits none of `pieces`, the readings of it, read
/// ([`Finding::Dropout`]), where no join proves the block ([`join`]).
///
/// Each channel and baseline loses a dropout's bits from its own first to its own last, as the
/// signal falls under its slicer and rises over it again; the block is the start that reads
/// furthest, the gap, and the end that starts soonest. A start is taken where its last
/// [`JOIN_LEAST`] bits before the gap kept's agree with the one kept, and an end where its first
/// behind it do, so that each is in step with the block where it hands over. The block still
/// proves nothing.
fn narrow(base: &mut Decoded, i: usize, pieces: &[&(&Decoded, usize, Vec<bool>, Option<End>)]) {
    let Some(lost) = base.lost(i) else { return };
    let Some(data) = standard(&base.blocks[i]) else { return };
    let bits: Vec<bool> = data.iter().flat_map(|&d| (0..8).map(move |b| d & (0x80 >> b) != 0)).collect();
    let (before, behind) = (
        lost.start.saturating_sub(JOIN_LEAST)..lost.start,
        lost.end..(lost.end + JOIN_LEAST).min(bits.len()),
    );
    let start = pieces
        .iter()
        .map(|(_, _, s, _)| s)
        .filter(|s| s.len() > lost.start && s[before.clone()] == bits[before.clone()])
        .max_by_key(|s| s.len().min(lost.end));
    let end = pieces
        .iter()
        .filter_map(|(.., e)| e.as_ref())
        .filter_map(|e| {
            e.at.filter(|&at| at < lost.end && at + e.bits.len() == bits.len()).map(|at| (at, &e.bits))
        })
        .filter(|(at, e)| behind.clone().all(|p| e[p - at] == bits[p]))
        .min_by_key(|(at, _)| *at);
    let from = start.map_or(lost.start, |s| s.len().min(lost.end));
    let to = end.map_or(lost.end, |(at, _)| at.max(from));
    if (from, to) == (lost.start, lost.end) {
        return;
    }
    let mut bits = bits;
    if let Some(s) = start {
        bits[lost.start..from].copy_from_slice(&s[lost.start..from]);
    }
    if let Some((at, e)) = end {
        bits[to..lost.end].copy_from_slice(&e[to - at..lost.end - at]);
    }
    let bytes: Vec<u8> =
        bits.chunks(8).map(|c| c.iter().fold(0u8, |v, &one| v << 1 | u8::from(one))).collect();
    let holds = proof::xor_ok(&bytes);
    if let Some(d) = image_mut(&mut base.blocks[i]) {
        *d = bytes;
    }
    base.findings.retain(
        |f| !matches!(f, Finding::Dropout { block, .. } | Finding::BadChecksum { block } if *block == i),
    );
    let at =
        base.findings.iter().position(|f| f.block().is_some_and(|b| b > i)).unwrap_or(base.findings.len());
    base.findings.insert(at, Finding::Dropout { block: i, from, bits: to - from });
    if !holds {
        base.findings.insert(at, Finding::BadChecksum { block: i });
    }
}

/// A reading's end of a block ([`join`]): its bits, and where the first of them lies in the block
/// where a gap's length says ([`Finding::Dropout`]).
struct End {
    bits: Vec<bool>,
    at: Option<usize>,
}

/// Block `k` of `r`, a reading of a block asked for `asked` bytes if a header asks: its start, the
/// bits from the first up to where they stop or a gap took them, and its end, if it read on to
/// the block's end, through a lost lobe where it lost one, which leaves the bits behind the loss a
/// few bits out ([`join`]). A reading that stopped short of the block's end has none: a header
/// in front says so ([`Finding::Short`]), or the signal behind where it stopped
/// ([`Loss::Rest`]).
fn ends_of(r: &Decoded, k: usize, asked: Option<usize>) -> Option<(Vec<bool>, Option<End>)> {
    let data = standard(&r.blocks[k])?;
    let used = r.findings.iter().find_map(|f| match f {
        Finding::PartialFinalByte { block, used_bits, .. } if *block == k => Some(usize::from(*used_bits)),
        _ => None,
    });
    let bits: Vec<bool> = data.iter().flat_map(|&d| (0..8).map(move |b| d & (0x80 >> b) != 0)).collect();
    let read = used.map_or(bits.len(), |u| bits.len() - 8 + u);
    let stopped = r.findings.iter().any(|f| match f {
        Finding::Short { block, .. } => *block == k,
        Finding::Lost { block: Some(block), what: Loss::Rest, .. } => *block == k,
        _ => false,
    });
    if let Some(lost) = r.lost(k) {
        let end = End { bits: bits[lost.end..].to_vec(), at: Some(lost.end) };
        return Some((bits[..lost.start].to_vec(), Some(end)));
    }
    let start = bits[..read].to_vec();
    let end =
        (!stopped && asked.is_none_or(|n| data.len() == n)).then(|| End { bits: start.clone(), at: None });
    Some((start, end))
}

/// Where each run of [`JOIN_LEAST`] bits of a reading that is not one byte repeated starts in it,
/// by its bits ([`in_step`]).
type Windows = std::collections::HashMap<u64, Vec<usize>>;

/// The [`JOIN_LEAST`] bits of `bits` from `p`, as a word.
fn window(bits: &[bool], p: usize) -> u64 {
    bits[p..p + JOIN_LEAST].iter().fold(0u64, |w, &b| w << 1 | u64::from(b))
}

/// Whether a window's bits are more than one byte repeated, which a reading a bit out reads alike.
fn varied(w: u64) -> bool {
    w.rotate_left(8) != w
}

/// The [`Windows`] of `bits`.
fn windows(bits: &[bool]) -> Windows {
    let mut at = Windows::new();
    for q in 0..bits.len().saturating_sub(JOIN_LEAST - 1) {
        let w = window(bits, q);
        if varied(w) {
            at.entry(w).or_default().push(q);
        }
    }
    at
}

/// Each shift that puts an end, by its [`Windows`] `end`, in step with `start`, the bit of the end
/// at `i` lying at `i + shift` in the block, where some [`JOIN_LEAST`] bits of the two that are not
/// one byte repeated agree.
fn in_step(start: &[bool], end: &Windows) -> Vec<isize> {
    let mut shifts = BTreeSet::new();
    for p in 0..start.len().saturating_sub(JOIN_LEAST - 1) {
        if let Some(qs) = end.get(&window(start, p)) {
            shifts.extend(qs.iter().map(|&q| p as isize - q as isize));
        }
    }
    shifts.into_iter().collect()
}

/// Where the last run ends that `start`, the first bits of one reading of a block, and `end`, the
/// bits of another lying `shift` on in the block, agree over, and the bytes of the one handing over
/// to the other in that run's middle; `None` where no run of [`JOIN_LEAST`] bits that are not one
/// byte repeated is left.
///
/// The block is as long as a header asks, or else as the reading `end` is, to the byte: it read
/// the block to its end. Bits `end` holds past the block's last byte are the boundary, as behind
/// any block that proves where it ends. A shift that makes another length puts `end` in step
/// over content the block repeats, and the rest of it, to the end, out of step.
fn joined(start: &[bool], end: &[bool], shift: isize, asked: Option<usize>) -> Option<(usize, Vec<u8>)> {
    let reach = usize::try_from(shift + end.len() as isize).ok()?;
    let total = 8 * asked.unwrap_or(end.len().div_ceil(8));
    if reach < total || reach >= total + 8 {
        return None;
    }
    let from = usize::try_from(shift.max(0)).ok()?;
    let other = |p: usize| end[(p as isize - shift) as usize];
    // The last run that counts, and the one being read: where each starts, and whether its bits
    // are more than one byte repeated.
    let (mut last, mut run, mut varied) = (None, from, false);
    for p in from..start.len().min(total) {
        if start[p] != other(p) {
            run = p + 1;
            varied = false;
            continue;
        }
        varied |= p >= run + 8 && start[p] != start[p - 8];
        if varied && p + 1 - run >= JOIN_LEAST {
            last = Some(run..p + 1);
        }
    }
    let last = last?;
    let cut = last.start + last.len() / 2;
    let bits: Vec<bool> = start[..cut].iter().copied().chain((cut..total).map(other)).collect();
    Some((last.end, bits.chunks(8).map(|c| c.iter().fold(0u8, |v, &one| v << 1 | u8::from(one))).collect()))
}

/// `n` bytes, each the value a majority of `readings` hold where they are in step, at least
/// three of them; `None` where a byte has no such majority.
///
/// A reading is in step from its first byte up to where it slips: from there it parts from the
/// majority of all the readings in most of its bytes to its end, a byte it lacks parting too, as
/// [`told_apart`] sets a slip aside. That majority is a first pass over every reading, from its
/// first byte, whose slipped tails seldom agree with each other. A reading holds no byte past its
/// end, even where the first pass found no majority to part from there, nor one a gap took
/// (`None`), which neither holds nor parts.
fn by_majority(readings: &[Vec<Option<u8>>], n: usize) -> Option<Vec<u8>> {
    const LEAST: usize = 3;
    if readings.len() < LEAST {
        return None;
    }
    // The value more than half of `held` hold.
    let most = |held: &[u8]| {
        held.iter().copied().find(|&v| 2 * held.iter().filter(|&&h| h == v).count() > held.len())
    };
    let first: Vec<Option<u8>> = (0..n)
        .map(|k| most(&readings.iter().filter_map(|r| r.get(k).copied().flatten()).collect::<Vec<u8>>()))
        .collect();
    let in_step: Vec<usize> = readings
        .iter()
        .map(|r| {
            let (mut slip, mut parted) = (n, 0);
            for k in (0..n).rev() {
                let held = r.get(k).copied();
                if held != Some(None) && held.flatten() != first[k] {
                    parted += 1;
                    if 2 * parted > n - k {
                        slip = k;
                    }
                }
            }
            slip.min(r.len())
        })
        .collect();
    (0..n)
        .map(|k| {
            let held: Vec<u8> =
                readings.iter().zip(&in_step).filter(|&(_, &s)| k < s).filter_map(|(r, _)| r[k]).collect();
            if held.len() < LEAST {
                return None;
            }
            most(&held)
        })
        .collect()
}

/// Whether the checksum tells `whole`, a reading of a block that proves itself, from `failed`, a
/// reading that proves nothing: whether the bytes where the two part, outside a slipped tail
/// (set aside as one event), differ by more than XOR is blind to.
///
/// If their differences there XOR to anything but zero, `whole` is the tape's. If they XOR to
/// zero, a single bit wrong in two bytes, which a merged sync or a half-bit slip leaves readily,
/// `whole` checks out whichever of the two is right, and `failed` is as likely to be it.
fn told_apart(failed: &[u8], whole: &[u8]) -> bool {
    let n = failed.len().max(whole.len());
    let parts = |k: usize| failed.get(k) != whole.get(k);
    let (mut tail, mut parted) = (n, 0);
    for k in (0..n).rev() {
        if parts(k) {
            parted += 1;
            if 2 * parted > n - k {
                tail = k;
            }
        }
    }
    let differ = (0..tail).filter(|&k| parts(k)).fold(0, |x, k| x ^ failed[k] ^ whole[k]);
    (0..tail).all(|k| !parts(k)) || differ != 0
}

/// Where block `i` of `d`, a standard block of proof `proof` where it holds, sits on the
/// `Rank` ladder.
fn rank_of(d: &Decoded, i: usize, proof: Proof, readings: &[&Decoded]) -> Rank {
    let (asymmetric, peak, alike) = ties_of(d, i, readings);
    Rank::Proven {
        proof,
        unsplit: !d.findings.contains(&Finding::LostLobe { block: i }),
        rom_sync: !d.findings.contains(&Finding::MergedSync { block: i }),
        clear: true,
        asymmetric,
        peak,
        alike,
    }
}

/// Where block `i` of `d`, a turbo loader's whose bytes carry no check that holds, sits on the
/// `Rank` ladder.
fn read_rank(d: &Decoded, i: usize, readings: &[&Decoded]) -> Rank {
    let (asymmetric, peak, alike) = ties_of(d, i, readings);
    Rank::Read { clear: true, asymmetric, peak, alike }
}

/// Whether block `j` of `donor` read on behind a dropout to the length `front`, the header in
/// front, asks ([`Finding::Dropout`]) where `run`, what `base` holds at its place, holds no block
/// of bytes that long.
///
/// Such a block proves nothing, but it is the block at its length with the gap's bits lost,
/// where `base` stopped at the gap or read nothing there, and enters as a turbo loader's block
/// does, ranked as read: over raw signal, silence or a reading short of it, never over a block
/// that proves itself or one read to its length.
fn read_on_over_short(
    base: &Decoded,
    run: &Range<usize>,
    donor: &Decoded,
    j: usize,
    front: Option<&[u8]>,
) -> bool {
    let Some(n) = front.and_then(asks) else { return false };
    donor.lost(j).is_some()
        && standard(&donor.blocks[j]).is_some_and(|d| d.len() == n)
        && run.clone().all(|i| image(&base.blocks[i]).is_none_or(|b| b.len() < n))
}

/// Where block `i` of `d`, a turbo loader's, sits on the `Rank` ladder: by its own check where
/// its loader makes one and it holds ([`checked`]), as read otherwise.
fn turbo_rank(d: &Decoded, i: usize, readings: &[&Decoded]) -> Rank {
    match checked(d, i) {
        Some(proof) if proof >= Proof::Checksum => rank_of(d, i, proof, readings),
        _ => read_rank(d, i, readings),
    }
}

/// Where block `i` of `d` sits on the `Rank` ladder as it ranks among `d`'s own blocks:
/// a turbo loader's block as read or by its check, a standard block by its proof there,
/// `None` where that proves less than a checksum, and for a block of no bytes.
fn rank_at(d: &Decoded, i: usize, readings: &[&Decoded]) -> Option<Rank> {
    if read(&d.blocks[i]).is_some() {
        return Some(turbo_rank(d, i, readings));
    }
    let proof = d.proof_of(i, proof::at(&d.blocks, i));
    (proof >= Proof::Checksum).then(|| rank_of(d, i, proof, readings))
}

/// What breaks a tie at one rank for block `i` of `d`: how many of its bits were read through
/// asymmetric halves (fewer first), whether it was read by the peak slicer, and how many of
/// `readings` read the same bytes at its place.
fn ties_of(d: &Decoded, i: usize, readings: &[&Decoded]) -> (std::cmp::Reverse<usize>, bool, usize) {
    let data = image(&d.blocks[i]).expect("a block of data");
    let span = d.extents[i];
    let asymmetric = d
        .findings
        .iter()
        .find_map(|f| match f {
            Finding::Asymmetric { block, bits } if *block == i => Some(*bits),
            _ => None,
        })
        .unwrap_or(0);
    let alike = readings
        .iter()
        .filter(|r| {
            (0..r.blocks.len()).any(|k| image(&r.blocks[k]) == Some(data) && overlap(&r.extents[k], &span))
        })
        .count();
    (std::cmp::Reverse(asymmetric), !d.findings.contains(&Finding::FadeSlicer { block: i }), alike)
}

/// Whether the bits two readings of one block differ in say which is the tape's: block `i` of
/// `base`, whose bytes are `b`, and block `j` of `donor`, whose are `d`. `Some(true)` for the
/// donor's, `Some(false)` for `base`'s, `None` where the ladder is left to decide.
///
/// A pair within the noise's reach of the threshold may have been carried across it
/// ([`Finding::NearThreshold`]); the same bit read clear of it by the other reading is the bit the
/// saver wrote. Two such bits wrong in one bit of two bytes leave the checksum holding, and a
/// count of pairs elsewhere in the block ([`Finding::Asymmetric`]) says nothing of them. So where
/// one reading read every bit the two differ in near the threshold and the other read every one
/// clear of it, the other's is the tape's: the noise at the threshold explains all that parts them.
fn clear_in_dispute(base: &Decoded, i: usize, b: &[u8], donor: &Decoded, j: usize, d: &[u8]) -> Option<bool> {
    // The two must be as long and differ.
    if b.len() != d.len() || b == d {
        return None;
    }
    // `None` where the bytes of either are not one reading's bits (`near_bits`).
    let (kept, others) = (near_bits(base, i)?, near_bits(donor, j)?);
    // Whether any of the bits in dispute was read near the threshold, and any clear of it, by
    // the reading kept and by the other.
    let (mut kept_read, mut others_read) = ([false; 2], [false; 2]);
    for (k, x) in b.iter().zip(d).map(|(x, y)| x ^ y).enumerate().filter(|&(_, x)| x != 0) {
        for bit in (0..8).filter(|bit| x & (0x80 >> bit) != 0) {
            let at = (8 * k + bit) as u32;
            kept_read[usize::from(kept.binary_search(&at).is_ok())] = true;
            others_read[usize::from(others.binary_search(&at).is_ok())] = true;
        }
    }
    match (kept_read, others_read) {
        ([false, true], [true, false]) => Some(true),
        ([true, false], [false, true]) => Some(false),
        // Either read some of the bits near and some clear, or both read one near: a reading through
        // a scheme whose threshold its bits lie along reads most of them near, right or wrong, and
        // one a bit out from a lost lobe on reads other pairs than the reading in step, however clear.
        _ => None,
    }
}

/// The bits of block `k` of `r` read near the threshold ([`Finding::NearThreshold`]), none where
/// it says of none; `None` where its bytes are not one reading's bits, of which nothing is known:
/// voted byte by byte, joined from two readings, or holding a gap's.
fn near_bits(r: &Decoded, k: usize) -> Option<&[u32]> {
    let mut near: Option<&[u32]> = Some(&[]);
    for f in r.findings.iter().filter(|f| f.block() == Some(k)) {
        match f {
            Finding::NearThreshold { bits, .. } => near = near.map(|_| bits.as_slice()),
            Finding::Voted { .. } | Finding::Joined { .. } | Finding::Dropout { .. } => near = None,
            _ => {}
        }
    }
    near
}

/// The run of `base`'s blocks a unit of another reading at `span` is ranked against, and the block
/// before it, if any. A run that holds any block of a part of `base`, or
/// falls empty inside one, is the whole part, start and end included, unless the unit is of a part
/// `base` holds too (`within`): then the run is what lies at its place.
fn run_at(base: &Decoded, span: &Extent, within: Within) -> (Option<usize>, Range<usize>) {
    // The blocks of `base` between the unit's neighbours, within `POSITION_TOL` of its signal's ends
    // or a quarter of its length where that is less.
    let tol = POSITION_TOL.min((span.signal_end - span.start) / 4.0);
    let after = (0..base.blocks.len())
        .find(|&i| base.extents[i].start + tol >= span.signal_end)
        .unwrap_or(base.blocks.len());
    let before = (0..after)
        .rev()
        .find(|&i| !is_pause(&base.blocks[i]) && base.extents[i].signal_end <= span.start + tol);
    let mut run = before.map_or(0, |b| b + 1)..after;
    match within {
        Within::Block | Within::Lacked => return (before, run),
        Within::Whole => {}
    }
    let gap = || {
        let b = group_around(base, before?)?;
        (run.end < base.blocks.len() && group_around(base, run.end) == Some(b.clone())).then_some(b)
    };
    let groups = if run.is_empty() {
        gap().into_iter().collect::<Vec<_>>()
    } else {
        [run.start, run.end - 1].into_iter().filter_map(|k| group_around(base, k)).collect()
    };
    for g in groups {
        run = run.start.min(g.start)..run.end.max(g.end);
    }
    let before = (0..run.start).rev().find(|&i| !is_pause(&base.blocks[i]));
    (before, run)
}

/// The part of raw signal `b`, a CSW block at `extent` of a recording at `rate_hz`, that lies
/// in `within`, in the recording's samples, and whether it is shaped like a block
/// (`fallback::block_shaped`); `None` where nothing of it does.
///
/// A CSW block holds the run lengths of its pulses in samples, each in a byte or, where it is 0,
/// in the four after it. The run across either end is cut there. The part keeps the block's
/// pause where it reaches the block's end.
fn cut(
    b: &Block,
    extent: Extent,
    rate_hz: u32,
    within: impl std::ops::RangeBounds<f64>,
) -> Option<(Block, Extent, bool)> {
    use std::ops::Bound;
    let Body::Csw { pause, compression: 1, data, .. } = &b.body else { return None };
    let mut runs = Vec::new();
    let mut k = 0;
    while k < data.len() {
        match data[k] {
            0 => {
                let n = data.get(k + 1..k + 5)?;
                runs.push(u64::from(u32::from_le_bytes([n[0], n[1], n[2], n[3]])));
                k += 5;
            }
            n => {
                runs.push(u64::from(n));
                k += 1;
            }
        }
    }
    let from = match within.start_bound() {
        Bound::Included(&t) | Bound::Excluded(&t) => t.max(extent.start),
        Bound::Unbounded => extent.start,
    };
    let to = match within.end_bound() {
        Bound::Included(&t) | Bound::Excluded(&t) => t.min(extent.signal_end),
        Bound::Unbounded => extent.signal_end,
    };
    let (mut kept, mut at) = (Vec::new(), extent.start);
    for n in runs {
        let (a, z) = (at.max(from), (at + n as f64).min(to));
        if z > a {
            kept.push((z - a).round() as u64);
        }
        at += n as f64;
    }
    let t = f64::from(TSTATES_PER_SEC) / f64::from(rate_hz);
    let pulses: Vec<crate::pulses::Pulse> = kept
        .iter()
        .scan(from, |at, &n| {
            let p = crate::pulses::Pulse { tstates: n as f64 * t, start: *at, quiet: false };
            *at += n as f64;
            Some(p)
        })
        .collect();
    let shaped = crate::fallback::block_shaped(&pulses);
    let mut part = crate::capture::csw_of_runs(rate_hz, &kept);
    let reaches_end = to >= extent.signal_end;
    if let (Body::Csw { pause: p, .. }, true) = (&mut part.body, reaches_end) {
        *p = *pause;
    }
    let end = if reaches_end { extent.end } else { to };
    Some((part, Extent { start: from, signal_end: to, end }, shaped))
}

/// Whether the signals of two extents of one recording overlap.
fn overlap(a: &Extent, b: &Extent) -> bool {
    a.start < b.signal_end && b.start < a.signal_end
}

/// `samples` at `rate_hz` in milliseconds, as a pause holds them.
fn ms(samples: f64, rate_hz: u32) -> u16 {
    (samples.max(0.0) / f64::from(rate_hz) * 1000.0).round().min(f64::from(u16::MAX)) as u16
}

/// Ends the pause of `base`'s block `i` where a block put in behind it starts, at `at`: `base`
/// played that segment as the pause while it heard nothing there. Where the pause ended before
/// `at`, at what the block put in took the place of, it runs on to there: what lay between
/// was signal that holds no block, which plays as the pause. A group's end plays no pause: the
/// last block before it that does holds the group's.
fn end_pause_at(base: &mut Decoded, i: usize, at: f64) {
    let i = match base.blocks[i].body {
        Body::GroupEnd => (0..i).rev().find(|&k| pause_of(&base.blocks[k]).is_some()).unwrap_or(i),
        _ => i,
    };
    let extent = base.extents[i];
    if extent.end == at {
        return;
    }
    let held = ms(at - extent.signal_end, base.rate_hz);
    if let Some(pause) = pause_mut(&mut base.blocks[i]) {
        *pause = if extent.end < at { (*pause).max(held) } else { (*pause).min(held) };
    }
    base.extents[i].end = at.max(extent.signal_end);
}

fn is_pause(b: &Block) -> bool {
    matches!(b.body, Body::Pause { .. })
}

/// The pause a block plays after its signal, where it has one.
fn pause_of(b: &Block) -> Option<u16> {
    match b.body {
        Body::Standard { pause, .. }
        | Body::Turbo { pause, .. }
        | Body::PureData { pause, .. }
        | Body::Csw { pause, .. }
        | Body::Direct { pause, .. } => Some(pause),
        _ => None,
    }
}

fn pause_mut(b: &mut Block) -> Option<&mut u16> {
    match &mut b.body {
        Body::Standard { pause, .. }
        | Body::Turbo { pause, .. }
        | Body::PureData { pause, .. }
        | Body::Csw { pause, .. }
        | Body::Direct { pause, .. } => Some(pause),
        _ => None,
    }
}

/// Puts `with` in place of `range` in `base`, its findings about the blocks there dropped and
/// those after moved along.
fn splice_into(base: &mut Decoded, range: Range<usize>, with: Vec<(Block, Extent)>) {
    let (start, end, n) = (range.start, range.end, with.len());
    let (blocks, extents): (Vec<Block>, Vec<Extent>) = with.into_iter().unzip();
    base.blocks.splice(range.clone(), blocks);
    base.extents.splice(range, extents);
    base.findings.retain_mut(|f| match f.block_mut() {
        Some(b) if *b >= end => {
            *b = *b + n - (end - start);
            true
        }
        Some(b) => *b < start,
        None => true,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vote_takes_no_byte_from_past_a_shorter_reading_s_end() {
        // Three readings of four bytes, two of five, which part on the fifth: the first pass finds
        // no majority there, so the short readings part from nothing, and still hold no fifth byte.
        let held = |r: &[u8]| r.iter().map(|&v| Some(v)).collect::<Vec<_>>();
        let (a, b) = (held(&[1, 2, 3, 4]), held(&[1, 2, 3, 4, 5]));
        let voted = by_majority(&[a.clone(), a.clone(), a.clone(), b.clone(), held(&[1, 2, 3, 4, 6])], 5);
        assert_eq!(voted, None);
        assert_eq!(by_majority(&[a, b.clone(), b.clone(), b.clone()], 5), Some(vec![1, 2, 3, 4, 5]));
    }

    #[test]
    fn a_byte_a_gap_took_has_no_vote() {
        // Three readings whose second byte a gap took, as 0s, and two that read it: no majority
        // of three holds it, and the 0s are no reading of it.
        let gap = vec![Some(1), None, Some(3)];
        let read = vec![Some(1), Some(7), Some(3)];
        let voted = by_majority(&[gap.clone(), gap.clone(), gap.clone(), read.clone(), read.clone()], 3);
        assert_eq!(voted, None);
        let voted = by_majority(&[gap.clone(), gap, read.clone(), read.clone(), read], 3);
        assert_eq!(voted, Some(vec![1, 7, 3]));
    }
}
