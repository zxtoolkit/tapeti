// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Renders a TZX file as a recording and decodes it back, printing what came back different.
//!
//! `cargo run --release -p tapeti-decode --example roundtrip -- TAPE.tzx [--rate HZ] [--mic]
//! [--loader NAME] [--wav OUT.wav] [--tzx OUT.tzx]`. The tape is rendered block by block in file
//! order (a cassette carries every block; jumps, loops and stops are an emulator's) as a mono
//! 16-bit recording, 44.1 kHz and a plain square wave unless `--rate` and `--mic` say otherwise,
//! and decoded as the apps' "Blocks, decoded" does, with the loaders the tape names unless
//! `--loader` names one for every block (`rom` for the ROM's alone). `--wav` and `--tzx` keep
//! the rendering and the decode for a look.
//!
//! Then the tape's blocks that carry bytes (standard, turbo, pure data, direct) are lined up with
//! the decode's by their bytes, a last byte by the bits of it that play. Pure data blocks that
//! play straight on behind a block of bytes, with no pause or tone between, are one stream with
//! it, as a loader reads them, whatever parts a file cut it into. A short pure data block that
//! plays straight on and a pulse sequence on the other side that play the same half-waves, each
//! within one sample period of the rendering, are one signal, lined up first and taken out of the
//! streams: files write a loader's marker or mid-sync as bits or as pulses, and neither carries
//! the stream's bytes. Nor do files agree where a marker written as pulses ends and the bytes
//! begin: a stream whose bits do not line up as they are is tried behind the last bits of the
//! pulse sequence that plays straight into it, pairs of two halves of its 0 or its 1, on either
//! side. A decode that reads a stream whole and a few bits more where a pause
//! follows has read the pause's closing half-wave: a note, not a difference.
//!
//! Every line of the report is one of:
//!
//! - `tape I: KIND …` and `read J: KIND …`, the two inventories;
//! - `finding J: …`, each of the decode's findings (`finding -: …` for the recording as a whole);
//! - `match I J [notes]`, a tape block read back with its bytes, or as the same half-waves, with
//!   what else differs in the notes (the kind it was written as, the parts the tape cut it into,
//!   its pause, a turbo block's pilot count, the bits read behind it);
//! - `differ I J BYTE`, read back as a block of other bytes, the first differing byte (or the
//!   lengths, where one is the other's start); `differ I J bits`, the same bytes to a different
//!   last-byte count;
//! - `miss I [what stands there]` and `extra J`, blocks on one side only;
//! - last `roundtrip: whole` or `roundtrip: N differences`, with the times.
//!
//! The exit code is 0 for a whole round trip, 1 for differences and 2 for a tape that could not
//! be read or rendered.

use std::sync::atomic::AtomicBool;
use std::time::Instant;
use tapeti_core::audio::{encode_wav, render_tape, RenderOptions, TSTATES_PER_SEC};
use tapeti_core::parser::parse_tzx;
use tapeti_core::types::{Block, Body};
use tapeti_decode::entry::{decode_file, Channels, Decoded};
use tapeti_decode::loaders::{Loader, Loaders};
use tapeti_decode::waveform::filter::Filter;

fn main() {
    match run() {
        Ok(whole) => std::process::exit(if whole { 0 } else { 1 }),
        Err(e) => {
            eprintln!("roundtrip: {e}");
            std::process::exit(2);
        }
    }
}

struct Options {
    input: String,
    rate: u32,
    mic: bool,
    loaders: Loaders,
    wav: Option<String>,
    tzx: Option<String>,
}

fn options() -> Result<Options, String> {
    const USAGE: &str =
        "usage: roundtrip TAPE.tzx [--rate HZ] [--mic] [--loader NAME] [--wav OUT.wav] [--tzx OUT.tzx]";
    let mut o = Options {
        input: String::new(),
        rate: 44100,
        mic: false,
        loaders: Loaders::Recognised,
        wav: None,
        tzx: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--rate" => o.rate = value()?.parse().map_err(|_| "--rate takes a number")?,
            "--mic" => o.mic = true,
            "--loader" => {
                let name = value()?;
                o.loaders = Loaders::Only(Loader::by_name(&name).ok_or_else(|| {
                    let names: Vec<_> = Loader::ALL.iter().map(|l| l.name()).collect();
                    format!("no loader called {name}; one of {}", names.join(", "))
                })?);
            }
            "--wav" => o.wav = Some(value()?),
            "--tzx" => o.tzx = Some(value()?),
            _ if arg.starts_with('-') => return Err(format!("unknown switch {arg}\n{USAGE}")),
            _ if o.input.is_empty() => o.input = arg,
            _ => return Err(USAGE.into()),
        }
    }
    if o.input.is_empty() {
        return Err(USAGE.into());
    }
    Ok(o)
}

