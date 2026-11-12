// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Bytes and pulses nobody wrote: the readers that take a block's bytes for a loader's code or
//! tables, and whole decodes, on cut, changed and random input.
//!
//! Nothing is asked of what they answer but that they answer: no panic, no decode that never
//! ends, and a result both apps can show and save. Every case comes from a seed, so one that fails
//! is run again alone with `ARBITRARY_FROM=seed ARBITRARY_CASES=1`; `ARBITRARY_CASES` alone runs
//! each test over that many seeds in place of its own count, and `ARBITRARY_KEEP=dir` writes the
//! pulse lengths of each changed tape decoded there, one a line, as `seed-N.pulses`.

mod common;

use common::degrade::stereo_wav;
use common::Rng;
use std::collections::{BTreeMap, HashMap};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, Once};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};
use tapeti_core::audio::{encode_wav, playback_order, render_tape, FlowOptions, RenderOptions};
use tapeti_core::bits::{crypt_key_for, crypt_preset_for, encrypt_bytes};
use tapeti_core::parser::parse_tzx;
use tapeti_core::types::{Block, Body};
use tapeti_core::writer::serialize_tzx;
use tapeti_decode::entry::{decode_file, decode_pulses_as, tape_band, Channels, DecodeError, Decoded};
use tapeti_decode::loaders::speedlock::{self, Loads};
use tapeti_decode::loaders::{biturbo, bleepload, dinaload, edge, softlock, zeta};
use tapeti_decode::loaders::{gb_max_routine, recognise, Loaders};
use tapeti_decode::pulses::{from_tstates, of_blocks};
use tapeti_decode::readers::Channel;
use tapeti_decode::waveform::filter::Filter;

/// How long one case may run before it counts as never ending. A whole sample decodes in well
/// under a second; the unoptimised build and a loaded machine are what the rest is for.
const LIMIT: Duration = Duration::from_secs(120);

/// How long a decode that ran past [`LIMIT`] is given to stop once its cancel flag is set.
const CANCEL_WITHIN: Duration = Duration::from_secs(10);

fn below(r: &mut Rng, n: usize) -> usize {
    ((r.unit() * n as f64) as usize).min(n.saturating_sub(1))
}

/// A number under one of `sizes`, so that the small ones come up as often as the large.
fn under(r: &mut Rng, sizes: &[usize]) -> usize {
    let most = sizes[below(r, sizes.len())];
    below(r, most)
}

fn chance(r: &mut Rng, p: f64) -> bool {
    r.unit() < p
}

fn byte(r: &mut Rng) -> u8 {
    below(r, 256) as u8
}

fn bytes(r: &mut Rng, n: usize) -> Vec<u8> {
    (0..n).map(|_| byte(r)).collect()
}

/// The seeds a test runs: its own count from 0, or what the environment asks.
fn seeds(own: usize) -> std::ops::Range<u64> {
    let var = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let from = var("ARBITRARY_FROM").unwrap_or(0);
    from..from + var("ARBITRARY_CASES").unwrap_or(own as u64)
}

/// The synthetic tapes, each with its file's name.
fn samples() -> Vec<(String, Vec<Block>)> {
    let mut all: Vec<_> = std::fs::read_dir("../core/tests/samples")
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "tzx"))
        .map(|p| {
            let name = p.file_stem().unwrap().to_string_lossy().into_owned();
            (name, parse_tzx(&std::fs::read(&p).unwrap()).unwrap().blocks)
        })
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(all.len() >= 12, "the samples are where the tests expect them");
    all
}

fn data_of(b: &Block) -> Option<&Vec<u8>> {
    match &b.body {
        Body::Standard { data, .. } | Body::Turbo { data, .. } | Body::PureData { data, .. } => Some(data),
        _ => None,
    }
}

fn data_mut(b: &mut Block) -> Option<&mut Vec<u8>> {
    match &mut b.body {
        Body::Standard { data, .. } | Body::Turbo { data, .. } | Body::PureData { data, .. } => Some(data),
        _ => None,
    }
}

/// Every block of bytes the samples carry.
fn corpus(samples: &[(String, Vec<Block>)]) -> Vec<Vec<u8>> {
    samples.iter().flat_map(|(_, t)| t.iter().filter_map(data_of).cloned()).collect()
}

// What went wrong, and where.

/// The last panic of each thread running a case: where and what.
static PANICS: Mutex<Option<HashMap<ThreadId, String>>> = Mutex::new(None);

/// The name of the threads whose panics are kept for the report in place of being printed.
const CASE_THREAD: &str = "arbitrary case";

fn keep_panics() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if thread::current().name() != Some(CASE_THREAD) {
                return default(info);
            }
            let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            let what = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_default();
            let mut all = PANICS.lock().unwrap_or_else(|e| e.into_inner());
            all.get_or_insert_with(HashMap::new).insert(thread::current().id(), format!("{at}: {what}"));
        }));
    });
}

fn last_panic(id: ThreadId) -> String {
    let mut all = PANICS.lock().unwrap_or_else(|e| e.into_inner());
    all.get_or_insert_with(HashMap::new).remove(&id).unwrap_or_else(|| "a panic".into())
}

/// What a test found: each failure once, with the first case that showed it and how many did.
#[derive(Default)]
struct Report {
    failures: BTreeMap<String, (String, usize)>,
    slowest: Vec<(f64, String)>,
}

impl Report {
    fn fail(&mut self, what: String, case: &str) {
        self.failures.entry(what).or_insert_with(|| (case.to_string(), 0)).1 += 1;
    }

    fn took(&mut self, seconds: f64, case: &str) {
        self.slowest.push((seconds, case.to_string()));
        self.slowest.sort_by(|a, b| b.0.total_cmp(&a.0));
        self.slowest.truncate(5);
    }

