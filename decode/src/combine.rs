// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The readings of one recording: one kept, the others merged into it.
//!
//! A stereo capture's two heads sit a few samples apart, drifting along the tape, so a sync
//! half-wave of about eight samples at 44.1 kHz can cancel in the mix where either channel
//! alone reads it; sampled audio is also read on the zero line and on the tracked baseline
//! ([`Baseline`]) for a worn tape whose baseline wanders. No statistic says beforehand which
//! reading is best, so each is decoded, one kept ([`select`]) and the rest merged in ([`merge`]).
//! A decode is judged by its verified bytes, not its block count.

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
///
/// A header adds a name, which is no loaded material; a turbo loader's bytes weigh as a standard
/// block's where its own check holds (`checked`).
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
/// tape whose short lobes do not cross zero reads nothing on the zero line, where the tracked
/// baseline reads the header with its checksum wrong).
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
/// weighed with the bits it did not read set, under which the checksum the 0s complete fails.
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
}

/// What a segment of a reading holds, from nothing up: the one ladder every merge climbs.
///
/// Silence, then signal that proves nothing (raw signal, a checksum that fails, a block
/// [`Proof::Trivial`]), then a block a turbo loader read whole, whose bytes carry no check the
/// decoder can make ([`proof::standard`]) or whose check fails, then a block by its [`Proof`]
/// from [`Proof::Checksum`] up, a turbo loader's block whose own check holds among them
/// ([`checked`]). At one rank the fields below break the tie in the order they are declared, the
/// first to differ deciding, and where all agree the reading kept prevails.
///
/// Each field weighs one way a block's bits can be read wrong.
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
        /// A late kind of edge leaves such pairs too (`Bits::cell`).
        asymmetric: std::cmp::Reverse<usize>,
        /// Read by the peak slicer rather than again by the fade slicer, whose level follows a
        /// dropout down ([`Finding::FadeSlicer`], `entry::read_faded`).
        peak: bool,
    },
    /// A block by its proof, then read whole; `clear`, `asymmetric` and `peak` are as for `Read`. A checksum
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
    },
}

