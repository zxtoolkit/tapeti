// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The 48K ROM's loader (`LD-BYTES`, 0556 to 0604) run over a pulse list, read by read, at each
//! of the 59 phases its sampling loop can have against the signal: whether a Spectrum loads a
//! block at every phase, at some or at none. A copy of it with other constants runs by its [`Loop`].
//!
//! The loader reads the EAR bit every 59 T-states while waiting for an edge, seen at the first
//! read after it; the delay to the next read depends on where the loader is (such as the 358 T
//! of `LD-EDGE-1` and its surrounding instructions). Every decision is a read count held in `B`,
//! so the phase of the first read, 0 to 58 T, is the only freedom a pulse list leaves, but for
//! the `B` the caller leaves, which moves the one-second wait ([`Loader::entered`]). `framing`'s
//! loop constants are the delays less a read each, checked in `tests/rom.rs` and `tests/injecta.rs`.

use std::sync::atomic::AtomicBool;
use tapeti_core::types::Body;
use tapeti_decode::entry::decode_pulses;
use tapeti_decode::pulses::Pulse;

/// The loader's loops: the ROM's `LD-BYTES`, or another loader's copy of it with its own
/// constants ([`Loop::ROM`], [`Loop::ALKATRAZ`], [`Loop::PAUL_OWENS`], [`Loop::POWER_LOAD`] and
/// [`Loop::POWER_LOAD_FAST`], [`Loop::INJECTALOAD`], [`Loop::EXCELERATOR`], [`Loop::BLEEPLOAD`],
/// [`Loop::ZETA_BODY`], [`Loop::SOFTLOCK`], [`Loop::SOFTLOCK_ROM_LOCK`], [`Loop::SOFTLOCK_CYCLING`],
/// [`Loop::BITURBO`] with its other border writes, [`Loop::BITURBO_II`], [`Loop::BITURBO_III`],
/// [`Loop::DINALOAD`], [`Loop::EDGE`] and [`Loop::GB_MAX`]).
///
/// Every delay runs from the read that saw an edge to the first read for the next, and every
/// decision compares `B`'s count of reads, from a start value, with a constant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loop {
    /// The T-states of one pass of the sampling loop, one read of the EAR bit: the ROM's
    /// `LD-SAMPLE` takes 59.
    pub read: f64,
    /// The second edge of a pair, `LD-EDGE-2` calling `LD-EDGE-1` again.
    pub second: f64,
    /// The second edge of the unchecked pair and of each leader pair, where the lock calls another
    /// edge routine than the bit loop does; `None` where it is `second`.
    pub leader_second: Option<f64>,
    /// The sampling loop's period in the lock (the searches, the unchecked pair, the leader pairs
    /// and the sync loop), where the lock reads through another edge routine than the bit loop;
    /// `None` where it is `read`.
    pub leader_read: Option<f64>,
    /// The edge searched for after a restart: `CALL LD-EDGE-1`, its delay and the first read.
    /// Where a restart comes from moves this by a few dozen T-states, which only moves the phase.
    pub start: f64,
    /// From the edge a restart sees to the first read of the unchecked pair, where the search
    /// left `B` at 0: the edge routine's exit, `LD HL,0415h`, 1,045 passes of `DJNZ` (256 turns,
    /// 3,349 T a pass with `DEC HL … JR NZ`) and the calls into the next search. The first pass
    /// counts down from the `B` the search left, `wait_turn` T a turn fewer for each turn it is
    /// short of 256 ([`Loader::load`]); a loader with no wait has only the instructions between.
    pub wait: f64,
    /// What one turn of the wait's first `DJNZ` pass takes, 13 T for the ROM's; 0 where there is
    /// no wait, so that `wait` is the same whatever `B` the search left.
    pub wait_turn: f64,
    /// The first edge of the first leader pair checked, behind the unchecked one (`LD-LEADER`
    /// entered past its loop's own instructions).
    pub leader_first: f64,
    /// The first edge of every later leader pair.
    pub leader: f64,
    /// The first pulse the sync loop reads, straight out of the leader.
    pub sync_from_leader: f64,
    /// Every later pulse the sync loop reads.
    pub sync: f64,
    /// The second sync pulse.
    pub sync2: f64,
    /// The leader loop's counter at a pair's start.
    pub leader_b: u8,
    /// A leader pair whose counter ends at this or lower is too short.
    pub leader_few: u8,
    /// How many leader pairs in a row the loop checks behind the unchecked one before it looks
    /// for the sync: the ROM's `INC H; JR NZ` from `H` at 0, 256.
    pub leader_pairs: usize,
    /// The sync loop's counter, for the first sync pulse and the second together.
    pub sync_b: u8,
    /// A pulse whose counter ends at this or higher is pilot.
    pub sync_pilot: u8,
    /// The first edge of the block's first bit, from the second sync pulse.
    pub bit_flag: f64,
    /// The first edge of the second byte's first bit, behind the first byte's check.
    pub bit_first_byte: f64,
    /// The first edge of the first bit of every later byte, the checksum included.
    pub bit_byte: f64,
    /// The first edge of a bit inside a byte.
    pub bit: f64,
    /// The bit loop's counter at a pair's start.
    pub bit_b: u8,
    /// The counter at a byte's first bit but the first byte's.
    pub byte_b: u8,
    /// A pair whose counter ends above this is a 1.
    pub one: u8,
    /// Whether a search that runs out in the sync loop starts the loader again, as the ROM's
    /// `JR NC` behind each call does. Without it the loader carries on with the counter at 0,
    /// and the pulse is taken for the first sync pulse.
    pub restarts: bool,
    /// Whether a search that runs out in the unchecked pair starts the loader again (the ROM's
    /// `JR NC,LD-BREAK` behind it). Without it the loader carries on into the leader loop, whose
    /// next pair is then too short.
    pub unchecked_restarts: bool,
    /// Whether the loader searches for a first edge and times a pair it does not check before
    /// the leader pairs, as the ROM does behind its wait. Without them its first leader pair's
    /// first edge is the first edge it sees, its first read `leader_first` behind the read of the
    /// level at `LD-START`, and a pair that fails or a sync search that runs out counts the pairs
    /// again from where it stands.
    pub unchecked: bool,
    /// The pairs read for each byte: eight bits, and any behind them the loader throws away
    /// unlooked at, whatever they read and even where they run out.
    pub pairs: usize,
    /// Whether the first byte must be the flag asked for: the ROM's check.
    pub flag: bool,
    /// Whether the bytes, flag included, must XOR to zero: the ROM's checksum.
    pub parity: bool,
    /// Whether the bit loop draws a count between a byte's bits, as BITURBO II does: a bit inside a
    /// byte comes [`DRAWING`]'s T-states on from [`Loop::bit`] by where the drawing stands.
    pub drawing: bool,
    /// Whether a border routine behind every edge writes its own first instruction over by what
    /// `H` holds, as BITURBO II's does: 2 T less on the way out of an edge while `H` is `FFh`, and
    /// 1 T more out of the edge behind one that was.
    pub rewrites: bool,
}

