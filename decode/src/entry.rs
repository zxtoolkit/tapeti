// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! What the apps call: describe a recording file, keep it whole as raw signal, or decode it.
//!
//! Kept whole, sampled audio (WAV, VOC, IFF) goes into Direct Recording blocks, a CSW file into a
//! CSW block as it is, and an OUT trace into a CSW block at 3.5 MHz. Decoded, standard blocks are
//! read as the ROM reads them, and what lies between them is kept as raw signal where it is shaped
//! like a block and plays as their pause where it is not.

use crate::capture::{
    csw_block, csw_of_tstates, direct_recording, spacing, tzx_size, MAX_BLOCK_BYTES, MAX_CSW_RATE,
};
use crate::combine::{checksum_holds, merge, Source};
use crate::fallback::{
    bits_in, block_shaped, burst_behind, pilot_in_pieces, raw_signal, rom_pilot, signal, sort, Part,
};
use crate::framing::{next_block, Scheme, BYTE_PULSES, ROM};
use crate::loaders::{bleepload, dinaload, recognise, speedlock, Loader, Loaders, Signature};
use crate::proof::{self, Proof};
use crate::pulses::{from_runs, from_tstates, Pulse};
use crate::readers::{read, Channel, Csw, ReadError, Recording, Sound};
use crate::waveform::edges;
use crate::waveform::filter::{Filter, FilterError};
use std::fmt;
use std::ops::{ControlFlow, Range};
use std::sync::atomic::{AtomicBool, Ordering};
use tapeti_core::audio::TSTATES_PER_SEC;
use tapeti_core::types::{Block, Body};

mod findings;
mod readings;

pub use findings::{Extent, Finding, Loss, PilotHeard};
pub(crate) use readings::{bytes_from, rom_reading, Reading};
use readings::{next_reading, At, InForce};

/// Why a recording could not be kept.
#[derive(Clone, Debug, PartialEq)]
pub enum ImportError {
    Read(ReadError),
    Filter(FilterError),
    /// Read, but not something that can be kept: what, in words.
    Unsupported(String),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::Read(e) => e.fmt(f),
            ImportError::Filter(e) => write!(f, "the filter: {e}"),
            ImportError::Unsupported(what) => f.write_str(what),
        }
    }
}

impl std::error::Error for ImportError {}

impl From<ReadError> for ImportError {
    fn from(e: ReadError) -> Self {
        ImportError::Read(e)
    }
}

/// Inflates a Z-RLE CSW file's data. The apps have zlib; this crate does not.
pub type Inflate<'a> = &'a dyn Fn(&[u8]) -> Result<Vec<u8>, String>;

/// The block type a recording is kept in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// One bit per sample (TZX 0x15): sampled audio.
    DirectRecording,
    /// Pulse lengths (TZX 0x18): a CSW file or an OUT trace.
    Csw,
}

/// What a recording file holds, and what keeping it makes.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    /// The format's name: WAV, VOC, IFF/8SVX, CSW or OUT.
    pub format: &'static str,
    /// Samples a second; an OUT trace counts T-states, 3,500,000 a second.
    pub rate_hz: u32,
    pub channels: u16,
    pub samples: usize,
    /// Bytes of audio the header announces that the file does not hold.
    pub missing_bytes: u64,
    /// Blocks the reader passed over, each in words.
    pub skipped: Vec<String>,
    pub kept: Kept,
    /// How many blocks keep it.
    pub blocks: usize,
    /// The size of the TZX file that keeps it.
    pub tzx_size: usize,
}

impl Summary {
    pub fn seconds(&self) -> f64 {
        self.samples as f64 / f64::from(self.rate_hz)
    }
}

/// The filter the apps offer for a recording at `rate_hz`.
///
/// A gentle second-order Butterworth band from 300 Hz to 4 kHz, kept below half the rate. It holds
/// the standard loader's tones (the 807 Hz pilot, bits at 1 and 2 kHz) with room for faster
/// loaders.
pub fn tape_band(rate_hz: u32) -> Filter {
    Filter::Butterworth { order: 2, low_hz: 300.0, high_hz: 4000f64.min(0.45 * f64::from(rate_hz)) }
}

/// A TZX file of one CSW block: the 10-byte file header, the block's ID and 14-byte header, its
/// data.
fn csw_tzx_size(data_len: usize) -> usize {
    10 + 15 + data_len
}

/// What reading `bytes` as a recording finds, or why it cannot be kept.
pub fn describe(name: &str, bytes: &[u8], inflate: Inflate) -> Result<Summary, ImportError> {
    let summary = match read(name, bytes, Channel::Mix)? {
        Recording::Sound(s) => {
            spacing_for(s.rate_hz)?;
            let samples = s.len();
            Summary {
                format: s.format,
                rate_hz: s.rate_hz,
                channels: s.channels,
                samples,
                missing_bytes: s.missing_bytes,
                skipped: s.skipped.clone(),
                kept: Kept::DirectRecording,
                blocks: samples.div_ceil(8).div_ceil(MAX_BLOCK_BYTES).max(1),
                tzx_size: tzx_size(samples),
            }
        }
        Recording::Csw(c) => {
            csw_rate(&c)?;
            let runs = csw_runs(&c, inflate)?;
            Summary {
                format: "CSW",
                rate_hz: c.rate_hz,
                channels: 1,
                samples: runs.iter().map(|&n| n as usize).sum(),
                missing_bytes: 0,
                skipped: Vec::new(),
                kept: Kept::Csw,
                blocks: 1,
                tzx_size: csw_tzx_size(c.data.len()),
            }
        }
        Recording::Out(lengths) => {
            let data_len = match csw_of_tstates(&lengths).body {
                Body::Csw { data, .. } => data.len(),
                _ => unreachable!("csw_of_tstates makes a CSW block"),
            };
            Summary {
                format: "OUT",
                rate_hz: TSTATES_PER_SEC,
                channels: 1,
                samples: lengths.iter().map(|&t| t as usize).sum(),
                missing_bytes: 0,
                skipped: Vec::new(),
                kept: Kept::Csw,
                blocks: 1,
                tzx_size: csw_tzx_size(data_len),
            }
        }
    };
    if summary.samples == 0 {
        return Err(no_sound());
    }
    Ok(summary)
}

/// The recording as the blocks [`describe`] said.
///
/// Sampled audio reads `channel` and goes through `filter`; a sample is high when it is above the
/// average of them all, which allows for a recording that does not sit on zero. `channel` and
/// `filter` do not apply to a CSW file or an OUT trace, whose pulses are kept exactly.
pub fn keep_as_raw_signal(
    name: &str,
    bytes: &[u8],
    channel: Channel,
    filter: Filter,
    inflate: Inflate,
) -> Result<Vec<Block>, ImportError> {
    let blocks = match read(name, bytes, channel)? {
        Recording::Sound(sound) => {
            let spacing = spacing_for(sound.rate_hz)?;
            direct_recording(spacing, levels(&sound, filter)?, MAX_BLOCK_BYTES)
        }
        Recording::Csw(c) => {
            csw_rate(&c)?;
            // Uncompressed run lengths are checked against the count here; Z-RLE data was checked
            // when it was described, and is kept without inflating it.
            if c.compression == 1 {
                csw_runs(&c, inflate)?;
            }
            vec![csw_block(c.rate_hz, c.compression, c.pulse_count, c.data)]
        }
        Recording::Out(lengths) => vec![csw_of_tstates(&lengths)],
    };
    if blocks.is_empty() {
        return Err(no_sound());
    }
    Ok(blocks)
}

