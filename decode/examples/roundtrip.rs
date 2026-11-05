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
//! the decode's by their bytes, a last byte by the bits of it that play (a file may carry
//! anything in the rest). Pure data blocks that play straight on behind a block of bytes, with no
//! pause and no tone between, are one stream with it, as a loader reads them and the decoder
//! writes them: a file may cut one stream into parts wherever its loader's own bookkeeping does.
//! Every line of the report is one of:
//!
//! - `tape I: KIND …` and `read J: KIND …`, the two inventories;
//! - `finding J: …`, each of the decode's findings (`finding -: …` for the recording as a whole);
//! - `match I J [notes]`, a tape block read back with its bytes, with what else differs in the
//!   notes (the kind it was written as, the parts the tape cut it into, its pause, a turbo
//!   block's pilot count);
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
use tapeti_core::audio::{encode_wav, render_tape, RenderOptions};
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
    let carrying = streams(&tape.blocks);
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

    let differences = report(&tape.blocks, &carrying, &got);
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

/// A stream of bytes on the tape: the block at `first` and the pure data blocks up to `last`
/// that play straight on behind it, their bits joined.
struct Stream {
    first: usize,
    last: usize,
    bytes: Vec<u8>,
    used: u8,
}

/// The tape's streams of bytes ([`Stream`]): each block that carries bytes, with every pure data
/// block behind it that follows with no pause, nothing that plays coming between, at the same
/// bit timings: a flag at another speed in front of its bytes, as ZetaLoad's, is a block of its
/// own to the loader and to the decoder.
fn streams(tape: &[Block]) -> Vec<Stream> {
    let mut out: Vec<Stream> = Vec::new();
    let mut open = false;
    let timings = |b: &Block| match &b.body {
        Body::Turbo { zero, one, .. } | Body::PureData { zero, one, .. } => Some((*zero, *one)),
        _ => None,
    };
    for (i, b) in tape.iter().enumerate() {
        let Some((bytes, used)) = bytes_of(b) else {
            // A tone or a pulse sequence plays; groups, texts and the like do not.
            open &= !matches!(
                b.body,
                Body::PureTone { .. } | Body::PulseSeq { .. } | Body::Pause { .. } | Body::Csw { .. }
            );
            continue;
        };
        match out.last_mut() {
            Some(s)
                if open
                    && matches!(b.body, Body::PureData { .. })
                    && timings(b) == timings(&tape[s.last]) =>
            {
                let bits = s.bytes.iter().enumerate().flat_map(|(k, &v)| {
                    let n = if k + 1 == s.bytes.len() { s.used } else { 8 };
                    (0..n).map(move |j| v >> (7 - j) & 1 == 1)
                });
                let more = bytes.iter().enumerate().flat_map(|(k, &v)| {
                    let n = if k + 1 == bytes.len() { used } else { 8 };
                    (0..n).map(move |j| v >> (7 - j) & 1 == 1)
                });
                let all: Vec<bool> = bits.chain(more).collect();
                s.bytes = all
                    .chunks(8)
                    .map(|c| c.iter().enumerate().fold(0, |a, (j, &x)| a | u8::from(x) << (7 - j)))
                    .collect();
                s.used = match all.len() % 8 {
                    0 => 8,
                    n => n as u8,
                };
                s.last = i;
            }
            _ => out.push(Stream { first: i, last: i, bytes, used }),
        }
        open = pause_of(b) == Some(0);
    }
    out
}