fn run() -> Result<bool, String> {
    let o = options()?;
    let bytes = std::fs::read(&o.input).map_err(|e| format!("{}: {e}", o.input))?;
    let tape = parse_tzx(&bytes).map_err(|e| format!("{}: {e}", o.input))?;
    for w in &tape.warnings {
        println!("tape warning: {w}");
    }
    let tolerance = TSTATES_PER_SEC.div_ceil(o.rate);
    let carrying = streams(&tape.blocks, &[], tolerance);
    println!(
        "tape: {} blocks, {} streams carrying bytes, TZX {}.{}",
        tape.blocks.len(),
        carrying.len(),
        tape.major,
        tape.minor
    );
    for (i, b) in tape.blocks.iter().enumerate() {
        println!("tape {i}: {}", describe(b));
    }

    let started = Instant::now();
    let order: Vec<u32> = (0..tape.blocks.len() as u32).collect();
    let samples =
        render_tape(&tape.blocks, RenderOptions { sample_rate: o.rate, mic: o.mic, amplitude: 0.5 }, &order);
    let wav = encode_wav(&samples, o.rate, 16);
    let rendered = started.elapsed().as_secs_f64();
    if let Some(path) = &o.wav {
        std::fs::write(path, &wav).map_err(|e| format!("{path}: {e}"))?;
    }
    let seconds = samples.len() as f64 / f64::from(o.rate);

    let started = Instant::now();
    let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("a Z-RLE CSW file needs zlib".into()) };
    let got = decode_file(
        "roundtrip.wav",
        &wav,
        Channels::Best,
        o.loaders,
        Filter::None,
        None,
        &no_zlib,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .map_err(|e| e.to_string())?;
    let decoded = started.elapsed().as_secs_f64();
    if let Some(path) = &o.tzx {
        let tzx = tapeti_core::writer::serialize_tzx(&got.blocks, None).map_err(|e| e.to_string())?;
        std::fs::write(path, tzx).map_err(|e| format!("{path}: {e}"))?;
    }

    for (j, b) in got.blocks.iter().enumerate() {
        println!("read {j}: {}", describe(b));
    }
    for f in &got.findings {
        match f.block() {
            Some(j) => println!("finding {j}: {f:?}"),
            None => println!("finding -: {f:?}"),
        }
    }

    // A half-wave read off the rendering is measured in whole samples, so the decoder's length and
    // the file's nominal one may lie a sample period apart: 80 T at 44.1 kHz.
    let differences = report(&tape.blocks, &got, tolerance);
    println!(
        "roundtrip: {} ({seconds:.1} s of recording, rendered in {rendered:.2} s, decoded in {decoded:.2} s)",
        match differences {
            0 => "whole".to_string(),
            1 => "1 difference".to_string(),
            n => format!("{n} differences"),
        }
    );
    Ok(differences == 0)
}

/// A stream of bits on the tape: the block at `first` and the pure data blocks up to `last`
/// that play straight on behind it, their bits joined, and `lead`, the bits the pulse sequence in
/// front of a pure data block's stream ends in ([`bits_behind`]).
struct Stream {
    first: usize,
    last: usize,
    bits: Vec<bool>,
    lead: Vec<bool>,
}

