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
use crate::combine::{join, merge, vote, Heard, Source};
use crate::fallback::{
    block_shaped, burst_behind, pilot_in_pieces, raw_signal, rom_pilot, signal, sort, Part,
};
use crate::framing::{
    measure, next_block, pilot_run_at, RawBlock, Scheme, LEADER_PAIRS, ONE_PAIR_LEAST, ROM, ZERO_PAIR_MOST,
};
use crate::loaders::{
    biturbo, bleepload, dinaload, edge, recognise, softlock, speedlock, zeta, Loader, Loaders, Signature,
    BLEEPLOAD, DINALOAD, EDGE,
};
use crate::proof::{self, Proof};
use crate::pulses::{from_runs, from_tstates, Pulse};
use crate::readers::{read, Channel, Csw, ReadError, Recording, Sound};
use crate::waveform::edges;
use crate::waveform::filter::{Filter, FilterError};
use std::fmt;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, Ordering};
use tapeti_core::audio::TSTATES_PER_SEC;
use tapeti_core::types::{Block, Body};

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

/// Where a decoded block came from, in the source's samples: the recording's, or T-states for a
/// source that has none. The pause is the block's too.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Extent {
    pub start: f64,
    pub end: f64,
    /// Where the block's own signal ends and its pause begins: `end` for a block with no pause,
    /// `start` for a pause block.
    pub signal_end: f64,
}

/// What of a block that did not read lies in a gap ([`Finding::Lost`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    /// A pilot tone the ROM locks on, and signal behind it (`fallback::burst_behind`).
    Pilot,
    /// The rest of the block in front, whose bits stopped short of its end: shorter than its
    /// header asked for, inside a byte, or with no header and its checksum wrong, and signal
    /// behind it.
    Rest,
    /// A SpeedLock train, clicking or a composite lead-in and its tones, with its marker whole and
    /// no part read behind it (`speedlock::heard`).
    Train,
}

/// What a recording that reads no block holds of a pilot tone ([`Finding::NoBlock`]), from
/// nothing up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PilotHeard {
    /// No pilot tone.
    None,
    /// A pilot tone broken into pieces the ROM never locks on (`fallback::pilot_in_pieces`).
    Pieces,
    /// A pilot tone the ROM locks on (`fallback::rom_pilot`).
    Whole,
}

/// Something a decode found, about the block at the index it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    /// The bytes do not add up to their checksum.
    BadChecksum { block: usize },
    /// The header in front asked for more bytes than the signal holds.
    Short { block: usize, expected: usize, read: usize },
    /// A segment no reader took, kept as raw signal.
    RawSignal { block: usize },
    /// Pulses in a gap, blank tape or not shaped like a block, played as the pause of the block
    /// that holds them; `pilot` where a pilot the ROM locks on is among them, with nothing behind
    /// it to say a block was lost (`fallback::rom_pilot`).
    Collapsed { block: usize, pulses: usize, pilot: bool },
    /// Pulses in a gap that hold a block that did not read, `what` of it, played as the pause of
    /// the block that holds them, or before the first block left out with the lead-in (`None`);
    /// or raw signal holding a SpeedLock part that did not read ([`Loss::Train`]), the block itself.
    Lost { block: Option<usize>, pulses: usize, what: Loss },
    /// What lies before the first block, `ms` long, left out: a tape starts with its first
    /// block. `pulses` it holds that are not a plain pause, none where it is silence.
    LeadIn { ms: u64, pulses: usize },
    /// No block read in the whole recording, `ms` long, said in place of [`Finding::LeadIn`];
    /// `pulses` it holds that are not a plain pause, none where it is silence, and `pilot` what
    /// a reading of it holds of a pilot tone: any is a tape that did not read.
    NoBlock { ms: u64, pulses: usize, pilot: PilotHeard },
    /// Of a stereo recording's mix and its two channels, the decode of `kept` delivers most.
    Channel { kept: Channel },
    /// The block's last byte holds only `used_bits` bits read from the tape, from its top bit;
    /// the rest are 0s, since a standard block cannot say how many bits its last byte holds.
    /// `completes` where the 0s make the checksum hold, which then proves nothing
    /// ([`proof::filled_out`]).
    PartialFinalByte { block: usize, used_bits: u8, completes: bool },
    /// The bit loop stopped at bit `from` on a pair no bit makes, a dropout or a bit stretched past
    /// its timeout, and the block was read on behind it, the length its header asks for saying
    /// that `bits` bits did not read there: they are 0s, and the block proves nothing
    /// ([`crate::framing::RawBlock::lost`]).
    Dropout { block: usize, from: usize, bits: usize },
    /// A 0x00 byte read behind the header, a tape copier's, was left out
    /// ([`crate::framing::RawBlock::stray_zero`]).
    StrayZero { block: usize },
    /// Of the decodes on the zero line and on the tracked baseline, the tracked baseline's delivers
    /// most ([`edges::Baseline`]).
    TrackedBaseline,
    /// The block was read from `channel`, which proves it more surely than the channel kept
    /// ([`crate::combine::merge`]).
    FromChannel { block: usize, channel: Channel },
    /// The block was read on `baseline`, which proves it more surely than the baseline kept
    /// ([`crate::combine::merge`]).
    FromBaseline { block: usize, baseline: edges::Baseline },
    /// The block was read as two of the mix and the two channels both read it, where the one
    /// kept read other bytes whose checksum held too ([`crate::combine::merge`]).
    BothChannels { block: usize },
    /// The sync pair had merged into a half-wave beside it, or lay past the ROM's window, and the
    /// block was read where its bits are ([`crate::framing::DECIDE`]).
    MergedSync { block: usize },
    /// The block was read again by a slicer that follows the signal's level down through a
    /// dropout, where the first read stopped ([`edges::Slicer::Fade`]).
    FadeSlicer { block: usize },
    /// The pilot tone in front held fewer pairs than the ROM locks on, and the block stands on
    /// its own proof ([`crate::framing::SHORT_LEADER_PAIRS`]).
    ShortLeader { block: usize },
    /// The raw signal is the overrun of the block in front: the bits it reads past the length it
    /// was asked for ([`crate::framing::RawBlock::bits_end`]).
    Overrun { block: usize },
    /// None of the readings read the block whole, and it was read byte by byte as most of them
    /// read each byte, of `readings` that hold it ([`crate::combine::vote`]).
    Voted { block: usize, readings: usize },
    /// None of the readings read the block whole, and it was joined from two: the start of one
    /// and the end of another, in step where they agree, and the checksum holds
    /// ([`crate::combine::join`]).
    Joined { block: usize },
    /// `bits` of the block were read from two half-waves that differ as no saver writes a bit's
    /// ([`crate::framing::Scheme::asymmetric_halves`]) or sum to more than any bit
    /// ([`crate::framing::Scheme::merged_pair_least`]): where the signal lost a lobe and three
    /// half-waves merged into one, or where one kind of edge runs late; read by their sum, as the
    /// ROM reads them. A reading of the block through fewer ranks above it
    /// ([`crate::combine::merge`]).
    Asymmetric { block: usize, bits: usize },
    /// `bits` of the block, counted from its first byte's top bit, were read from a pair within
    /// the noise's reach of the threshold between a 0 and a 1 (`Bits::one` in
    /// [`crate::framing`]), where no bit a saver writes lies: read as the pair falls, each as
    /// likely the other bit. Two of them wrong in one bit of two bytes leave the checksum
    /// holding. Where two readings of the block that prove as much differ only in bits one of
    /// them read so near and the other clear, the other's is the tape's
    /// ([`crate::combine::merge`]).
    NearThreshold { block: usize, bits: Vec<u32> },
    /// A lobe the signal lost had merged a whole bit into a half-wave beside it, so the block read
    /// a bit short and its check failed; that half-wave was read split into the three it held, and
    /// the check holds ([`crate::loaders::speedlock`]).
    LostLobe { block: usize },
    /// The tape slowed inside the block past the speed its pilot measured, as drag in the
    /// transport holds it back, and the block was read again at the speed of the bits before
    /// each pair, where its checksum holds ([`crate::framing::SPEED_BITS`]).
    Drag { block: usize },
    /// The block was read through the band-pass filter the apps offer, which proves it more
    /// surely than the signal as it is ([`tape_band`]).
    BandPass { block: usize },
    /// The signal as it is reads no block, and the decode through the band-pass filter, which
    /// does, is kept whole ([`tape_band`]).
    BandPassOnly,
    /// The block carries `signature`, which names `loader`: the blocks behind it are read with
    /// that loader's timings, until a ROM header or another signature
    /// ([`crate::loaders::recognise`]).
    Loader { block: usize, loader: Loader, signature: Signature },
    /// The block was read with `loader`'s timings, a turbo loader's; its bytes are as read
    /// ([`crate::proof::standard`]). `checked` is what the loader's own check says of its whole
    /// bytes: `None` where it makes none, `Some(true)` where it holds, `Some(false)` where it
    /// fails, with a [`Finding::BadChecksum`] beside it. A block whose check holds ranks among a
    /// recording's readings as the standard block its bytes are ([`crate::combine`]).
    ReadBy { block: usize, loader: Loader, checked: Option<bool> },
    /// The block was read with timings measured from its own pulses, no loader in front having
    /// named one ([`crate::framing::measure`]): the pilot, sync and bit lengths written in it are
    /// the measurement, and its bytes are as read. `matches` is the first loader of the table
    /// whose own scheme reads the same pilot to the same bytes, if one does: what choosing that
    /// loader would write the block as, decided after the reading and deciding nothing.
    Measured { block: usize, matches: Option<Loader> },
}

