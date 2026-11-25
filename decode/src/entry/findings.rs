// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! What a decode says of its blocks and of the recording: where each block lies ([`Extent`]), and
//! each thing found ([`Finding`]), with whether it is a problem and what it says in words.

use crate::loaders::{Loader, Signature};
use crate::readers::Channel;
use crate::waveform::edges;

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
    /// A pilot tone the ROM locks on, and signal behind it (`fallback::burst_behind`). Behind a
    /// block that was read they are kept as raw signal, as they were heard, and the finding
    /// names that raw block; before the first block they are left out with the lead-in.
    Pilot,
    /// The rest of the block in front, whose bits stopped short of its end: shorter than its
    /// header asked for, inside a byte, or with no header and its checksum wrong, and signal
    /// behind it.
    Rest,
    /// A SpeedLock train, clicking or a composite lead-in and its tones, with its marker whole and
    /// no part read behind it (`speedlock::heard`).
    Train,
    /// Bits of a block, pairs its bit loop reads as bits and no pilot a Spectrum locks on in front
    /// (`fallback::bits_in`), kept as raw signal: `rest` where they lie right behind a block that
    /// stopped short of its end, as [`Loss::Rest`] would be, and are its rest.
    Bits { rest: bool },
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
    /// the block that holds them ([`Loss::Rest`]), or before the first block left out with the
    /// lead-in (`None`); or raw signal holding a block that did not read, the block itself: a
    /// pilot with signal behind it ([`Loss::Pilot`]), a SpeedLock part ([`Loss::Train`]) or the
    /// bits of a block ([`Loss::Bits`]).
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
    /// ([`proof::filled_out`](crate::proof::filled_out)).
    PartialFinalByte { block: usize, used_bits: u8, completes: bool },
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
    /// The sync pair had merged into a half-wave beside it, or lay past the ROM's window, and the
    /// block was read where its bits are ([`crate::framing::DECIDE`]).
    MergedSync { block: usize },
    /// The block was read again by a slicer that follows the signal's level down through a
    /// dropout, where the first read stopped ([`edges::Slicer::Fade`]).
    FadeSlicer { block: usize },
    /// The pilot tone in front held fewer pairs than the ROM locks on, and the block stands on
    /// its own proof ([`crate::framing::SHORT_LEADER_PAIRS`]). `checksum`: whether the block's
    /// proof says its checksum holds, as it stands once the decode is done (`say_checksums`).
    ShortLeader { block: usize, checksum: bool },
    /// The raw signal is the overrun of the block in front: the bits it reads past the length it
    /// was asked for ([`crate::framing::RawBlock::bits_end`]).
    Overrun { block: usize },
    /// `bits` of the block were read from two half-waves that differ as no saver writes a bit's
    /// ([`crate::framing::Scheme::asymmetric_halves`]) or sum to more than any bit
    /// ([`crate::framing::Scheme::merged_pair_least`]): where the signal lost a lobe and three
    /// half-waves merged into one, or where one kind of edge runs late; read by their sum, as the
    /// ROM reads them. A reading of the block through fewer ranks above it
    /// ([`crate::combine::merge`]). `disputed` where one such pair holds a lost lobe
    /// (`Bits::lobe` in [`crate::framing`]) and the block read with it as its two bits is other
    /// bytes whose checksum holds too: one of the two readings holds it by chance, and the block
    /// proves nothing ([`proof::disputed`](crate::proof::disputed)).
    Asymmetric { block: usize, bits: usize, disputed: bool },
    /// `bits` of the block, counted from its first byte's top bit, were read from a pair within
    /// the noise's reach of the threshold between a 0 and a 1 (`Bits::one` in
    /// [`crate::framing`]), where no bit a saver writes lies: read as the pair falls, each as
    /// likely the other bit. Two of them wrong in one bit of two bytes leave the checksum
    /// holding. Where two readings of the block that prove as much differ only in bits one of
    /// them read so near and the other clear, the other's is the tape's
    /// ([`crate::combine::merge`]). `disputed` where another reading of the block that ranks as
    /// this one, or as high or higher where it is asked only what it disputes
    /// ([`crate::combine::dispute`]), is other bytes whose checksum holds too, some of the bits they
    /// differ in among these: the block proves nothing ([`proof::disputed`](crate::proof::disputed)).
    NearThreshold { block: usize, bits: Vec<u32>, disputed: bool },
    /// No edge was cut inside a half-wave as long as three: a lobe the signal lost, or one under
    /// the slicing level, had merged a whole bit into the half-wave beside it, which a loader's
    /// bit loop that hears one half-wave there reads as one, a bit short; that half-wave was read
    /// as the three it held (`Bits::lobe` in [`crate::framing`], and
    /// [`crate::loaders::speedlock`] for its parts). `checksum` says whether the block's checksum,
    /// or its loader's own check, then holds: a block whose scheme has one stands so read only
    /// where it does, and one whose scheme has none is as read. `disputed` where a half-wave read
    /// so as a 0 and a 1 lasts as long as three 0 bits that lost two lobes, and the block read with
    /// it as those is other bytes whose checksum holds too: the block proves nothing
    /// ([`proof::disputed`](crate::proof::disputed)).
    LostLobe { block: usize, checksum: bool, disputed: bool },
    /// The block was read through the band-pass filter the apps offer, which proves it more
    /// surely than the signal as it is ([`tape_band`](super::tape_band)).
    BandPass { block: usize },
    /// The signal as it is reads no block, and the decode through the band-pass filter, which
    /// does, is kept whole ([`tape_band`](super::tape_band)).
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
            | Finding::MergedSync { block }
            | Finding::FromChannel { block, .. }
            | Finding::FromBaseline { block, .. }
            | Finding::FadeSlicer { block }
            | Finding::ShortLeader { block, .. }
            | Finding::Overrun { block }
            | Finding::Asymmetric { block, .. }
            | Finding::NearThreshold { block, .. }
            | Finding::LostLobe { block, .. }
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
            | Finding::Lost { .. } => true,
            Finding::Asymmetric { disputed, .. }
            | Finding::NearThreshold { disputed, .. }
            | Finding::LostLobe { disputed, .. } => *disputed,
            Finding::NoBlock { pilot, .. } => *pilot != PilotHeard::None,
            Finding::RawSignal { .. }
            | Finding::Collapsed { .. }
            | Finding::LeadIn { .. }
            | Finding::Channel { .. }
            | Finding::TrackedBaseline
            | Finding::FromChannel { .. }
            | Finding::FromBaseline { .. }
            | Finding::FadeSlicer { .. }
            | Finding::ShortLeader { .. }
            | Finding::Overrun { .. }
            | Finding::StrayZero { .. }
            | Finding::MergedSync { .. }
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
                // Not "noise": a few pulses of a block's bits, under the run that says bits
                // (`fallback::bits_in`), collapse too.
                format!("The pause held {pulses} pulses that read as no block; they play as silence.")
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
                "A block that did not read: a pilot tone a Spectrum locks on, and signal behind it. Its {pulses} pulses are kept as they were heard."
            ),
            Finding::Lost { pulses, what: Loss::Bits { rest: true }, .. } => format!(
                "The rest of the block in front, which stops short of its end: {pulses} pulses that read as bits. They are kept as they were heard."
            ),
            Finding::Lost { pulses, what: Loss::Bits { rest: false }, .. } => format!(
                "Bits of a block that did not read: {pulses} pulses that read as bits, with no pilot tone in front of them that a Spectrum locks on. They are kept as they were heard."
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
            Finding::TrackedBaseline => {
                "Read about the signal's own baseline, which wanders off zero: it reads more.".into()
            }
            Finding::PartialFinalByte { used_bits, completes, .. } => format!(
                "The last byte holds only {used_bits} bit{} read from the tape; the rest are 0{}",
                if used_bits == 1 { "" } else { "s" },
                if completes { ", and they make the checksum hold: it proves nothing here." } else { "." }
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
            Finding::Asymmetric { bits, disputed, .. } => format!(
                "{bits} of its bits {} read from two half-waves no saver writes as a bit, which differ too far or sum to more than any bit: the signal lost a lobe there, or one kind of edge runs late. Read as a Spectrum reads them.{}",
                if bits == 1 { "is" } else { "are" },
                if disputed {
                    " Read with the lost lobe as the two bits it holds, the block is other bytes whose checksum holds too: the checksum cannot say which is the tape's."
                } else {
                    ""
                }
            ),
            Finding::NearThreshold { ref bits, disputed, .. } => format!(
                "{} of its bits {} read from a pair of half-waves close to the length that parts a 0 from a 1, where no saved bit lies: each is read as it falls, and may be the other bit.{}",
                bits.len(),
                if bits.len() == 1 { "is" } else { "are" },
                if disputed {
                    " Read again otherwise, the block is other bytes in some of those bits, whose checksum holds too: the checksum cannot say which is the tape's."
                } else {
                    ""
                }
            ),
            Finding::LostLobe { checksum, disputed, .. } => format!(
                "No edge was found inside a half-wave as long as three: a lobe the signal lost, or one too weak to read, merged a whole bit into the half-wave beside it. That half-wave is read as the three it held{}. A Spectrum that hears one half-wave there does not load the block from this recording.{}",
                if checksum { ", and the block's check holds" } else { "" },
                if disputed {
                    " That half-wave and the one beside it last as long as three 0 bits that lost two lobes; read as those, the block is other bytes whose checksum holds too: the checksum cannot say which is the tape's."
                } else {
                    ""
                }
            ),
            Finding::BandPass { .. } => {
                "Read through a band-pass filter, which proves it more surely than the signal as it is.".into()
            }
            Finding::BandPassOnly => "Read through a band-pass filter: the signal as it is reads no block.".into(),
            Finding::ShortLeader { checksum, .. } => format!(
                "The pilot tone in front is too short for the Spectrum's ROM to load the block: cut, broken by a dropout, or shortened by a game's own loader. It was read from what is left{}.",
                if checksum { ", and its checksum holds" } else { "" }
            ),
        }
    }
}