/// Each sample of `sound` through `filter`, true when above the average of them all.
fn levels<'a>(sound: &'a Sound, filter: Filter) -> Result<impl Iterator<Item = bool> + 'a, ImportError> {
    let design = || filter.design(sound.rate_hz).map_err(ImportError::Filter);
    let mean = mean(design()?.apply(sound.samples()));
    Ok(design()?.apply(sound.samples()).map(move |v| f64::from(v) > mean))
}

fn no_sound() -> ImportError {
    ImportError::Unsupported("the recording holds no sound".into())
}

fn spacing_for(rate_hz: u32) -> Result<u16, ImportError> {
    spacing(rate_hz).ok_or_else(|| {
        // Over twice the clock a sample is under half a T-state, which rounds to none.
        let side = if f64::from(rate_hz) > 2.0 * f64::from(TSTATES_PER_SEC) { "high" } else { "low" };
        ImportError::Unsupported(format!("a sample rate of {rate_hz} Hz is too {side}"))
    })
}

fn csw_rate(c: &Csw) -> Result<(), ImportError> {
    if c.rate_hz > MAX_CSW_RATE {
        let what = format!("a CSW rate of {} Hz is more than a TZX CSW block holds", c.rate_hz);
        return Err(ImportError::Unsupported(what));
    }
    Ok(())
}

fn csw_runs(c: &Csw, inflate: Inflate) -> Result<Vec<u32>, ImportError> {
    let inflated = match c.compression {
        2 => {
            Some(inflate(c.data).map_err(|e| ImportError::Unsupported(format!("CSW: the Z-RLE data: {e}")))?)
        }
        _ => None,
    };
    Ok(c.pulses(inflated.as_deref())?)
}

fn mean(samples: impl Iterator<Item = f32>) -> f64 {
    let (sum, n) = samples.fold((0.0f64, 0usize), |(s, n), v| (s + f64::from(v), n + 1));
    if n == 0 {
        0.0
    } else {
        sum / n as f64
    }
}

/// A decoded recording.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    pub blocks: Vec<Block>,
    /// One per block.
    pub extents: Vec<Extent>,
    pub findings: Vec<Finding>,
    /// The source's samples a second: 3,500,000 for T-states.
    pub rate_hz: u32,
    /// How many pulses before the first block read, and after the last, were not a plain pause
    /// and went into one or the lead-in all the same ([`Finding::Collapsed`]). A decode of part
    /// of a recording that begins or ends inside a neighbour cuts that neighbour there.
    pub collapsed_ends: [usize; 2],
}

impl Decoded {
    /// Whether the decode filled block `i`'s last byte out with 0s past the bits it read
    /// ([`Finding::PartialFinalByte`]).
    pub fn filled_out(&self, i: usize) -> bool {
        self.findings.iter().any(|f| matches!(f, Finding::PartialFinalByte { block, .. } if *block == i))
    }

    /// Whether block `i`'s checksum holds over a second reading of its bits with other bytes
    /// ([`Finding::Asymmetric`]'s `disputed`, [`Finding::NearThreshold`]'s, [`Finding::LostLobe`]'s).
    pub fn disputed(&self, i: usize) -> bool {
        self.findings.iter().any(|f| {
            matches!(f, Finding::Asymmetric { block, disputed: true, .. }
                | Finding::NearThreshold { block, disputed: true, .. }
                | Finding::LostLobe { block, disputed: true, .. } if *block == i)
        })
    }

    /// What block `i` proves, given `proof` from its bytes: no more than [`proof::filled_out`]
    /// allows where its last byte was filled out, nor [`proof::disputed`] where a second reading
    /// of its bits holds the checksum too.
    pub fn proof_of(&self, i: usize, proof: Proof) -> Proof {
        if self.filled_out(i) {
            proof::filled_out(proof)
        } else if self.disputed(i) {
            proof::disputed(proof)
        } else {
            proof
        }
    }
}

/// How far a decode has come.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress {
    pub pulses_read: usize,
    pub pulses: usize,
    /// Blocks read so far: the most any of the decodes has read yet, of the channels of a stereo
    /// recording read for [`Channels::Best`], and of the zero line and the tracked baseline.
    pub blocks: usize,
    /// The share of the whole decode done, from 0 to 1. Finding the edges in sampled audio takes
    /// most of the time, before any block is read, and is counted in it.
    pub done: f32,
}

/// The share of a decode of sampled audio taken by finding its edges: they are found in about
/// 97% of the time.
const EDGES_SHARE: f32 = 0.95;

/// The samples a pass reads between two reports of how far the edge detector has come.
const REPORT_EVERY: usize = 1 << 16;

/// Why a decode ended without a result.
#[derive(Clone, Debug, PartialEq)]
pub enum DecodeError {
    Import(ImportError),
    /// The cancel flag was set.
    Cancelled,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Import(e) => e.fmt(f),
            DecodeError::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for DecodeError {}

impl From<ImportError> for DecodeError {
    fn from(e: ImportError) -> Self {
        DecodeError::Import(e)
    }
}

/// Which channel of a stereo recording a decode reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Channels {
    /// The mix, the left and the right channel each in turn, keeping the decode that delivers
    /// most and merging the others into it ([`crate::combine`]).
    #[default]
    Best,
    Only(Channel),
}