/// The `block` field of a [`Finding`] behind a shared or a mutable reference, as a reference of
/// the same kind; `None` for one about the recording as a whole.
macro_rules! block_of {
    ($finding:expr) => {
        match $finding {
            Finding::BadChecksum { block }
            | Finding::Short { block, .. }
            | Finding::RawSignal { block }
            | Finding::Collapsed { block, .. }
            | Finding::StrayZero { block }
            | Finding::PartialFinalByte { block, .. }
            | Finding::Dropout { block, .. }
            | Finding::MergedSync { block }
            | Finding::FromChannel { block, .. }
            | Finding::FromBaseline { block, .. }
            | Finding::BothChannels { block }
            | Finding::FadeSlicer { block }
            | Finding::ShortLeader { block }
            | Finding::Overrun { block }
            | Finding::Voted { block, .. }
            | Finding::Joined { block }
            | Finding::Asymmetric { block, .. }
            | Finding::NearThreshold { block, .. }
            | Finding::LostLobe { block }
            | Finding::Drag { block }
            | Finding::BandPass { block }
            | Finding::Loader { block, .. }
            | Finding::ReadBy { block, .. }
            | Finding::Measured { block, .. }
            | Finding::Lost { block: Some(block), .. } => Some(block),
            Finding::Lost { block: None, .. }
            | Finding::LeadIn { .. }
            | Finding::NoBlock { .. }
            | Finding::Channel { .. }
            | Finding::TrackedBaseline
            | Finding::BandPassOnly => None,
        }
    };
}

impl Finding {
    /// The block it is about; `None` for the recording as a whole.
    pub fn block(&self) -> Option<usize> {
        block_of!(self).copied()
    }

    /// The block it is about, to move it along when blocks go in or out before it.
    pub(crate) fn block_mut(&mut self) -> Option<&mut usize> {
        block_of!(self)
    }

    /// Whether it says something of the tape is missing or wrong, rather than how it was read.
    pub fn is_problem(&self) -> bool {
        match self {
            Finding::BadChecksum { .. }
            | Finding::Short { .. }
            | Finding::PartialFinalByte { .. }
            | Finding::Dropout { .. }
            | Finding::Lost { .. } => true,
            Finding::NoBlock { pilot, .. } => *pilot != PilotHeard::None,
            Finding::RawSignal { .. }
            | Finding::Collapsed { .. }
            | Finding::LeadIn { .. }
            | Finding::Channel { .. }
            | Finding::TrackedBaseline
            | Finding::FromChannel { .. }
            | Finding::FromBaseline { .. }
            | Finding::BothChannels { .. }
            | Finding::FadeSlicer { .. }
            | Finding::ShortLeader { .. }
            | Finding::Overrun { .. }
            | Finding::StrayZero { .. }
            | Finding::MergedSync { .. }
            | Finding::Voted { .. }
            | Finding::Joined { .. }
            | Finding::Asymmetric { .. }
            | Finding::NearThreshold { .. }
            | Finding::LostLobe { .. }
            | Finding::Drag { .. }
            | Finding::BandPass { .. }
            | Finding::BandPassOnly
            | Finding::Loader { .. }
            | Finding::ReadBy { .. }
            | Finding::Measured { .. } => false,
        }
    }