/// What BITURBO II's drawing adds to a bit inside a byte against [`Loop::bit`], by the step it
/// takes in front of the bit: the first step behind a byte's first bit counts the byte, and the
/// next six draw, one of twelve steps a turn. Counting takes the figure's own time, and 7 T more
/// on the 64th byte, when it counts down the number drawn and starts the drawing again; the drawing
/// steps take 6 T more, the same, 2 T less or 4 T less.
pub const DRAWING: [f64; 12] = [6.0, 0.0, 0.0, 0.0, -2.0, 0.0, 0.0, 0.0, 6.0, 0.0, 0.0, -4.0];
/// What counting down the number drawn adds, every 64th byte.
pub const DRAWING_COUNT: f64 = 7.0;

impl Loop {
    /// The ROM's: 59 T a read; a leader pair of 43 to 99 reads (the counter from `0x9C`, too
    /// few at `0xC6`); a first sync pulse of 10 reads or fewer (from `0xC9`, pilot at `0xD4`);
    /// `LD-MARKER` and `LD-8-BITS`, 79 reads to a pair at most, a 1 from 28 reads.
    pub const ROM: Loop = Loop {
        read: 59.0,
        second: 468.0,
        leader_second: None,
        leader_read: None,
        start: 402.0,
        wait: 3_500_214.0,
        wait_turn: 13.0,
        leader_first: 511.0,
        leader: 545.0,
        sync_from_leader: 523.0,
        sync: 517.0,
        sync2: 505.0,
        leader_b: 0x9C,
        leader_few: 0xC6,
        leader_pairs: 256,
        sync_b: 0xC9,
        sync_pilot: 0xD4,
        bit_flag: 550.0,
        bit_first_byte: 657.0,
        bit_byte: 653.0,
        bit: 538.0,
        bit_b: 0xB0,
        byte_b: 0xB2,
        one: 0xCB,
        restarts: true,
        unchecked_restarts: true,
        unchecked: true,
        pairs: 8,
        flag: true,
        parity: true,
        drawing: false,
        rewrites: false,
    };

    /// Alkatraz's: the ROM's leader and sync, and the ROM's bit loop with the counter from `0xD7`, 40 reads
    /// to a pair at most, a 1 from 14 reads (`CP 0xE4`). The loader's bounds at every phase are a 0 pair to
    /// 1,655 T, a 1 pair from 1,721 T and the loop run out past 3,221 T. From them come its other work: 538 T
    /// inside a byte as the ROM's, 545 T at a byte's first bit and 511 T at the block's first, the ROM's own
    /// leader-pair figures. The second byte's first bit is not told apart by the bounds and is taken as every
    /// later byte's. No flag and no checksum.
    pub const ALKATRAZ: Loop = Loop {
        bit_flag: 511.0,
        bit_first_byte: 545.0,
        bit_byte: 545.0,
        bit: 538.0,
        bit_b: 0xD7,
        byte_b: 0xD7,
        one: 0xE4,
        flag: false,
        parity: false,
        ..Loop::ROM
    };

    /// The Paul Owens Protection System's: the routine that loads every block behind the first
    /// turbo one, `LD-BYTES` copied to `A64F` with the flag `98h` and three changes, read off a
    /// release's memory once its first stage has loaded it. Its bit loop decides at `LD A,C8h; CP B`
    /// where the ROM's has `CBh`, so a 1 from 25 reads; its sampling loop has `RET Z` where the
    /// ROM tests BREAK with `RET NC`, the same 5 T and never taken; and its store has `JR NZ,$+2`
    /// where the ROM's has `JR NC,LD-VERIFY`, the same 7 T. Every delay is the ROM's. The first
    /// stage at `8200`, which loads the first turbo block alone, XORs each byte into memory
    /// instead, 24 T more at a byte's first bit, and is not this loop.
    pub const PAUL_OWENS: Loop = Loop { one: 0xC8, ..Loop::ROM };