/// The tape's streams ([`Stream`]): each block that carries bytes, with every pure data block
/// behind it that follows with no pause, nothing that plays coming between, at the same bit
/// timings: a flag at another speed in front of its bytes, as ZetaLoad's, is a block of its own
/// to the loader and to the decoder. The blocks in `signal` (sorted) play as one signal with a
/// block on the other side ([`signal_pairs`]) and carry none of a stream's bytes. A pure data
/// block that opens a stream straight behind a pulse sequence has the bits that sequence's last
/// pairs play at its timings for its `lead` ([`bits_behind`]), a half within `tolerance` T-states.
fn streams(tape: &[Block], signal: &[usize], tolerance: u32) -> Vec<Stream> {
    let mut out: Vec<Stream> = Vec::new();
    let mut open = false;
    // The pulse sequence that played last, while nothing else has played since.
    let mut pulses: Option<&[u16]> = None;
    let timings = |b: &Block| match &b.body {
        Body::Turbo { zero, one, .. } | Body::PureData { zero, one, .. } => Some((*zero, *one)),
        _ => None,
    };
    for (i, b) in tape.iter().enumerate() {
        let as_signal = signal.binary_search(&i).is_ok();
        let Some(bits) = bits_of(b).filter(|_| !as_signal) else {
            // A tone, a pulse sequence or a signal plays; groups, texts and the like do not.
            let plays = as_signal
                || matches!(
                    b.body,
                    Body::PureTone { .. } | Body::PulseSeq { .. } | Body::Pause { .. } | Body::Csw { .. }
                );
            open &= !plays;
            if plays {
                // Paired as a signal or not: a lead is only tried where the bits do not line up,
                // and the pairing goes by half-waves alone, so it may take one part's marker
                // for another's.
                pulses = match &b.body {
                    Body::PulseSeq { pulses } => Some(pulses),
                    _ => None,
                };
            }
            continue;
        };
        match out.last_mut() {
            Some(s)
                if open
                    && matches!(b.body, Body::PureData { .. })
                    && timings(b) == timings(&tape[s.last]) =>
            {
                s.bits.extend(bits);
                s.last = i;
            }
            _ => {
                let lead = match (pulses, &b.body) {
                    (Some(p), Body::PureData { zero, one, .. }) => bits_behind(p, *zero, *one, tolerance),
                    _ => Vec::new(),
                };
                out.push(Stream { first: i, last: i, bits, lead });
            }
        }
        pulses = None;
        open = pause_of(b) == Some(0);
    }
    out
}

/// The bits the last pairs of `pulses` play at a pure data block's `zero` and `one`: each pair two
/// halves within `tolerance` T-states of one of them, back from the end to the first that is not.
fn bits_behind(pulses: &[u16], zero: u16, one: u16, tolerance: u32) -> Vec<bool> {
    let near = |p: u16, t: u16| u32::from(p.abs_diff(t)) <= tolerance;
    let mut bits = Vec::new();
    for pair in pulses.rchunks_exact(2) {
        match (pair[0], pair[1]) {
            (a, b) if near(a, zero) && near(b, zero) => bits.push(false),
            (a, b) if near(a, one) && near(b, one) => bits.push(true),
            _ => break,
        }
    }
    bits.reverse();
    bits
}

/// The bits a block plays, for the blocks that carry bytes: its last byte to `used_bits`.
fn bits_of(b: &Block) -> Option<Vec<bool>> {
    let (data, used) = match &b.body {
        Body::Standard { data, .. } => (data, 8),
        Body::Turbo { data, used_bits, .. }
        | Body::PureData { data, used_bits, .. }
        | Body::Direct { data, used_bits, .. } => (data, *used_bits),
        _ => return None,
    };
    let used = usize::from(used.clamp(1, 8));
    Some(
        data.iter()
            .enumerate()
            .flat_map(|(k, &v)| {
                let n = if k + 1 == data.len() { used } else { 8 };
                (0..n).map(move |j| v >> (7 - j) & 1 == 1)
            })
            .collect(),
    )
}

/// Bits as bytes, the last one's bits past them 0, and how many of the last byte's are used.
fn pack(bits: &[bool]) -> (Vec<u8>, usize) {
    let bytes = bits
        .chunks(8)
        .map(|c| c.iter().enumerate().fold(0, |a, (j, &x)| a | u8::from(x) << (7 - j)))
        .collect();
    (
        bytes,
        match bits.len() % 8 {
            0 => 8,
            r => r,
        },
    )
}

/// The half-waves of a block that may be written either as bits or as pulses: a pulse
/// sequence's pulses, or a pure data block's bits at its zero and one lengths, two halves a
/// bit, where it plays straight on (pause 0) and a pulse sequence (255 pulses) could hold it.
fn halves(b: &Block) -> Option<Vec<u32>> {
    match &b.body {
        Body::PulseSeq { pulses } => Some(pulses.iter().map(|&p| u32::from(p)).collect()),
        Body::PureData { zero, one, pause: 0, .. } => {
            let bits = bits_of(b)?;
            (bits.len() * 2 <= 255).then(|| {
                bits.iter()
                    .flat_map(|&x| {
                        let len = u32::from(if x { *one } else { *zero });
                        [len, len]
                    })
                    .collect()
            })
        }
        _ => None,
    }
}

