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
//! ([`crate::proof::standard`]), unless the loader ends its blocks in the ROM's checksum: such
//! a block is weighed and ranked, where its checksum holds, as the standard block its bytes are
//! (`checked`).

use crate::entry::{Decoded, Extent, Finding, Loss, PilotHeard};
use crate::proof::{self, asks, header_shaped, image, standard, Proof};
use crate::readers::Channel;
use crate::waveform::edges::Baseline;
use std::collections::BTreeSet;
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

/// A block whose bytes alone prove themselves as loaded material ([`Proof::Verified`]). A
/// header is a name, no loaded material, and counts with the program it heads.
fn verified(b: &Block) -> Option<&[u8]> {
    standard(b).filter(|d| proof::of(d) == Proof::Verified)
}

/// A turbo loader's block: bytes read whole by its loop, which carry no check the decoder can
/// make ([`proof::standard`]) but where its loader ends its blocks in the ROM's checksum
/// ([`checked`]).
fn read(b: &Block) -> Option<&[u8]> {
    match &b.body {
        Body::Turbo { data, .. } => Some(data),
        _ => None,
    }
}

/// What the bytes of block `i` of `d`, a turbo loader's, prove where its loader ends its blocks
/// in the ROM's checksum ([`crate::loaders::Loader::checksum`], told by [`Finding::ReadBy`]):
/// [`proof::of`] over its whole bytes, no more than [`Proof::Trivial`] where its bits stopped
/// inside a byte ([`proof::filled_out`]), as a standard block's last byte filled out proves
/// nothing. `None` for a standard block, and for a turbo block of a loader whose blocks carry
/// no check, whose bytes are never asked for a proof.
fn checked(d: &Decoded, i: usize) -> Option<Proof> {
    let Body::Turbo { data, used_bits, .. } = &d.blocks[i].body else { return None };
    let checks = d
        .findings
        .iter()
        .any(|f| matches!(f, Finding::ReadBy { block, loader } if *block == i && loader.checksum()));
    checks.then(|| {
        let partial = *used_bits < 8;
        let proof = proof::of(&data[..data.len() - usize::from(partial)]);
        if partial {
            proof::filled_out(proof)
        } else {
            proof
        }
    })
}

/// The header that heads the pair at `i`, and the block answering it.
fn program_at(blocks: &[Block], i: usize) -> Option<(&[u8], &Block)> {
    let leg = answered(blocks, i)?;
    Some((standard(&blocks[i]).expect("a pair's header has bytes"), leg))
}

/// What a decode delivers: the programs it proves, its verified bytes, and the bytes a turbo
/// loader read, each counted once.
///
/// A program is its header's bytes, counted once with the bytes of the block answering it, so
/// a second copy adds nothing. A verified block no header answers counts once for its bytes,
/// and so does a turbo loader's block, among the read bytes.
pub fn delivered(blocks: &[Block]) -> (usize, usize, usize) {
    let mut programs: std::collections::BTreeMap<&[u8], usize> = std::collections::BTreeMap::new();
    let mut answered: BTreeSet<&[u8]> = BTreeSet::new();
    for i in 0..blocks.len() {
        if let Some((header, leg)) = program_at(blocks, i) {
            programs.entry(header).or_insert(verified(leg).map_or(0, <[u8]>::len));
            answered.extend(standard(leg));
        }
    }
    let unanswered: BTreeSet<&[u8]> =
        blocks.iter().filter_map(verified).filter(|d| !answered.contains(d)).collect();
    let read: BTreeSet<&[u8]> = blocks.iter().filter_map(read).collect();
    (
        programs.len(),
        programs.values().sum::<usize>() + unanswered.iter().map(|d| d.len()).sum::<usize>(),
        read.iter().map(|d| d.len()).sum(),
    )
}

/// Every image [`delivered`] counts: each verified block, and the header of each program.
fn images(blocks: &[Block]) -> BTreeSet<&[u8]> {
    let mut out: BTreeSet<&[u8]> = blocks.iter().filter_map(verified).collect();
    out.extend((0..blocks.len()).filter_map(|i| program_at(blocks, i)).map(|(header, _)| header));
    out
}