    fn settle(self) {
        for (seconds, case) in &self.slowest {
            eprintln!("{seconds:8.2} s  {case}");
        }
        let lines: Vec<String> = self
            .failures
            .iter()
            .map(|(what, (case, n))| format!("{what}\n    first in {case}, {n} case(s)"))
            .collect();
        assert!(lines.is_empty(), "{} failure(s):\n{}", lines.len(), lines.join("\n"));
    }
}

/// How a watched case ended.
enum Ended<T> {
    Returned(T, f64),
    Panicked(String),
    /// Past [`LIMIT`]; whether setting the cancel flag then stopped it.
    Stuck {
        cancelled: bool,
    },
}

/// Runs `f` on a thread of its own and waits for it no longer than [`LIMIT`]: a case that never
/// ends is left running and reported, so the rest still run. The thread has the stack a thread
/// has unless it asks for another, which is what the apps decode on.
fn watched<T: Send + 'static>(cancel: &Arc<AtomicBool>, f: impl FnOnce() -> T + Send + 'static) -> Ended<T> {
    keep_panics();
    let (tx, rx) = mpsc::channel();
    let began = Instant::now();
    let handle = thread::Builder::new()
        .name(CASE_THREAD.into())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .unwrap();
    match rx.recv_timeout(LIMIT) {
        Ok(v) => Ended::Returned(v, began.elapsed().as_secs_f64()),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let id = handle.thread().id();
            let _ = handle.join();
            Ended::Panicked(last_panic(id))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            cancel.store(true, Ordering::Relaxed);
            Ended::Stuck { cancelled: rx.recv_timeout(CANCEL_WITHIN).is_ok() }
        }
    }
}

/// Runs `case` for each seed over the machine's cores and gathers what they report.
fn over_seeds(own: usize, case: impl Fn(u64, &mut Report) + Sync) {
    let seeds = seeds(own);
    let next = AtomicUsize::new(0);
    let report = Mutex::new(Report::default());
    let workers = thread::available_parallelism().map_or(2, |n| n.get()).min(seeds.clone().count().max(1));
    thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let seed = seeds.start + next.fetch_add(1, Ordering::Relaxed) as u64;
                if seed >= seeds.end {
                    break;
                }
                let mut mine = Report::default();
                case(seed, &mut mine);
                let mut all = report.lock().unwrap();
                for (what, (first, n)) in mine.failures {
                    let entry = all.failures.entry(what).or_insert((first, 0));
                    entry.1 += n;
                }
                for (seconds, label) in mine.slowest {
                    all.took(seconds, &label);
                }
            });
        }
    });
    report.into_inner().unwrap().settle();
}

// The readers of a block's bytes.

/// A value a length, a count or an address breaks on.
fn edge_byte(r: &mut Rng) -> u8 {
    [0x00, 0x01, 0x02, 0x7F, 0x80, 0xFE, 0xFF][below(r, 7)]
}

/// `data` changed in a few places: bytes at random, values a count breaks on, two bytes as one
/// word of them, a stretch from elsewhere in the block, the end cut off or bytes added.
fn changed(data: &[u8], r: &mut Rng) -> Vec<u8> {
    let mut d = data.to_vec();
    for _ in 0..1 + below(r, 6) {
        if d.is_empty() {
            break;
        }
        // The front of a block is where a loader's code and tables are.
        let at = if chance(r, 0.5) { below(r, d.len().min(0x200)) } else { below(r, d.len()) };
        match below(r, 6) {
            0 => d[at] = byte(r),
            1 => d[at] = edge_byte(r),
            2 => {
                let v = edge_byte(r);
                d[at] = v;
                if let Some(next) = d.get_mut(at + 1) {
                    *next = if chance(r, 0.5) { v } else { edge_byte(r) };
                }
            }
            3 => d[at] ^= 1 << below(r, 8),
            4 => {
                let n = 1 + below(r, 32.min(d.len()));
                let from = below(r, d.len() - n + 1);
                let to = at.min(d.len() - n);
                d.copy_within(from..from + n, to);
            }
            _ => {
                d.remove(at);
            }
        }
    }
    if chance(r, 0.15) {
        d.truncate(below(r, d.len() + 1));
    } else if chance(r, 0.1) {
        let n = below(r, 300);
        d.extend(bytes(r, n));
    }
    d
}

/// Bytes of the kinds a walk through code looks for, in no order that means anything.
fn code_soup(r: &mut Rng, n: usize) -> Vec<u8> {
    const OPCODES: [u8; 24] = [
        0x00, 0x01, 0x11, 0x19, 0x21, 0x32, 0x3A, 0x3E, 0xC3, 0xC9, 0xCD, 0xD5, 0xDD, 0xE1, 0xED, 0xFD, 0xFF,
        0x18, 0x20, 0x28, 0x10, 0xB0, 0x5B, 0xFE,
    ];
    (0..n).map(|_| if chance(r, 0.7) { OPCODES[below(r, OPCODES.len())] } else { byte(r) }).collect()
}

/// Every reader of a block's bytes, on `data`.
fn read_every_way(data: &[u8], r: &mut Rng) {
    let _ = recognise(data);
    let _ = gb_max_routine(data);
    let _ = biturbo::calls(data);
    let _ = bleepload::first_length(data);
    let _ = bleepload::chain_step(data);
    let _ = bleepload::opens_group(data);
    let _ = bleepload::ends_group(data);
    let plain = dinaload::plain(data);
    let _ = dinaload::stream(data);
    let _ = dinaload::stream(&plain);
    let _ = edge::routine(data);
    let _ = edge::table(data);
    // ZetaLoad's key is its own inverse, so this is both a block as stored and one in the clear.
    let turned = zeta::decrypt(data);
    for d in [data, &turned[..]] {
        let _ = zeta::call_length(d);
        let _ = zeta::table(d);
    }
    let _ = speedlock::load_address(data);
    let at = u16::from_le_bytes([byte(r), byte(r)]);
    for loads in [Loads::Unknown, Loads::Fixed, Loads::At(at)] {
        if let Some(walk) = speedlock::Walk::of(data, loads) {
            walk_speedlock(walk, r);
        }
    }
    if let Some(walk) = softlock::Walk::new(data) {
        walk_softlock(walk, r);
    }
}