impl Rank {
    /// The rank of a reading that read the bits in dispute near the threshold, the other reading
    /// having read each clear of it (`clear_in_dispute`).
    fn near(self) -> Rank {
        match self {
            Rank::Read { asymmetric, peak, .. } => Rank::Read { clear: false, asymmetric, peak },
            Rank::Proven { proof, unsplit, rom_sync, asymmetric, peak, .. } => {
                Rank::Proven { proof, unsplit, rom_sync, clear: false, asymmetric, peak }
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
/// (`run_at`), a part by the best of its blocks of data. Nothing a donor failed to read enters.
/// Donors are asked in order, unit by unit, against `base` as merged so far, and each block placed
/// is reported ([`Finding::FromChannel`], or [`Finding::FromBaseline`]).
pub fn merge(base: &mut Decoded, donors: &[(Source, &Decoded)]) {
    merge_or_dispute(base, donors, true);
}

/// Says in dispute what `donors` read otherwise of `base`, and puts nothing of theirs in.
///
/// A standard block of `base` read near the threshold is in dispute where one of them reads it
/// with other bytes, its checksum holding, at a rank as high or higher
/// ([`Finding::NearThreshold`]'s `disputed`).
///
/// For a decode that lost nothing, where a second reading is asked only whether a block that
/// checks out is the tape's: [`merge`]'s weighing, a block it would put in over one read near the
/// threshold saying that one in dispute instead.
pub fn dispute(base: &mut Decoded, donors: &[(Source, &Decoded)]) {
    merge_or_dispute(base, donors, false);
}

/// [`merge`], or with `enter` false [`dispute`].
fn merge_or_dispute(base: &mut Decoded, donors: &[(Source, &Decoded)], enter: bool) {
    if donors.is_empty() {
        return;
    }
    // Where each reading, the one kept as it was read and every donor, starts a block of bytes: raw
    // signal one of them starts a block in stays raw signal (`raw_around`).
    let starts: Vec<f64> = std::iter::once(&*base)
        .chain(donors.iter().map(|&(_, d)| d))
        .flat_map(|r| {
            (0..r.blocks.len()).filter(|&k| image(&r.blocks[k]).is_some()).map(|k| r.extents[k].start)
        })
        .collect();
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
                        merge_unit(base, source, donor, k..k + 1, &starts, Within::Block, enter);
                    } else {
                        merge_unit(
                            base,
                            source,
                            donor,
                            data[n - 1] + 1..k + 1,
                            &starts,
                            Within::Lacked,
                            enter,
                        );
                    }
                }
            } else {
                // A part ranks by the best of its blocks of data and enters whole, framing and data.
                merge_unit(base, source, donor, unit, &starts, Within::Whole, enter);
            }
        }
    }
    if !enter {
        return;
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
fn part_rank(d: &Decoded, unit: &Range<usize>) -> Rank {
    unit.clone().filter_map(|k| rank_at(d, k)).max().unwrap_or(Rank::Unproven)
}

/// Merges `donor`'s blocks `unit` into `base`, as [`merge`] says: one block, a whole part, or a
/// block of data of a part `base` holds too, alone or with the framing in front of it (`within`),
/// and says where the first of them now lies; `None` where they did not enter.
///
/// In this order: what the unit brings, the run of `base` at its place ([`run_at`]), a part's
/// start and end kept, an overrun kept behind its own block, the two ranks ([`Unit::rank`],
/// [`base_rank`]) as they weigh against each other ([`weighed`]), whether it enters ([`enters`]),
/// the run with its overrun ([`with_overrun`]), the raw signal that stays at either side
/// ([`raw_around`]), the blocks put in ([`read_otherwise`] at a tie, [`Unit::blocks_in`]
/// otherwise), then `base` around them and what is said ([`Unit::say`]).
fn merge_unit(
    base: &mut Decoded,
    source: Source,
    donor: &Decoded,
    unit: Range<usize>,
    starts: &[f64],
    within: Within,
    enter: bool,
) -> Option<usize> {
    let u = Unit::of(donor, unit);
    let (j, part, span) = (u.blocks.start, u.part(), u.span);
    let data = u.data();
    let raw = !part && matches!(donor.blocks[j].body, Body::Csw { .. } | Body::Direct { .. });
    // Raw signal enters from another channel only: a stereo recording can hold a segment, such as a
    // custom loader's data, on one track alone, while one channel's two baselines read the same samples.
    if data.is_none() && !(raw && matches!(source, Source::Channel(_))) {
        return None;
    }
    let (before, run) = run_at(base, &span, within);
    // A block of data of a part enters among the blocks of the part `base` holds: never over a
    // group's start, which would leave that group's end with none open, and where it reaches past
    // the group's end, that end stays, behind it.
    let end = match within {
        Within::Whole => None,
        Within::Block | Within::Lacked => {
            if run.clone().any(|k| matches!(base.blocks[k].body, Body::GroupStart { .. })) {
                return None;
            }
            run.clone().find(|&k| matches!(base.blocks[k].body, Body::GroupEnd))
        }
    };
    // An overrun is said of the block in front, the donor's own reading of its tail, where `base`
    // read that block to its own end; it goes only behind that block taken from the donor.
    if donor.findings.contains(&Finding::Overrun { block: j })
        && !before.is_some_and(|b| taken(base, b, source))
    {
        return None;
    }
    let there = u.rank(base, &run)?;
    let here = base_rank(base, before, &run, &span);
    let single = (run.len() == 1).then(|| image(&base.blocks[run.start])).flatten();
    let (here, there) = match (data, single) {
        (Some(d), Some(b)) => weighed(base, run.start, b, &u, d, here, there),
        _ => (here, there),
    };
    let entry = enters(base, &u, before, &run, single, here, there);
    // Asked only what it disputes, a block that would enter weighs as one that ties.
    let alike = here == there || entry.is_some();
    let Some(Entry { tie, by_loader }) = entry.filter(|_| enter) else {
        let disputed = match (data, single) {
            (Some(d), Some(b)) => in_dispute(base, run.start, b, &u, d, alike),
            _ => false,
        };
        if disputed {
            for f in &mut base.findings {
                if let Finding::NearThreshold { block, disputed, .. } = f {
                    *disputed |= *block == run.start;
                }
            }
        }
        return None;
    };
    let run = with_overrun(base, run, tie, &span);
    let (head, tail) = raw_around(base, &run, tie, &span, starts);
    let at = run.start + usize::from(head.is_some());
    let mut with: Vec<(Block, Extent)> = if tie {
        vec![read_otherwise(base, &u, at, by_loader)]
    } else {
        u.blocks_in(base, &run, end, tail.is_some())
    };
    if let Some(g) = end {
        let e = with.last().map_or(span.signal_end, |(_, e)| e.signal_end);
        with.push((base.blocks[g].clone(), Extent { start: e, signal_end: e, end: e }));
    }
    let start = with[0].1.start;
    if let (false, Some(b)) = (tie, before) {
        end_pause_at(base, b, head.as_ref().map_or(start, |h| h.1.start));
    }
    if !tie && before.is_none() && run.clone().all(|k| is_pause(&base.blocks[k])) {
        // Put before the first block, it is the block whose pilot `base` heard in the lead-in and
        // did not read. Behind a block such a pilot is raw signal, which the finding names
        // (`Loss::Pilot`) and which goes with it where a block enters over it.
        base.findings.retain(|f| !matches!(f, Finding::Lost { block: None, what: Loss::Pilot, .. }));
    }
    lead_in_to(base, start);
    let pieces = (head.is_some(), tail.is_some());
    let behind = at + with.len();
    let with_end = with.last().map_or(start, |(_, e)| e.signal_end);
    splice_into(base, run, head.into_iter().chain(with).chain(tail).collect());
    let mut at = at;
    if let (Within::Lacked, Some(ge)) =
        (within, before.filter(|&b| matches!(base.blocks[b].body, Body::GroupEnd)))
    {
        group_end_behind(base, ge, behind, with_end);
        at -= 1;
    }
    u.say(base, source, pieces, at, behind);
    Some(at)
}

/// A unit of a donor's blocks as [`merge_unit`] weighs it against `base`.
struct Unit<'a> {
    donor: &'a Decoded,
    /// Its blocks in `donor`.
    blocks: Range<usize>,
    /// Where they lie ([`span_of`]).
    span: Extent,
    /// The bytes of a part's blocks of data, joined; `None` for a block alone, and for a part that
    /// holds none.
    joined: Option<Vec<u8>>,
}

