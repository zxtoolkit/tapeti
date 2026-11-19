// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! A block behind a leader that broke short of the pairs its loader checks, read all the same
//! where it proves itself.
//!
//! Such a leader is a pilot cut short in front of its sync, by a recording that starts inside it
//! or a dropout that breaks it, so its sync stands where the leader broke, or behind more of the
//! same pilot where a glitch or flutter broke it. The loader loads nothing there; the sync and
//! the bits behind are read by its loops, and the block stands on its own proof ([`block`]).

use super::{block_from, search, sync_behind, Bound, RawBlock, Scheme};
use crate::fallback::TONE_RUN;
use crate::proof::{self, Proof};
use crate::pulses::Pulse;
use std::sync::atomic::AtomicBool;
use tapeti_core::types::RomTimings;

/// The fewest pairs a leader the ROM gives up on may hold and still be locked on.
///
/// The block behind such a leader stands only where it proves itself ([`super::next_block`]). The
/// count is a tone of `TONE_RUN` pulses, the run that makes a burst block-shaped. The ROM's 256
/// pairs, and the second it waits before them, are its guard against reading noise as a block;
/// a recording that starts inside a pilot, or a dropout that breaks one, leaves fewer pairs in
/// front of the sync, and the ROM loads nothing there. Where a scheme's lock checks more pairs than
/// the floor ([`Scheme::leader_pairs`]: the ROM's 256, BleepLoad's 100, ZetaLoad's 32), its saver's
/// pilots, 65 half-waves and more, lock whole and one that breaks between the two is cut short.
/// From below, a fragment of a dozen, which no loader above the floor loads, is no tone.
pub const SHORT_LEADER_PAIRS: usize = TONE_RUN / 2;

/// The fewest leader pairs behind which a block no ROM header asks for may stand on its checksum
/// alone ([`super::next_block`]).
///
/// A game's own copy of `LD-BYTES` may cut the ROM's wait and leader count and still write ROM
/// blocks, flag `0xFF` and a checksum: one patches its leader to 100 pairs behind a block of its
/// own that sets the length, so no ROM header is there to answer. Behind fewer pairs a checksum
/// is not enough: out of blank tape a 4-byte block reads with one that holds by chance, and under
/// flutter a block reads on into the next pilot by two bytes alike, which keep it.
pub const LOADER_LEADER_PAIRS: usize = 100;

/// The block behind a leader that broke after `pairs` pairs, the unchecked pair at `start`, where
/// it holds enough of them ([`SHORT_LEADER_PAIRS`]) and the block proves itself; `None` where the
/// search goes on. Its arguments are the search's ([`super::next_block`]).
///
/// The block stands where it proves itself beyond any misreading: a ROM header in every field, or
/// the block a header in front asked for, as long and its checksum good ([`Proof::Answer`]); a
/// block on its checksum alone behind [`LOADER_LEADER_PAIRS`] pairs; or a header that the next
/// block answers, whatever its name ([`proof::between`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn block(
    pulses: &[Pulse],
    floor: usize,
    start: usize,
    pairs: usize,
    expected: Option<usize>,
    scheme: &Scheme,
    cancel: &AtomicBool,
    look_behind: bool,
) -> Option<RawBlock> {
    if pairs < SHORT_LEADER_PAIRS {
        return None;
    }
    let first_checked = start + 2;
    // The sync loop reads no further than a whole pilot behind the pairs, as many half-waves as the
    // saver writes in one, a header's where the scheme writes ROM headers, and past them stops as at
    // a timeout.
    let whole_pilot = if scheme.headers { RomTimings::PILOT_HEADER } else { scheme.pilot_halves };
    // A leader that breaks in a block's data, on a run of 1 bits as long as the short leader's
    // floor, would otherwise walk to the recording's end once for every such run, and the search
    // starts again at each break.
    let until = first_checked + 2 * pairs + usize::from(whole_pilot);
    let found = sync_behind(pulses, first_checked, pairs, expected, Some(until), scheme)
        .ok()
        .and_then(|locked| block_from(pulses, floor, locked, expected, scheme));
    let proof = |b: &RawBlock| raw_proof(b, expected);
    let enough = if pairs >= LOADER_LEADER_PAIRS { Proof::Verified } else { Proof::Answer };
    // A header the next block answers proves itself by that block, which is read as the ROM would
    // read it behind the header, at the length it asks for.
    let answered = |b: &RawBlock| {
        let asks = proof::asks(&b.data).filter(|_| look_behind && b.used_bits == 8);
        asks.and_then(|n| search(pulses, b.end, Bound::Leader(usize::MAX), Some(n), scheme, cancel, false))
            .is_some_and(|next| proof::between(None, &b.data, Some(&next.data)) >= enough)
    };
    // A saver that writes no ROM blocks gives a reader nothing to ask of the bytes: its loader was
    // put in force by a signature in front, and the block stands as that loader reads it, as the
    // ROM's own would behind a whole leader.
    found
        .filter(|b| !scheme.headers || proof(b) >= enough || answered(b))
        .map(|b| RawBlock { short_leader: true, ..b })
}

/// How far `b` proves itself, read where a header in front asked for `expected` bytes: its last
/// byte filled out with 0s proves nothing ([`proof::filled_out`]).
fn raw_proof(b: &RawBlock, expected: Option<usize>) -> Proof {
    let p = match expected {
        Some(n) => proof::answering(&b.data, n),
        None => proof::of(&b.data),
    };
    if b.used_bits < 8 {
        proof::filled_out(p)
    } else {
        p
    }
}