/// The tape's and the decode's blocks that are one signal written in the two forms: a pure data
/// block on one side and a pulse sequence on the other playing the same half-waves, each within
/// `tolerance` T-states, lined up in order. A file may write a loader's marker or mid-sync as
/// bits where the decoder writes pulses, or the other way round.
fn signal_pairs(tape: &[Block], read: &[Block], tolerance: u32) -> Vec<(usize, usize)> {
    let shapes = |blocks: &[Block]| -> Vec<(usize, bool, Vec<u32>)> {
        blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| Some((i, matches!(b.body, Body::PureData { .. }), halves(b)?)))
            .collect()
    };
    let (a, b) = (shapes(tape), shapes(read));
    let alike = |x: usize, y: usize| {
        let ((_, bits, p), (_, other, q)) = (&a[x], &b[y]);
        bits != other && p.len() == q.len() && p.iter().zip(q).all(|(u, v)| u.abs_diff(*v) <= tolerance)
    };
    in_order(a.len(), b.len(), alike).into_iter().map(|(x, y)| (a[x].0, b[y].0)).collect()
}

/// The longest run of pairs `(x, y)` of `0..n` and `0..m`, both rising, for which `same` holds.
fn in_order(n: usize, m: usize, same: impl Fn(usize, usize) -> bool) -> Vec<(usize, usize)> {
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for a in (0..n).rev() {
        for b in (0..m).rev() {
            lcs[a][b] = if same(a, b) { lcs[a + 1][b + 1] + 1 } else { lcs[a + 1][b].max(lcs[a][b + 1]) };
        }
    }
    let mut pairs = Vec::new();
    let (mut a, mut b) = (0, 0);
    while a < n && b < m {
        if same(a, b) {
            pairs.push((a, b));
            a += 1;
            b += 1;
        } else if lcs[a + 1][b] >= lcs[a][b + 1] {
            a += 1;
        } else {
            b += 1;
        }
    }
    pairs
}

/// Bits a decode may read behind a stream it reads whole, where a pause follows, and still
/// match: fewer than a byte. A pause starts with 1 ms at the level the last bit left (the
/// renderer's closing half-wave, 3,500 T), and through `--mic`'s high-pass its edge and the
/// decay behind it can be read as a few halves more; a loader that counts its bytes stops in
/// front of them.
const BEHIND_MOST: usize = 7;

/// The tape's pause behind block `last`: its own and every pause block up to the next sound, in ms.
fn pause_behind(tape: &[Block], last: usize) -> u32 {
    let mut ms = u32::from(pause_of(&tape[last]).unwrap_or(0));
    for b in &tape[last + 1..] {
        match &b.body {
            Body::Pause { pause } => ms += u32::from(*pause),
            Body::Standard { .. }
            | Body::Turbo { .. }
            | Body::PureTone { .. }
            | Body::PulseSeq { .. }
            | Body::PureData { .. }
            | Body::Direct { .. }
            | Body::Csw { .. }
            | Body::Generalized { .. } => break,
            _ => {}
        }
    }
    ms
}

fn pause_of(b: &Block) -> Option<u16> {
    match &b.body {
        Body::Standard { pause, .. }
        | Body::Turbo { pause, .. }
        | Body::PureData { pause, .. }
        | Body::Direct { pause, .. }
        | Body::Csw { pause, .. }
        | Body::Pause { pause } => Some(*pause),
        _ => None,
    }
}