impl<'a> Unit<'a> {
    /// `donor`'s blocks `blocks`.
    fn of(donor: &'a Decoded, blocks: Range<usize>) -> Unit<'a> {
        let span = span_of(donor, &blocks);
        let joined: Option<Vec<u8>> = (blocks.len() > 1)
            .then(|| {
                blocks.clone().filter_map(|k| image(&donor.blocks[k])).flatten().copied().collect::<Vec<u8>>()
            })
            .filter(|d| !d.is_empty());
        Unit { donor, blocks, span, joined }
    }

    /// Whether it is a part, more than one block.
    fn part(&self) -> bool {
        self.blocks.len() > 1
    }

    /// Its bytes: a part's blocks of data joined, a block's own; `None` for raw signal.
    fn data(&self) -> Option<&[u8]> {
        if self.part() {
            self.joined.as_deref()
        } else {
            image(&self.donor.blocks[self.blocks.start])
        }
    }

    /// Where it sits on the `Rank` ladder: a part by the best of its blocks of data, a turbo
    /// loader's block by its check, a standard block by its proof between `base`'s neighbouring
    /// blocks of data at `run`. `None` where a standard block proves less than a checksum there,
    /// which does not enter.
    fn rank(&self, base: &Decoded, run: &Range<usize>) -> Option<Rank> {
        let (donor, j) = (self.donor, self.blocks.start);
        Some(match self.data() {
            None => Rank::Unproven,
            Some(_) if self.part() => part_rank(donor, &self.blocks),
            Some(_) if read(&donor.blocks[j]).is_some() => turbo_rank(donor, j),
            Some(d) => {
                // Ranked there between `base`'s neighbouring blocks of data.
                let front = base.blocks[..run.start].iter().rev().find_map(standard);
                let behind = base.blocks[run.end..].iter().find_map(standard);
                let proof = donor.proof_of(j, proof::between(front, d, behind));
                if proof >= Proof::Checksum {
                    rank_of(donor, j, proof)
                } else {
                    return None;
                }
            }
        })
    }

    /// Its blocks as they enter in place of `run`, the last that plays a pause given the one the
    /// segment leaves, as a block alone does; `tail` where raw signal stays behind it. `end` is a
    /// group's end in `run` that stays behind them ([`merge_unit`]), which leaves no pause.
    fn blocks_in(
        &self,
        base: &Decoded,
        run: &Range<usize>,
        end: Option<usize>,
        tail: bool,
    ) -> Vec<(Block, Extent)> {
        let span = self.span;
        let mut with: Vec<(Block, Extent)> =
            self.blocks.clone().map(|k| (self.donor.blocks[k].clone(), self.donor.extents[k])).collect();
        // The last block that plays a pause takes the one the segment leaves, as a block alone does.
        let last = with.iter().rposition(|(b, _)| pause_of(b).is_some()).unwrap_or(0);
        let (block, extent) = &mut with[last];
        if tail {
            // The raw signal behind it starts where its signal ends.
            if let Some(pause) = pause_mut(block) {
                *pause = 0;
            }
            extent.end = extent.signal_end;
        } else {
            match run.clone().rev().find(|&k| Some(k) != end).filter(|&k| !is_pause(&base.blocks[k])) {
                Some(k) => {
                    let end = base.extents[k].end.max(span.signal_end);
                    if let Some(pause) = pause_mut(block) {
                        *pause = ms_of_samples(end - span.signal_end, base.rate_hz);
                    }
                    extent.end = end;
                }
                // Into silence it comes as the donor has it, its pause ending where `base`'s next
                // block starts, so that nothing after it moves.
                None => {
                    if let Some(next) = base.extents.get(run.end).map(|e| e.start.max(span.signal_end)) {
                        if next < span.end {
                            if let Some(pause) = pause_mut(block) {
                                *pause = ms_of_samples(next - span.signal_end, base.rate_hz);
                            }
                            extent.end = next;
                        }
                    }
                }
            }
        }
        with
    }

    /// Says in `base` what the unit, put in at `at`, brings: the raw signal left at either side
    /// (`pieces`, the one behind at `behind`), what the donor said of its blocks, and where each
    /// came from.
    fn say(&self, base: &mut Decoded, source: Source, pieces: (bool, bool), at: usize, behind: usize) {
        let (donor, unit, part) = (self.donor, &self.blocks, self.part());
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
                    | Finding::Loader { .. }
                    | Finding::ReadBy { .. }
                    | Finding::Measured { .. }
                    | Finding::BadChecksum { .. }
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
                Source::Channel(channel) => Finding::FromChannel { block, channel },
                Source::Baseline(baseline) => Finding::FromBaseline { block, baseline },
                Source::BandPass => Finding::BandPass { block },
            });
        }
    }
}