    /// Power-Load's at the ROM's speed, read off a release's memory once its decryptor has run:
    /// `LD-BYTES` copied with the ROM's delay (`LD A,16h`) and counters, whose sampling loop has a
    /// `NOP` where the ROM tests BREAK, 58 T a read and 1 T less on the way out; whose flag path
    /// has a `NOP` where the ROM compares the flag (`RET NZ`), and whose store has no `JR NC` to
    /// a verify. It returns with no verdict, and the stream reads on into the next part.
    pub const POWER_LOAD: Loop = Loop {
        read: 58.0,
        second: 467.0,
        start: 402.0,
        wait: 3_500_213.0,
        leader_first: 510.0,
        leader: 544.0,
        sync_from_leader: 522.0,
        sync: 516.0,
        sync2: 504.0,
        bit_flag: 549.0,
        bit_first_byte: 655.0,
        bit_byte: 645.0,
        bit: 537.0,
        flag: false,
        parity: false,
        ..Loop::ROM
    };

    /// Power-Load's fast release: the same routine with the edge delay `LD A,0Bh`, 176 T less
    /// behind every edge, and the bit pair counted from `E1h`, from `E3h` at a byte's first but
    /// the flag's, a 1 above `CP EDh`: 12 reads a 0, 30 to the wrap.
    pub const POWER_LOAD_FAST: Loop = Loop {
        second: 291.0,
        start: 226.0,
        wait: 3_500_037.0,
        leader_first: 334.0,
        leader: 368.0,
        sync_from_leader: 346.0,
        sync: 340.0,
        sync2: 328.0,
        bit_flag: 373.0,
        bit_first_byte: 479.0,
        bit_byte: 469.0,
        bit: 361.0,
        bit_b: 0xE1,
        byte_b: 0xE3,
        one: 0xED,
        ..Loop::POWER_LOAD
    };

    /// Injectaload's: `LD-BYTES` copied to `FF10` with other constants, counted from the routine as
    /// Alessandro Grussu's page of loading schemes lists it. The counters are the ROM's in the leader and
    /// sync loops.
    pub const INJECTALOAD: Loop = Loop {
        // A `NOP` where the ROM tests BREAK.
        read: 58.0,
        // The edge routine (`FF96`) delays by `LD A,11h` where the ROM's has `16h`, 80 T less, and sets the
        // border from `R` (`LD A,R`), 9 T more on the way out: 97 T from the read that saw the edge to the
        // return, against 89.
        second: 396.0,
        // A search is 294 T from the routine's entry to the first read, against the ROM's 374.
        start: 322.0,
        wait: 3_500_135.0,
        // No `JR NC` follows the calls in the leader and sync loops: 7 T less each, and a search that runs
        // out carries on.
        leader_first: 432.0,
        leader: 466.0,
        sync_from_leader: 444.0,
        sync: 438.0,
        sync2: 426.0,
        bit_flag: 478.0,
        bit_first_byte: 530.0,
        bit_byte: 562.0,
        bit: 466.0,
        // The bit pair counts from `CDh`, from `CEh` at a byte's first but the flag's, and is a 1 above `CP
        // DDh`: 16 reads a 0, 50 to the wrap.
        bit_b: 0xCD,
        byte_b: 0xCE,
        one: 0xDD,
        restarts: false,
        unchecked_restarts: false,
        // A byte is nine pairs: behind the eighth bit, `CALL FF92` reads one more pair from the counter's
        // `CDh` with no `RET NC` behind it, and the byte's work comes after it.
        pairs: 9,
        // The flag is not compared; the bytes, flag included, XOR to zero (`CP 01h` on `H`).
        flag: false,
        parity: true,
        ..Loop::ROM
    };

    /// Excelerator's: Injectaload's routine with its border written twice on the way out of the
    /// edge routine (`AND 07h; OR 08h; OUT (FEh),A; LD A,08h; OUT (FEh),A`), where Injectaload's
    /// has `LD A,R` before the first: 9 T more behind every edge, and nothing else.
    pub const EXCELERATOR: Loop = Loop {
        second: 405.0,
        wait: 3_500_144.0,
        leader_first: 441.0,
        leader: 475.0,
        sync_from_leader: 453.0,
        sync: 447.0,
        sync2: 435.0,
        bit_flag: 487.0,
        bit_first_byte: 539.0,
        bit_byte: 571.0,
        bit: 475.0,
        ..Loop::INJECTALOAD
    };

    /// BleepLoad's: `LD-BYTES` copied with no second's wait and a leader of 100 timed pairs behind
    /// the one it does not time (`LD H,64h; LD B,0`, then `DEC H; JR NZ` where the ROM counts `INC
    /// H` from 0), read off a release's memory. Its sampling loop has a `NOP` where the ROM tests
    /// BREAK, 58 T a read, and its edge routine writes the border by `XOR 24h` where the ROM's has
    /// `CPL`, 3 T more on the way out. A leader pair or a sync search that runs out restarts at
    /// `LD-START`; the untimed pair's does not (a `NOP` for `JR NC,LD-BREAK`). The counters are
    /// the ROM's in every loop; the flag is not compared (`NOP` for `RET NZ`), and the parity kept
    /// in `H` is never compared (`EI; POP IX; POP HL; POP DE; RET` for `LD A,H; CP 01h; RET`).
    pub const BLEEPLOAD: Loop = Loop {
        read: 58.0,
        second: 470.0,
        start: 402.0,
        wait: 520.0,
        wait_turn: 0.0,
        leader_first: 510.0,
        leader: 547.0,
        sync_from_leader: 525.0,
        sync: 519.0,
        sync2: 507.0,
        leader_pairs: 100,
        bit_flag: 554.0,
        bit_first_byte: 660.0,
        bit_byte: 657.0,
        bit: 542.0,
        unchecked_restarts: false,
        flag: false,
        parity: false,
        ..Loop::ROM
    };