/// The shape of a decode: blocks that check out and headers that are answered, then payload.
///
/// A block counts at [`Proof::Checksum`] or better; a header counts when it is shaped like one
/// whose next block is as long as it declares, checksum or not, since a one-bit slip keeps a
/// checksum good about half the time while spoiling the declared length. Without that pairing, a
/// channel that reads pilot tones and headers as runs of 0xFF would outscore one that reads every
/// block whole. A turbo loader's block counts as read, with its bytes.
pub fn shape(blocks: &[Block]) -> (usize, usize) {
    let (mut count, mut bytes, mut pairs) = (0, 0, 0);
    let mut pending = None;
    for b in blocks {
        if let Some(d) = read(b) {
            count += 1;
            bytes += d.len();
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

/// Which of `decodes`, in the order they were read, to keep.
///
/// The shape names the incumbent, the earliest on a tie. The selection is, among the decodes that
/// deliver every image the incumbent does, the one with the most verified bytes, then the most
/// bytes a turbo loader read, then the most programs, then the incumbent, then the best shape,
/// then the earliest.
pub fn select(decodes: &[&[Block]]) -> usize {
    let n = decodes.len();
    let shapes: Vec<_> = decodes.iter().map(|d| shape(d)).collect();
    let incumbent = (0..n).max_by_key(|&i| (shapes[i], std::cmp::Reverse(i))).expect("a decode to pick from");
    let held = images(decodes[incumbent]);
    (0..n)
        .filter(|&i| held.is_subset(&images(decodes[i])))
        .max_by_key(|&i| {
            let (programs, bytes, read) = delivered(decodes[i]);
            (bytes, read, programs, i == incumbent, shapes[i], std::cmp::Reverse(i))
        })
        .expect("the incumbent delivers all of itself")
}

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
    let views: Vec<std::borrow::Cow<'_, [Block]>> = read
        .iter()
        .map(|&i| {
            let others = readings.iter().enumerate().filter(move |&(k, _)| k != i).filter_map(|(_, r)| *r);
            witnessed(readings[i].expect("a reading that read"), others)
        })
        .collect();
    let views: Vec<&[Block]> = views.iter().map(|v| &v[..]).collect();
    read[select(&views)]
}

/// The blocks of `d`, each block that checks out weighed as a failed reading of it in one of
/// `others` that the checksum cannot tell it from ([`select_reading`]).
///
/// A block whose last byte the decode filled out proves nothing ([`proof::filled_out`]): it is
/// weighed with the bits it did not read set, under which the checksum the 0s complete fails.
/// A turbo loader's block whose loader ends its blocks in the ROM's checksum is, where that
/// holds, weighed as the standard block its bytes are ([`checked`]), so a reading that reads it
/// is kept by its verified bytes.
fn witnessed<'a, 'b>(
    d: &'a Decoded,
    others: impl Iterator<Item = &'b Decoded> + Clone,
) -> std::borrow::Cow<'a, [Block]> {
    let mut out = std::borrow::Cow::Borrowed(&d.blocks[..]);
    for i in 0..d.blocks.len() {
        if let (Some(Body::Turbo { pause, data, .. }), true) =
            (Some(&d.blocks[i].body), checked(d, i).is_some_and(|p| p >= Proof::Checksum))
        {
            out.to_mut()[i] = Block::new(Body::Standard { pause: *pause, data: data.clone() });
        }
        let Some(data) = standard(&out[i]).map(<[u8]>::to_vec) else { continue };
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
        if proof::of(&data) < Proof::Checksum {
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
        Body::Standard { data, .. } | Body::Turbo { data, .. } => Some(data),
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
/// from [`Proof::Checksum`] up, a turbo loader's block whose checksum holds among them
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

/// Merges into `base`, the reading kept, each block of `donors` that ranks higher on the
/// `Rank` ladder than what `base` holds at its place.
///
/// A donor's block is ranked against the run of `base`'s blocks it falls between, within
/// `POSITION_TOL` (or a quarter of its own signal where that is less), ranked there between
/// `base`'s neighbouring blocks of data ([`proof::between`]). What enters: a block past chance
/// ([`Proof::Verified`] or more) that the checksum tells apart from a read of the run that
/// proves nothing (`told_apart`); a turbo loader's block over a run that proves nothing, where
/// its bytes tell it from any read of the run; at the same rank, the same block read otherwise,
/// where the run is one block of data as long, and a turbo loader's block whose checksum holds
/// over the ROM's reading of its very bytes, which never saw the loader named; or raw signal
/// where `base` heard silence and read nothing proved, from another channel only, since a stereo
/// recording can hold a segment, such as a custom loader's data, on one track alone, while the
/// two lines of one channel read the same samples and are no second hearing. Nothing a donor
/// failed to read enters; donors are asked in order, block by block, against `base` as merged
/// so far, and each block placed is reported
/// ([`Finding::FromChannel`], [`Finding::FromBaseline`], or [`Finding::BothChannels`] where readings
/// alike decided).
pub fn merge(base: &mut Decoded, donors: &[(Source, &Decoded)]) {
    if donors.is_empty() {
        return;
    }
    let kept = base.clone();
    let readings: Vec<&Decoded> = std::iter::once(&kept).chain(donors.iter().map(|&(_, d)| d)).collect();
    for &(source, donor) in donors {
        for j in 0..donor.blocks.len() {
            merge_block(base, source, donor, j, &readings);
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
}

/// Merges block `j` of `donor` into `base`, as [`merge`] says.
fn merge_block(base: &mut Decoded, source: Source, donor: &Decoded, j: usize, readings: &[&Decoded]) {
    let span = donor.extents[j];
    let data = image(&donor.blocks[j]);
    let raw = matches!(donor.blocks[j].body, Body::Csw { .. } | Body::Direct { .. });
    if data.is_none() && !(raw && matches!(source, Source::Channel(_))) {
        return;
    }
    let (before, run) = run_at(base, &span);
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
    let (tie, by_votes) = match (here, there) {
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
    let (block, extent) = if tie {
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
        (block, base.extents[at])
    } else if tail.is_some() {
        // The raw signal behind it starts where its signal ends.
        let mut block = donor.blocks[j].clone();
        if let Some(pause) = pause_mut(&mut block) {
            *pause = 0;
        }
        (block, Extent { end: span.signal_end, ..span })
    } else {
        let mut block = donor.blocks[j].clone();
        match run.clone().next_back().filter(|&k| !is_pause(&base.blocks[k])) {
            Some(last) => {
                let end = base.extents[last].end.max(span.signal_end);
                if let Some(pause) = pause_mut(&mut block) {
                    *pause = ms(end - span.signal_end, base.rate_hz);
                }
                (block, Extent { start: span.start, signal_end: span.signal_end, end })
            }
            // Into silence it comes as the donor has it, its pause ending where `base`'s next
            // block starts, so that nothing after it moves.
            None => match base.extents.get(run.end).map(|e| e.start.max(span.signal_end)) {
                Some(next) if next < span.end => {
                    if let Some(pause) = pause_mut(&mut block) {
                        *pause = ms(next - span.signal_end, base.rate_hz);
                    }
                    (block, Extent { end: next, ..span })
                }
                _ => (block, span),
            },
        }
    };
    if let (false, Some(b)) = (tie, before) {
        end_pause_at(base, b, head.as_ref().map_or(extent.start, |h| h.1.start));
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
            let ms = (extent.start.max(0.0) / f64::from(base.rate_hz) * 1000.0).round() as u64;
            *f = Finding::LeadIn { ms, pulses };
        }
    }
    let pieces = (head.is_some(), tail.is_some());
    splice_into(base, run, head.into_iter().chain([(block, extent)]).chain(tail).collect());
    if pieces.0 {
        base.findings.push(Finding::RawSignal { block: at - 1 });
    }
    if pieces.1 {
        base.findings.push(Finding::RawSignal { block: at + 1 });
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
                | Finding::Drag { .. }
                | Finding::Loader { .. }
                | Finding::ReadBy { .. }
        );
        if said && f.block() == Some(j) {
            let mut f = f.clone();
            *f.block_mut().expect("about a block") = at;
            base.findings.push(f);
        }
    }
    base.findings.push(match source {
        _ if by_votes => Finding::BothChannels { block: at },
        Source::Channel(channel) => Finding::FromChannel { block: at, channel },
        Source::Baseline(baseline) => Finding::FromBaseline { block: at, baseline },
        Source::BandPass => Finding::BandPass { block: at },
    });
}

/// Reads again, byte by byte, each block of `base` that the header in front asks for and that
/// proves nothing, and each block a turbo loader read.
///
/// Such a block's checksum fails, holds over what a misread leaves, or holds only by the last
/// byte the decode filled out (which then has no vote); a turbo loader's block has no check,
/// and the majority is the most a stereo recording can say of it, unless its loader ends its
/// blocks in the ROM's checksum (`checked`): then it is voted on only where that fails.
/// A byte is taken from a majority of `readings` in step there, three at least
/// (`by_majority`), since two readings can share a wrong byte where both tracks carry the
/// tape's own defects; a standard block is replaced only where the result answers the header
/// ([`Proof::Answer`], [`Finding::Voted`]), a turbo loader's wherever the majority differs from
/// it, or where its checksum holds for a loader that writes one. `readings` are those the
/// decode was kept and merged from, not `base`.
pub fn vote(base: &mut Decoded, readings: &[&Decoded]) {
    for i in 0..base.blocks.len() {
        let Some(data) = image(&base.blocks[i]) else { continue };
        let check = checked(base, i);
        let asked = if read(&base.blocks[i]).is_some() {
            // A turbo loader's block has no check to fail: it is voted on wherever the readings
            // hold it, to the length the one kept read; one that carries the ROM's checksum is
            // left where that holds, as a standard block that checks out is.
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
        let answers = |v: &Vec<u8>| match check {
            Some(_) => proof::of(v) >= Proof::Checksum,
            None => read(&base.blocks[i]).is_some() || proof::answering(v, asked) >= Proof::Answer,
        };
        let Some(voted) = by_majority(&at, asked).filter(answers).filter(|v| v != data) else {
            continue;
        };
        if let Some(data) = image_mut(&mut base.blocks[i]) {
            *data = voted;
        }
        // What was said of the block's bytes and how they were read is said of none of them now;
        // what its pause holds stays, and so does the loader that read it.
        base.findings.retain(|f| {
            f.block() != Some(i)
                || matches!(
                    f,
                    Finding::Collapsed { .. }
                        | Finding::Lost { what: Loss::Pilot, .. }
                        | Finding::ReadBy { .. }
                )
        });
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

/// Where block `i` of `d`, a turbo loader's, sits on the `Rank` ladder: by its checksum where
/// its loader ends its blocks in the ROM's and it holds ([`checked`]), as read otherwise.
fn turbo_rank(d: &Decoded, i: usize, readings: &[&Decoded]) -> Rank {
    match checked(d, i) {
        Some(proof) if proof >= Proof::Checksum => rank_of(d, i, proof, readings),
        _ => read_rank(d, i, readings),
    }
}

/// Where block `i` of `d` sits on the `Rank` ladder as it ranks among `d`'s own blocks:
/// a turbo loader's block as read or by its checksum, a standard block by its proof there,
/// `None` where that proves less than a checksum.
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

/// The run of `base`'s blocks a block of another reading at `span` is ranked against, as [`merge`]
/// says, and the block before it, if any.
fn run_at(base: &Decoded, span: &Extent) -> (Option<usize>, std::ops::Range<usize>) {
    let tol = POSITION_TOL.min((span.signal_end - span.start) / 4.0);
    let after = (0..base.blocks.len())
        .find(|&i| base.extents[i].start + tol >= span.signal_end)
        .unwrap_or(base.blocks.len());
    let before = (0..after)
        .rev()
        .find(|&i| !is_pause(&base.blocks[i]) && base.extents[i].signal_end <= span.start + tol);
    (before, before.map_or(0, |b| b + 1)..after)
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
/// was signal that holds no block, which plays as the pause.
fn end_pause_at(base: &mut Decoded, i: usize, at: f64) {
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
        | Body::Csw { pause, .. }
        | Body::Direct { pause, .. } => Some(pause),
        _ => None,
    }
}

fn pause_mut(b: &mut Block) -> Option<&mut u16> {
    match &mut b.body {
        Body::Standard { pause, .. }
        | Body::Turbo { pause, .. }
        | Body::Csw { pause, .. }
        | Body::Direct { pause, .. } => Some(pause),
        _ => None,
    }
}

/// Puts `with` in place of `range` in `base`, its findings about the blocks there dropped and
/// those after moved along.
fn splice_into(base: &mut Decoded, range: std::ops::Range<usize>, with: Vec<(Block, Extent)>) {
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