/// A SpeedLock walk through sub-blocks of the length it asks, of another, and re-keys.
fn walk_speedlock(mut walk: speedlock::Walk, r: &mut Rng) {
    for _ in 0..24 {
        let key = walk.key();
        let sub = match below(r, 4) {
            0 => encrypt_bytes(&[0x3E, byte(r)], key.xor, key.add),
            1 => {
                let n = below(r, 40);
                bytes(r, n)
            }
            _ => {
                let n = walk.expect().unwrap_or(1 + below(r, 300));
                bytes(r, n)
            }
        };
        walk.loaded(&sub);
        let _ = (walk.keys().len(), walk.base());
        let _ = speedlock::keyed_name(7, 1, walk.keys());
    }
}

/// A Softlock walk through steps whose loads land anywhere, on the walk's own code among it.
fn walk_softlock(mut walk: softlock::Walk, r: &mut Rng) {
    for _ in 0..24 {
        let mut descriptor = [byte(r), byte(r), byte(r), byte(r)];
        if chance(r, 0.5) {
            // An address at the walk's own memory, `5B00h` to `5B3Fh`, mirrored as it plays.
            let address = softlock::WALK_AT.wrapping_add(below(r, 0x60) as u16).wrapping_sub(0x10);
            let [lo, hi] = address.to_le_bytes();
            (descriptor[2], descriptor[3]) = (lo.reverse_bits(), hi.reverse_bits());
        }
        if chance(r, 0.5) {
            descriptor[1] = if chance(r, 0.5) { 0 } else { 0xFF };
        }
        match walk.step(descriptor) {
            Some(softlock::Step::Load { count, address, .. }) => {
                let n = usize::from(count) + 1;
                walk.store(address, &bytes(r, n.min(0x400)));
                if n > 0x400 {
                    walk.store(address.wrapping_add(0x400), &vec![edge_byte(r); n - 0x400]);
                }
            }
            Some(softlock::Step::Returns { .. }) | None => {}
        }
        let _ = (walk.tail(), walk.over());
    }
}

/// A SpeedLock Block 1 whose opening and table a key makes appear, the entries anything.
fn speedlock_block_1(r: &mut Rng) -> Vec<u8> {
    let n = 18 + below(r, 400);
    let mut image = bytes(r, n);
    let word = |r: &mut Rng| if chance(r, 0.5) { [edge_byte(r), edge_byte(r)] } else { [byte(r), byte(r)] };
    let (ix, de) = (word(r), word(r));
    let opening = [0xDD, 0x21, ix[0], ix[1], 0x11, de[0], de[1]];
    let at = below(r, 8);
    if chance(r, 0.8) {
        image[at..at + opening.len()].copy_from_slice(&opening);
    }
    if chance(r, 0.8) {
        let table = if chance(r, 0.5) { speedlock::TABLE_AT[below(r, 2)] } else { below(r, image.len()) };
        let mut at = table;
        let first: &[u8] =
            if chance(r, 0.5) { &speedlock::TABLE_FIRST } else { &[0x00, 0x80, 0x10, 0x00, 0x11] };
        for k in 0..1 + below(r, 12) {
            let entry: Vec<u8> = match k {
                0 => first.to_vec(),
                _ => [&word(r)[..], &word(r)[..], &[0x10 + below(r, 8) as u8]].concat(),
            };
            for (i, b) in entry.into_iter().enumerate() {
                if let Some(slot) = image.get_mut(at + i) {
                    *slot = b;
                }
            }
            at += speedlock::TABLE_ENTRY;
        }
    }
    let key = speedlock::KEYS[below(r, speedlock::KEYS.len())];
    encrypt_bytes(&image, key.xor, key.add)
}

#[test]
fn the_readers_of_a_block_s_bytes_answer_every_prefix_of_every_sample_block() {
    // A reader that looks at an offset without asking how long the block is fails on the block
    // cut just short of it.
    let corpus = corpus(&samples());
    let failures = Mutex::new(Report::default());
    let next = AtomicUsize::new(0);
    thread::scope(|s| {
        for _ in 0..thread::available_parallelism().map_or(2, |n| n.get()) {
            s.spawn(|| loop {
                let k = next.fetch_add(1, Ordering::Relaxed);
                let Some(block) = corpus.get(k) else { break };
                let block = block.clone();
                let n = block.len();
                // Every length up to where the fixed offsets lie and near the end, a sample of
                // the rest.
                let lengths: Vec<usize> =
                    (0..=n).filter(|&l| l <= 0x600 || n - l <= 0x140 || l % 61 == 0).collect();
                let label = format!("sample block {k} of {n} bytes");
                let ended = watched(&Arc::new(AtomicBool::new(false)), move || {
                    let mut r = Rng::new(k as u64 + 1);
                    let mut failed = Vec::new();
                    for l in lengths {
                        if catch_unwind(AssertUnwindSafe(|| read_every_way(&block[..l], &mut r))).is_err() {
                            failed.push((last_panic(thread::current().id()), l));
                        }
                    }
                    failed
                });
                let mut report = failures.lock().unwrap();
                match ended {
                    Ended::Returned(failed, _) => {
                        for (what, l) in failed {
                            report.fail(what, &format!("{label} cut to {l}"));
                        }
                    }
                    Ended::Panicked(what) => report.fail(what, &label),
                    Ended::Stuck { .. } => report.fail("a reader never ended".into(), &label),
                }
            });
        }
    });
    failures.into_inner().unwrap().settle();
}