    /// The loader ZetaLoad's releases load their game's own turbo blocks with: `LD-BYTES` copied with no
    /// wait, no untimed pair and no delay behind an edge, read off a release's memory. The flag is compared
    /// with `A` and the parity in `H` is its verdict (`LD A,H; CP 01h; RET`), as the ROM's are.
    pub const ZETA_BODY: Loop = Loop {
        // The edge routine is `AND A; INC B; RET Z; LD A,7Fh; IN A,(FEh); RRA; NOP; XOR C; AND 20h; JR Z`: 58
        // T a read, the first read 31 T behind the call and 77 T out of a read that saw an edge.
        read: 58.0,
        second: 113.0,
        start: 0.0,
        wait: 0.0,
        wait_turn: 0.0,
        leader_first: 190.0,
        leader: 190.0,
        sync_from_leader: 168.0,
        sync: 162.0,
        sync2: 150.0,
        // The leader counts `LD H,00h` to 256 pairs from `LD B,90h`, too short at `CP BFh`; a failed pair or
        // a sync search that runs out counts again from `LD H,00h` (no search).
        leader_b: 0x90,
        leader_few: 0xBF,
        // The sync loop runs from `C3h` against `CP D4h`.
        sync_b: 0xC3,
        bit_flag: 200.0,
        bit_first_byte: 302.0,
        bit_byte: 298.0,
        bit: 183.0,
        // A bit pair counts from `C0h`, from `C2h` at a byte's first but the flag's, and is a 1 above `CP
        // DBh`.
        bit_b: 0xC0,
        byte_b: 0xC2,
        one: 0xDB,
        unchecked_restarts: false,
        // The first pair's first read comes 94 T behind `LD-START`'s read of the level, at no edge, which
        // moves the phase alone: it is counted as every other pair's.
        unchecked: false,
        ..Loop::ROM
    };

    /// Softlock's: `LD-BYTES` copied to `FF00`, read off releases' memory, with its own edge
    /// routine (`FF8D`, `FF91`) delaying by `LD A,11h` where the ROM's has `16h`, 80 T less behind
    /// every edge, and every other instruction of the lock the ROM's, the second's wait and its 256
    /// pairs included. The bit loop counts a pair from `84h`, from `86h` at a byte's first but the
    /// flag's (`LD B,86h` at `FF70`, where the walk calls it for a byte), a 1 above `CP 99h`,
    /// shifted in with `RR L` from `80h` in the T-states of the ROM's `RL L` from `01h`: 21 reads a
    /// 0, 123 to the wrap. The flag is compared with the caller's `A` as the loop stores it,
    /// mirrored, and the parity in `H` is acted on by nothing: the routine returns to the walk at
    /// `5B00`, which it pushes in place of `SA/LD-RET`, whatever it holds.
    pub const SOFTLOCK: Loop = Loop {
        second: 388.0,
        start: 322.0,
        wait: 3_500_134.0,
        leader_first: 431.0,
        leader: 465.0,
        sync_from_leader: 443.0,
        sync: 437.0,
        sync2: 425.0,
        bit_flag: 470.0,
        bit_first_byte: 577.0,
        bit_byte: 573.0,
        bit: 458.0,
        bit_b: 0x84,
        byte_b: 0x86,
        one: 0x99,
        parity: false,
        ..Loop::ROM
    };

    /// Softlock's copy whose leader and sync loops call the ROM's `LD-EDGE-1` and `LD-EDGE-2`
    /// (`05E7`, `05E3`) and whose bit loop calls its own: the ROM's lock to the T-state, the bits
    /// [`Loop::SOFTLOCK`]'s. The ROM's routine reads the second sync pulse and leaves as the copy's
    /// does, so the flag's first bit is read as there.
    pub const SOFTLOCK_ROM_LOCK: Loop = Loop {
        leader_second: Some(468.0),
        start: 402.0,
        wait: 3_500_214.0,
        leader_first: 511.0,
        leader: 545.0,
        sync_from_leader: 523.0,
        sync: 517.0,
        sync2: 505.0,
        ..Loop::SOFTLOCK
    };

    /// [`Loop::SOFTLOCK_ROM_LOCK`] where the copy's own edge routine cycles the border colour on
    /// the way out (`INC A; XOR 20h; AND 27h` for `CPL`), 14 T more behind every edge the bit loop
    /// sees.
    pub const SOFTLOCK_CYCLING: Loop =
        Loop { second: 402.0, bit_first_byte: 591.0, bit_byte: 587.0, bit: 472.0, ..Loop::SOFTLOCK_ROM_LOCK };