/// Whether `base`'s block `b` was taken from `source` ([`Finding::FromChannel`],
/// [`Finding::FromBaseline`], [`Finding::BandPass`]).
fn taken(base: &Decoded, b: usize, source: Source) -> bool {
    base.findings.iter().any(|f| match (f, source) {
        (Finding::FromChannel { block, channel }, Source::Channel(c)) => *block == b && *channel == c,
        (Finding::FromBaseline { block, baseline }, Source::Baseline(a)) => *block == b && *baseline == a,
        (Finding::BandPass { block }, Source::BandPass) => *block == b,
        _ => false,
    })
}

/// Where `base`'s run `run` at a unit's place `span` sits on the `Rank` ladder: its best block
/// that ranks, or silence where it holds nothing but pauses, or the pause of `before` playing into
/// the span, and no raw signal nor block in dispute; `Rank::Unproven` otherwise.
///
/// A block in dispute ([`Decoded::disputed`]) was read whole, its checksum holding, and proves no
/// more than [`Proof::Trivial`]: signal that proves nothing, never silence, so raw signal does not
/// enter over it.
fn base_rank(base: &Decoded, before: Option<usize>, run: &Range<usize>, span: &Extent) -> Rank {
    run.clone().filter_map(|i| rank_at(base, i)).max().unwrap_or_else(|| {
        let pause_into = before.is_some_and(|b| {
            pause_of(&base.blocks[b]).is_some_and(|p| p > 0) && base.extents[b].end > span.start
        });
        let pieces = &base.blocks[run.clone()];
        let signal = pieces.iter().any(|b| matches!(b.body, Body::Csw { .. } | Body::Direct { .. }))
            || run.clone().any(|i| base.disputed(i));
        if !signal && (pause_into || pieces.iter().any(is_pause)) {
            Rank::Silence
        } else {
            Rank::Unproven
        }
    })
}