/// Decodes a recording file.
///
/// CSW and OUT go by their pulses, sampled audio by the edges the edge detector finds in it after
/// `filter`. Where no filter was asked for and the decode of sampled audio still loses something
/// (no block at all, a problem, raw signal, or a header whose block it has the time for and does
/// not hold), it is decoded again through the band the apps offer ([`tape_band`]) and merged in
/// ([`Finding::BandPass`]): the band takes out the hum, hiss and wander outside the tape's tones
/// but rings, reading some defects further and others less far than the unfiltered signal, so a
/// block enters from it only where it proves more than what stands there; only where the
/// unfiltered decode reads no block at all is the band-pass's kept whole instead
/// ([`Finding::BandPassOnly`]). `window` keeps only the pulses that start
/// inside it, in the source's samples as [`Pulse::start`] counts them; positions stay those of the
/// whole file. A stereo recording read for [`Channels::Best`] is decoded three times, each a third
/// of [`Progress::done`]. `loaders` is the loader every block is read with, or the ones the tape
/// names ([`Loaders::Recognised`]).
#[allow(clippy::too_many_arguments)]
pub fn decode_file(
    name: &str,
    bytes: &[u8],
    channels: Channels,
    loaders: Loaders,
    filter: Filter,
    window: Option<std::ops::Range<f64>>,
    inflate: Inflate,
    progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<Decoded, DecodeError> {
    let (sound, stereo) = match read(name, bytes, Channel::Mix) {
        Ok(Recording::Sound(s)) => (Some(s.rate_hz), s.channels == 2),
        _ => (None, false),
    };
    let Some(band) = sound.filter(|_| filter == Filter::None).map(tape_band) else {
        return decode_through(
            name, bytes, channels, loaders, filter, window, inflate, stereo, progress, cancel,
        );
    };
    let mut most = 0;
    let mut first = |p: Progress| {
        most = most.max(p.blocks);
        progress(Progress { done: PLAIN_SHARE * p.done, ..p });
    };
    let mut kept = decode_through(
        name,
        bytes,
        channels,
        loaders,
        filter,
        window.clone(),
        inflate,
        stereo,
        &mut first,
        cancel,
    )?;
    let loses = kept.blocks.is_empty()
        || kept.findings.iter().any(|f| f.is_problem() || matches!(f, Finding::RawSignal { .. }))
        || crate::combine::expects_a_block(&kept);
    // A standard block whose checksum holds over bits read near the threshold
    // ([`Finding::NearThreshold`]) may hold two read as the other bit, the checksum blind to them:
    // the band-pass reads those pairs otherwise.
    let near_checked = |i: usize| {
        kept.blocks.get(i).and_then(proof::standard).is_some() && crate::combine::checksum_holds(&kept, i)
    };
    // A recording that reads whole with no such bits, or a stereo one whose channels make up for
    // each other, pays nothing for the second pass.
    let near = kept
        .findings
        .iter()
        .any(|f| matches!(f, Finding::NearThreshold { block, .. } if near_checked(*block)));
    // Where the decode loses nothing but holds such a block, the band-pass is decoded too and asked
    // only which blocks it reads otherwise with their checksums holding ([`crate::combine::dispute`]).
    if loses || near {
        let mut second = |p: Progress| {
            let done = PLAIN_SHARE + (1.0 - PLAIN_SHARE) * p.done;
            progress(Progress { blocks: most.max(p.blocks), done, ..p });
        };
        // A band-pass the rate cannot hold is no reading.
        match decode_through(
            name,
            bytes,
            channels,
            loaders,
            band,
            window,
            inflate,
            stereo,
            &mut second,
            cancel,
        ) {
            // A decode of no block read nothing, and has no tie to keep.
            Ok(mut filtered) if kept.blocks.is_empty() && !filtered.blocks.is_empty() => {
                filtered.findings.insert(0, Finding::BandPassOnly);
                kept = filtered;
            }
            Ok(filtered) if loses => merge(&mut kept, &[(Source::BandPass, &filtered)]),
            // Where nothing was lost, it is asked only what it disputes: its readings of the blocks
            // that read whole enter nothing, as they would not have been asked at all.
            Ok(filtered) => crate::combine::dispute(&mut kept, &[(Source::BandPass, &filtered)]),
            Err(DecodeError::Cancelled) => return Err(DecodeError::Cancelled),
            Err(_) => {}
        }
    }
    say_checksums(&mut kept);
    progress(Progress { pulses_read: 0, pulses: 0, blocks: most, done: 1.0 });
    Ok(kept)
}

/// The share of a decode of sampled audio [`decode_file`] gives the signal as it is, where the
/// band-pass may follow: about as much work again, and done only where something is lost.
const PLAIN_SHARE: f32 = 0.5;

/// [`decode_file`] through `filter` alone; `stereo` whether the recording has two channels.
///
/// A stereo recording with no channel chosen is decoded per channel (`best_channel`).
#[allow(clippy::too_many_arguments)]
fn decode_through(
    name: &str,
    bytes: &[u8],
    channels: Channels,
    loaders: Loaders,
    filter: Filter,
    window: Option<std::ops::Range<f64>>,
    inflate: Inflate,
    stereo: bool,
    progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<Decoded, DecodeError> {
    let channel = match channels {
        Channels::Only(channel) => channel,
        Channels::Best if stereo => {
            return best_channel(
                |channel, progress| {
                    decode_channel(
                        name,
                        bytes,
                        channel,
                        loaders,
                        filter,
                        window.clone(),
                        inflate,
                        progress,
                        cancel,
                    )
                },
                progress,
            )
            .map(|mut d| {
                say_checksums(&mut d);
                d
            });
        }
        Channels::Best => Channel::Mix,
    };
    let mut kept = decode_channel(name, bytes, channel, loaders, filter, window, inflate, progress, cancel)?;
    say_checksums(&mut kept);
    Ok(kept)
}

/// The decode `decode` makes of the mix, the left or the right channel that delivers most, the
/// other two merged into it ([`crate::combine::merge`]). A channel that cannot be decoded
/// delivers nothing; when none can, the mix's error stands.
fn best_channel(
    mut decode: impl FnMut(Channel, &mut dyn FnMut(Progress)) -> Result<Decoded, DecodeError>,
    progress: &mut dyn FnMut(Progress),
) -> Result<Decoded, DecodeError> {
    const ORDER: [Channel; 3] = [Channel::Mix, Channel::Left, Channel::Right];
    let mut decodes = Vec::with_capacity(ORDER.len());
    let mut most = 0;
    for (i, channel) in ORDER.into_iter().enumerate() {
        let got = decode(channel, &mut |p| {
            most = most.max(p.blocks);
            let done = (i as f32 + p.done) / ORDER.len() as f32;
            progress(Progress { blocks: most, done, ..p });
        });
        if matches!(got, Err(DecodeError::Cancelled)) {
            return Err(DecodeError::Cancelled);
        }
        decodes.push(got);
    }
    let (i, mut kept) = keep_and_merge(decodes, |k| Source::Channel(ORDER[k]))?;
    kept.findings.insert(0, Finding::Channel { kept: ORDER[i] });
    Ok(kept)
}

/// The decode of `decodes` that delivers most (`best_index`), the others merged into it
/// ([`merge`]), each from `source` of its index; and which it is.
fn keep_and_merge(
    decodes: Vec<Result<Decoded, DecodeError>>,
    source: impl Fn(usize) -> Source,
) -> Result<(usize, Decoded), DecodeError> {
    let (i, decodes) = best_index(decodes)?;
    let mut decodes: Vec<Option<Decoded>> = decodes.into_iter().map(Result::ok).collect();
    let mut kept = decodes[i].take().expect("the decode selected is one that read");
    let donors: Vec<(Source, &Decoded)> =
        decodes.iter().enumerate().filter_map(|(k, d)| d.as_ref().map(|d| (source(k), d))).collect();
    merge(&mut kept, &donors);
    Ok((i, kept))
}

/// Which of `decodes` delivers most ([`crate::combine::select_reading`]), the earliest on a tie, with
/// them all. One that failed delivers nothing; when all failed, the first one's error stands.
#[allow(clippy::type_complexity)]
fn best_index(
    mut decodes: Vec<Result<Decoded, DecodeError>>,
) -> Result<(usize, Vec<Result<Decoded, DecodeError>>), DecodeError> {
    if decodes.iter().any(|d| matches!(d, Err(DecodeError::Cancelled))) {
        return Err(DecodeError::Cancelled);
    }
    if decodes.iter().all(Result::is_err) {
        return Err(decodes.swap_remove(0).expect_err("every decode failed"));
    }
    let readings: Vec<Option<&Decoded>> = decodes.iter().map(|d| d.as_ref().ok()).collect();
    let i = crate::combine::select_reading(&readings);
    Ok((i, decodes))
}

/// Decodes `channel` of a recording file, as [`decode_file`] says.
#[allow(clippy::too_many_arguments)]
fn decode_channel(
    name: &str,
    bytes: &[u8],
    channel: Channel,
    loaders: Loaders,
    filter: Filter,
    window: Option<std::ops::Range<f64>>,
    inflate: Inflate,
    progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<Decoded, DecodeError> {
    let in_window = |pulses: Vec<Pulse>| -> Result<Vec<Pulse>, DecodeError> {
        let pulses: Vec<Pulse> = match &window {
            Some(window) => pulses.into_iter().filter(|p| window.contains(&p.start)).collect(),
            None => pulses,
        };
        if pulses.is_empty() {
            return Err(no_sound().into());
        }
        Ok(pulses)
    };
    let (pulses, rate_hz) = match read(name, bytes, channel).map_err(ImportError::from)? {
        Recording::Sound(sound) => return decode_sound(&sound, loaders, filter, in_window, progress, cancel),
        Recording::Csw(c) => {
            csw_rate(&c)?;
            (from_runs(&csw_runs(&c, inflate)?, c.rate_hz), c.rate_hz)
        }
        Recording::Out(lengths) => (from_tstates(&lengths), TSTATES_PER_SEC),
    };
    decode_pulses_from(&in_window(pulses)?, rate_hz, loaders, progress, cancel, (0.0, 1.0))
}

/// Decodes sampled audio, its edges found on the zero line and on the tracked baseline
/// ([`edges::Baseline`]), keeping the decode that delivers most, the zero line's on a tie, and
/// merging the other into it, as the channels are ([`crate::combine`]). `in_window` keeps the
/// pulses asked for.
///
/// A worn tape's centre can wander further than its shrunken short half-waves swing, so the zero
/// line never crosses and two bits merge into one, where the tracked baseline's lobes are each their own
/// excursion; a wander that wide also leaves the zero line no pilot to lock on, so a decode of no
/// block at all is not taken as whole. Nothing says beforehand which line reads best, so both are
/// decoded and a block is kept from whichever proves it more surely.
fn decode_sound(
    sound: &Sound,
    loaders: Loaders,
    filter: Filter,
    in_window: impl Fn(Vec<Pulse>) -> Result<Vec<Pulse>, DecodeError>,
    progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<Decoded, DecodeError> {
    use std::cell::{Cell, RefCell};
    const BASELINES: [edges::Baseline; 2] = [edges::Baseline::Zero, edges::Baseline::Tracked];
    // The samples run out when the flag is set, so a cancel ends the edge detector's passes too:
    // the statistics pass, the zero line's edges and quiet pulses, and the tracked baseline's edges, which
    // takes its quiet pulses from the zero line's pass.
    let read = Cell::new(0usize);
    let all = ((1 + 2 + 1) * sound.len()).max(1);
    let edges_done = || EDGES_SHARE * (read.get().min(all) as f32 / all as f32);
    // Reading the blocks of each line takes its share of what is left.
    let per_axis = (1.0 - EDGES_SHARE) / BASELINES.len() as f32;
    let (blocks_done, most) = (Cell::new(0.0f32), Cell::new(0usize));
    let report = RefCell::new(&mut *progress);
    let samples = || {
        sound.samples().take_while(|_| !cancel.load(Ordering::Relaxed)).inspect(|_| {
            read.set(read.get() + 1);
            if read.get().is_multiple_of(REPORT_EVERY) {
                let done = edges_done() + blocks_done.get();
                (report.borrow_mut())(Progress { pulses_read: 0, pulses: 0, blocks: most.get(), done });
            }
        })
    };
    let decodes =
        edges::detect_pulses_each(samples, sound.rate_hz, filter, &BASELINES, |baseline, pulses| {
            if cancel.load(Ordering::Relaxed) {
                return ControlFlow::Break(Err(DecodeError::Cancelled));
            }
            let from = edges_done() + blocks_done.get();
            blocks_done.set(blocks_done.get() + per_axis);
            let mut each = |p: Progress| {
                most.set(most.get().max(p.blocks));
                (report.borrow_mut())(Progress { blocks: most.get(), ..p });
            };
            let got = in_window(pulses).and_then(|p| {
                let read = decode_pulses_from(
                    &p,
                    sound.rate_hz,
                    loaders,
                    &mut each,
                    cancel,
                    (from, from + per_axis),
                )?;
                // On either line, a block a header asks for that does not read whole is read again
                // by the fade slicer (`read_faded`).
                let faded = || {
                    let fade_pulses = edges::detect_pulses_sliced(
                        samples,
                        sound.rate_hz,
                        filter,
                        baseline,
                        edges::Slicer::Fade,
                    );
                    in_window(fade_pulses.map_err(ImportError::Filter)?)
                };
                read_faded(read, &p, faded, sound.rate_hz, loaders, cancel)
            });
            // The tracked baseline is skipped only once the zero line's decode holds nothing but
            // whole blocks and plain pauses, since neither the selection nor the merge could then
            // take anything more from it.
            let whole = got.as_ref().is_ok_and(|d| {
                !d.blocks.is_empty()
                    && !d.findings.iter().any(|f| {
                        matches!(
                            f,
                            Finding::BadChecksum { .. }
                                | Finding::Short { .. }
                                | Finding::PartialFinalByte { .. }
                                | Finding::RawSignal { .. }
                                | Finding::Collapsed { .. }
                                | Finding::Lost { .. }
                        )
                    })
            });
            if whole {
                ControlFlow::Break(got)
            } else {
                ControlFlow::Continue(got)
            }
        })
        .map_err(ImportError::Filter)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(DecodeError::Cancelled);
    }
    let (i, mut kept) = keep_and_merge(decodes, |k| Source::Baseline(BASELINES[k]))?;
    if BASELINES[i] == edges::Baseline::Tracked {
        kept.findings.insert(0, Finding::TrackedBaseline);
    }
    progress(Progress { pulses_read: 0, pulses: 0, blocks: most.get(), done: 1.0 });
    Ok(kept)
}

/// `read`, the decode of the `peak_pulses`, with each block expected to hold bytes it does not
/// (`unanswered`) read again from the fade slicer's pulses ([`edges::Slicer::Fade`]), which `faded`
/// cuts when one is expected.
///
/// A dropout narrower than the peak slicer's window leaves no edge across it, so the block ends
/// there and the bytes are not in those pulses at all. Each answer's segment, from its pilot to
/// where its bits stop, takes the fade slicer's pulses in place of the peak slicer's and the whole
/// is decoded again, so the pauses and blocks around it are read as ever
/// ([`Finding::FadeSlicer`]).
fn read_faded(
    read: Decoded,
    peak_pulses: &[Pulse],
    faded: impl FnOnce() -> Result<Vec<Pulse>, DecodeError>,
    grid_hz: u32,
    loaders: Loaders,
    cancel: &AtomicBool,
) -> Result<Decoded, DecodeError> {
    let to_t = f64::from(TSTATES_PER_SEC) / f64::from(grid_hz);
    let end_of = |p: &Pulse| p.start + p.tstates / to_t;
    let (mut faded, mut fade_pulses) = (Some(faded), Vec::new());
    // Each answer: its bytes and the segment it takes, in order.
    let mut answers: Vec<(Vec<u8>, f64, f64)> = Vec::new();
    // The expected already looked for, by where and how much: what is still expected is asked again
    // of each new decode, and the passes end once none answers something new, since each answer
    // takes a segment no other has taken.
    let mut asked: Vec<(u64, usize)> = Vec::new();
    let (mut kept, mut merged_now): (Decoded, Option<Vec<Pulse>>) = (read, None);
    loop {
        let heard = merged_now.as_deref().unwrap_or(peak_pulses);
        let expected: Vec<Expected> = unanswered(&kept, heard)
            .into_iter()
            .filter(|o| !asked.contains(&(o.from.to_bits(), o.want)))
            .collect();
        if expected.is_empty() {
            return Ok(kept);
        }
        if let Some(cut) = faded.take() {
            fade_pulses = cut()?;
        }
        let start_at =
            |i: usize| fade_pulses.get(i).map_or_else(|| fade_pulses.last().map_or(0.0, end_of), |p| p.start);
        let mut found = Vec::new();
        for Expected { had, from: look, until, want, behind } in expected {
            asked.push((look.to_bits(), want));
            let Some(at) = fade_pulses.iter().position(|p| p.start >= look) else { continue };
            let Some(b) = next_block(&fade_pulses, at, Some(want), &ROM, cancel) else { continue };
            // From the run the leader locked on: a pilot's front before a break in it is the
            // peak slicer's to read, the fade slicer only where the block was lost.
            let (from, to) = (start_at(b.tone), start_at(b.bits_end));
            // A block stands only where its checksum is good in the fade slicer's read at the length
            // asked, never as the peak slicer's read filled out with 0x00 bytes, which keeps the
            // checksum too.
            let zeros_behind =
                b.data.starts_with(had) && b.data[had.len().min(b.data.len())..].iter().all(|&d| d == 0);
            // A header expected by its flag answers as a header in every field; a block behind one, as
            // the block it asks for: not with a byte a lower-arming slicer reads past the block's end.
            let answers_it = b.used_bits == 8
                && match behind {
                    Some(_) => proof::between(None, &b.data, behind) >= Proof::Answer && to <= until,
                    None if had.first() == Some(&0x00) && want == proof::HEADER_LEN => {
                        proof::of(&b.data) == Proof::Header
                    }
                    None => proof::answering(&b.data, want) == Proof::Answer,
                };
            let free = |a: &(Vec<u8>, f64, f64)| a.2 <= from || to <= a.1;
            if answers_it && !zeros_behind && from < until && answers.iter().chain(&found).all(free) {
                found.push((b.data, from, to));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(DecodeError::Cancelled);
        }
        if found.is_empty() {
            return Ok(kept);
        }
        let mut all = answers.clone();
        all.extend(found);
        all.sort_by(|a, b| a.1.total_cmp(&b.1));
        // The peak slicer's pulses up to each segment, the fade slicer's inside it, the pulse that runs
        // across either end cut there.
        let mut merged = Vec::with_capacity(peak_pulses.len());
        let mut rest = peak_pulses;
        for (_, from, to) in &all {
            let before = rest.partition_point(|p| p.start < *from);
            merged.extend_from_slice(&rest[..before]);
            if let Some(last) = merged.last_mut().filter(|p| end_of(p) > *from) {
                last.tstates = (from - last.start) * to_t;
            }
            merged.extend(fade_pulses.iter().filter(|p| p.start >= *from && p.start < *to));
            rest = &rest[before..];
            let after = rest.partition_point(|p| p.start < *to);
            if let Some(across) = after.checked_sub(1).map(|k| rest[k]).filter(|p| end_of(p) > *to) {
                merged.push(Pulse {
                    tstates: (end_of(&across) - to) * to_t,
                    start: *to,
                    quiet: across.quiet,
                });
            }
            rest = &rest[after..];
        }
        merged.extend_from_slice(rest);
        let mut again = decode_pulses_from(&merged, grid_hz, loaders, &mut |_| {}, cancel, (0.0, 1.0))?;
        merged_now = Some(merged);
        for (data, from, to) in &all {
            let found = (0..again.blocks.len()).find(|&i| {
                matches!(&again.blocks[i].body, Body::Standard { data: d, .. } if d == data)
                    && again.extents[i].start < *to
                    && *from < again.extents[i].end
            });
            // Read again from the same pulses, the answer is there; where it is not, nothing
            // stands.
            let Some(block) = found else { return Ok(kept) };
            again.findings.push(Finding::FadeSlicer { block });
        }
        answers = all;
        kept = again;
    }
}

/// A block a decode expects (`unanswered`).
struct Expected<'a> {
    /// The bytes read in its place.
    had: &'a [u8],
    /// Where to look for it from.
    from: f64,
    /// Before where its pilot must start.
    until: f64,
    /// The length expected.
    want: usize,
    /// For a header expected in front of a block, that block, which must answer it.
    behind: Option<&'a [u8]>,
}

/// The blocks of `d` expected to hold bytes they do not, in order: the block a ROM header asks
/// for, a header under its flag that its fields do not prove, and a header in front of a block of
/// data no header asks for, by `pulses`, the ones `d` was read from.
fn unanswered<'a>(d: &'a Decoded, pulses: &[Pulse]) -> Vec<Expected<'a>> {
    // A header and what answers it are standard blocks; a turbo loader's block is expected nothing of
    // by its bytes.
    let image = proof::standard;
    let mut expected = Vec::new();
    for (i, b) in d.blocks.iter().enumerate() {
        let Some(data) = image(b) else { continue };
        let extent = d.extents[i];
        // A block under the header's flag `0x00` that is no header its fields prove is expected to
        // hold a header's 19 bytes, which the ROM asks for by that flag.
        if data.first() == Some(&0x00) && d.proof_of(i, proof::of(data)) < Proof::Header {
            expected.push(Expected {
                had: data,
                from: extent.start,
                until: extent.end,
                want: proof::HEADER_LEN,
                behind: None,
            });
        }
        // A header is expected in front of a block under the data flag `0xFF` that no header asks
        // for, where a block did not read in front of it. The ROM loads such a block behind its header,
        // and a dropout at the header's sync or flag leaves the peak slicer no block to expect it of.
        if data.first() == Some(&0xFF) && d.proof_of(i, proof::at(&d.blocks, i)) == Proof::Verified {
            let front = i.checked_sub(1);
            // The lead-in before it holds a ROM pilot with bits behind ([`Finding::Lost`]).
            let lost = d
                .findings
                .iter()
                .any(|f| matches!(f, Finding::Lost { block, what: Loss::Pilot, .. } if *block == front));
            // Or the pulses show that the raw signal before it does, whether or not a finding names it.
            let raw = front
                .filter(|&k| matches!(d.blocks[k].body, Body::Csw { .. } | Body::Direct { .. }))
                .is_some_and(|k| {
                    let e = d.extents[k];
                    let held = &pulses[pulses.partition_point(|p| p.start < e.start)
                        ..pulses.partition_point(|p| p.start < e.signal_end)];
                    rom_pilot(held).is_some_and(|pilot| burst_behind(held, pilot))
                });
            if lost || raw {
                let from = match front {
                    Some(k) if raw => d.extents[k].start,
                    Some(k) => d.extents[k].signal_end,
                    None => 0.0,
                };
                // Nothing says how long the lost block was, so only a header the block behind it
                // answers is taken ([`proof::between`]), which a chance checksum is not.
                expected.push(Expected {
                    had: &[],
                    from,
                    until: extent.start,
                    want: proof::HEADER_LEN,
                    behind: Some(data),
                });
            }
        }
        // Behind a ROM header, the block it asks for, from where the header's signal ends.
        let Some(want) = proof::asks(data) else { continue };
        let from = extent.signal_end;
        match (i + 1..d.blocks.len()).find(|&j| image(&d.blocks[j]).is_some()) {
            // To the end of the next block of bytes, which does not answer it ([`proof::answering`])
            // whatever lies between.
            Some(leg) => {
                let data = image(&d.blocks[leg]).expect("found by its bytes");
                if d.proof_of(leg, proof::answering(data, want)) != Proof::Answer {
                    expected.push(Expected {
                        had: data,
                        from,
                        until: d.extents[leg].end,
                        want,
                        behind: None,
                    });
                }
            }
            // Or to the end of the recording: a block whose pilot or sync a dropout took was read as
            // nothing.
            None => expected.push(Expected { had: &[], from, until: f64::INFINITY, want, behind: None }),
        }
    }
    // A block behind a header can be expected twice, as the header's answer and by its own flag: the
    // header's request, the one the ROM loads it by, comes first, and an answer to it leaves no
    // room for the second.
    expected.sort_by(|a, b| a.from.total_cmp(&b.from));
    expected.dedup_by(|b, a| a.from == b.from);
    expected
}

/// The T-states a pause opens with: TZX plays one as 1 ms at the level the block left, then low.
const PAUSE_OPENING: f64 = 3500.0;

/// The T-states of a millisecond.
const MS: f64 = TSTATES_PER_SEC as f64 / 1000.0;

/// Decodes pulses whose `start` counts samples at `grid_hz`.
///
/// Standard blocks are read as the ROM reads them ([`crate::framing`]). What lies between two
/// blocks becomes the first one's pause when it is the most a pause plays, one level or the 1 ms
/// opening and a second; anything else is sorted ([`crate::fallback`]): its gaps play as pauses
/// and its block-shaped bursts are kept as raw signal on the grid. A block after a header has the
/// header's length; the rest of a longer one is raw signal.
pub fn decode_pulses(
    pulses: &[Pulse],
    grid_hz: u32,
    progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<Decoded, DecodeError> {
    decode_pulses_from(pulses, grid_hz, Loaders::Recognised, progress, cancel, (0.0, 1.0))
}

/// [`decode_pulses`], reading with `loaders`: the ones the tape names, or one named here.
pub fn decode_pulses_as(
    loaders: Loaders,
    pulses: &[Pulse],
    grid_hz: u32,
    progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<Decoded, DecodeError> {
    decode_pulses_from(pulses, grid_hz, loaders, progress, cancel, (0.0, 1.0))
}

/// [`decode_pulses_as`], with [`Progress::done`] counted from the first to the second of `span`.
///
/// The loader in force reads the tape: the ROM's until a standard block carries another's
/// signature ([`recognise`]), from which that loader reads, until a ROM header says the ROM is
/// loading again or another signature names its loader. While a turbo loader is in force each
/// pilot is read both ways and the reading that prevails is kept (`by_loader`), so the standard
/// blocks a part holds between its turbo blocks (a level's stub, a 128K release's banks, the
/// next game's BASIC) come out as standard blocks. A loader whose code says what it loads next
/// (BleepLoad, ZetaLoad, Softlock, Biturbo, Dinaload, Edge) reads each pilot as that code asks,
/// and while the ROM is in force `rom_in_force` looks for a SpeedLock part and a block to measure.
fn decode_pulses_from(
    pulses: &[Pulse],
    grid_hz: u32,
    loaders: Loaders,
    progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
    span: (f32, f32),
) -> Result<Decoded, DecodeError> {
    let (from, to) = span;
    let mut out = Decoded {
        blocks: Vec::new(),
        extents: Vec::new(),
        findings: Vec::new(),
        rate_hz: grid_hz,
        collapsed_ends: [0; 2],
    };
    let grid_t = f64::from(TSTATES_PER_SEC) / f64::from(grid_hz);
    // Where pulse `i` starts on the grid; the end of the last for `i` past it.
    let at = |i: usize| match pulses.get(i) {
        Some(p) => p.start,
        None => pulses.last().map_or(0.0, |p| p.start + p.tstates / grid_t),
    };
    let mut pos = 0;
    let mut expected = None;
    // Where the bits of the last block read stop, past its end when it ran on.
    let mut bits_end = 0;
    // Whether the last block read stopped short of its end (`Loss::Rest`), and the scheme it was
    // read by, whose bits a gap behind it may hold (`Loss::Bits`).
    let mut cut = false;
    let mut front: Option<Scheme> = None;
    let mut loader = match loaders {
        Loaders::Recognised => Loader::Rom,
        Loaders::Only(l) => l,
    };
    let behind = speedlock::Behind::default();
    loop {
        // What the SpeedLock parts read so far say of the next: the table Block 1 carries, and the
        // count a clicking part's bursts hold and the marker it compares, where its check held.
        let ahead = speedlock::ahead(&out.blocks, &out.findings, &behind);
        // From where the bits stop: an overrun's 1 bits are as long as pilot, and the next block's
        // pilot must not start among them.
        let search = bits_end.max(pos);
        let InForce { reading: mut found, train, sub_block } = next_reading(
            &At { pulses, search, asked: expected, loaders, blocks: &out.blocks, ahead: &ahead, cancel },
            loader,
        );
        if cancel.load(Ordering::Relaxed) {
            return Err(DecodeError::Cancelled);
        }
        let collapsed =
            place_segment(&mut out, pulses, (pos, bits_end), found.as_mut(), (cut, front), at, grid_hz);
        if pos == 0 {
            out.collapsed_ends[0] = collapsed;
        }
        let Some(reading) = found else {
            if pos > 0 {
                out.collapsed_ends[1] = collapsed;
            }
            break;
        };
        if !sub_block {
            end_open_group(&mut out, at(reading.start()));
        }
        let index = out.blocks.len();
        for mut f in reading.findings {
            if let Some(block) = f.block_mut() {
                *block += index;
            }
            out.findings.push(f);
        }
        (cut, front) = (reading.cut, Some(reading.scheme));
        expected = reading.asks;
        if train {
            loader = Loader::SpeedLock;
            out.findings.push(Finding::Loader { block: index, loader, signature: Signature::SpeedLockTrain });
        }
        if let Some(named) = named(&mut out, index, loaders, reading.blocks.first()) {
            loader = named;
        }
        for (body, signal) in reading.blocks {
            out.blocks.push(Block::new(body));
            out.extents.push(Extent {
                start: at(signal.start),
                end: at(signal.end),
                signal_end: at(signal.end),
            });
        }
        pos = reading.end;
        bits_end = reading.bits_end;
        let done = from + (to - from) * (pos as f32 / pulses.len() as f32);
        progress(Progress { pulses_read: pos, pulses: pulses.len(), blocks: out.blocks.len(), done });
    }
    end_open_group(&mut out, at(pulses.len()));
    speedlock::name_parts(&mut out.blocks, &out.findings);
    if out.blocks.is_empty() {
        no_block(&mut out, pulses);
    }
    progress(Progress {
        pulses_read: pulses.len(),
        pulses: pulses.len(),
        blocks: out.blocks.len(),
        done: to,
    });
    say_checksums(&mut out);
    Ok(out)
}

/// Places the pulses from `pos` up to where `found` starts, or to the recording's end where nothing
/// was found, after the blocks read so far ([`settle`]), the first of them up to `bits_end`, where
/// the bits of the block in front stop, kept as signal; `behind` whether that block stopped short
/// of its end and the scheme it was read by. How many pulses went into gaps that are not a plain
/// pause.
fn place_segment(
    out: &mut Decoded,
    pulses: &[Pulse],
    (pos, bits_end): (usize, usize),
    found: Option<&mut Reading>,
    behind: (bool, Option<Scheme>),
    at: impl Fn(usize) -> f64,
    grid_hz: u32,
) -> usize {
    let segment_end = found.as_ref().map_or(pulses.len(), |r| r.start());
    let mut segment: Vec<Pulse> = pulses[pos..segment_end].to_vec();
    let stage = found.as_ref().and_then(|r| r.stage).map_or(0, |s| segment_end - s.clamp(pos, segment_end));
    if let (Some(r), Some(last)) = (found, segment.last_mut()) {
        // After a pause the level is low and a pilot's first half rises from it with no edge
        // of its own: it ends the segment's last pulse when that pulse is longer than any the
        // loader takes as pilot, though it is still one of the pilot's pulses, as the saver counted them.
        if last.tstates > r.scheme.pilot_pulse_most() {
            last.tstates -= r.pilot_half;
            r.add_pilot_pulse();
        }
    }
    let keep = bits_end.clamp(pos, segment_end) - pos;
    settle(out, &segment, keep, stage, behind, at(segment_end), grid_hz)
}

/// Ends a BleepLoad group its walk broke off inside, or a Dinaload group, at `here`, where what
/// follows is no sub-block of it, so that every group start has its end.
fn end_open_group(out: &mut Decoded, here: f64) {
    if bleepload::open_group(&out.blocks) || dinaload::open_group(&out.blocks) {
        out.blocks.push(Block::new(Body::GroupEnd));
        out.extents.push(Extent { start: here, end: here, signal_end: here });
    }
}

/// The loader the tape names in `first`, the first block of a reading put at `index`, where the
/// tape names its loaders: a loader's signature in a standard block that checks out puts that
/// loader in force ([`Finding::Loader`]), and a ROM header says the ROM is loading again. `None`
/// where it names none.
fn named(
    out: &mut Decoded,
    index: usize,
    loaders: Loaders,
    first: Option<&(Body, Range<usize>)>,
) -> Option<Loader> {
    let (Loaders::Recognised, Some((Body::Standard { data, .. }, _))) = (loaders, first) else {
        return None;
    };
    let proof = out.proof_of(index, proof::of(data));
    match recognise(data).filter(|_| proof >= Proof::Checksum) {
        Some(signature) => {
            let loader = signature.loader();
            out.findings.push(Finding::Loader { block: index, loader, signature });
            Some(loader)
        }
        None if proof == Proof::Header => Some(Loader::Rom),
        None => None,
    }
}

/// Says of `out`, a decode of `pulses` that read no block, what the whole recording holds, in
/// place of its lead-in: there is no first block for it to lead into ([`Finding::NoBlock`]).
fn no_block(out: &mut Decoded, pulses: &[Pulse]) {
    let lead_in = out.findings.iter().position(|f| matches!(f, Finding::LeadIn { .. }));
    let (ms, held) = match lead_in.map(|k| out.findings.remove(k)) {
        Some(Finding::LeadIn { ms, pulses }) => (ms, pulses),
        _ => (0, 0),
    };
    let pilot = if rom_pilot(pulses).is_some() {
        PilotHeard::Whole
    } else if pilot_in_pieces(pulses) {
        PilotHeard::Pieces
    } else {
        PilotHeard::None
    };
    out.findings.push(Finding::NoBlock { ms, pulses: held, pilot });
}

/// Says in each [`Finding::ShortLeader`] and [`Finding::LostLobe`] of `d` whether its block's
/// checksum holds, by the block's proof as `d` holds it ([`crate::combine::checksum_holds`]): where
/// a decode is done, since a merge can change the block's bytes.
fn say_checksums(d: &mut Decoded) {
    let holds: Vec<Option<bool>> = d
        .findings
        .iter()
        .map(|f| match *f {
            Finding::ShortLeader { block, .. } | Finding::LostLobe { block, .. } => {
                Some(checksum_holds(d, block))
            }
            _ => None,
        })
        .collect();
    for (f, holds) in d.findings.iter_mut().zip(holds) {
        if let (Finding::ShortLeader { checksum, .. } | Finding::LostLobe { checksum, .. }, Some(holds)) =
            (f, holds)
        {
            *checksum = holds;
        }
    }
}

/// Places `segment`, which ends at `end`, after the blocks read so far. A pause-shaped segment is
/// the last block's pause; any other is sorted, its first `keep` pulses kept as signal. A gap too
/// short to round to a millisecond is kept with the signal beside it, since a pause of 0 ms is no
/// pause; with none beside it, it is no block either, and goes into the pause in front as a gap.
/// Before any block, a gap is the lead-in, left out and reported. How many pulses went into
/// gaps that are not a plain pause.
fn settle(
    out: &mut Decoded,
    segment: &[Pulse],
    keep: usize,
    stage: usize,
    (cut, front): (bool, Option<Scheme>),
    end: f64,
    grid_hz: u32,
) -> usize {
    let s = Segment { pulses: segment, keep, stage, cut, front, end, grid_hz };
    if keep == 0 && s.pause_shaped(segment) {
        add_pause(out, segment.iter().map(|p| p.tstates).sum(), s.at(0), end, 0);
        return 0;
    }
    let mut collapsed = 0;
    // Whether the part in front was a gap, played as a pause.
    let mut behind_pause = false;
    for part in s.parts() {
        let behind = std::mem::replace(&mut behind_pause, matches!(part, Part::Gap(_)));
        match part {
            Part::Gap(r) => collapsed += s.place_gap(out, r),
            Part::Signal(r) => s.place_signal(out, r, behind),
        }
    }
    collapsed
}

/// A segment [`settle`] places: its pulses, which end at `end` on a grid of `grid_hz`, the first
/// `keep` kept as signal and the last `stage` a decryption stage; `cut` whether the block in front
/// stopped short of its end, and `front` the scheme it was read by, none before the first block.
struct Segment<'a> {
    pulses: &'a [Pulse],
    keep: usize,
    stage: usize,
    cut: bool,
    front: Option<Scheme>,
    end: f64,
    grid_hz: u32,
}

impl Segment<'_> {
    /// Where pulse `k` starts; the segment's end for `k` past its last.
    fn at(&self, k: usize) -> f64 {
        self.pulses.get(k).map_or(self.end, |p| p.start)
    }

    /// The T-states of the pulses `r`.
    fn length(&self, r: &Range<usize>) -> f64 {
        self.pulses[r.clone()].iter().map(|p| p.tstates).sum::<f64>()
    }

    /// Whether `p` is a pause as a player leaves it: nothing, one level, or the 1 ms opening and
    /// the rest. The opening level may be up to one sample of the grid longer than 1 ms.
    fn pause_shaped(&self, p: &[Pulse]) -> bool {
        let opening = PAUSE_OPENING + f64::from(TSTATES_PER_SEC) / f64::from(self.grid_hz);
        match p {
            [] | [_] => true,
            [a, _] => a.tstates <= opening,
            _ => false,
        }
    }

    /// Whether `burst` is bits of a block, behind a block that was read: no pilot a Spectrum
    /// locks on leads it and it is no SpeedLock train, and the bit loop of the scheme in front or
    /// the ROM's reads it as bits ([`bits_in`] at the scheme's own pilot).
    ///
    /// Bits are neither noise nor silence: they are the rest of a block that did not read, kept as
    /// raw signal and said to be ([`Loss::Bits`]), the bits of a block whose pilot and sync a dropout
    /// took, or behind a lost lobe that stopped its block short, seconds of them where it was long.
    /// The ROM's loop reads behind every loader. Blank tape, hiss and noise hold no such run.
    fn bits(&self, burst: &[Pulse]) -> bool {
        self.front.is_some_and(|s| {
            rom_pilot(burst).is_none()
                && !speedlock::heard(burst)
                && [s, ROM].iter().any(|s| bits_in(burst, s, s.pilot))
        })
    }

    /// Whether a pilot the ROM locks on leads `burst`, with bits behind it ([`burst_behind`]),
    /// behind a block that was read: before the first, the burst is the lead-in's.
    ///
    /// It is a block whose sync or bits did not read, such as one whose halves treble loss merged:
    /// the pilot and the bits are one raw block, as they were heard, said to be a block that did
    /// not read ([`Loss::Pilot`]). A pilot with nothing behind it plays as the pause that holds it.
    fn pilot_led(&self, burst: &[Pulse]) -> bool {
        self.front.is_some() && rom_pilot(burst).is_some_and(|p| burst_behind(burst, p))
    }

    /// The segment sorted into gaps and signal ([`sort`]), a gap too short to round to a
    /// millisecond kept with the signal beside it, and signal beside signal one part.
    fn parts(&self) -> Vec<Part> {
        let sorted =
            sort(self.pulses, self.keep, self.stage, |burst| self.bits(burst) || self.pilot_led(burst));
        let signal_at = |i: Option<usize>| matches!(i.and_then(|i| sorted.get(i)), Some(Part::Signal(_)));
        let mut parts: Vec<Part> = Vec::new();
        for (i, part) in sorted.iter().enumerate() {
            let part = match part {
                Part::Gap(r)
                    if ms_of_tstates(self.length(r)) == 0
                        && (signal_at(i.checked_sub(1)) || signal_at(Some(i + 1))) =>
                {
                    Part::Signal(r.clone())
                }
                part => part.clone(),
            };
            match (parts.last_mut(), part) {
                (Some(Part::Signal(r)), Part::Signal(n)) => r.end = n.end,
                (_, part) => parts.push(part),
            }
        }
        parts
    }

    /// Plays the gap `r` as the pause of the block in front, or before the first block as the
    /// lead-in, and says what it held; how many of its pulses are not a plain pause.
    fn place_gap(&self, out: &mut Decoded, r: Range<usize>) -> usize {
        let gap = &self.pulses[r.clone()];
        let pulses = if self.pause_shaped(gap) { 0 } else { r.len() };
        let held = add_pause(out, self.length(&r), self.at(r.start), self.at(r.end), pulses);
        if pulses == 0 {
            return 0;
        }
        // A gap that holds a block that did not read says so ([`Finding::Lost`]). Where the block in
        // front stopped short of its end, that is signal from where it stopped on, `BYTE_PULSES`
        // pulses with no gap among them: a block's pause opens with its 1 ms level and then a gap.
        let rest = self.cut && r.start == 0 && gap.get(..BYTE_PULSES).is_some_and(|p| p.iter().all(signal));
        let pilot = rom_pilot(gap);
        // A pilot with signal behind it is a gap's only before the first block, left out with the
        // lead-in: behind one it is kept as raw signal.
        let lost = if rest {
            Some(Loss::Rest)
        } else if pilot.is_none() && speedlock::heard(gap) {
            Some(Loss::Train)
        } else {
            let led = |p: &Range<usize>| held.is_none() && burst_behind(gap, p.clone());
            pilot.clone().filter(led).map(|_| Loss::Pilot)
        };
        match (lost, held) {
            (Some(what), block) => out.findings.push(Finding::Lost { block, pulses, what }),
            (None, Some(block)) => {
                out.findings.push(Finding::Collapsed { block, pulses, pilot: pilot.is_some() })
            }
            (None, None) => {}
        }
        pulses
    }

    /// Keeps the signal `r` as raw signal behind the blocks read so far, `behind` a gap played as
    /// a pause where one lies in front of it, and says what it holds.
    fn place_signal(&self, out: &mut Decoded, r: Range<usize>, behind: bool) {
        // Raw signal holds what some loader can read: a burst shaped like a block, or a
        // block's overrun past its header's length, whole bytes of it. A gap too short
        // for a millisecond goes in only beside one of those.
        let (keep, stage) = (self.keep, self.stage);
        let part = &self.pulses[r.clone()];
        let shaped = block_shaped(part);
        debug_assert!(
            (r.start < keep && keep >= BYTE_PULSES)
                || r.end + stage > self.pulses.len()
                || shaped
                || self.bits(part)
                || self.pilot_led(part),
            "raw signal of {} pulses holds no block, {keep} kept",
            r.len()
        );
        if let Some(block) = raw_signal(&self.pulses[r.clone()], behind, self.grid_hz) {
            out.findings.push(Finding::RawSignal { block: out.blocks.len() });
            if r.start == 0 && keep > 0 {
                out.findings.push(Finding::Overrun { block: out.blocks.len() });
            }
            if speedlock::heard(part) {
                let lost =
                    Finding::Lost { block: Some(out.blocks.len()), pulses: r.len(), what: Loss::Train };
                out.findings.push(lost);
            } else if r.start >= keep && r.end + stage <= self.pulses.len() && (!shaped || r.start == 0) {
                // With no gap behind the block in front, bits are a block that did not read whatever
                // shape their runs give them (1 bits a tone, the 0s behind a payload): the rest of a
                // block a hole stopped where nothing asked its length, as a measured block's.
                let what = if self.bits(part) {
                    Some(Loss::Bits { rest: self.cut && r.start == 0 })
                } else {
                    self.pilot_led(part).then_some(Loss::Pilot)
                };
                if let Some(what) = what {
                    let block = Some(out.blocks.len());
                    out.findings.push(Finding::Lost { block, pulses: r.len(), what });
                }
            }
            out.blocks.push(block);
            out.extents.push(Extent {
                start: self.at(r.start),
                end: self.at(r.end),
                signal_end: self.at(r.end),
            });
        }
    }
}

/// `t` T-states in milliseconds, rounded half to even.
pub(crate) fn ms_of_tstates(t: f64) -> u64 {
    (t / MS).round_ties_even() as u64
}

/// Adds a pause of `t` T-states, from `start` to `end`, to the last block, and past what its field
/// holds as Pause blocks; the block it starts in, if any. Before any block it is the lead-in,
/// which holds `pulses` that are not a plain pause. A group's end plays no pause: the pause goes
/// on the last block of the group, inside it.
fn add_pause(out: &mut Decoded, t: f64, start: f64, end: f64, pulses: usize) -> Option<usize> {
    let mut ms = ms_of_tstates(t);
    let Some(last) = out.blocks.iter().rposition(|b| !matches!(b.body, Body::GroupEnd)) else {
        if ms > 0 {
            out.findings.push(Finding::LeadIn { ms, pulses });
        }
        return None;
    };
    let held = match &mut out.blocks[last].body {
        Body::Standard { pause, .. }
        | Body::Turbo { pause, .. }
        | Body::PureData { pause, .. }
        | Body::Csw { pause, .. }
        | Body::Pause { pause } => Some(pause),
        _ => None,
    };
    let mut first = None;
    if let Some(pause) = held {
        let part = ms.min(u64::from(u16::MAX - *pause));
        *pause += part as u16;
        ms -= part;
        out.extents[last].end = end;
        first = Some(last);
    }
    while ms > 0 {
        let part = ms.min(u64::from(u16::MAX));
        first.get_or_insert(out.blocks.len());
        out.blocks.push(Block::new(Body::Pause { pause: part as u16 }));
        out.extents.push(Extent { start, end, signal_end: start });
        ms -= part;
    }
    first
}