    /// Biturbo's first routine, the one a part header of types 1 and 2 copies to `FF4B`: `LD-BYTES`
    /// with its edge routine (`FFC9`, `FFCD`) delaying by `LD A,0Dh` where the ROM's has `16h`, 144 T
    /// less, and no BREAK test in its sampling loop, 54 T a read and 5 T less on the way out: 149 T
    /// less behind every edge. Its border written by `AND n; OR 08h` on the way out, as the ROM's
    /// `AND 07h`. The second's wait, the leader's and the sync loop's counters are the ROM's; a bit
    /// pair counts from `D0h`, from `D2h` at a byte's first but the flag's, a 1 above `CP DCh`: 12
    /// reads a 0, 47 to the wrap. The flag is compared with the routine's own `LD A,n`, and the
    /// store has no `JR NC` to a verify, 7 T less at a byte's first bit; the parity is kept in `H`
    /// and acted on by nothing, the routine returning by `LD A,D; OR E; JR NZ; RET`.
    pub const BITURBO: Loop = Loop {
        read: 54.0,
        second: 319.0,
        start: 258.0,
        wait: 3_500_065.0,
        leader_first: 362.0,
        leader: 396.0,
        sync_from_leader: 374.0,
        sync: 368.0,
        sync2: 356.0,
        bit_flag: 401.0,
        bit_first_byte: 508.0,
        bit_byte: 497.0,
        bit: 389.0,
        bit_b: 0xD0,
        byte_b: 0xD2,
        one: 0xDC,
        parity: false,
        ..Loop::ROM
    };

    /// [`Loop::BITURBO`] whose edge routine takes the border colour from `B` (`LD A,B; AND 07h`),
    /// 4 T more behind every edge.
    pub const BITURBO_B: Loop = Loop::biturbo_by(4.0);

    /// [`Loop::BITURBO`] with `LD A,B; NOP; AND 07h`, 8 T more behind every edge.
    pub const BITURBO_B_NOP: Loop = Loop::biturbo_by(8.0);

    /// [`Loop::BITURBO`] with `LD A,R; AND 07h`, 9 T more behind every edge.
    pub const BITURBO_R: Loop = Loop::biturbo_by(9.0);

    /// [`Loop::BITURBO`] with `more` T-states more on the way out of every edge.
    const fn biturbo_by(more: f64) -> Loop {
        let b = Loop::BITURBO;
        Loop {
            second: b.second + more,
            wait: b.wait + more,
            leader_first: b.leader_first + more,
            leader: b.leader + more,
            sync_from_leader: b.sync_from_leader + more,
            sync: b.sync + more,
            sync2: b.sync2 + more,
            bit_flag: b.bit_flag + more,
            bit_first_byte: b.bit_first_byte + more,
            bit_byte: b.bit_byte + more,
            bit: b.bit + more,
            ..b
        }
    }

    /// Biturbo's second routine, BITURBO II, which a part header of type 3 copies to `FE00`: two edge
    /// routines and a border routine at `FF00` called behind every edge. The flag is compared with the
    /// routine's own `LD A,FFh` and the parity is the verdict, `LD A,H; CP 01h; JP NC` to the header's error
    /// routine.
    pub const BITURBO_II: Loop = Loop {
        // The bit loop's (`FEC8`, `FED1`) has no BREAK test, 54 T a read, and no delay before a pair's first
        // edge, `LD A,10h` before its second.
        read: 54.0,
        second: 466.0,
        // The lock's edge routine (`FEE6`, `FEEA`) is the ROM's, 59 T a read with the ROM's delay, the
        // second's wait and the ROM's counters.
        leader_second: Some(536.0),
        leader_read: Some(59.0),
        start: 402.0,
        wait: 3_500_282.0,
        leader_first: 579.0,
        leader: 613.0,
        sync_from_leader: 591.0,
        sync: 585.0,
        sync2: 573.0,
        bit_flag: 368.0,
        bit_first_byte: 397.0,
        bit_byte: 397.0,
        bit: 397.0,
        // A bit pair counts from `B0h` at every position, a 1 above `CP C9h`: 25 reads a 0, 79 to the wrap.
        bit_b: 0xB0,
        byte_b: 0xB0,
        one: 0xC9,
        // Between a byte's bits the loop draws a count of the blocks of 64 bytes still to load (`DRAWING`),
        // one step behind each bit: a bit inside a byte lies 392 to 404 T behind the last one's second edge,
        // and that edge 464 to 467 T behind the first, for the state most bits run in.
        drawing: true,
        // The border routine writes the border from `B` and, while `H` is `FFh`, writes its own first
        // instruction over with `LD A,R` (back to `LD A,B; NOP` once it is not): 68 T more behind every edge
        // than the ROM's way out.
        rewrites: true,
        ..Loop::ROM
    };

    /// BITURBO II whose border routine writes the border from `R` and then black, and writes
    /// nothing over itself (the routine that prints `BITURBO III`): 41 T less behind every edge, 82 T
    /// a pair, the drawing as BITURBO II's.
    pub const BITURBO_III: Loop = Loop {
        second: 425.0,
        leader_second: Some(495.0),
        wait: 3_500_241.0,
        leader_first: 538.0,
        leader: 572.0,
        sync_from_leader: 550.0,
        sync: 544.0,
        sync2: 532.0,
        bit_flag: 327.0,
        bit_first_byte: 356.0,
        bit_byte: 356.0,
        bit: 356.0,
        rewrites: false,
        ..Loop::BITURBO_II
    };

    /// Dinaload's, which Poliload's releases share: `LD-BYTES` copied with a wait of one `DJNZ`
    /// pass (`LD HL,0001h` where the ROM's has `0415h`) and a leader of one pair behind the one it
    /// does not check (`LD HL,FF00h` in front of `LD-LEADER`, so `INC H` ends it), read off
    /// releases' memory once their loader block has decrypted itself. Every other instruction is
    /// the ROM's or takes its T-states: the edge routine's delay and sampling loop, the border
    /// written from a variable on the way out (`LD A,n`, for `AND 07h`), the counters, the flag
    /// compared and the parity the verdict. So the wait is the ROM's 514 T of other work and its
    /// last pass, 3,344 T with `B` at 0 from the search, and the leader pair 10 T later.
    pub const DINALOAD: Loop = Loop { wait: 3_858.0, leader_first: 521.0, leader_pairs: 1, ..Loop::ROM };