#[test]
fn the_readers_of_a_block_s_bytes_answer_changed_and_random_bytes() {
    let corpus = Arc::new(corpus(&samples()));
    // Each seed is a batch, so that a thread is started for many cases and not for each.
    const BATCH: usize = 400;
    over_seeds(16, |seed, report| {
        let corpus = corpus.clone();
        let ended = watched(&Arc::new(AtomicBool::new(false)), move || {
            let mut r = Rng::new(0xB10C_0000 + seed);
            let mut failed = Vec::new();
            for case in 0..BATCH {
                let n = under(&mut r, &[8, 300, 8000, 70000]);
                let (kind, data) = match below(&mut r, 8) {
                    0 => ("random bytes", bytes(&mut r, n)),
                    1 => ("code-like bytes", code_soup(&mut r, n.min(2000))),
                    2 => ("a SpeedLock Block 1", speedlock_block_1(&mut r)),
                    _ => ("a changed sample block", changed(&corpus[below(&mut r, corpus.len())], &mut r)),
                };
                if catch_unwind(AssertUnwindSafe(|| read_every_way(&data, &mut r))).is_err() {
                    failed.push((last_panic(thread::current().id()), format!("{kind}, case {case}")));
                }
            }
            failed
        });
        match ended {
            Ended::Returned(failed, _) => {
                for (what, case) in failed {
                    report.fail(what, &format!("seed {seed}: {case}"));
                }
            }
            Ended::Panicked(what) => report.fail(what, &format!("seed {seed}")),
            Ended::Stuck { .. } => report.fail("a reader never ended".into(), &format!("seed {seed}")),
        }
    });
}

// The loaders' own blocks, changed where their readers look.

/// The XOR of `data` but its last byte, put in its last byte: the check a standard block or a
/// loader's block holds, so that a block changed inside is still one the reader is handed.
fn checked(mut data: Vec<u8>) -> Vec<u8> {
    if let Some((last, rest)) = data.split_last_mut() {
        *last = rest.iter().fold(0, |x, &b| x ^ b);
    }
    data
}

/// A word changed as a count or an address breaks: a value at an edge, one a step off, or any.
fn changed_word(w: u16, r: &mut Rng) -> u16 {
    match below(r, 4) {
        0 => u16::from_le_bytes([edge_byte(r), edge_byte(r)]),
        1 => w.wrapping_add(below(r, 13) as u16).wrapping_sub(6),
        2 => w ^ 1 << below(r, 16),
        _ => u16::from_le_bytes([byte(r), byte(r)]),
    }
}

/// `data` with one to four of the bytes at `places` changed, as [`changed`] changes a byte.
fn changed_at(data: &mut [u8], places: &[usize], r: &mut Rng) {
    let places: Vec<usize> = places.iter().copied().filter(|&p| p < data.len()).collect();
    if places.is_empty() {
        return;
    }
    for _ in 0..1 + below(r, 4) {
        let p = places[below(r, places.len())];
        data[p] = match below(r, 4) {
            0 => byte(r),
            1 => edge_byte(r),
            2 => data[p] ^ 1 << below(r, 8),
            _ => data[p].wrapping_add(below(r, 5) as u8).wrapping_sub(2),
        };
    }
}

/// Code that branches on flags a walk through it does not follow, again and again: a few
/// instructions, conditional jumps among them, repeated up to thousands of times.
fn branching_code(r: &mut Rng) -> Vec<u8> {
    const PIECES: [&[u8]; 11] = [
        &[0x20, 0x00],
        &[0x28, 0x00],
        &[0x30, 0x00],
        &[0x38, 0x00],
        &[0x10, 0x00],
        &[0x20, 0x02, 0x3E, 0x01],
        &[0x38, 0x01, 0x00],
        &[0xB7],
        &[0x00],
        &[0xAF],
        &[0xFE, 0x07],
    ];
    let unit: Vec<u8> = (0..1 + below(r, 4)).flat_map(|_| PIECES[below(r, PIECES.len())].to_vec()).collect();
    let mut code = unit.repeat(1 + under(r, &[4, 64, 4096]));
    code.truncate(0x4000);
    code
}

/// `header`, a Biturbo part header, with other code behind its stub: code put in front of what the
/// stub copies, over a stretch of it, or all it copies changed. The stub's destination and length
/// are set to match and the check byte made to hold, so that the header's first checks pass and
/// the code is walked.
fn biturbo_header_changed(header: &[u8], r: &mut Rng) -> Vec<u8> {
    // The stub: `DI; LD SP,nn; LD HL,0013h; ADD HL,BC; LD DE,dest; LD BC,len; LDIR; JP dest`.
    let at = header
        .windows(8)
        .position(|w| w[..2] == [0xF3, 0x31] && w[4..] == [0x21, 0x13, 0x00, 0x09])
        .expect("a part header holds its stub");
    let word = |i: usize| u16::from_le_bytes([header[at + i], header[at + i + 1]]);
    let (dest, len) = (word(9), usize::from(word(12)));
    let from = at + 19;
    let end = (from + len).min(header.len() - 1);
    let image = &header[from..end];
    let code = |r: &mut Rng| {
        if chance(r, 0.6) {
            branching_code(r)
        } else {
            let n = 1 + below(r, 600);
            code_soup(r, n)
        }
    };
    let (dest, image) = match below(r, 3) {
        0 => {
            let c = code(r);
            (dest.wrapping_sub(c.len() as u16), [c, image.to_vec()].concat())
        }
        1 => {
            let mut c = code(r);
            let start = below(r, image.len() + 1);
            c.truncate(image.len() - start);
            let mut image = image.to_vec();
            image[start..start + c.len()].copy_from_slice(&c);
            (dest, image)
        }
        _ => (dest, changed(image, r)),
    };
    let dest = if chance(r, 0.1) { changed_word(dest, r) } else { dest };
    let mut h = header[..at + 9].to_vec();
    h.extend(dest.to_le_bytes());
    h.push(0x01);
    h.extend((image.len() as u16).to_le_bytes());
    h.extend([0xED, 0xB0, 0xC3]);
    h.extend(dest.to_le_bytes());
    h.extend(image);
    h.extend(&header[end..]);
    checked(h)
}