/// The bytes a block carries and the bits of its last byte, for the blocks that carry any: the
/// last byte as it plays, its bits past those 0.
fn bytes_of(b: &Block) -> Option<(Vec<u8>, u8)> {
    let (data, used) = match &b.body {
        Body::Standard { data, .. } => (data, 8),
        Body::Turbo { data, used_bits, .. }
        | Body::PureData { data, used_bits, .. }
        | Body::Direct { data, used_bits, .. } => (data, *used_bits),
        _ => return None,
    };
    let mut played = data.clone();
    if let Some(last) = played.last_mut() {
        *last &= 0xFFu8 << (8 - used.clamp(1, 8));
    }
    Some((played, used))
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

/// Lines the tape's streams of bytes `carrying` up with the decode's, gathered the same way, and
/// prints the result; the number of differences.
fn report(tape: &[Block], carrying: &[Stream], got: &Decoded) -> usize {
    let decoded = streams(&got.blocks);
    let read: Vec<usize> = decoded.iter().map(|s| s.first).collect();
    let same = |s: &Stream, k: usize| {
        let d = &decoded[k];
        s.bytes == d.bytes && (s.used == d.used || s.bytes.is_empty())
    };
    // The longest common run of blocks read back with their bytes, then the stretches between
    // one pair and the next paired off in order as readings of other bytes.
    let (n, m) = (carrying.len(), read.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for a in (0..n).rev() {
        for b in (0..m).rev() {
            lcs[a][b] =
                if same(&carrying[a], b) { lcs[a + 1][b + 1] + 1 } else { lcs[a + 1][b].max(lcs[a][b + 1]) };
        }
    }
    let mut pairs = Vec::new();
    let (mut a, mut b) = (0, 0);
    while a < n && b < m {
        if same(&carrying[a], b) {
            pairs.push((a, b));
            a += 1;
            b += 1;
        } else if lcs[a + 1][b] >= lcs[a][b + 1] {
            a += 1;
        } else {
            b += 1;
        }
    }
    pairs.push((n, m));

    let mut differences = 0;
    let (mut a, mut b) = (0, 0);
    for &(pa, pb) in &pairs {
        // The stretch before this pair: tape blocks `a..pa`, read blocks `b..pb`, none alike.
        let gap_a: Vec<usize> = (a..pa).collect();
        let gap_b: Vec<usize> = (b..pb).collect();
        for k in 0..gap_a.len().max(gap_b.len()) {
            differences += 1;
            match (gap_a.get(k), gap_b.get(k)) {
                (Some(&x), Some(&y)) => {
                    let (i, j) = (carrying[x].first, read[y]);
                    let (p, pb) = (&carrying[x].bytes, carrying[x].used);
                    let (q, qb) = (&decoded[y].bytes, decoded[y].used);
                    let where_ = match p.iter().zip(q.iter()).position(|(c, d)| c != d) {
                        Some(k) => format!("byte {k} of {} ({:#04x} read {:#04x})", p.len(), p[k], q[k]),
                        None if p.len() != q.len() => format!("len {} read {}", p.len(), q.len()),
                        None => format!("bits {pb} read {qb}"),
                    };
                    println!("differ {i} {j} {where_}");
                }
                (Some(&x), None) => {
                    let i = carrying[x].first;
                    // What the decode holds where the block should be: the blocks between the
                    // paired neighbours that carry no bytes (raw signal, a pause).
                    let after = if b == 0 { 0 } else { read[b - 1] + 1 };
                    let before = read.get(pb).copied().unwrap_or(got.blocks.len());
                    let there: Vec<String> = (after..before)
                        .filter(|&j| bytes_of(&got.blocks[j]).is_none())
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
            let last = carrying[pa].last;
            let mut notes = Vec::new();
            if last > i {
                let parts = (i..=last).filter(|&k| bytes_of(&tape[k]).is_some()).count();
                notes.push(format!("{parts} parts"));
            }
            match (&tape[i].body, &got.blocks[j].body) {
                (Body::Turbo { pilot_len: x, .. }, Body::Turbo { pilot_len: y, .. }) => {
                    if x != y {
                        notes.push(format!("pilot_len {x} read {y}"));
                    }
                }
                (x, y) if std::mem::discriminant(x) != std::mem::discriminant(y) => {
                    notes.push(format!(
                        "read as {}",
                        describe(&got.blocks[j]).split(' ').next().unwrap_or("?")
                    ));
                }
                _ => {}
            }
            // The tape's pause is the block's own and every pause block up to the next sound.
            let mut want = u32::from(pause_of(&tape[last]).unwrap_or(0));
            for b in &tape[last + 1..] {
                match &b.body {
                    Body::Pause { pause } => want += u32::from(*pause),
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
    differences
}