    /// What it says, in words, without the block it is about.
    pub fn text(&self) -> String {
        match *self {
            Finding::BadChecksum { .. } => "The checksum does not match the bytes.".into(),
            Finding::Loader { signature: Signature::SpeedLockTrain, .. } => {
                "A SpeedLock train, a clicking one or a composite lead-in and its tones, which no other loader's saver writes: this part and the blocks behind it are read with SpeedLock's timings.".into()
            }
            Finding::Loader { signature, .. } => {
                format!("{}: the blocks behind this one are read with its timings.", signature.title())
            }
            Finding::ReadBy { loader, checked: Some(_), .. } => {
                format!("{}: read with its loader's timings.", loader.title())
            }
            Finding::ReadBy { loader, checked: None, .. } => format!(
                "{}: read with its loader's timings. Its blocks carry no checksum, so the bytes are as read.",
                loader.title()
            ),
            Finding::Measured { matches, .. } => {
                let mut text = "Read with timings measured from its own pulses, no loader in front having named one: the pilot, sync and bit lengths written in the block are the measurement, and its bytes are as read.".to_string();
                if let Some(loader) = matches {
                    text.push_str(&format!(" {} reads it alike.", loader.title()));
                }
                text
            }
            Finding::Short { expected, read, .. } => {
                format!("The header asks for {expected} bytes; the signal holds {read}.")
            }
            Finding::RawSignal { .. } => "Kept as raw signal.".into(),
            Finding::Collapsed { pulses, pilot: false, .. } => {
                format!("The pause held {pulses} pulses of noise; they play as silence.")
            }
            Finding::Collapsed { pulses, pilot: true, .. } => format!(
                "The pause held {pulses} pulses that read as no block, a pilot tone a Spectrum locks on among them; they play as silence."
            ),
            Finding::Lost { pulses, what: Loss::Train, .. } => format!(
                "A SpeedLock part did not read: its train was heard, a clicking one or a composite lead-in and its tones, with its marker, and the bytes behind did not read. Its {pulses} pulses are kept as they were heard."
            ),
            // No block stands in front of the lead-in to have stopped short.
            Finding::Lost { block: None, pulses, .. } => format!(
                "The lead-in holds a block that did not read: a pilot tone a Spectrum locks on, and signal behind it. Its {pulses} pulses are left out with it."
            ),
            Finding::Lost { block: Some(_), pulses, what: Loss::Pilot } => format!(
                "The pause holds a block that did not read: a pilot tone a Spectrum locks on, and signal behind it. Its {pulses} pulses play as silence."
            ),
            Finding::Lost { block: Some(_), pulses, what: Loss::Rest } => format!(
                "The block stops short of its end: the {pulses} pulses behind where it stops play as its pause."
            ),
            Finding::LeadIn { ms, pulses: 0 } => {
                format!("lead-in: {:.1} s of silence before the first block, left out", ms as f64 / 1000.0)
            }
            Finding::LeadIn { ms, pulses } => format!(
                "lead-in: {:.1} s before the first block, left out, with {pulses} pulses that read as no block",
                ms as f64 / 1000.0
            ),
            Finding::NoBlock { ms, pulses: 0, .. } => {
                format!("No block: the recording is {:.1} s of silence.", ms as f64 / 1000.0)
            }
            Finding::NoBlock { ms, pulses, pilot } => format!(
                "No block reads in the recording: {pulses} pulses over {:.1} s, {}",
                ms as f64 / 1000.0,
                match pilot {
                    PilotHeard::Whole => "a pilot tone a Spectrum locks on among them, of a tape that did not read.",
                    PilotHeard::Pieces => {
                        "a pilot tone among them in pieces too short for a Spectrum to lock on, of a tape that did not read."
                    }
                    PilotHeard::None => "and no pilot tone among them.",
                }
            ),
            Finding::Channel { kept: Channel::Mix } => {
                "Read from both channels mixed: neither alone reads more.".into()
            }
            Finding::Channel { kept } => format!(
                "Read from the {} channel: of the mix and each channel alone, it reads the most.",
                if kept == Channel::Left { "left" } else { "right" }
            ),
            Finding::FromChannel { channel, .. } => format!(
                "Read from the {} channel, which proves it more surely than the channel kept.",
                match channel {
                    Channel::Left => "left",
                    Channel::Right => "right",
                    Channel::Mix => "mixed",
                }
            ),
            Finding::FromBaseline { baseline, .. } => match baseline {
                edges::Baseline::Zero => {
                    "Read on the zero line, which proves it more surely than the signal's own baseline.".into()
                }
                edges::Baseline::Tracked => {
                    "Read about the signal's own baseline, which proves it more surely than the zero line.".into()
                }
            },
            Finding::BothChannels { .. } => {
                "Read as two of the mix and the two channels both read it: the one kept read other bytes, whose checksum held by chance.".into()
            }
            Finding::TrackedBaseline => {
                "Read about the signal's own baseline, which wanders off zero: it reads more.".into()
            }
            Finding::PartialFinalByte { used_bits, completes, .. } => format!(
                "The last byte holds only {used_bits} bit{} read from the tape; the rest are 0{}",
                if used_bits == 1 { "" } else { "s" },
                if completes { ", and they make the checksum hold: it proves nothing here." } else { "." }
            ),
            Finding::Dropout { from, bits, .. } => format!(
                "The bits stop at byte {}, where the signal drops out or a bit is stretched too long to read, and {bits} bit{} lost there; the block was read on behind, the length its header asks for saying how many. They are 0s here, never read, so the checksum proves nothing.",
                from / 8,
                if bits == 1 { " is" } else { "s are" }
            ),
            Finding::StrayZero { .. } => {
                "A stray 0x00 byte behind the header, which a tape copier leaves, is left out.".into()
            }
            Finding::FadeSlicer { .. } => {
                "The signal fades out for a moment; the block was read again following its level down.".into()
            }
            Finding::MergedSync { .. } => {
                "The sync pulses are merged into the signal beside them or distorted; the bits are read where the block is.".into()
            }
            Finding::Overrun { .. } => {
                "The block in front reads on past the length it was asked for; the bits behind it are kept as raw signal.".into()
            }
            Finding::Voted { readings, .. } => format!(
                "None of the {readings} readings of the channels and baselines reads it whole; each byte is the one most of them read where they are in step, and the checksum holds."
            ),
            Finding::Joined { .. } => {
                "None of the readings of the channels and baselines reads it whole, each losing it at its own place; it is joined from the start of one and the end of another, which agree where one hands over to the other, and the checksum holds.".into()
            }
            Finding::Asymmetric { bits, .. } => format!(
                "{bits} of its bits {} read from two half-waves no saver writes as a bit, which differ too far or sum to more than any bit: the signal lost a lobe there, or one kind of edge runs late. Read as a Spectrum reads them.",
                if bits == 1 { "is" } else { "are" }
            ),
            Finding::NearThreshold { ref bits, .. } => format!(
                "{} of its bits {} read from a pair of half-waves close to the length that parts a 0 from a 1, where no saved bit lies: each is read as it falls, and may be the other bit.",
                bits.len(),
                if bits.len() == 1 { "is" } else { "are" }
            ),
            Finding::LostLobe { .. } => {
                "The signal lost a lobe here, which merged a whole bit into the half-wave beside it; that half-wave is read as the three it held, and the loader's check holds.".into()
            }
            Finding::BandPass { .. } => {
                "Read through a band-pass filter, which proves it more surely than the signal as it is.".into()
            }
            Finding::BandPassOnly => "Read through a band-pass filter: the signal as it is reads no block.".into(),
            Finding::Drag { .. } => {
                "The tape slows inside the block, as drag in the transport holds it back; its bits were read at the speed of the bits before each one, and the checksum holds.".into()
            }
            Finding::ShortLeader { .. } => {
                "The pilot tone in front is too short for the Spectrum's ROM to load the block: cut, broken by a dropout, or shortened by a game's own loader. It was read from what is left, and its checksum holds.".into()
            }
        }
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

    /// The bits of block `i` a gap took, 0s never read ([`Finding::Dropout`]).
    pub fn lost(&self, i: usize) -> Option<std::ops::Range<usize>> {
        self.findings.iter().find_map(|f| match *f {
            Finding::Dropout { block, from, bits } if block == i => Some(from..from + bits),
            _ => None,
        })
    }

    /// What block `i` proves, given `proof` from its bytes: no more than [`proof::filled_out`]
    /// allows where its last byte was filled out, or a gap's bits.
    pub fn proof_of(&self, i: usize, proof: Proof) -> Proof {
        if self.filled_out(i) || self.lost(i).is_some() {
            proof::filled_out(proof)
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
/// 97 % of the time (a five-minute WAV at 44.1 kHz in 0.39 of 0.40 s).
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
/// ([`Finding::BandPassOnly`]). A recording that reads whole, or a stereo one whose channels make
/// up for each other, pays nothing for the second pass. `window` keeps only the pulses that start
/// inside it, in the source's samples as [`Pulse::start`] counts them; positions stay those of the
/// whole file. A stereo recording
/// read for [`Channels::Best`] is decoded three times, each a third of [`Progress::done`].
/// `loaders` is the loader every block is read with, or the ones the tape names ([`Loaders::Recognised`]).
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
    if loses {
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
            Ok(filtered) => merge(&mut kept, &[(Source::BandPass, &filtered)]),
            Err(DecodeError::Cancelled) => return Err(DecodeError::Cancelled),
            Err(_) => {}
        }
    }
    progress(Progress { pulses_read: 0, pulses: 0, blocks: most, done: 1.0 });
    Ok(kept)
}

/// The share of a decode of sampled audio [`decode_file`] gives the signal as it is, where the
/// band-pass may follow: about as much work again, and done only where something is lost.
const PLAIN_SHARE: f32 = 0.5;

/// [`decode_file`] through `filter` alone; `stereo` whether the recording has two channels.
///
/// A stereo recording with no channel chosen is decoded per channel (`best_channel`); one
/// channel, or a mono recording, has the blocks none of its baselines reads whole joined from the
/// start of one and the end of the other ([`crate::combine::join`]).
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
            );
        }
        Channels::Best => Channel::Mix,
    };
    let (mut kept, readings) =
        decode_channel(name, bytes, channel, loaders, filter, window, inflate, progress, cancel)?;
    // One channel's baselines each lose a lobe at their own places, as two channels do; with two
    // readings at most there is no vote, and the same samples narrow no gap.
    join(&mut kept, &readings.iter().collect::<Vec<&Decoded>>(), None);
    Ok(kept)
}

