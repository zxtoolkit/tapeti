// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The loaders a tape loads with: the ROM's, and each custom loader whose blocks the decoder
//! reads, as a timing scheme ([`Scheme`]) and what in its BASIC loader names it.
//!
//! A tape says what is loading it. The ROM loads the first blocks, and a custom loader's BASIC
//! program carries its name or its own code; from there the loader in memory decides how the next block is
//! read. So the decoder reads standard blocks until one carries a loader's signature
//! ([`recognise`]), and then reads each pilot both ways, by that loader's scheme and by the ROM's,
//! keeping the reading that ranks higher ([`crate::entry::decode_pulses`]). A loader's blocks
//! carry no check the decoder can make, so its reading stands on itself, below any block whose
//! checksum holds ([`crate::proof::standard`]), and the ROM's reading of a loader's bits is one
//! repeated value, which proves nothing either way.

use crate::framing::{Scheme, ROM};
use tapeti_core::types::Body;

/// A loader the decoder reads blocks by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loader {
    /// The 48K ROM's `LD-BYTES`: standard blocks.
    Rom,
    /// The Alkatraz Protection System's turbo loader.
    Alkatraz,
}

impl Loader {
    /// Every loader, the ROM's first.
    pub const ALL: [Loader; 2] = [Loader::Rom, Loader::Alkatraz];

    /// The row its blocks are read by.
    pub fn scheme(self) -> &'static Scheme {
        match self {
            Loader::Rom => &ROM,
            Loader::Alkatraz => &ALKATRAZ,
        }
    }

    /// The name to ask for it by.
    pub fn name(self) -> &'static str {
        match self {
            Loader::Rom => "rom",
            Loader::Alkatraz => "alkatraz",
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
        }
    }

    /// The block a reading of `data` by this loader is written as: the ROM's a standard block,
    /// a turbo loader's a Turbo Speed block at the loader's nominal timings, with the pilot's
    /// pulses as counted and the bits of its last byte as read. 564.5 T cannot be written; 564 is
    /// what the files other decoders made carry.
    pub fn block(self, data: Vec<u8>, pilot_pulses: usize, used_bits: u8) -> Body {
        match self {
            Loader::Rom => Body::Standard { pause: 0, data },
            Loader::Alkatraz => Body::Turbo {
                pilot: 2168,
                sync1: 667,
                sync2: 735,
                zero: 564,
                one: 1129,
                pilot_len: pilot_pulses.min(usize::from(u16::MAX)) as u16,
                used_bits,
                pause: 0,
                data,
            },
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
}

impl Signature {
    /// The loader it names.
    pub fn loader(self) -> Loader {
        match self {
            Signature::Alkatraz | Signature::Alkatraz2 => Loader::Alkatraz,
        }
    }

    /// What to call it where a person reads it.
    pub fn title(self) -> &'static str {
        match self {
            Signature::Alkatraz => Loader::Alkatraz.title(),
            Signature::Alkatraz2 => "Alkatraz 2 loader",
        }
    }
}

/// The text the Alkatraz BASIC loader's program block carries, and how far into the block (its
/// flag counted) it may start: at byte 0x13 from 1986 on, at 0x1B in the protection's first
/// year, always inside the first BASIC line.
const ALKATRAZ_SIGNATURE: (&[u8], usize) = (b"ALKATRAZ PROTECTION SYSTEM", 0x40);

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
/// Alkatraz's is the text its BASIC loader prints, in the program block's first line; the same
/// text inside a game's code, far into a long block, names nothing. Alkatraz 2's loader prints
/// none, and is named by the code its first line opens with (`ALKATRAZ_2_OPENING`), which
/// nothing else carries. Timing cannot name a loader: SpeedLock 1 and 2 load Alkatraz's bit
/// timings through another loop.
pub fn recognise(data: &[u8]) -> Option<Signature> {
    let (text, within) = ALKATRAZ_SIGNATURE;
    let head = &data[..data.len().min(within + text.len())];
    if head.windows(text.len()).any(|w| w == text) {
        return Some(Signature::Alkatraz);
    }
    let (before, after) = ALKATRAZ_2_OPENING;
    let opens =
        data.starts_with(before) && data.get(before.len() + 1..).is_some_and(|d| d.starts_with(after));
    opens.then_some(Signature::Alkatraz2)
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
            Loaders::Recognised => "Recognised from the tape",
            Loaders::Only(Loader::Rom) => "ROM loader only",
            Loaders::Only(loader) => loader.title(),
        }
    }

    /// What it reads, in a sentence or two.
    pub fn about(self) -> String {
        match self {
            Loaders::Recognised => {
                "Standard blocks, read as the Spectrum's ROM reads them; from a block that names a custom \
                 loader, that loader's blocks by its own timings, until a ROM header. Alkatraz today. What \
                 neither reads is kept as raw signal."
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
