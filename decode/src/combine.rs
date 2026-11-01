// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The readings of one recording: one kept, the others merged into it.
//!
//! A stereo capture's two heads sit a few samples apart, drifting along the tape, so a sync
//! half-wave of about eight samples at 44.1 kHz can cancel in the mix where either channel
//! alone reads it; sampled audio is also read on the zero line and on the tracked baseline
//! ([`Baseline`]) for a worn tape whose baseline wanders. No statistic says beforehand which reading
//! is best, so each is decoded, one kept ([`select`]) and the rest merged in ([`merge`]); a block
//! none of them reads whole is voted on byte by byte ([`vote`]). A decode is judged by its
//! verified bytes, not its block count: the shape score names the incumbent, ties going to the
//! first, and the selection moves off it only to a decode that delivers every image the incumbent
//! does plus more verified bytes (a header adds a name, which is no loaded material), then
//! more bytes read by a turbo loader, whose blocks carry no check and are never verified
//! ([`crate::proof::standard`]), unless the loader makes a check of its own: such a block is
//! weighed and ranked, where its check holds, as the standard block its bytes are (`checked`).
//! The blocks of a part a loader reads as one, a group from its start to its end, are one unit
//! in the merge: the part enters whole or not at all, and only against another reading of the
//! same part is it merged block by block, a sub-block that reading lacks entering inside the group.