/// The decode `decode` makes of the mix, the left or the right channel that delivers most, the
/// other two merged into it ([`crate::combine::merge`]), and the blocks none of them reads whole
/// joined from the start of one reading and the end of another ([`crate::combine::join`]) or read
/// again byte by byte from every reading of every channel ([`crate::combine::vote`]). A
/// channel that cannot be decoded delivers nothing; when none can, the mix's error stands.
fn best_channel(
    mut decode: impl FnMut(Channel, &mut dyn FnMut(Progress)) -> Result<Readings, DecodeError>,
    progress: &mut dyn FnMut(Progress),
) -> Result<Decoded, DecodeError> {
    const ORDER: [Channel; 3] = [Channel::Mix, Channel::Left, Channel::Right];
    let mut decodes = Vec::with_capacity(ORDER.len());
    let (mut readings, mut channels) = (Vec::new(), Vec::new());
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
        decodes.push(got.map(|(kept, read)| {
            channels.extend(std::iter::repeat_n(channel, read.len()));
            readings.extend(read);
            kept
        }));
    }
    let (i, mut kept) = keep_and_merge(decodes, |k| Source::Channel(ORDER[k]))?;
    let readings: Vec<&Decoded> = readings.iter().collect();
    join(&mut kept, &readings, Some(Heard { channels: &channels, kept: ORDER[i] }));
    vote(&mut kept, &readings);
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

/// What `decode_channel` and `decode_sound` give: the decode, and the readings it was kept
/// and merged from, one for each baseline it was read on (only one for pulses).
type Readings = (Decoded, Vec<Decoded>);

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
) -> Result<Readings, DecodeError> {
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
    let read = decode_pulses_from(&in_window(pulses)?, rate_hz, loaders, progress, cancel, (0.0, 1.0))?;
    Ok((read.clone(), vec![read]))
}

/// Decodes sampled audio, its edges found on the zero line and on the tracked baseline
/// ([`edges::Baseline`]), keeping the decode that delivers most, the zero line's on a tie, and
/// merging the other into it, as the channels are ([`crate::combine`]). `in_window` keeps the
/// pulses asked for.
///
/// A worn tape's centre can wander further than its shrunken short half-waves swing, so the zero
/// line never crosses and two bits merge into one, where the tracked baseline's lobes are each their own
/// excursion; a wander that wide also leaves the zero line no pilot to lock on, so a decode of no
/// block at all is not taken as whole and the tracked baseline is tried too. Nothing says beforehand which
/// line reads best, so both are decoded and a block is kept from whichever proves it more surely;
/// the tracked baseline is skipped only once the zero line's decode holds nothing but whole blocks and
/// plain pauses, since neither the selection nor the merge could then take anything more from it. On
/// either line, a block a header asks for that does not read whole is read again by the fade slicer
/// (`read_faded`).
fn decode_sound(
    sound: &Sound,
    loaders: Loaders,
    filter: Filter,
    in_window: impl Fn(Vec<Pulse>) -> Result<Vec<Pulse>, DecodeError>,
    progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<Readings, DecodeError> {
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
    let readings = decodes.iter().filter_map(|d| d.as_ref().ok().cloned()).collect();
    let (i, mut kept) = keep_and_merge(decodes, |k| Source::Baseline(BASELINES[k]))?;
    if BASELINES[i] == edges::Baseline::Tracked {
        kept.findings.insert(0, Finding::TrackedBaseline);
    }
    progress(Progress { pulses_read: 0, pulses: 0, blocks: most.get(), done: 1.0 });
    Ok((kept, readings))
}

/// `read`, the decode of the `peak_pulses`, with each block expected to hold bytes it does not
/// (`unanswered`) read again from the fade slicer's pulses ([`edges::Slicer::Fade`]), which `faded`
/// cuts when one is expected.
///
/// A dropout narrower than the peak slicer's window leaves no edge across it, so the block ends
/// there and the bytes are not in those pulses at all; read again from the fade slicer at the length
/// its header asks for, a block stands only where its checksum is good there, never as the
/// peak slicer's read filled out with 0x00 bytes (which also keeps the checksum) or with a byte a
/// lower-arming slicer reads past the block's end. Each answer's segment, from its pilot to where
/// its bits stop, takes the fade slicer's pulses in place of the peak slicer's and the whole is
/// decoded again, so the pauses and blocks around it are read as ever ([`Finding::FadeSlicer`]);
/// what is still expected is asked again of that decode, and the passes end once none answers
/// something new, since each answer takes a segment no other has taken.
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
    // The expected already looked for, by where and how much.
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
            let (from, to) = (start_at(b.lock), start_at(b.bits_end));
            let zeros_behind =
                b.data.starts_with(had) && b.data[had.len().min(b.data.len())..].iter().all(|&d| d == 0);
            // A header expected by its flag answers as a header in every field; a block behind one, as
            // the block it asks for.
            let answers_it = b.used_bits == 8
                && b.lost.is_none()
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

/// A block a decode expects: the bytes read in its place, where to look for it from, before where its
/// pilot must start, and the length expected; and for a header expected in front of a block, that block,
/// which must answer it.
struct Expected<'a> {
    had: &'a [u8],
    from: f64,
    until: f64,
    want: usize,
    behind: Option<&'a [u8]>,
}