/// `loader`, a block carrying Edge's routine, with its table's head or entries changed: where the
/// table lies, how many entries it has, where the routine's base is, an entry's count or address.
fn edge_table_changed(loader: &[u8], r: &mut Rng) -> Vec<u8> {
    let start = edge::routine(loader).expect("the block carries the routine");
    let word = |i: usize| u16::from_le_bytes([loader[start + i], loader[start + i + 1]]);
    let base = word(edge::JUMP_AT + 1).wrapping_sub(edge::BIT_LOOP);
    let top = word(4);
    let n = usize::from(loader[start + 7]).max(1);
    // The head's `nn` and `n` and the bit loop's jump, then each entry's six bytes and those of the
    // entries the head would count past its own.
    let mut places: Vec<usize> =
        [1, 2, 4, 5, 7, edge::JUMP_AT + 1, edge::JUMP_AT + 2].map(|i| start + i).to_vec();
    for k in 1..=n + 2 {
        let entry = usize::from(top.wrapping_sub(6 * k as u16).wrapping_sub(base));
        places.extend((0..6).map(|i| start + entry + i));
    }
    let mut d = loader.to_vec();
    changed_at(&mut d, &places, r);
    if chance(r, 0.15) {
        let to = places[below(r, places.len())].min(d.len());
        d.truncate(to);
        return d;
    }
    checked(d)
}

/// What BleepLoad's walk reads of a sub-block: the index, the load address's high byte, `k`, the
/// code at `FF05h + k` and the next length's byte at `FF08h + k`, by their offsets in the block.
fn bleepload_descriptor(data: &[u8]) -> Vec<usize> {
    let k = match data.get(0x105) {
        Some(0) => 256,
        Some(&k) => usize::from(k),
        None => 0,
    };
    [0x102, 0x104, 0x105, 0x106, 0x109, 0x106 + k, 0x107 + k, 0x108 + k, 0x109 + k].to_vec()
}

/// `block`, BleepLoad's loader block or one of its sub-blocks, with what the walk reads of it
/// changed: the loader's first length and the variable it is kept in, or a sub-block's descriptor.
/// The parity is made to hold, and where the change leaves a group's first sub-block, the check
/// byte the groups' reader asks of one too, so that the walk goes on behind it.
fn bleepload_changed(block: &[u8], r: &mut Rng) -> Vec<u8> {
    let mut d = block.to_vec();
    if bleepload::first_length(block).is_some() {
        // `LD A,(nn); LD DE,0109h` and `LD A,n; LD (nn),A`.
        let read = block.windows(6).position(|w| w[0] == 0x3A && w[3..] == [0x11, 0x09, 0x01]).unwrap();
        let var = [block[read + 1], block[read + 2]];
        let set = block.windows(5).position(|w| w[0] == 0x3E && w[2] == 0x32 && w[3..] == var).unwrap();
        changed_at(&mut d, &[read + 1, read + 2, set + 1, set + 3, set + 4], r);
    } else {
        changed_at(&mut d, &bleepload_descriptor(block), r);
        if chance(r, 0.5) && d.len() == bleepload::GROUP_LEN {
            d[0x102] = 0;
            d[0x109] = d[2..0x109].iter().fold(0, |x, &b| x ^ b);
        }
    }
    if chance(r, 0.1) {
        let n = below(r, d.len() + 1);
        d.truncate(n);
        return d;
    }
    checked(d)
}

/// Whether `data` is a block one of the generators above changes, and which.
#[derive(Clone, Copy, Debug, PartialEq)]
enum LoaderBlock {
    BiturboHeader,
    EdgeTable,
    BleepLoad,
}

fn loader_block(data: &[u8]) -> Option<LoaderBlock> {
    if biturbo::calls(data).is_some() {
        Some(LoaderBlock::BiturboHeader)
    } else if edge::table(data).is_some() {
        Some(LoaderBlock::EdgeTable)
    } else if bleepload::first_length(data).is_some() || bleepload::chain_step(data).is_some() {
        Some(LoaderBlock::BleepLoad)
    } else {
        None
    }
}

fn loader_block_changed(kind: LoaderBlock, data: &[u8], r: &mut Rng) -> Vec<u8> {
    match kind {
        LoaderBlock::BiturboHeader => biturbo_header_changed(data, r),
        LoaderBlock::EdgeTable => edge_table_changed(data, r),
        LoaderBlock::BleepLoad => bleepload_changed(data, r),
    }
}

#[test]
fn the_readers_of_a_loader_s_code_and_tables_answer_them_changed_inside() {
    // Random bytes seldom get past a part header's stub or a table's head, so these keep the
    // samples' own loader blocks and change what lies behind.
    let blocks: Vec<(LoaderBlock, Vec<u8>)> =
        corpus(&samples()).into_iter().filter_map(|d| loader_block(&d).map(|k| (k, d))).collect();
    for kind in [LoaderBlock::BiturboHeader, LoaderBlock::EdgeTable, LoaderBlock::BleepLoad] {
        assert!(blocks.iter().any(|(k, _)| *k == kind), "no sample block for {kind:?}");
    }
    let blocks = Arc::new(blocks);
    const BATCH: usize = 200;
    over_seeds(16, |seed, report| {
        let blocks = blocks.clone();
        let ended = watched(&Arc::new(AtomicBool::new(false)), move || {
            let mut r = Rng::new(0x10AD_0000 + seed);
            let mut failed = Vec::new();
            for case in 0..BATCH {
                let (kind, block) = &blocks[below(&mut r, blocks.len())];
                let data = loader_block_changed(*kind, block, &mut r);
                if catch_unwind(AssertUnwindSafe(|| read_every_way(&data, &mut r))).is_err() {
                    failed.push((last_panic(thread::current().id()), format!("{kind:?}, case {case}")));
                }
            }
            failed
        });
        match ended {
            Ended::Returned(failed, _) => {
                for (what, case) in failed {
                    report.fail(what, &format!("seed {seed}: {case}"));
                }
            }
            Ended::Panicked(what) => report.fail(what, &format!("seed {seed}")),
            Ended::Stuck { .. } => report.fail("a reader never ended".into(), &format!("seed {seed}")),
        }
    });
}