    /// Edge's: `LD-BYTES` copied to `FF00` by its BASIC loader, calling the ROM's own edge
    /// routines, read off its releases' BASIC blocks. The wait is `LD L,18h` round a `DJNZ`, 24
    /// passes of 3,339 T where the ROM's are 1,045 of 3,349, so 80,642 T with `B` at 0 from the
    /// search; `LD H,C4h; LD L,00h` in front of the first leader pair, 14 T, and `INC H` from `C4h`,
    /// 60 pairs; a `JR NC` where the ROM's `RET NC` follows the second sync pulse and every bit's
    /// pair, 2 T more; a byte stored behind the check for the last (`LD A,D; OR E; JR NZ`), with no
    /// flag and no `EX AF,AF'` between bytes, 32 T less at a byte's first bit from the second on; a
    /// 1 above `CP BDh`. The parity in `H` over every byte read is the verdict (`LD A,H; OR A`).
    pub const EDGE: Loop = Loop {
        wait: 80_642.0,
        leader_first: 525.0,
        leader_pairs: 60,
        bit_flag: 552.0,
        bit_first_byte: 621.0,
        bit_byte: 621.0,
        bit: 540.0,
        one: 0xBD,
        flag: false,
        ..Loop::ROM
    };

    /// G.B. Max's: `LD-BYTES` copied to `FF4D` by the code in its BASIC loader's REM, read off
    /// the block. Every instruction is the ROM's but four: the edge routine's delay is `LD A,0Fh`
    /// where the ROM's is `16h`, 112 T less, and its way out pushes `AF` round `AND B` before the
    /// ROM's `AND 07h`, 25 T more, so 87 T less behind every edge and 112 T less into a search;
    /// a bit pair counts from `D2h`, from `D4h` at a byte's first but the flag's (`LD B,D2h`
    /// behind the sync, `LD B,D4h` at `LD-DEC`), a 1 above `CP E1h`: 16 reads a 1, 46 to the
    /// wrap. The flag is compared with the caller's `A`, and the parity is acted on by nothing:
    /// the routine returns through `SA/LD-RET` to code that tests no carry.
    pub const GB_MAX: Loop = Loop {
        second: 381.0,
        start: 290.0,
        wait: 3_500_127.0,
        leader_first: 424.0,
        leader: 458.0,
        sync_from_leader: 436.0,
        sync: 430.0,
        sync2: 418.0,
        bit_flag: 463.0,
        bit_first_byte: 570.0,
        bit_byte: 566.0,
        bit: 451.0,
        bit_b: 0xD2,
        byte_b: 0xD4,
        one: 0xE1,
        parity: false,
        ..Loop::ROM
    };

    /// The sampling loop's period in the lock ([`Loop::leader_read`]).
    pub const fn lock_read(&self) -> f64 {
        match self.leader_read {
            Some(read) => read,
            None => self.read,
        }
    }
}

/// What one call of `LD-BYTES` did.
#[derive(Clone, Debug, PartialEq)]
pub struct Load {
    /// The pulse taken as the first sync pulse, if one was.
    pub sync: Option<usize>,
    /// The bytes read, flag and checksum included, whole bytes only.
    pub bytes: Vec<u8>,
    /// Whether it returned with the carry set: the flag asked for, every byte read, the checksum
    /// good.
    pub loaded: bool,
}

/// The loader at some point of a signal.
pub struct Loader {
    lp: Loop,
    /// Where each pulse ends: the edges, in T-states. Pulse `k` ends at edge `k`; the last ends the
    /// signal and is none.
    edges: Vec<f64>,
    /// The read that saw the last edge, or where the last search ran out.
    now: f64,
    /// How many edges lie at or before `now`: their parity is the level the loader holds.
    seen: usize,
    /// `B` as the last search left it, where the loader starts again: the restart's first search
    /// counts on from it, and the wait behind that search's edge counts down from where it ends.
    /// `None` where the caller's `B` is taken as one that leaves the first search's at 0, the
    /// longest wait, so that the phase alone moves the first lock.
    b: Option<u8>,
    /// The `B` each call starts with, as [`Loader::entered`] gave it.
    entry: Option<u8>,
    /// `H` as the loop holds it, where a border routine reads it ([`Loop::rewrites`]): the leader's
    /// count of pairs, then the parity of the bytes read.
    h: u8,
    /// Whether the border routine holds its rewritten first instruction.
    rewritten: bool,
    /// What the way out of the last edge seen adds to the next delay.
    late: f64,
}

impl Loader {
    /// The ROM's loader on `pulses`, whose first read for an edge comes `phase` T-states into them.
    pub fn new(pulses: &[Pulse], phase: f64) -> Self {
        Self::with(Loop::ROM, pulses, phase)
    }

    /// The loader with the bit loop `lp` on `pulses`, its first read `phase` T-states into them.
    pub fn with(lp: Loop, pulses: &[Pulse], phase: f64) -> Self {
        let mut t = 0.0;
        let mut edges: Vec<f64> = pulses
            .iter()
            .map(|p| {
                t += p.tstates;
                t
            })
            .collect();
        edges.pop();
        Loader {
            lp,
            edges,
            now: phase - lp.start,
            seen: 0,
            b: None,
            entry: None,
            h: 0,
            rewritten: false,
            late: 0.0,
        }
    }