use crate::entry::{Decoded, Extent, Finding, Loss, PilotHeard};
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
/// whose bytes are never asked for a proof.
fn checked(d: &Decoded, i: usize) -> Option<Proof> {
    let (data, used_bits) = match &d.blocks[i].body {
        Body::Turbo { data, used_bits, .. } | Body::PureData { data, used_bits, .. } => (data, *used_bits),
        _ => return None,
    };
    let holds = d.findings.iter().find_map(|f| match f {
        Finding::ReadBy { block, checked, .. } if *block == i => Some(*checked),
        _ => None,
    })??;
    if !holds {
        return Some(Proof::None);
    }
    let partial = used_bits < 8;
    let proof = proof::of_checked(&data[..data.len() - usize::from(partial)]);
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

/// The shape of a decode: blocks that check out and headers that are answered, then payload;
/// its loader's blocks weighed by their bytes alone.
///
/// A block counts at [`Proof::Checksum`] or better; a header counts when it is shaped like one
/// whose next block is as long as it declares, checksum or not, since a one-bit slip keeps a
/// checksum good about half the time while spoiling the declared length. Without that pairing, a
/// channel that reads pilot tones and headers as runs of 0xFF would outscore one that reads every
/// block whole. A turbo loader's block counts as read, with its bytes.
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
        match header_shaped(data) {
            Some(len) => pending = Some(len),
            None => {
                if pending.take() == Some(data.len()) {
                    pairs += 1;
                }
            }
        }
        if proof::of(data) >= Proof::Checksum {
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
        let against = others.clone().find_map(|r| {
            (0..r.blocks.len()).find_map(|k| {
                image(&r.blocks[k]).filter(|failed| {
                    r.proof_of(k, proof::of(failed)) < Proof::Checksum
                        && overlap(&r.extents[k], &span)
                        && !told_apart(failed, &data)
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
/// ([`checked`]). At one rank, ties go, in order: to the ROM's own sync pair over a
/// form of it where the two readings differ in most of their bytes ([`Finding::MergedSync`]);
/// to fewer bits read through halves no saver writes ([`Finding::Asymmetric`]), each where a
/// lobe was lost and the bits behind it may be one out; to the peak slicer over the fade slicer
/// ([`Finding::FadeSlicer`]); then to more readings alike. A checksum is blind to one bit wrong in
/// two bytes and holds by chance over a reading a bit out one time in 256, so two readings that
/// both check out are told apart only by these, and two readings a loader made are told apart
/// by nothing else; where they tie on all of them, the reading kept prevails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Silence,
    Unproven,
    Read { asymmetric: std::cmp::Reverse<usize>, peak: bool, alike: usize },
    Proven { proof: Proof, rom_sync: bool, asymmetric: std::cmp::Reverse<usize>, peak: bool, alike: usize },
}

/// How far apart, in samples, two readings of one boundary may lie: where one decode ends a block
/// and another starts the next.
const POSITION_TOL: f64 = 1000.0;

/// Merges into `base`, the reading kept, each unit of `donors` that ranks higher on the
/// `Rank` ladder than what `base` holds at its place.
///
/// A unit is a block, or the blocks of a part a loader read as one, from its group's start to
/// its end (`unit_at`). A donor's block is ranked against the run of `base`'s blocks it falls
/// between, within `POSITION_TOL` (or a quarter of its own signal where that is less), ranked
/// there between `base`'s neighbouring blocks of data ([`proof::between`]); a run that cuts into
/// a part of `base` is widened to the whole part, which is one unit (`run_at`). What enters: a
/// block past chance ([`Proof::Verified`] or more) that the checksum tells apart from a read of
/// the run that proves nothing (`told_apart`); a turbo loader's block over a run that proves
/// nothing, where its bytes tell it from any read of the run; at the same rank, the same block
/// read otherwise, where the run is one block of data as long, and a turbo loader's block whose
/// own check holds over the ROM's reading of its very bytes, which never saw the loader named;
/// or raw signal where `base` heard silence and read nothing proved, from another channel only,
/// since a stereo recording can hold a segment, such as a custom loader's data, on one track
/// alone, while the two lines of one channel read the same samples and are no second hearing.
/// A donor's part ranks by the best of its blocks of data and enters whole, its framing with
/// its data; where `base` holds a part over the same segment, the donor's is merged block of
/// data by block of data instead, each against `base`'s of the same segment, and a sub-block at
/// whose place `base` holds no block of data enters with the mid-sync in front of it, inside the
/// group (`Within::Lacked`). Nothing a donor
/// failed to read enters; donors are asked in order, unit by unit, against `base` as merged so
/// far, and each block placed is reported ([`Finding::FromChannel`], [`Finding::FromBaseline`],
/// or [`Finding::BothChannels`] where readings alike decided). SpeedLock's parts are then named
/// again, as one decode's (`speedlock::name_parts`).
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
    crate::loaders::speedlock::name_parts(&mut base.blocks);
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
    let there = match data {
        None => Rank::Unproven,
        Some(_) if part => part_rank(donor, &unit, readings),
        Some(_) if read(&donor.blocks[j]).is_some() => turbo_rank(donor, j, readings),
        Some(d) => {
            let front = base.blocks[..run.start].iter().rev().find_map(standard);
            let behind = base.blocks[run.end..].iter().find_map(standard);
            let proof = donor.proof_of(j, proof::between(front, d, behind));
            if proof < Proof::Checksum {
                return;
            }
            rank_of(donor, j, proof, readings)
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
    // A part is never the same block read otherwise: at one rank the part `base` holds stands.
    let (tie, by_votes) = match (here, there) {
        _ if part => (false, false),
        (
            Rank::Proven { proof: a, rom_sync: s, asymmetric: u, peak: o, .. },
            Rank::Proven { proof: b, rom_sync: t, asymmetric: v, peak: p, .. },
        ) if a == b => (true, s == t && u == v && o == p),
        (Rank::Read { asymmetric: u, peak: o, .. }, Rank::Read { asymmetric: v, peak: p, .. }) => {
            (true, u == v && o == p)
        }
        _ => (false, false),
    };
    // The very bytes read by the loader in force and by the ROM are the loader's: the ROM also reads
    // bits of its own shape, as Paul Owens' are, in a reading that never saw the signature, and
    // nothing in its reading says whose saver wrote them.
    let by_loader = tie
        && single.is_some_and(|b| data == Some(b))
        && read(&donor.blocks[j]).is_some()
        && standard(&base.blocks[run.start]).is_some();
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
    let enters = (there > here || takes_overrun || by_loader)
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
                | Finding::LostLobe { .. }
                | Finding::Drag { .. }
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
            _ if by_votes => Finding::BothChannels { block },
            Source::Channel(channel) => Finding::FromChannel { block, channel },
            Source::Baseline(baseline) => Finding::FromBaseline { block, baseline },
            Source::BandPass => Finding::BandPass { block },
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
        let at: Vec<&[u8]> = readings
            .iter()
            .filter_map(|r| {
                (0..r.blocks.len()).filter(|&k| overlap(&r.extents[k], &span)).find_map(|k| {
                    let d = image(&r.blocks[k])?;
                    Some(if r.filled_out(k) { &d[..d.len() - 1] } else { d })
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

/// `n` bytes, each the value a majority of `readings` hold where they are in step, at least
/// three of them; `None` where a byte has no such majority.
///
/// A reading is in step from its first byte up to where it slips: from there it parts from the
/// majority of all the readings in most of its bytes to its end, a byte it lacks parting too, as
/// [`told_apart`] sets a slip aside. That majority is a first pass over every reading, from its
/// first byte, whose slipped tails seldom agree with each other.
fn by_majority(readings: &[&[u8]], n: usize) -> Option<Vec<u8>> {
    const LEAST: usize = 3;
    if readings.len() < LEAST {
        return None;
    }
    // The value more than half of `held` hold.
    let most = |held: &[u8]| {
        held.iter().copied().find(|&v| 2 * held.iter().filter(|&&h| h == v).count() > held.len())
    };
    let first: Vec<Option<u8>> = (0..n)
        .map(|k| most(&readings.iter().filter_map(|r| r.get(k).copied()).collect::<Vec<u8>>()))
        .collect();
    let in_step: Vec<usize> = readings
        .iter()
        .map(|r| {
            let (mut slip, mut parted) = (n, 0);
            for k in (0..n).rev() {
                if r.get(k).copied() != first[k] {
                    parted += 1;
                    if 2 * parted > n - k {
                        slip = k;
                    }
                }
            }
            slip
        })
        .collect();
    (0..n)
        .map(|k| {
            let held: Vec<u8> =
                readings.iter().zip(&in_step).filter(|&(_, &s)| k < s).map(|(r, _)| r[k]).collect();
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
        rom_sync: !d.findings.contains(&Finding::MergedSync { block: i }),
        asymmetric,
        peak,
        alike,
    }
}

/// Where block `i` of `d`, a turbo loader's whose bytes carry no check that holds, sits on the
/// `Rank` ladder.
fn read_rank(d: &Decoded, i: usize, readings: &[&Decoded]) -> Rank {
    let (asymmetric, peak, alike) = ties_of(d, i, readings);
    Rank::Read { asymmetric, peak, alike }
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