#[test]
fn a_group_s_name_is_read_whatever_it_says() {
    // A group's name comes from any TZX file a user opens: the decrypt presets and the part
    // numbering read it.
    let key = speedlock::KEYS[1];
    let names = [
        speedlock::group_name(7, 2),
        speedlock::keyed_name(7, 2, &[(1, key)]),
        speedlock::keyed_name(5, 12, &[(1, key), (5, speedlock::KEYS[0])]),
        "SpeedLock 99999999999999999999 block 99999999999999999999999 (XOR 1FF, ADD 100; from 99999999999999999999: XOR C1, ADD 11)".into(),
        "SpeedLock 7 block 2 (XOR é1, ADD 11; from é: XOR 5A, ADD é)".into(),
        "SpeedLock é block é".into(),
    ];
    let mut r = Rng::new(7);
    let mut tried = Vec::new();
    for name in &names {
        let chars: Vec<char> = name.chars().collect();
        // Every cut, and every character dropped or made one of more bytes than it was.
        for cut in 0..=chars.len() {
            tried.push(chars[..cut].iter().collect::<String>());
            tried.push(chars[cut..].iter().collect::<String>());
        }
        for at in 0..chars.len() {
            let mut dropped = chars.clone();
            dropped.remove(at);
            tried.push(dropped.into_iter().collect());
            for other in ['é', '\u{1F}', '9', ';', ':', ',', '(', ' '] {
                let mut put = chars.clone();
                put[at] = other;
                tried.push(put.into_iter().collect());
            }
        }
        for _ in 0..200 {
            let mut c = chars.clone();
            for _ in 0..1 + below(&mut r, 4) {
                let at = below(&mut r, c.len());
                c.swap(at, below(&mut r, chars.len()));
            }
            tried.push(c.into_iter().collect());
        }
    }
    for name in &tried {
        let _ = speedlock::parse_group_name(name);
        let _ = crypt_preset_for(name);
        for nth in [0, 1, 2, 5, usize::MAX] {
            let _ = crypt_key_for(name, nth);
        }
    }
}

// Whole decodes.

/// What a decode returned that an app cannot show or save, if anything.
fn unsound(got: &Decoded) -> Option<String> {
    if got.extents.len() != got.blocks.len() {
        return Some(format!("{} extents for {} blocks", got.extents.len(), got.blocks.len()));
    }
    for (i, e) in got.extents.iter().enumerate() {
        if !(e.start.is_finite() && e.end.is_finite() && e.signal_end.is_finite()) {
            return Some(format!("block {i}'s extent is no number"));
        }
    }
    for f in &got.findings {
        if f.block().is_some_and(|b| b >= got.blocks.len()) {
            return Some(format!("a finding names block {:?} of {}: {f:?}", f.block(), got.blocks.len()));
        }
        let _ = f.text();
    }
    let (mut group, mut looping) = (false, false);
    for (i, b) in got.blocks.iter().enumerate() {
        let wrong = match b.body {
            Body::GroupStart { .. } => {
                std::mem::replace(&mut group, true).then_some("a group opens inside a group")
            }
            Body::GroupEnd => {
                (!std::mem::replace(&mut group, false)).then_some("a group ends that never opened")
            }
            Body::LoopStart { .. } => {
                std::mem::replace(&mut looping, true).then_some("a loop opens inside a loop")
            }
            Body::LoopEnd => {
                (!std::mem::replace(&mut looping, false)).then_some("a loop ends that never opened")
            }
            _ => None,
        };
        if let Some(wrong) = wrong {
            return Some(format!("{wrong}, at block {i}"));
        }
    }
    if group || looping {
        return Some("a group or a loop is left open at the tape's end".into());
    }
    if let Err(e) = serialize_tzx(&got.blocks, None) {
        return Some(format!("the tape cannot be written: block {} {}", e.block, e.what));
    }
    None
}