/// One line on a block: its kind, its timings where it has any, its length and pause.
fn describe(b: &Block) -> String {
    let xor = |data: &[u8]| data.iter().fold(0u8, |x, &d| x ^ d);
    match &b.body {
        Body::Standard { pause, data } => format!(
            "standard len {} pause {pause} flag {} checksum {}",
            data.len(),
            data.first().map_or("-".into(), |f| format!("{f:#04x}")),
            if data.len() >= 2 && xor(data) == 0 { "ok" } else { "bad" }
        ),
        Body::Turbo { pilot, sync1, sync2, zero, one, pilot_len, used_bits, pause, data } => format!(
            "turbo pilot {pilot} sync {sync1}/{sync2} zero {zero} one {one} pilot_len {pilot_len} used_bits {used_bits} \
             len {} pause {pause} flag {} checksum {}",
            data.len(),
            data.first().map_or("-".into(), |f| format!("{f:#04x}")),
            if data.len() >= 2 && xor(data) == 0 { "ok" } else { "bad" }
        ),
        Body::PureTone { pulse_len, count } => format!("tone {pulse_len} x {count}"),
        Body::PulseSeq { pulses } => format!("pulses {}", pulses.len()),
        Body::PureData { zero, one, used_bits, pause, data } => {
            format!("puredata zero {zero} one {one} used_bits {used_bits} len {} pause {pause}", data.len())
        }
        Body::Direct { tstates, pause, used_bits, data } => {
            format!("direct tstates {tstates} used_bits {used_bits} len {} pause {pause}", data.len())
        }
        Body::Csw { pause, pulse_count, .. } => format!("raw pulses {pulse_count} pause {pause}"),
        Body::Generalized { pause, totp, totd, .. } => format!("generalized totp {totp} totd {totd} pause {pause}"),
        Body::Pause { pause: 0 } => "stop".into(),
        Body::Pause { pause } => format!("pause {pause}"),
        Body::GroupStart { name } => format!("group {name:?}"),
        Body::GroupEnd => "group end".into(),
        Body::Jump { offset } => format!("jump {offset}"),
        Body::LoopStart { count } => format!("loop {count}"),
        Body::LoopEnd => "loop end".into(),
        Body::Call { offsets } => format!("call {}", offsets.len()),
        Body::Stop48 => "stop48".into(),
        other => format!("{:?}", other).split([' ', '{']).next().unwrap_or("?").to_lowercase(),
    }
}

/// The first word of [`describe`]: what kind of block it is.
fn kind(b: &Block) -> String {
    describe(b).split(' ').next().unwrap_or("?").to_string()
}