/// The blocks expected to hold bytes they do not, in order.
///
/// Behind a ROM header, the block it asks for: from where the header's signal ends to the end of
/// the next block of bytes, which does not answer it ([`proof::answering`]) whatever lies
/// between, or to the end of the recording where no block of bytes follows: a block whose
/// pilot or sync a dropout took was read as nothing. And each block under the header's flag
/// `0x00` that is no header its fields prove, expected to hold a header's 19 bytes, which the ROM asks for
/// by that flag.
///
/// And a header in front of a block under the data flag `0xFF` that no header asks for, where a
/// block did not read in front of it: the pause before it holds a ROM pilot with bits behind
/// ([`Finding::Lost`]), or `pulses`, the ones `d` was read from, show the raw signal before it
/// does. The ROM loads such a block behind its header, and a dropout at the header's sync or flag
/// leaves the peak slicer no block there to expect anything of. Nothing says how long the lost block
/// was, so only a header the block behind it answers is taken ([`proof::between`]), which a
/// chance checksum is not.
fn unanswered<'a>(d: &'a Decoded, pulses: &[Pulse]) -> Vec<Expected<'a>> {
    // A header and what answers it are standard blocks; a turbo loader's block is expected nothing of
    // by its bytes.
    let image = proof::standard;
    let mut expected = Vec::new();
    for (i, b) in d.blocks.iter().enumerate() {
        let Some(data) = image(b) else { continue };
        let extent = d.extents[i];
        if data.first() == Some(&0x00) && d.proof_of(i, proof::of(data)) < Proof::Header {
            expected.push(Expected {
                had: data,
                from: extent.start,
                until: extent.end,
                want: proof::HEADER_LEN,
                behind: None,
            });
        }
        if data.first() == Some(&0xFF) && d.proof_of(i, proof::at(&d.blocks, i)) == Proof::Verified {
            let front = i.checked_sub(1);
            let lost = d
                .findings
                .iter()
                .any(|f| matches!(f, Finding::Lost { block, what: Loss::Pilot, .. } if *block == front));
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
                expected.push(Expected {
                    had: &[],
                    from,
                    until: extent.start,
                    want: proof::HEADER_LEN,
                    behind: Some(data),
                });
            }
        }
        let Some(want) = proof::asks(data) else { continue };
        let from = extent.signal_end;
        match (i + 1..d.blocks.len()).find(|&j| image(&d.blocks[j]).is_some()) {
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

/// The fewest pulses a byte of a block's overrun takes: its eight pairs. A folded glitch only adds
/// pulses.
const BYTE_PULSES: usize = 16;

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
    // Whether the last block read stopped short of its end (`Loss::Rest`).
    let mut cut = false;
    let mut loader = match loaders {
        Loaders::Recognised => Loader::Rom,
        Loaders::Only(l) => l,
    };
    let behind = speedlock::Behind::default();
    loop {
        // From where the bits stop: an overrun's 1 bits are as long as pilot, and the next block's
        // pilot must not start among them.
        let mut search = bits_end.max(pos);
        let mut train = false;
        // Whether the reading is a BleepLoad or Dinaload sub-block inside its group.
        let mut sub_block = false;
        // What the SpeedLock parts read so far say of the next: the table Block 1 carries, and the
        // count a clicking part's bursts hold and the marker it compares, where its check held.
        let ahead = speedlock::ahead(&out.blocks, &out.findings, &behind);
        let mut found = loop {
            // What BleepLoad's loader asks of the next sub-block, where it is in force and its walk
            // goes on. The ROM reads as a header in front asked, if one did: a loader's ask is not
            // the ROM's.
            let ask = (loader == Loader::Bleepload).then(|| bleepload::asks(&out.blocks)).flatten();
            let asked = expected;
            let rom = next_block(pulses, search, asked, &ROM, cancel);
            let recognised = loaders == Loaders::Recognised;
            // A part's ask: the length of its first block of data, whether the part is whole, and the
            // scheme of its bits.
            let part_ask = |t: &Reading, whole: bool, scheme: &Scheme| Ask {
                len: t.image().map_or(0, <[u8]>::len),
                whole,
                scheme: *scheme,
            };
            let found = match loader {
                Loader::Rom => {
                    let (found, part) = rom_in_force(pulses, search, rom, asked, recognised, cancel, &ahead);
                    train = part;
                    found
                }
                Loader::SpeedLock => {
                    let part = own_reading(pulses, search, Loader::SpeedLock, cancel, &ahead);
                    // SpeedLock's reader is no scheme, and a release's code loads more than its parts:
                    // the turbo blocks behind them (a 128K release's levels) are read by timings
                    // measured from them where the ROM's lock and bytes come before any part's.
                    let measured = rom
                        .as_ref()
                        .filter(|b| measurable(b, asked))
                        .filter(|b| part.as_ref().is_none_or(|p| bytes_from(b) <= p.lock))
                        .and_then(|b| measured_reading(pulses, b, search, cancel));
                    by_loader(pulses, rom, measured.or(part), asked, None)
                }
                Loader::Bleepload => {
                    let own =
                        next_block(pulses, search, ask.as_ref().map(bleepload::Ask::len), &BLEEPLOAD, cancel);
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
                    let found =
                        by_loader(pulses, rom, own.map(|b| bleepload_reading(b, ask.as_ref())), asked, asks);
                    // Inside its group only where the loader's reading prevailed: a ROM block in an
                    // asked sub-block's place stands behind the group's end.
                    sub_block =
                        ask.is_some() && found.as_ref().is_some_and(|r| read_by(r, Loader::Bleepload));
                    found
                }
                Loader::Zeta => {
                    let ask = zeta::asks(&out.blocks, loaders == Loaders::Only(Loader::Zeta));
                    let part = ask.as_ref().and_then(|a| zeta::part(pulses, search, a, cancel));
                    // Where the routine reads no part at the pilot (its flag is not the routine's: a
                    // later side's own blocks, or a Block 2 whose flag misread) the pilot is read by
                    // the row, as the pilots behind a part are.
                    match part {
                        Some((t, whole)) => {
                            let ask = part_ask(&t, whole, &zeta::ZETA_DATA);
                            by_loader(pulses, rom, Some(t), asked, Some(ask))
                        }
                        None => by_loader(
                            pulses,
                            rom,
                            own_reading(pulses, search, Loader::Zeta, cancel, &ahead),
                            asked,
                            None,
                        ),
                    }
                }
                Loader::Softlock => {
                    let ask = softlock::asks(&out.blocks, loaders == Loaders::Only(Loader::Softlock));
                    let part = ask.as_ref().and_then(|a| softlock::part(pulses, search, a, cancel));
                    // Where the copy loads no stream at the pilot (its first block's bytes at 5B00
                    // are not the walk) the pilot is read by the row, as the pilots behind a part are.
                    match part {
                        Some((t, whole)) => {
                            let ask = part_ask(&t, whole, &t.scheme);
                            by_loader(pulses, rom, Some(t), asked, Some(ask))
                        }
                        None => by_loader(
                            pulses,
                            rom,
                            own_reading(pulses, search, Loader::Softlock, cancel, &ahead),
                            asked,
                            None,
                        ),
                    }
                }
                Loader::Biturbo => match biturbo::asks(&out.blocks) {
                    // Behind a part the menu's blocks are the ROM's or measured, as the ROM in
                    // force reads them, and the next part header names the loader again; under
                    // the forced pick the rows read them, and so they do behind a part cut short
                    // at a block, whose blocks behind are still the routine's saver's.
                    None if recognised && !biturbo::cut(&out.blocks) => {
                        let (found, part) = rom_in_force(pulses, search, rom, asked, true, cancel, &ahead);
                        train = part;
                        found
                    }
                    None => {
                        let own = own_reading(pulses, search, Loader::Biturbo, cancel, &ahead);
                        by_loader(pulses, rom, own, asked, None)
                    }
                    // BITURBO II's bits lie just past the ROM's threshold, so the ROM reads a clean
                    // block of its byte for byte and proves it; the call's is the loader's all the
                    // same, by its timing.
                    Some(call) => {
                        let own = next_block(pulses, search, Some(call.len()), call.scheme(), cancel)
                            .map(|b| as_saved(pulses, search, b, call.scheme(), cancel));
                        let ask = own.as_ref().map(|b| Ask::of(call.len(), b, call.scheme()));
                        by_loader(pulses, rom, own.map(|b| biturbo_reading(b, &call)), asked, ask)
                    }
                },
                Loader::Edge => match edge::asks(&out.blocks) {
                    // Behind the table's last block the game loads through the ROM: the ROM in
                    // force reads what follows under the default, the row under the forced pick
                    // and behind a part cut short at a block, whose blocks behind are still the
                    // routine's saver's.
                    None if recognised && !edge::cut(&out.blocks) => {
                        let (found, part) = rom_in_force(pulses, search, rom, asked, true, cancel, &ahead);
                        train = part;
                        found
                    }
                    None => {
                        let own = own_reading(pulses, search, Loader::Edge, cancel, &ahead);
                        by_loader(pulses, rom, own, asked, None)
                    }
                    // The ROM reads every pair of the block as a 0 bit, bytes of 0x00 that prove
                    // nothing; the entry's is the loader's at the same pilot.
                    Some(len) => {
                        let own = next_block(pulses, search, Some(len), &EDGE, cancel);
                        let ask = own.as_ref().map(|b| Ask::of(len, b, &EDGE));
                        by_loader(pulses, rom, own.map(|b| edge_reading(b, len)), asked, ask)
                    }
                },
                Loader::Dinaload => {
                    let stream = dinaload::in_force(&out.blocks);
                    // The sub-block at the length the loader block asks; with no loader block in
                    // the recording (a second side under the forced pick) each pilot read to where
                    // its bits stop, as the row reads it, grouped all the same.
                    let found = match stream {
                        Some(s) => {
                            let own = dinaload::next_sub_block(pulses, search, s.len, cancel);
                            let ask =
                                own.as_ref().map(|&(_, whole)| Ask { len: s.len, whole, scheme: DINALOAD });
                            let own = own.map(|(b, whole)| dinaload_reading(b, s, whole, &out.blocks));
                            by_loader(pulses, rom, own, asked, ask)
                        }
                        None => {
                            let own = own_reading(pulses, search, Loader::Dinaload, cancel, &ahead)
                                .map(|r| grouped(r, dinaload::GROUPS[0], &out.blocks));
                            by_loader(pulses, rom, own, asked, None)
                        }
                    };
                    sub_block = found.as_ref().is_some_and(|r| read_by(r, Loader::Dinaload));
                    found
                }
                l => by_loader(pulses, rom, own_reading(pulses, search, l, cancel, &ahead), asked, None),
            };
            // A standard block holds at most `STANDARD_MOST` bytes, so a reading of more by the
            // ROM's loop, such as one through SpeedLock's mid-syncs, is no block: its signal
            // stays raw and the search goes on behind it.
            match found {
                Some(r) if r.blocks.iter().any(|(b, _)| oversize(b)) => search = r.bits_end.max(search + 1),
                found => break found,
            }
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(DecodeError::Cancelled);
        }
        let segment_end = found.as_ref().map_or(pulses.len(), Reading::start);
        let mut segment: Vec<Pulse> = pulses[pos..segment_end].to_vec();
        if let (Some(r), Some(last)) = (found.as_mut(), segment.last_mut()) {
            // After a pause the level is low and a pilot's first half rises from it with no edge
            // of its own: it ends the segment's last pulse when that pulse is longer than any the
            // loader takes as pilot, though it is still one of the pilot's pulses, as the saver counted them.
            if last.tstates > r.scheme.pilot_pulse_most() {
                last.tstates -= r.pilot_half;
                r.add_pilot_pulse();
            }
        }
        let keep = bits_end.clamp(pos, segment_end) - pos;
        let stage =
            found.as_ref().and_then(|r| r.stage).map_or(0, |s| segment_end - s.clamp(pos, segment_end));
        let collapsed = settle(&mut out, &segment, keep, stage, cut, at(segment_end), grid_hz);
        if pos == 0 {
            out.collapsed_ends[0] = collapsed;
        }
        let Some(reading) = found else {
            if pos > 0 {
                out.collapsed_ends[1] = collapsed;
            }
            break;
        };
        // A BleepLoad group its walk broke off inside, or a Dinaload group, ends where what follows
        // is no sub-block of it, so that every group start has its end.
        if !sub_block && (bleepload::open_group(&out.blocks) || dinaload::open_group(&out.blocks)) {
            out.blocks.push(Block::new(Body::GroupEnd));
            let here = at(reading.start());
            out.extents.push(Extent { start: here, end: here, signal_end: here });
        }

        let index = out.blocks.len();
        for mut f in reading.findings {
            if let Some(block) = f.block_mut() {
                *block += index;
            }
            out.findings.push(f);
        }
        cut = reading.cut;
        expected = reading.asks;
        if train {
            loader = Loader::SpeedLock;
            out.findings.push(Finding::Loader { block: index, loader, signature: Signature::SpeedLockTrain });
        }
        // The tape names what loads it: a loader's signature in a standard block that checks out
        // puts that loader in force, and a ROM header says the ROM is loading again.
        if let (Loaders::Recognised, Some((Body::Standard { data, .. }, _))) =
            (loaders, reading.blocks.first())
        {
            let proof = out.proof_of(index, proof::of(data));
            match recognise(data).filter(|_| proof >= Proof::Checksum) {
                Some(signature) => {
                    loader = signature.loader();
                    out.findings.push(Finding::Loader { block: index, loader, signature });
                }
                None if proof == Proof::Header => loader = Loader::Rom,
                None => {}
            }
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
    if bleepload::open_group(&out.blocks) || dinaload::open_group(&out.blocks) {
        out.blocks.push(Block::new(Body::GroupEnd));
        let here = at(pulses.len());
        out.extents.push(Extent { start: here, end: here, signal_end: here });
    }
    speedlock::name_parts(&mut out.blocks, &out.findings);
    if out.blocks.is_empty() {
        // The whole recording is the lead-in, and there is no first block for it to lead into.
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
    progress(Progress {
        pulses_read: pulses.len(),
        pulses: pulses.len(),
        blocks: out.blocks.len(),
        done: to,
    });
    Ok(out)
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
    /// The first pulse of the tone the lock locked on ([`RawBlock::lock`]).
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
    /// Whether the bits stopped short of the block's end ([`Loss::Rest`]).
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
        findings.push(Finding::ShortLeader { block: 0 });
    }
    if b.asymmetric > 0 {
        findings.push(Finding::Asymmetric { block: 0, bits: b.asymmetric });
    }
    if !b.near.is_empty() {
        findings.push(Finding::NearThreshold { block: 0, bits: b.near.clone() });
    }
    if b.drag {
        findings.push(Finding::Drag { block: 0 });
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
    if let Some(lost) = &b.lost {
        findings.push(Finding::Dropout { block: 0, from: lost.start, bits: lost.len() });
    }
    Reading {
        scheme: ROM,
        findings,
        lock: b.lock,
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
/// the ROM's checksum, the whole bytes say whether it holds ([`Finding::ReadBy`]). Where the block
/// was read on behind a gap to the length its loader asked ([`RawBlock::lost`]), the gap is said
/// ([`Finding::Dropout`]) and the check cannot hold: the gap's bits are 0s never read.
fn turbo_reading(b: RawBlock, loader: Loader, scheme: &Scheme) -> Reading {
    let mut findings = how_read(&b);
    let whole = &b.data[..b.data.len() - usize::from(b.used_bits < 8)];
    let checked = scheme.checksum.then(|| b.lost.is_none() && proof::of(whole) != Proof::None);
    findings.push(Finding::ReadBy { block: 0, loader, checked });
    if checked == Some(false) {
        findings.push(Finding::BadChecksum { block: 0 });
    }
    if let Some(lost) = &b.lost {
        findings.push(Finding::Dropout { block: 0, from: lost.start, bits: lost.len() });
    }
    Reading {
        scheme: *scheme,
        findings,
        lock: b.lock,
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
/// ([`Loss::Rest`]).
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
    search: usize,
    rom: Option<RawBlock>,
    asked: Option<usize>,
    recognised: bool,
    cancel: &AtomicBool,
    ahead: &speedlock::Ahead,
) -> (Option<Reading>, bool) {
    let until = rom.as_ref().map_or(pulses.len(), bytes_from);
    let part = recognised
        .then(|| speedlock::part(pulses, search, until, true, cancel, ahead))
        .flatten()
        .filter(|p| rom.as_ref().is_none_or(|r| p.lock < r.lock || !rom_over_part(r, asked)));
    if part.is_some() {
        return (part, true);
    }
    let measured = rom
        .as_ref()
        .filter(|b| recognised && measurable(b, asked))
        .and_then(|b| measured_reading(pulses, b, search, cancel));
    (by_loader(pulses, rom, measured, asked, None), false)
}

/// Dinaload's reading `b` of a sub-block its loader block asked for (`stream`), `whole` at the
/// length asked or cut by the recording's end: a turbo block at the ROM's timings
/// ([`turbo_reading`]) with the parity's verdict, in its group ([`grouped`]). A sub-block cut by
/// the recording's end stopped short ([`Loss::Rest`]).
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
/// is the tape's shorter block, written as read, and stopped short ([`Loss::Rest`]): the part
/// ends with it.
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
            if on.lock == b.lock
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
/// ([`Loss::Rest`]): the part ends with it.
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
/// T-state under it, as [`Loader::block_at`] writes a scheme's, the pilot's pulses as counted and
/// the bits of its last byte as read. Nothing says it stopped short or asks for the next. Each
/// scheme of every loader but the ROM's and SpeedLock's, whose reader is no scheme, then reads the
/// same pilot, and the first to read the same bytes is named ([`Finding::Measured`]).
fn measured_reading(pulses: &[Pulse], b: &RawBlock, search: usize, cancel: &AtomicBool) -> Option<Reading> {
    let m = measure(pulses, b)?;
    let scheme = m.scheme();
    // The timings are `b`'s, so only a reading of `b`'s pilot is written at them: the scheme's leader
    // is the ROM's, and locks on that pilot where the ROM's did, a pulse either way under hiss. A
    // lock in front, on a short leader the ROM's passed over, is another block's, and the pilot
    // measured is then read from the ROM's lock.
    let on_pilot = |r: &RawBlock| (b.tone..bytes_from(b)).contains(&r.lock) && !r.short_leader;
    let (from, read) = [search, b.lock].into_iter().find_map(|from| {
        next_block(pulses, from, None, &scheme, cancel).filter(on_pilot).map(|r| (from, r))
    })?;
    let alike = |o: &RawBlock| o.lock == read.lock && o.data == read.data && o.used_bits == read.used_bits;
    let matches =
        Loader::ALL.into_iter().filter(|l| !matches!(l, Loader::Rom | Loader::SpeedLock)).find(|l| {
            l.schemes().iter().any(|s| next_block(pulses, from, None, s, cancel).is_some_and(|o| alike(&o)))
        });
    let mut findings = how_read(&read);
    findings.push(Finding::Measured { block: 0, matches });
    let t = |x: f64| x as u16;
    let signal = read.tone..read.end;
    let bits_from = bytes_from(&read);
    let body = Body::Turbo {
        pilot: t(m.pilot),
        sync1: t(m.sync1),
        sync2: t(m.sync2),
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
        lock: read.lock,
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
        return speedlock::part(pulses, from, pulses.len(), false, cancel, ahead);
    }
    // A scheme misreads another's bits as 0s where its windows hold both of the other's pairs under
    // its threshold (Power-Load's slow scheme in the fast one's bits) or runs out at the other's first
    // 1 bit where its loop is shorter (the fast scheme in the slow one's): not the length its saver writes.
    let off = |b: &RawBlock, scheme: &Scheme| {
        let (sum, count) = bit_pairs(pulses, b);
        let saved = 2.0 * b.pilot_half / scheme.pilot * (count[1] * scheme.one + count[0] * scheme.zero);
        ((sum[0] + sum[1]) / saved).ln().abs()
    };
    let rank = |(b, scheme): &(RawBlock, &Scheme)| (std::cmp::Reverse(b.lock), -off(b, scheme));
    loader
        .schemes()
        .iter()
        .filter_map(|scheme| next_block(pulses, from, None, scheme, cancel).map(|b| (b, scheme)))
        .reduce(|a, b| if rank(&b) > rank(&a) { b } else { a })
        .map(|(b, scheme)| turbo_reading(b, loader, scheme))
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

/// `t` with the bits of a gap its first block of data was read on behind ([`Finding::Dropout`])
/// taken from `rom`, the ROM's reading of the same pulses, where `rom` holds the same bytes outside
/// the gap; its check then said again ([`Finding::ReadBy`], [`Finding::BadChecksum`]) and the gap
/// no longer said. As it is otherwise.
fn filled(mut t: Reading, rom: &[u8]) -> Reading {
    let Some(i) = t.blocks.iter().position(|(body, _)| proof::image_of(body).is_some()) else { return t };
    let Some((from, bits)) = t.findings.iter().find_map(|f| match f {
        Finding::Dropout { block, from, bits } if *block == i => Some((*from, *bits)),
        _ => None,
    }) else {
        return t;
    };
    let checksum = t.scheme.checksum;
    let (Body::Turbo { data, used_bits: 8, .. } | Body::PureData { data, used_bits: 8, .. }) =
        &mut t.blocks[i].0
    else {
        return t;
    };
    let gap = from / 8..(from + bits).div_ceil(8);
    let outside = |k: usize| !gap.contains(&k);
    if rom.len() < data.len() || (0..data.len()).filter(|&k| outside(k)).any(|k| rom[k] != data[k]) {
        return t;
    }
    let n = data.len();
    data.copy_from_slice(&rom[..n]);
    let holds = proof::of(data) != Proof::None;
    t.findings.retain(
        |f| !matches!(f, Finding::Dropout { block, .. } | Finding::BadChecksum { block } if *block == i),
    );
    for f in &mut t.findings {
        if let Finding::ReadBy { block, checked, .. } = f {
            if *block == i && checksum {
                *checked = Some(holds);
            }
        }
    }
    if checksum && !holds {
        t.findings.push(Finding::BadChecksum { block: i });
    }
    t
}

/// Of the ROM's reading `rom`, read where a header in front asked for `expected` bytes, and the
/// loader in force's reading `own` of the pulses from one place, the one that prevails; `ask` what
/// the loader's code asked of the pilot, where it asked.
///
/// One order for every loader, whose facts are its inputs:
///
/// 0. A ROM reading no standard block holds never prevails over another.
/// 1. At different pilots the earlier prevails: the loader's where its bits begin at or before the
///    ROM's lock, the ROM's where its bytes begin at or before the loader's lock. A lock on the
///    same tone that counts fewer leader pairs, or that a click broke the ROM's leader in front
///    of, is the same pilot.
/// 2. A header the ROM honours, or a block answering the ROM header in front ([`Proof::Answer`]),
///    is the ROM's: the ROM is what loads it.
/// 3. A part whose check holds ([`checked_part`]) is the loader's.
/// 4. A block the loader's code asked for, read whole, is the loader's, unless its saver is not the
///    loader's and the ROM's reading proves itself with its bits the ROM's saver's or, the two
///    savers writing the same bits, longer than the ask; or the loader's reading proves nothing by
///    its check and the ROM's, longer, ends as a block ends.
/// 5. One cut short of the ask is the loader's, its part ending with it, unless the ROM's reading
///    proves itself and its saver is not the loader's, or the ROM reads the scheme's bits to the
///    same bytes and its reading runs on past the cut.
/// 6. Where nothing asked, the timing decides where both read the same bytes (`saved_by`, or a
///    loader's whole lock on fewer leader pairs than the ROM's short leader); otherwise the ROM's
///    prevails where its bytes prove themselves past chance ([`Proof::Verified`]), which a turbo
///    loader's never do, are the loader's very bytes under a checksum that holds, or read on past
///    where the loader's bits ran out. Otherwise the loader's prevails, since it is what is
///    loading the tape.
fn by_loader(
    pulses: &[Pulse],
    rom: Option<RawBlock>,
    own: Option<Reading>,
    expected: Option<usize>,
    ask: Option<Ask>,
) -> Option<Reading> {
    let rom = rom.filter(|r| r.data.len() <= STANDARD_MOST || own.is_none());
    let (r, t) = match (rom, own) {
        (None, None) => return None,
        (Some(r), None) => return Some(rom_reading(r, expected)),
        (None, Some(t)) => return Some(t),
        (Some(r), Some(t)) => (r, t),
    };
    if t.lock < r.lock && t.bits_from <= r.lock {
        return Some(t);
    }
    // A lock inside the ROM's leader is the same pilot: a tone running straight into the pilot, as a
    // decryption stage can, is leader to the ROM's loop, whose window is wider than the pilot's own.
    if r.lock < t.lock && bytes_from(&r) <= t.lock {
        return Some(rom_reading(r, expected));
    }
    let proof = rom_proof(&r, expected);
    // A header the ROM honours, as Alkatraz's and Excelerator's program headers, named with control
    // codes, are.
    let honoured = r.used_bits == 8 && proof::asks(&r.data).is_some();
    if honoured || proof >= Proof::Answer {
        return Some(rom_reading(r, expected));
    }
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
            // A block its saver wrote longer than the code asks is the loader's by its timing; one
            // written at the ROM's timings, or by a saver writing the ROM's bits, is the ROM's where
            // it proves itself past the ask (a standard block the game loads in the ask's place),
            // or where it runs on as a block does over a reading at the ask whose check fails. The
            // timing says whose saver wrote the bits only where the ROM reads them to the same bytes:
            // its reading of a faster scheme's bits is 0s, whose lengths say nothing.
            let ends = r.lost.is_none() && !r.short;
            saver != Saver::Loader
                && (proves && (saver == Saver::Rom || longer)
                    || own_proof(&t) < Proof::Checksum && longer && ends && rom_reads(&ask.scheme))
        } else {
            // Where the ROM reads the scheme's bits to the same bytes its reading keeps the cut
            // reading's bytes and the bits behind; where it does not, it reads 0s.
            proves && saver != Saver::Loader || rom_reads(&ask.scheme) && runs_on()
        };
        if roms {
            return Some(rom_reading(r, expected));
        }
        // A whole reading read on behind a gap the loader's loop timed out on, where the ROM's loop,
        // whose timeout is longer, read on through it: where the ROM reads the scheme's bits to the
        // same bytes, proves its reading, and reads the loader's bytes outside the gap, the gap's
        // bits are the ROM's.
        if ask.whole && proves && rom_reads(&ask.scheme) {
            return Some(filled(t, &r.data));
        }
        return Some(t);
    }
    // The loader read its very bytes, more than one value, under a checksum that holds, as
    // Injectaload's windows, which hold the ROM's pairs, do.
    let alike = proof > Proof::None && !repeated && t.image().is_some_and(|d| d.starts_with(&r.data));
    // A measured scheme (`measured_reading`) is fitted to the bits it reads, so the timing does not
    // tell its saver from the ROM's: where the ROM reads a block past chance, as it can where the
    // measured 1 bits lie over the bottom of its band, the block is the ROM's.
    if measured && proof >= Proof::Verified {
        return Some(rom_reading(r, expected));
    }
    // Where both read the same bytes the timing decides: the loader's saver's lengths, or a loader
    // whose lock checks fewer leader pairs than the ROM's, as BleepLoad's does, locked whole where
    // the ROM's reading stands behind a short leader: the ROM's `LD-LEADER` would not have locked
    // there, so the ROM is not what loads the block.
    let fewer = r.short_leader && t.scheme.leader_pairs < LEADER_PAIRS && whole_lock(&t);
    if alike && (fewer || saved_by(pulses, &r, &t.scheme)) {
        return Some(t);
    }
    // Bits read on past where the loader's ran out (Alkatraz's run out at a ROM block's first 1 bit)
    // are the ROM's unless they are repeated or run into a pilot.
    if proof >= Proof::Verified || alike || runs_on() {
        Some(rom_reading(r, expected))
    } else {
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
/// bytes: a last byte filled out with 0s proves nothing ([`proof::filled_out`]), nor do a gap's
/// bits ([`RawBlock::lost`]).
fn rom_proof(r: &RawBlock, expected: Option<usize>) -> Proof {
    let proof = match expected {
        Some(n) => proof::answering(&r.data, n),
        None => proof::of(&r.data),
    };
    if r.used_bits < 8 || r.lost.is_some() {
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
fn rom_over_part(r: &RawBlock, expected: Option<usize>) -> bool {
    let honoured = r.used_bits == 8 && proof::asks(&r.data).is_some();
    rom_proof(r, expected) >= Proof::Answer || honoured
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

/// Places `segment`, which ends at `end`, after the blocks read so far. A pause-shaped segment is
/// the last block's pause; any other is sorted, its first `keep` pulses kept as signal. A gap too
/// short to round to a millisecond is kept with the signal beside it, since a pause of 0 ms is no
/// pause; with none beside it, it is no block either, and goes into the pause in front as a gap.
/// Before any block, a gap is the lead-in, left out and reported. How many pulses went into
/// gaps that are not a plain pause.
///
/// A gap that holds a block that did not read says so ([`Finding::Lost`]): a pilot tone with
/// signal behind it, or, `cut` where the block in front stopped short of its end, signal from
/// where it stopped on, `BYTE_PULSES` pulses of it with no gap among them; a block's pause
/// opens with its 1 ms level and then a gap. Its last `stage` pulses, a decryption stage, stay signal.
fn settle(
    out: &mut Decoded,
    segment: &[Pulse],
    keep: usize,
    stage: usize,
    cut: bool,
    end: f64,
    grid_hz: u32,
) -> usize {
    let at = |k: usize| segment.get(k).map_or(end, |p| p.start);
    let length = |r: &std::ops::Range<usize>| segment[r.clone()].iter().map(|p| p.tstates).sum::<f64>();
    let opening = PAUSE_OPENING + f64::from(TSTATES_PER_SEC) / f64::from(grid_hz);
    // A pause as a player leaves it: nothing, one level, or the 1 ms opening and the rest. The
    // opening level may be up to one sample of the grid longer than 1 ms.
    let pause_shaped = |p: &[Pulse]| match p {
        [] | [_] => true,
        [a, _] => a.tstates <= opening,
        _ => false,
    };
    if keep == 0 && pause_shaped(segment) {
        add_pause(out, segment.iter().map(|p| p.tstates).sum(), at(0), end, 0);
        return 0;
    }
    let mut collapsed = 0;
    let mut parts: Vec<Part> = Vec::new();
    let sorted = sort(segment, keep, stage);
    let signal_at = |i: Option<usize>| matches!(i.and_then(|i| sorted.get(i)), Some(Part::Signal(_)));
    for (i, part) in sorted.iter().enumerate() {
        let part = match part {
            Part::Gap(r) if ms(length(r)) == 0 && (signal_at(i.checked_sub(1)) || signal_at(Some(i + 1))) => {
                Part::Signal(r.clone())
            }
            part => part.clone(),
        };
        match (parts.last_mut(), part) {
            (Some(Part::Signal(r)), Part::Signal(n)) => r.end = n.end,
            (_, part) => parts.push(part),
        }
    }
    for part in parts {
        match part {
            Part::Gap(r) => {
                let gap = &segment[r.clone()];
                let pulses = if pause_shaped(gap) { 0 } else { r.len() };
                let held = add_pause(out, length(&r), at(r.start), at(r.end), pulses);
                if pulses == 0 {
                    continue;
                }
                collapsed += pulses;
                let rest =
                    cut && r.start == 0 && gap.get(..BYTE_PULSES).is_some_and(|p| p.iter().all(signal));
                let pilot = rom_pilot(gap);
                let lost = if rest {
                    Some(Loss::Rest)
                } else if pilot.is_none() && speedlock::heard(gap) {
                    Some(Loss::Train)
                } else {
                    pilot.clone().filter(|p| burst_behind(gap, p.clone())).map(|_| Loss::Pilot)
                };
                match (lost, held) {
                    (Some(what), block) => out.findings.push(Finding::Lost { block, pulses, what }),
                    (None, Some(block)) => {
                        out.findings.push(Finding::Collapsed { block, pulses, pilot: pilot.is_some() })
                    }
                    (None, None) => {}
                }
            }
            Part::Signal(r) => {
                // Raw signal holds what some loader can read: a burst shaped like a block, or a
                // block's overrun past its header's length, whole bytes of it. A gap too short
                // for a millisecond goes in only beside one of those.
                debug_assert!(
                    (r.start < keep && keep >= BYTE_PULSES)
                        || r.end + stage > segment.len()
                        || block_shaped(&segment[r.clone()]),
                    "raw signal of {} pulses holds no block, {keep} kept",
                    r.len()
                );
                if let Some(block) = raw_signal(&segment[r.clone()], grid_hz) {
                    out.findings.push(Finding::RawSignal { block: out.blocks.len() });
                    if r.start == 0 && keep > 0 {
                        out.findings.push(Finding::Overrun { block: out.blocks.len() });
                    }
                    if speedlock::heard(&segment[r.clone()]) {
                        let lost = Finding::Lost {
                            block: Some(out.blocks.len()),
                            pulses: r.len(),
                            what: Loss::Train,
                        };
                        out.findings.push(lost);
                    }
                    out.blocks.push(block);
                    out.extents.push(Extent { start: at(r.start), end: at(r.end), signal_end: at(r.end) });
                }
            }
        }
    }
    collapsed
}

/// `t` T-states in milliseconds, rounded half to even.
pub(crate) fn ms(t: f64) -> u64 {
    (t / MS).round_ties_even() as u64
}

/// Adds a pause of `t` T-states, from `start` to `end`, to the last block, and past what its field
/// holds as Pause blocks; the block it starts in, if any. Before any block it is the lead-in,
/// which holds `pulses` that are not a plain pause. A group's end plays no pause: the pause goes
/// on the last block of the group, inside it.
fn add_pause(out: &mut Decoded, t: f64, start: f64, end: f64, pulses: usize) -> Option<usize> {
    let mut ms = ms(t);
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