/// `tape` with some of its blocks' bytes changed, cut, taken from another tape or made up, and
/// blocks dropped, doubled or moved; and what was done.
fn changed_tape(tape: &[Block], corpus: &[Vec<u8>], r: &mut Rng) -> (Vec<Block>, String) {
    let mut t = tape.to_vec();
    let mut said = Vec::new();
    for _ in 0..1 + below(r, 3) {
        let carrying: Vec<usize> = (0..t.len()).filter(|&i| data_of(&t[i]).is_some()).collect();
        if carrying.is_empty() {
            break;
        }
        let i = carrying[below(r, carrying.len())];
        match below(r, 12) {
            0..=4 => {
                let d = data_mut(&mut t[i]).unwrap();
                *d = changed(d, r);
                said.push(format!("block {i} changed"));
            }
            5 => {
                let d = data_mut(&mut t[i]).unwrap();
                let n = [0, 1, 2, 3, 19, 20, 21][below(r, 7)].min(d.len());
                let to = if chance(r, 0.5) { n } else { below(r, d.len() + 1) };
                d.truncate(to);
                said.push(format!("block {i} cut to {to}"));
            }
            6 => {
                let from = &corpus[below(r, corpus.len())];
                *data_mut(&mut t[i]).unwrap() = if chance(r, 0.5) { from.clone() } else { changed(from, r) };
                said.push(format!("block {i} given another tape's {} bytes", from.len()));
            }
            7 => {
                let n = [1, 2, 19, 300, 4000][below(r, 5)];
                let fill = [0x00, 0xFF, 0x55][below(r, 3)];
                *data_mut(&mut t[i]).unwrap() = if chance(r, 0.5) { vec![fill; n] } else { bytes(r, n) };
                said.push(format!("block {i} made {n} bytes"));
            }
            8 => {
                t.remove(i);
                said.push(format!("block {i} dropped"));
            }
            9 => {
                let b = t[i].clone();
                let to = below(r, t.len() + 1);
                t.insert(to, b);
                said.push(format!("block {i} doubled at {to}"));
            }
            10 => {
                let b = t.remove(i);
                let to = below(r, t.len() + 1);
                t.insert(to, b);
                said.push(format!("block {i} moved to {to}"));
            }
            _ => {
                // The pause of a block set to nothing or a long one: what follows it runs into
                // it or stands far off.
                let pause = [0, 1, 5000][below(r, 3)];
                if let Body::Standard { pause: p, .. }
                | Body::Turbo { pause: p, .. }
                | Body::PureData { pause: p, .. } = &mut t[i].body
                {
                    *p = pause;
                }
                said.push(format!("block {i} pause {pause}"));
            }
        }
    }
    (t, said.join(", "))
}

/// Pulse lengths with what a recording does to them, at random places: the end cut off, an edge
/// lost, a click, a hole, a stretch at another speed or of noise.
fn changed_pulses(lengths: &mut Vec<u64>, r: &mut Rng) -> String {
    let mut said = Vec::new();
    for _ in 0..below(r, 4) {
        if lengths.len() < 8 {
            break;
        }
        let at = below(r, lengths.len() - 4);
        match below(r, 7) {
            0 => {
                lengths.truncate(at);
                said.push(format!("cut at pulse {at}"));
            }
            1 => {
                let merged: u64 = lengths[at..at + 3].iter().sum();
                lengths.splice(at..at + 3, [merged]);
                said.push(format!("edge lost at {at}"));
            }
            2 => {
                let whole = lengths[at];
                let click = (20 + below(r, 400) as u64).min(whole / 3);
                if click > 0 {
                    let first = (whole - click) / 2;
                    lengths.splice(at..=at, [first, click, whole - click - first]);
                    said.push(format!("click at {at}"));
                }
            }
            3 => {
                let n = (1 + under(r, &[4, 40, 2000])).min(lengths.len() - at);
                let hole: u64 = lengths[at..at + n].iter().sum();
                lengths.splice(at..at + n, [hole]);
                said.push(format!("hole of {n} pulses at {at}"));
            }
            4 => {
                let n = (1 + below(r, 3000)).min(lengths.len() - at);
                let factor = 0.5 + r.unit() * 1.5;
                for l in &mut lengths[at..at + n] {
                    *l = ((*l as f64 * factor) as u64).max(1);
                }
                said.push(format!("{n} pulses from {at} at {factor:.2} times their length"));
            }
            5 => {
                let n = (1 + below(r, 600)).min(lengths.len() - at);
                for l in &mut lengths[at..at + n] {
                    *l = 100 + below(r, 3000) as u64;
                }
                said.push(format!("{n} pulses of noise from {at}"));
            }
            _ => {
                let pause = [1, 3500, 3_500_000][below(r, 3)];
                lengths[at] += pause;
                said.push(format!("pulse {at} longer by {pause}"));
            }
        }
    }
    said.join(", ")
}

/// A way of reading: the default, or one loader throughout, as the dialogs offer.
fn any_loaders(r: &mut Rng) -> Loaders {
    let all = Loaders::all();
    if chance(r, 0.4) {
        Loaders::Recognised
    } else {
        all[below(r, all.len())]
    }
}

fn lengths_of(tape: &[Block]) -> Vec<u64> {
    of_blocks(tape).unwrap().iter().map(|p| p.tstates as u64).collect()
}

/// Files a watched decode's ending under `label`.
fn judge(ended: Ended<Result<Decoded, DecodeError>>, label: &str, report: &mut Report) {
    match ended {
        Ended::Returned(Ok(got), seconds) => {
            report.took(seconds, label);
            if let Some(wrong) = unsound(&got) {
                // The same fault at another block is the same fault.
                let what: String = wrong.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
                report.fail(what, &format!("{label}: {wrong}"));
            }
        }
        Ended::Returned(Err(e), _) => report.fail(format!("refused: {e}"), label),
        Ended::Panicked(what) => report.fail(what, label),
        Ended::Stuck { cancelled } => {
            let how = if cancelled { "stopped once cancelled" } else { "not stopped by cancelling either" };
            report.fail(format!("still decoding after {} s, {how}", LIMIT.as_secs()), label);
        }
    }
}