/// `here` and `there`, the ranks of two readings of one block, as each weighs against the other:
/// `base`'s block at `i`, the run's one block, of bytes `b`, and `u`'s bytes `d`.
fn weighed(
    base: &Decoded,
    i: usize,
    b: &[u8],
    u: &Unit,
    d: &[u8],
    mut here: Rank,
    mut there: Rank,
) -> (Rank, Rank) {
    if let Rank::Proven { rom_sync, .. } = &mut here {
        // A form of the sync risks a reading out of step, which differs from the true one in
        // nearly every byte; two readings that differ in a few have the same start, and their
        // syncs say nothing about which is right.
        let differ = d.iter().zip(b).filter(|(x, y)| x != y).count();
        if d.len() != b.len() || 2 * differ <= d.len() {
            *rom_sync = matches!(there, Rank::Proven { rom_sync: true, .. });
        }
    }
    // The bits the two readings differ in are judged first, by which read them clear of the threshold.
    if !u.part() {
        match clear_in_dispute(base, i, b, u.donor, u.blocks.start, d) {
            Some(true) => here = here.near(),
            Some(false) => there = there.near(),
            None => {}
        }
    }
    (here, there)
}

/// Whether `base`'s block `i`, of bytes `b`, is in dispute ([`Finding::NearThreshold`]'s
/// `disputed`): where `u`, a standard block of bytes `d` that did not enter over it, is that block read
/// otherwise: both standard blocks that check out, as long, other bytes, ranked `alike` (the same
/// in every way, or, asked only what it disputes, `u` high enough to enter), and `base` having read
/// some of the bits they differ in near the threshold.
///
/// Two such bits wrong in one bit position of two bytes keep the checksum, so both readings hold
/// it and one of them by chance; nothing on the ladder tells which, and the block proves nothing
/// ([`proof::disputed`]). A turbo loader's block is ranked by its own check (`checked`), which
/// the dispute does not cap, and is left as it is.
fn in_dispute(base: &Decoded, i: usize, b: &[u8], u: &Unit, d: &[u8], alike: bool) -> bool {
    let j = u.blocks.start;
    let standard_both = standard(&base.blocks[i]).is_some() && standard(&u.donor.blocks[j]).is_some();
    if !alike || u.part() || !standard_both || b.len() != d.len() || b == d || !checksum_holds(base, i) {
        return false;
    }
    let near = near_bits(base, i);
    b.iter().zip(d).enumerate().any(|(k, (x, y))| {
        (0..8u32).any(|bit| (x ^ y) & (0x80 >> bit) != 0 && near.binary_search(&(8 * k as u32 + bit)).is_ok())
    })
}

/// How a unit that enters `base` takes its place.
struct Entry {
    /// The block `base` holds, read otherwise: it keeps its place and takes the unit's bytes.
    tie: bool,
    /// The loader's reading of the same bytes over the ROM's: the unit's block takes the place.
    by_loader: bool,
}