    /// [`Loader::with`], called with `B` at `b`: the first search counts on from it, and the wait
    /// behind its edge counts down from where it ends, as the loader's code does. The window a
    /// lock takes at the fast end moves with it.
    pub fn entered(lp: Loop, pulses: &[Pulse], phase: f64, b: u8) -> Self {
        Loader { entry: Some(b), ..Self::with(lp, pulses, phase) }
    }

    /// How many edges lie at or before `t`, from `seen` on.
    fn passed(&self, t: f64) -> usize {
        self.seen + self.edges[self.seen..].partition_point(|&e| e <= t)
    }

    /// One edge, its first read `first` T-states after `now` and one every `read` after it, each
    /// counted in `b`: whether one was seen before `b` ran out. A level that changed and changed
    /// back between two reads is no edge.
    fn edge(&mut self, first: f64, read: f64, b: &mut u8) -> bool {
        let mut t = self.now + first + std::mem::take(&mut self.late);
        loop {
            // `INC B; RET Z` comes before each read.
            if *b == 255 {
                *b = 0;
                self.now = t;
                return false;
            }
            *b += 1;
            let seen = self.passed(t);
            if (seen - self.seen) % 2 == 1 {
                self.seen = seen;
                self.now = t;
                if self.lp.rewrites {
                    let ff = self.h == 0xFF;
                    self.late = f64::from(u8::from(self.rewritten)) - if ff { 2.0 } else { 0.0 };
                    self.rewritten = ff;
                }
                return true;
            }
            // Nothing changes before the next edge: on to the first read at or after it.
            let reads = self.edges.get(seen).map_or(f64::INFINITY, |&e| ((e - t) / read).ceil());
            let left = f64::from(255 - *b);
            if reads > left {
                *b = 0;
                self.now = t + read * (left + 1.0);
                return false;
            }
            *b += (reads - 1.0) as u8;
            t += read * reads;
        }
    }

    /// Whether an edge is left past `now`.
    fn more(&self) -> bool {
        self.edges.last().is_some_and(|&e| e > self.now)
    }

    /// The first edge after a restart, however long it takes, counted on from the `B` the last
    /// search left: `B` as it leaves the search, `None` at the end of the signal.
    fn any_edge(&mut self) -> Option<u8> {
        let mut first = self.lp.start;
        let mut b = self.b.unwrap_or(0);
        while self.more() {
            if self.edge(first, self.lp.lock_read(), &mut b) {
                return Some(if self.b.is_some() { b } else { 0 });
            }
            first = self.lp.lock_read();
        }
        None
    }

    /// A pair of edges, the first `first` T-states after `now`, counted in `b` from `start`: the
    /// counter at the end, or `None` where it ran out.
    fn pair(&mut self, first: f64, start: u8) -> Option<u8> {
        self.pair_by(first, self.lp.second, self.lp.read, start)
    }

    /// A pair of the lock, the unchecked one or a leader pair ([`Loop::leader_second`],
    /// [`Loop::leader_read`]).
    fn leader_pair(&mut self, first: f64, start: u8) -> Option<u8> {
        self.pair_by(first, self.lp.leader_second.unwrap_or(self.lp.second), self.lp.lock_read(), start)
    }

    fn pair_by(&mut self, first: f64, second: f64, read: f64, start: u8) -> Option<u8> {
        let mut b = start;
        (self.edge(first, read, &mut b) && self.edge(second, read, &mut b)).then_some(b)
    }