/// Lines the tape's signals and streams of bytes up with the decode's, gathered the same way,
/// a half-wave within `tolerance` T-states of the other side's, and prints the result; the
/// number of differences.
fn report(tape: &[Block], got: &Decoded, tolerance: u32) -> usize {
    let signals = signal_pairs(tape, &got.blocks, tolerance);
    let sorted = |side: fn(&(usize, usize)) -> usize| {
        let mut v: Vec<usize> = signals.iter().map(side).collect();
        v.sort_unstable();
        v
    };
    let carrying = streams(tape, &sorted(|p| p.0), tolerance);
    let decoded = streams(&got.blocks, &sorted(|p| p.1), tolerance);
    let read: Vec<usize> = decoded.iter().map(|s| s.first).collect();
    // The bits a decode reads behind a stream it reads whole, where it does.
    // The two as they are, or either one behind the last `k` bits of its lead, where the files
    // end a marker `k` bits apart.
    let behind = |x: usize, y: usize| {
        let (s, d) = (&carrying[x], &decoded[y]);
        let pause = pause_behind(tape, s.last) > 0;
        let fits = |sk: usize, dk: usize| {
            let (sl, dl) = (&s.lead[s.lead.len() - sk..], &d.lead[d.lead.len() - dk..]);
            let (n, m) = (sl.len() + s.bits.len(), dl.len() + d.bits.len());
            let more = m.checked_sub(n)?;
            let alike = sl.iter().chain(&s.bits).eq(dl.iter().chain(&d.bits).take(n));
            (alike && (more == 0 || more <= BEHIND_MOST && pause)).then_some(more)
        };
        fits(0, 0)
            .or_else(|| (1..=d.lead.len()).find_map(|k| fits(0, k)))
            .or_else(|| (1..=s.lead.len()).find_map(|k| fits(k, 0)))
    };
    // The longest common run of streams read back with their bytes, then the stretches between
    // one pair and the next paired off in order as readings of other bytes.
    let (n, m) = (carrying.len(), read.len());
    let mut pairs = in_order(n, m, |x, y| behind(x, y).is_some());
    pairs.push((n, m));

    // The signals' matches, each printed in the tape's order among the streams' lines.
    let mut next_signal = 0;
    let mut signals_before = |i: usize| {
        while let Some(&(t, r)) = signals.get(next_signal).filter(|p| p.0 < i) {
            println!("match {t} {r} [read as {}]", kind(&got.blocks[r]));
            next_signal += 1;
        }
    };

    let mut differences = 0;
    let (mut a, mut b) = (0, 0);
    for &(pa, pb) in &pairs {
        // The stretch before this pair: tape streams `a..pa`, read streams `b..pb`, none alike.
        let gap_a: Vec<usize> = (a..pa).collect();
        let gap_b: Vec<usize> = (b..pb).collect();
        for k in 0..gap_a.len().max(gap_b.len()) {
            differences += 1;
            match (gap_a.get(k), gap_b.get(k)) {
                (Some(&x), Some(&y)) => {
                    let (i, j) = (carrying[x].first, read[y]);
                    signals_before(i);
                    let (p, pb) = pack(&carrying[x].bits);
                    let (q, qb) = pack(&decoded[y].bits);
                    let where_ = match p.iter().zip(q.iter()).position(|(c, d)| c != d) {
                        Some(k) => format!("byte {k} of {} ({:#04x} read {:#04x})", p.len(), p[k], q[k]),
                        None if p.len() != q.len() => format!("len {} read {}", p.len(), q.len()),
                        None => format!("bits {pb} read {qb}"),
                    };
                    println!("differ {i} {j} {where_}");
                }
                (Some(&x), None) => {
                    let i = carrying[x].first;
                    signals_before(i);
                    // What the decode holds where the block should be: the blocks between the
                    // paired neighbours that carry no bytes (raw signal, a pause).
                    let after = if b == 0 { 0 } else { read[b - 1] + 1 };
                    let before = read.get(pb).copied().unwrap_or(got.blocks.len());
                    let there: Vec<String> = (after..before)
                        .filter(|&j| bits_of(&got.blocks[j]).is_none())
                        .map(|j| describe(&got.blocks[j]))
                        .collect();
                    println!("miss {i} [{}]", there.join("; "));
                }
                (None, Some(&y)) => println!("extra {}", read[y]),
                (None, None) => unreachable!(),
            }
        }
        if pa < n {
            let (i, j) = (carrying[pa].first, read[pb]);
            signals_before(i);
            let last = carrying[pa].last;
            let mut notes = Vec::new();
            if last > i {
                let parts = (i..=last).filter(|&k| bits_of(&tape[k]).is_some()).count();
                notes.push(format!("{parts} parts"));
            }
            match (&tape[i].body, &got.blocks[j].body) {
                (Body::Turbo { pilot_len: x, .. }, Body::Turbo { pilot_len: y, .. }) => {
                    if x != y {
                        notes.push(format!("pilot_len {x} read {y}"));
                    }
                }
                (x, y) if std::mem::discriminant(x) != std::mem::discriminant(y) => {
                    notes.push(format!("read as {}", kind(&got.blocks[j])));
                }
                _ => {}
            }
            match behind(pa, pb) {
                Some(1) => notes.push("1 bit behind".into()),
                Some(more @ 2..) => notes.push(format!("{more} bits behind")),
                _ => {}
            }
            let want = pause_behind(tape, last);
            let read_last = decoded[pb].last;
            let mut have = u32::from(pause_of(&got.blocks[read_last]).unwrap_or(0));
            for b in &got.blocks[read_last + 1..] {
                match &b.body {
                    Body::Pause { pause } => have += u32::from(*pause),
                    _ => break,
                }
            }
            if want.abs_diff(have) > 20 {
                notes.push(format!("pause {want} read {have}"));
            }
            println!(
                "match {i} {j}{}",
                if notes.is_empty() { String::new() } else { format!(" [{}]", notes.join("; ")) }
            );
        }
        a = pa + 1;
        b = pb + 1;
    }
    signals_before(usize::MAX);
    differences
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pure(zero: u16, one: u16, used_bits: u8, pause: u16, data: &[u8]) -> Block {
        Block::new(Body::PureData { zero, one, used_bits, pause, data: data.to_vec() })
    }

    fn pulses(p: &[u16]) -> Block {
        Block::new(Body::PulseSeq { pulses: p.to_vec() })
    }

    /// A marker of six bits, `111010`, as pure data and as the pulses it plays.
    fn marker() -> (Block, Block) {
        let bits = pure(714, 1428, 6, 0, &[0xE8]);
        let p = pulses(&[1428, 1428, 1428, 1428, 1428, 1428, 714, 714, 1428, 1428, 714, 714]);
        (bits, p)
    }

    #[test]
    fn a_pure_data_block_plays_the_half_waves_of_its_bits_to_its_used_bits() {
        let (bits, p) = marker();
        assert_eq!(halves(&bits), halves(&p));
        assert_eq!(halves(&pure(714, 1428, 6, 1000, &[0xE8])), None, "a pause plays too");
        assert_eq!(halves(&pure(714, 1428, 8, 0, &[0; 16])), None, "more than a pulse sequence holds");
    }

    #[test]
    fn bits_and_pulses_of_the_same_half_waves_line_up_and_leave_the_stream() {
        // The file: a marker as bits, the bytes behind it, a mid-sync as bits at its own speed,
        // more bytes. The decode: the same as pulses, a half-wave measured a little long.
        let (bits, mut p) = marker();
        if let Body::PulseSeq { pulses } = &mut p.body {
            pulses[0] += 30;
        }
        let tape = vec![
            bits,
            pure(714, 1428, 8, 0, &[1, 2, 3]),
            pure(875, 1750, 5, 0, &[0x07, 0xFF, 0x00]),
            pure(714, 1428, 8, 1000, &[4, 5]),
        ];
        let mut sync = vec![875; 10];
        sync.extend([1750; 22]);
        sync.extend([875; 10]);
        let read =
            vec![p, pure(714, 1428, 8, 0, &[1, 2, 3]), pulses(&sync), pure(714, 1428, 8, 1000, &[4, 5])];
        let pairs = signal_pairs(&tape, &read, 80);
        assert_eq!(pairs, [(0, 0), (2, 2)]);
        let joined = streams(&tape, &[], 80);
        assert_eq!(joined.len(), 3, "the marker joins the bytes behind it");
        let apart = streams(&tape, &[0, 2], 80);
        assert_eq!(apart.iter().map(|s| (s.first, s.last)).collect::<Vec<_>>(), [(1, 1), (3, 3)]);
        assert_eq!(signal_pairs(&tape, &read, 20), [(2, 2)], "a half-wave past the tolerance");
    }

    #[test]
    fn a_pulse_sequences_last_bits_open_the_stream_it_plays_into() {
        // An end pair and a marker as pulses, then the bytes: one file ends the marker at
        // `111011` and starts the bytes behind it, the other ends it a bit earlier, at `11101`,
        // and its bytes start with that `1`. Both play the same stream.
        let (end, one, zero) = ([3150, 3150], [1130, 1130], [565, 565]);
        let six: Vec<u16> = [&end[..], &one, &one, &one, &zero, &one, &one].concat();
        let five: Vec<u16> = [&end[..], &one, &one, &one, &zero, &one].concat();
        let late = vec![pulses(&six), pure(565, 1130, 7, 1000, &[0xFF, 0xFF, 0xFE])];
        let early = vec![pulses(&five), pure(565, 1130, 8, 1000, &[0xFF, 0xFF, 0xFF])];
        let (a, b) = (streams(&late, &[], 80), streams(&early, &[], 80));
        assert_eq!((a.len(), a[0].first, a[0].lead.len(), b[0].lead.len()), (1, 1, 6, 5));
        let lead: Vec<bool> = a[0].lead[5..].iter().chain(&a[0].bits).copied().collect();
        assert_eq!(lead, b[0].bits, "the late file's bytes behind its marker's last bit");
        // The end pair is no bit, and a tone between leaves the stream no lead.
        assert!(bits_behind(&end, 565, 1130, 80).is_empty());
        let tone = Block::new(Body::PureTone { pulse_len: 2168, count: 2 });
        let toned = vec![pulses(&six), tone, late[1].clone()];
        assert!(streams(&toned, &[], 80)[0].lead.is_empty());
    }

    #[test]
    fn blocks_of_one_kind_are_no_signal_pair() {
        let (bits, p) = marker();
        assert!(signal_pairs(std::slice::from_ref(&p), std::slice::from_ref(&p), 80).is_empty());
        assert!(signal_pairs(std::slice::from_ref(&bits), std::slice::from_ref(&bits), 80).is_empty());
    }
}