/// Whether `u` enters `base` over the run `run` at its place, `before` the block in front of it,
/// `single` the run's bytes where it is one block of them, and the two ranks: `here` `base`'s,
/// `there` the unit's; and how.
fn enters(
    base: &Decoded,
    u: &Unit,
    before: Option<usize>,
    run: &Range<usize>,
    single: Option<&[u8]>,
    here: Rank,
    there: Rank,
) -> Option<Entry> {
    let (donor, j, part, span, data) = (u.donor, u.blocks.start, u.part(), &u.span, u.data());
    // A part is never the same block read otherwise: at one rank the part `base` holds stands.
    let tie = match (here, there) {
        _ if part => false,
        (Rank::Proven { proof: a, .. }, Rank::Proven { proof: b, .. }) => a == b,
        (Rank::Read { .. }, Rank::Read { .. }) => true,
        _ => false,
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
    enters.then_some(Entry { tie: tie && !takes_overrun, by_loader })
}

/// `run`, with the overrun behind it where a unit at `span` that is no `tie` replaces it.
///
/// The base's overrun behind the block it replaces is that reading's own tail, read on past
/// the length where its bits slipped; where it starts inside this block's signal, it goes with
/// the block.
fn with_overrun(base: &Decoded, run: Range<usize>, tie: bool, span: &Extent) -> Range<usize> {
    match run.end {
        k if !tie
            && k < base.blocks.len()
            && base.findings.contains(&Finding::Overrun { block: k })
            && base.extents[k].start < span.signal_end =>
        {
            run.start..k + 1
        }
        _ => run,
    }
}

/// The raw signal of `base`'s run `run` that stays at either side of a unit at `span`, the head in
/// front of it and the tail behind; none at a `tie`.
///
/// Raw signal the run holds beyond this block's own segment stays raw signal where it is
/// shaped like a block, or a reading starts a block of bytes in it (`starts`, from every reading
/// [`merge`] weighs); otherwise it plays as the pause.
#[allow(clippy::type_complexity)]
fn raw_around(
    base: &Decoded,
    run: &Range<usize>,
    tie: bool,
    span: &Extent,
    starts: &[f64],
) -> (Option<(Block, Extent)>, Option<(Block, Extent)>) {
    let tol = POSITION_TOL.min((span.signal_end - span.start) / 4.0);
    let raw = |k: usize| matches!(base.blocks[k].body, Body::Csw { .. });
    let holds = |e: &Extent| starts.iter().any(|&start| e.start <= start && start < e.signal_end);
    // Where a reading starts a block in the part, its shape is not asked.
    let signal = |k: usize, part: Extent| {
        let held = holds(&part);
        cut(&base.blocks[k], base.extents[k], base.rate_hz, part, !held)
            .filter(|&(_, shaped)| held || shaped)
            .map(|(b, _)| (b, part))
    };
    let head = Some(run.start)
        .filter(|&k| !tie && k < run.end && raw(k) && base.extents[k].start + tol < span.start)
        .and_then(|k| signal(k, cut_extent(base.extents[k], ..span.start)));
    let tail = run
        .clone()
        .rev()
        .find(|&k| !is_pause(&base.blocks[k]))
        .filter(|&k| !tie && raw(k) && base.extents[k].signal_end > span.signal_end + tol)
        .and_then(|k| signal(k, cut_extent(base.extents[k], span.signal_end..)));
    (head, tail)
}

/// `base`'s block at `at` read otherwise, with `u`'s bytes, and as `u`'s block where the loader's
/// prevails over the ROM's (`by_loader`), keeping `base`'s pause.
fn read_otherwise(base: &Decoded, u: &Unit, at: usize, by_loader: bool) -> (Block, Extent) {
    // The block kept, read otherwise: with the donor's bytes, and as the donor's block where
    // the loader's prevails over the ROM's.
    let mut block = if by_loader { u.donor.blocks[u.blocks.start].clone() } else { base.blocks[at].clone() };
    if let (true, Some(pause), Some(kept)) = (by_loader, pause_of(&base.blocks[at]), pause_mut(&mut block)) {
        *kept = pause;
    }
    if let (Some(bytes), Some(d)) = (image_mut(&mut block), u.data()) {
        *bytes = d.to_vec();
    }
    (block, base.extents[at])
}

/// Makes a recording `base` read no block of a lead-in again, up to `start`, where the first block
/// put in starts, its pulses those `base` heard in the whole of it ([`Finding::NoBlock`]).
fn lead_in_to(base: &mut Decoded, start: f64) {
    for f in &mut base.findings {
        if let Finding::NoBlock { pulses, .. } = *f {
            let ms = (start.max(0.0) / f64::from(base.rate_hz) * 1000.0).round() as u64;
            *f = Finding::LeadIn { ms, pulses };
        }
    }
}

/// Moves `base`'s group end at `ge`, where its chain ended in front of a sub-block put in, behind
/// it, to `behind - 1`, where its signal ends at `with_end`; the blocks between come forward one
/// place.
fn group_end_behind(base: &mut Decoded, ge: usize, behind: usize, with_end: f64) {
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
fn rank_of(d: &Decoded, i: usize, proof: Proof) -> Rank {
    Rank::Proven {
        proof,
        unsplit: !d.findings.iter().any(|f| matches!(f, Finding::LostLobe { block, .. } if *block == i)),
        rom_sync: !d.findings.contains(&Finding::MergedSync { block: i }),
        clear: true,
        asymmetric: asymmetric_of(d, i),
        peak: peak_of(d, i),
    }
}

/// Where block `i` of `d`, a turbo loader's whose bytes carry no check that holds, sits on the
/// `Rank` ladder.
fn read_rank(d: &Decoded, i: usize) -> Rank {
    Rank::Read { clear: true, asymmetric: asymmetric_of(d, i), peak: peak_of(d, i) }
}

/// Where block `i` of `d`, a turbo loader's, sits on the `Rank` ladder: by its own check where
/// its loader makes one and it holds ([`checked`]), as read otherwise.
fn turbo_rank(d: &Decoded, i: usize) -> Rank {
    match checked(d, i) {
        Some(proof) if proof >= Proof::Checksum => rank_of(d, i, proof),
        _ => read_rank(d, i),
    }
}

/// Where block `i` of `d` sits on the `Rank` ladder as it ranks among `d`'s own blocks:
/// a turbo loader's block as read or by its check, a standard block by its proof there,
/// `None` where that proves less than a checksum, and for a block of no bytes.
fn rank_at(d: &Decoded, i: usize) -> Option<Rank> {
    if read(&d.blocks[i]).is_some() {
        return Some(turbo_rank(d, i));
    }
    let proof = d.proof_of(i, proof::at(&d.blocks, i));
    (proof >= Proof::Checksum).then(|| rank_of(d, i, proof))
}

/// Whether block `i` of `d` holds a checksum that its proof says holds: by its loader's own check
/// where it is a turbo loader's block and the loader makes one ([`checked`]), by its proof as a
/// standard block otherwise, at [`Proof::Checksum`] or over, as [`rank_at`] ranks it
/// `Rank::Proven`. A turbo block whose loader makes no check, a measured one among them, holds none.
pub(crate) fn checksum_holds(d: &Decoded, i: usize) -> bool {
    if read(&d.blocks[i]).is_some() {
        return checked(d, i).is_some_and(|p| p >= Proof::Checksum);
    }
    d.proof_of(i, proof::at(&d.blocks, i)) >= Proof::Checksum
}

/// What breaks a tie at one rank for block `i` of `d`: how many of its bits were read through
/// asymmetric halves, fewer first.
fn asymmetric_of(d: &Decoded, i: usize) -> std::cmp::Reverse<usize> {
    let asymmetric = d
        .findings
        .iter()
        .find_map(|f| match f {
            Finding::Asymmetric { block, bits, .. } if *block == i => Some(*bits),
            _ => None,
        })
        .unwrap_or(0);
    std::cmp::Reverse(asymmetric)
}

/// What breaks a tie at one rank for block `i` of `d` once the asymmetric halves agree: whether
/// the peak slicer read it, over a reading by the fade slicer ([`Finding::FadeSlicer`]).
fn peak_of(d: &Decoded, i: usize) -> bool {
    !d.findings.contains(&Finding::FadeSlicer { block: i })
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
    let (kept, others) = (near_bits(base, i), near_bits(donor, j));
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
/// it says of none.
fn near_bits(r: &Decoded, k: usize) -> &[u32] {
    r.findings.iter().filter(|f| f.block() == Some(k)).fold(&[], |near, f| {
        if let Finding::NearThreshold { bits, .. } = f {
            bits.as_slice()
        } else {
            near
        }
    })
}

/// The run of `base`'s blocks a unit of another reading at `span` is ranked against, and the block
/// before it, if any. A run that holds any block of a part of `base`, or falls empty inside one, is
/// the whole part, start and end included, unless the unit is of a part `base` holds too
/// (`within`): then the run is what lies at its place.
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

/// Where the part of raw signal at `extent` that lies in `within` lies, in the recording's samples.
/// It keeps the block's end where it reaches the end of the block's signal.
fn cut_extent(extent: Extent, within: impl std::ops::RangeBounds<f64>) -> Extent {
    use std::ops::Bound;
    let from = match within.start_bound() {
        Bound::Included(&t) | Bound::Excluded(&t) => t.max(extent.start),
        Bound::Unbounded => extent.start,
    };
    let to = match within.end_bound() {
        Bound::Included(&t) | Bound::Excluded(&t) => t.min(extent.signal_end),
        Bound::Unbounded => extent.signal_end,
    };
    let end = if to >= extent.signal_end { extent.end } else { to };
    Extent { start: from, signal_end: to, end }
}

/// The part of raw signal `b`, a CSW block at `extent` of a recording at `rate_hz`, that lies at
/// `part` ([`cut_extent`]), and, where `shaped` asks, whether it is shaped like a block
/// (`fallback::block_shaped`); `None` where `b` is no such block.
///
/// A CSW block holds the run lengths of its pulses in samples, each in a byte or, where it is 0,
/// in the four after it. The run across either end is cut there. The part keeps the block's
/// pause where it reaches the block's end.
fn cut(b: &Block, extent: Extent, rate_hz: u32, part: Extent, shaped: bool) -> Option<(Block, bool)> {
    let Body::Csw { pause, compression: 1, data, .. } = &b.body else { return None };
    let (from, to) = (part.start, part.signal_end);
    // The runs of the part, as `csw_of_runs` writes them, how many, and their lengths where the
    // shape is asked: a run cut to less than half a sample is none, but a pulse of no length all the
    // same to the shape.
    let (mut held, mut count, mut kept) = (Vec::new(), 0u32, Vec::new());
    // Where the runs copied whole since the last run written again begin in `data`. A decode's raw
    // signal is `capture::csw_of_runs`'s, which writes no run of no length and each length in the
    // fewest bytes, so a run that lies in the part whole is copied as the block holds it.
    let mut whole = None;
    let (mut at, mut k) = (extent.start, 0);
    while k < data.len() && at < to {
        let (n, len) = match data[k] {
            0 => {
                let n = data.get(k + 1..k + 5)?;
                (u64::from(u32::from_le_bytes([n[0], n[1], n[2], n[3]])), 5)
            }
            n => (u64::from(n), 1),
        };
        let (a, z) = (at.max(from), (at + n as f64).min(to));
        let m = (z > a).then(|| (z - a).round() as u64);
        if m == Some(n) {
            whole.get_or_insert(k);
        } else if let Some(w) = whole.take() {
            held.extend_from_slice(&data[w..k]);
        }
        match m {
            Some(m) if m != n && m > 0 => match u8::try_from(m) {
                Ok(m) => held.push(m),
                Err(_) => {
                    held.push(0);
                    held.extend((m.min(u64::from(u32::MAX)) as u32).to_le_bytes());
                }
            },
            _ => {}
        }
        if let Some(m) = m {
            count += u32::from(m > 0);
            // Only where asked: [`merge`] cuts the raw signal behind every unit it puts in, and of a
            // recording a decode kept whole as one block the part behind each is all the rest.
            if shaped {
                kept.push(m);
            }
        }
        at += n as f64;
        k += len;
    }
    if let Some(w) = whole {
        held.extend_from_slice(&data[w..k]);
    }
    let t = f64::from(TSTATES_PER_SEC) / f64::from(rate_hz);
    let shaped = shaped && {
        let pulses: Vec<crate::pulses::Pulse> = kept
            .iter()
            .scan(from, |at, &n| {
                let p = crate::pulses::Pulse { tstates: n as f64 * t, start: *at, quiet: false };
                *at += n as f64;
                Some(p)
            })
            .collect();
        crate::fallback::block_shaped(&pulses)
    };
    let pause = if to >= extent.signal_end { *pause } else { 0 };
    let body = Body::Csw { pause, sample_rate: rate_hz, compression: 1, pulse_count: count, data: held };
    Some((Block::new(body), shaped))
}

/// Whether the signals of two extents of one recording overlap.
fn overlap(a: &Extent, b: &Extent) -> bool {
    a.start < b.signal_end && b.start < a.signal_end
}

/// `samples` at `rate_hz` in milliseconds, as a pause holds them: rounded half away from zero, at
/// most 65,535. Not `entry::ms_of_tstates`, which takes T-states, rounds half to even and has no
/// bound.
fn ms_of_samples(samples: f64, rate_hz: u32) -> u16 {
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
    let held = ms_of_samples(at - extent.signal_end, base.rate_hz);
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