#[test]
fn a_decode_of_a_changed_tape_ends_with_something_to_show() {
    let samples = samples();
    let corpus = corpus(&samples);
    over_seeds(48, |seed, report| {
        let mut r = Rng::new(0xDEC0_0000 + seed);
        let (name, tape) = &samples[below(&mut r, samples.len())];
        let (tape, blocks_said) = if chance(&mut r, 0.85) {
            changed_tape(tape, &corpus, &mut r)
        } else {
            (tape.clone(), String::new())
        };
        let mut lengths = lengths_of(&tape);
        let pulses_said =
            if chance(&mut r, 0.5) { changed_pulses(&mut lengths, &mut r) } else { String::new() };
        let loaders = any_loaders(&mut r);
        let label = format!(
            "seed {seed}: {name}, {loaders:?}, {} pulses; {blocks_said}; {pulses_said}",
            lengths.len()
        );
        if let Ok(dir) = std::env::var("ARBITRARY_KEEP") {
            let text: String = lengths.iter().map(|l| format!("{l}\n")).collect();
            std::fs::write(format!("{dir}/seed-{seed}.pulses"), text).unwrap();
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let ended = watched(&cancel, move || {
            decode_pulses_as(loaders, &from_tstates(&lengths), 3_500_000, &mut |_| {}, &flag)
        });
        judge(ended, &label, report);
    });
}

#[test]
fn a_decode_of_a_tape_whose_loader_s_code_or_tables_are_changed_ends_with_something_to_show() {
    // The samples whose loaders read their blocks' lengths off code and tables, with those
    // changed as the readers' test changes them: what the readers then ask of the blocks behind.
    let tapes: Vec<(String, Vec<Block>)> = samples()
        .into_iter()
        .filter(|(_, t)| t.iter().filter_map(data_of).any(|d| loader_block(d).is_some()))
        .collect();
    assert!(tapes.len() >= 3);
    over_seeds(24, |seed, report| {
        let mut r = Rng::new(0x10AD_DEC0_0000 + seed);
        let (name, tape) = &tapes[below(&mut r, tapes.len())];
        let mut tape = tape.clone();
        let carrying: Vec<(usize, LoaderBlock)> = (0..tape.len())
            .filter_map(|i| data_of(&tape[i]).and_then(|d| loader_block(d)).map(|k| (i, k)))
            .collect();
        let mut said = Vec::new();
        for _ in 0..1 + below(&mut r, 2) {
            let (i, kind) = carrying[below(&mut r, carrying.len())];
            let d = data_mut(&mut tape[i]).unwrap();
            // A block changed once may no longer be one its reader takes.
            if loader_block(d) != Some(kind) {
                continue;
            }
            *d = loader_block_changed(kind, d, &mut r);
            said.push(format!("block {i} ({kind:?}) changed"));
        }
        let mut lengths = lengths_of(&tape);
        if chance(&mut r, 0.3) {
            let at = below(&mut r, lengths.len());
            lengths.truncate(at);
            said.push(format!("cut at pulse {at}"));
        }
        let loaders = any_loaders(&mut r);
        let label =
            format!("seed {seed}: {name}, {loaders:?}, {} pulses; {}", lengths.len(), said.join(", "));
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let ended = watched(&cancel, move || {
            decode_pulses_as(loaders, &from_tstates(&lengths), 3_500_000, &mut |_| {}, &flag)
        });
        judge(ended, &label, report);
    });
}

#[test]
fn a_decode_of_a_damaged_recording_ends_with_something_to_show() {
    // Through the samples: both baselines, the band-pass, and for two channels the merge, the
    // join and the vote, each on blocks the other channel reads otherwise.
    let samples = samples();
    let corpus = corpus(&samples);
    // The short tapes: a second of sound is 44,100 samples through every pass.
    let short: Vec<&(String, Vec<Block>)> =
        samples.iter().filter(|(_, t)| lengths_of(t).len() < 130_000).collect();
    assert!(short.len() >= 4);
    over_seeds(6, |seed, report| {
        let mut r = Rng::new(0x50_0000 + seed);
        let (name, tape) = short[below(&mut r, short.len())];
        let render = |t: &[Block]| {
            let order = playback_order(t, FlowOptions::default());
            render_tape(t, RenderOptions { sample_rate: 44100, mic: false, amplitude: 0.5 }, &order)
        };
        let damaged = |x: &mut Vec<f32>, r: &mut Rng| {
            for _ in 0..below(r, 4) {
                if x.len() < 1000 {
                    break;
                }
                let at = below(r, x.len() - 600);
                let n = 1 + under(r, &[8, 600, 20_000]).min(x.len() - at - 1);
                match below(r, 4) {
                    0 => x[at..at + n].iter_mut().for_each(|s| *s = 0.0),
                    1 => x[at..at + n].iter_mut().for_each(|s| *s = (r.unit() - 0.5) as f32),
                    2 => x[at..at + n].iter_mut().for_each(|s| *s *= 0.05),
                    _ => x.truncate(at),
                }
            }
        };
        let (changed, said) = if chance(&mut r, 0.7) {
            changed_tape(tape, &corpus, &mut r)
        } else {
            (tape.clone(), String::new())
        };
        let mut left = render(&changed);
        let stereo = chance(&mut r, 0.6);
        let mut right = if chance(&mut r, 0.3) { render(tape) } else { left.clone() };
        damaged(&mut left, &mut r);
        damaged(&mut right, &mut r);
        let mut wav =
            if stereo { stereo_wav(&left, &right, 44100, 16) } else { encode_wav(&left, 44100, 16) };
        if chance(&mut r, 0.2) {
            wav.truncate(below(&mut r, wav.len()));
        }
        let loaders = any_loaders(&mut r);
        let channels =
            [Channels::Best, Channels::Only(Channel::Left), Channels::Only(Channel::Mix)][below(&mut r, 3)];
        let filter = if chance(&mut r, 0.25) { tape_band(44100) } else { Filter::None };
        let label = format!(
            "seed {seed}: {name}, {loaders:?}, {channels:?}, {} channel(s), {} bytes; {said}",
            1 + usize::from(stereo),
            wav.len()
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let ended = watched(&cancel, move || {
            let no_zlib = |_: &[u8]| -> Result<Vec<u8>, String> { Err("none".into()) };
            match decode_file("t.wav", &wav, channels, loaders, filter, None, &no_zlib, &mut |_| {}, &flag) {
                // A file cut inside its header is no recording, and saying so is an answer.
                Err(DecodeError::Import(_)) => Ok(Decoded {
                    blocks: Vec::new(),
                    extents: Vec::new(),
                    findings: Vec::new(),
                    rate_hz: 44100,
                    collapsed_ends: [0, 0],
                }),
                other => other,
            }
        });
        judge(ended, &label, report);
    });
}