    /// One call of `LD-BYTES` for a block of flag `flag` and `len` bytes behind it, checksum aside,
    /// from where the loader is. It looks for a leader until the signal ends, and leaves the loader
    /// where it returned. A loader that does not compare the flag reads `len + 2` bytes whatever
    /// the first, and one with no checksum says only that it read them all.
    pub fn load(&mut self, flag: u8, len: usize) -> Load {
        let lp = self.lp;
        self.b = self.entry;
        'start: loop {
            let failed = |sync, bytes| Load { sync, bytes, loaded: false };
            if lp.unchecked {
                let Some(b) = self.any_edge() else {
                    return failed(None, Vec::new());
                };
                // The unchecked pair, behind the second's wait, with `B` as the wait left it: 0.
                let turns = if b == 0 { 256.0 } else { f64::from(b) };
                self.b = Some(0);
                self.h = 0;
                if self.leader_pair(lp.wait - lp.wait_turn * (256.0 - turns), 0).is_none()
                    && lp.unchecked_restarts
                {
                    continue;
                }
            } else if !self.more() {
                return failed(None, Vec::new());
            }
            for n in 0..lp.leader_pairs {
                self.h = n as u8;
                let first = if n == 0 { lp.leader_first } else { lp.leader };
                let pair = self.leader_pair(first, lp.leader_b);
                if pair.is_none_or(|b| b <= lp.leader_few) {
                    self.b = Some(pair.unwrap_or(0));
                    continue 'start;
                }
            }
            let mut first = lp.sync_from_leader;
            self.h = 0;
            let sync = loop {
                let mut b = lp.sync_b;
                if !self.edge(first, lp.lock_read(), &mut b) && lp.restarts {
                    self.b = Some(0);
                    continue 'start;
                }
                if b < lp.sync_pilot {
                    let sync = self.seen - 1;
                    if !self.edge(lp.sync2, lp.lock_read(), &mut b) {
                        return failed(Some(sync), Vec::new());
                    }
                    break Some(sync);
                }
                first = lp.sync;
            };
            let (mut bytes, mut parity) = (Vec::with_capacity(len + 2), 0u8);
            // The drawing's counters: the bytes to the next count down, a byte's steps, the step.
            let (mut bytes_left, mut steps, mut step) = (0x40u8, 1u8, 0usize);
            for k in 0..len + 2 {
                let mut byte = 0u8;
                self.h = parity;
                for bit in 0..lp.pairs {
                    let (first, start) = match (k, bit) {
                        (0, 0) => (lp.bit_flag, lp.bit_b),
                        (1, 0) => (lp.bit_first_byte, lp.byte_b),
                        (_, 0) => (lp.bit_byte, lp.byte_b),
                        _ if lp.drawing => {
                            steps -= 1;
                            let more = if steps == 0 {
                                steps = 7;
                                bytes_left -= 1;
                                if bytes_left == 0 {
                                    (bytes_left, step) = (0x40, 0);
                                    DRAWING_COUNT
                                } else {
                                    0.0
                                }
                            } else {
                                step = (step + 1) % 12;
                                DRAWING[(step + 11) % 12]
                            };
                            (lp.bit + more, lp.bit_b)
                        }
                        _ => (lp.bit, lp.bit_b),
                    };
                    let read = self.pair(first, start);
                    if bit >= 8 {
                        continue;
                    }
                    let Some(b) = read else {
                        return failed(sync, bytes);
                    };
                    byte = byte << 1 | u8::from(b > lp.one);
                }
                bytes.push(byte);
                parity ^= byte;
                if lp.flag && k == 0 && byte != flag {
                    return failed(sync, bytes);
                }
            }
            return Load { sync, bytes, loaded: !lp.parity || parity == 0 };
        }
    }

    /// One byte read on from where the last call left the loader, as a loader's own code reads one
    /// through its copy of the bit loop entered past the lock: the first bit's first edge `first`
    /// T-states behind the read that saw the last edge, its counter from [`Loop::byte_b`], the rest
    /// as bits inside a byte. The byte as it plays, or `None` where a pair ran the counter out.
    pub fn byte_on(&mut self, first: f64) -> Option<u8> {
        let mut byte = 0u8;
        for bit in 0..8 {
            let (first, start) =
                if bit == 0 { (first, self.lp.byte_b) } else { (self.lp.bit, self.lp.bit_b) };
            let b = self.pair(first, start)?;
            byte = byte << 1 | u8::from(b > self.lp.one);
        }
        Some(byte)
    }
}

/// How the loader takes one block at all 59 phases.
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    /// At how many phases it loads.
    pub phases: usize,
    /// The bytes, flag and checksum included, where it loads at every phase the same bytes.
    pub bytes: Option<Vec<u8>>,
}

impl Verdict {
    /// Whether the block loads at every phase.
    pub fn every(&self) -> bool {
        self.bytes.is_some()
    }
}

/// `LD-BYTES` called for each of `blocks` (flag, length behind it) in turn over `pulses`, each
/// call where the last returned, at each phase: how each block loads.
pub fn loads(pulses: &[Pulse], blocks: &[(u8, usize)]) -> Vec<Verdict> {
    let runs: Vec<Vec<Load>> = (0..59)
        .map(|phase| {
            let mut loader = Loader::new(pulses, f64::from(phase));
            blocks.iter().map(|&(flag, len)| loader.load(flag, len)).collect()
        })
        .collect();
    (0..blocks.len())
        .map(|k| {
            let loaded: Vec<&Load> = runs.iter().map(|r| &r[k]).filter(|l| l.loaded).collect();
            let same = loaded.len() == 59 && loaded.iter().all(|l| l.bytes == loaded[0].bytes);
            Verdict { phases: loaded.len(), bytes: same.then(|| loaded[0].bytes.clone()) }
        })
        .collect()
}

/// Which of `blocks` the loader loads at every phase over `pulses`, whose starts count samples at
/// `grid_hz`, and [`decode_pulses`] does not read from them, with those bytes and in that order.
///
/// Bytes of one value are left out: an even count of them checks out whatever the value, so a
/// tape too slow for the loader still loads them, every bit read as 1, where the decoder reads
/// the tape at the speed its leader measures.
pub fn unread(pulses: &[Pulse], grid_hz: u32, blocks: &[(u8, usize)]) -> Vec<usize> {
    let decoded = decode_pulses(pulses, grid_hz, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    let datas: Vec<&Vec<u8>> = decoded
        .blocks
        .iter()
        .filter_map(|b| match &b.body {
            Body::Standard { data, .. } => Some(data),
            _ => None,
        })
        .collect();
    let mut from = 0;
    let mut unread = Vec::new();
    for (k, verdict) in loads(pulses, blocks).iter().enumerate() {
        let Some(bytes) = verdict.bytes.as_ref().filter(|b| b.iter().any(|&v| v != b[0])) else {
            continue;
        };
        match datas[from..].iter().position(|d| *d == bytes) {
            Some(i) => from += i + 1,
            None => unread.push(k),
        }
    }
    unread
}

/// Whether [`decode_pulses`] reads every block [`unread`] asks about; the first it does not, in
/// words.
pub fn agrees(pulses: &[Pulse], grid_hz: u32, blocks: &[(u8, usize)]) -> Result<(), String> {
    match unread(pulses, grid_hz, blocks).first() {
        None => Ok(()),
        Some(k) => Err(format!("block {k} loads at every phase, and the decoder reads no such block")),
    }
}
