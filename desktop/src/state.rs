// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The application state.
//!
//! egui redraws this struct every frame, so the fields are plain values and nothing
//! subscribes to them. Blocks stay immutable: an edit builds a new `Vec<Block>`, so an
//! undo snapshot is a cheap clone of a vector of `Rc`-free values that the compiler moves
//! rather than copies.
//!
//! `dirty` is version identity: every version of the blocks array carries a generation
//! number, compared with the saved one, so undoing back to the saved version clears it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use tapeti_core::audio::{playback_order, FlowOptions};
use tapeti_core::compare::{compare_tapes, find_matches, BlockCompareMode, CompareResult, TapeCompareMode};
use tapeti_core::consistency::{check_consistency, Issue, Severity};
use tapeti_core::hash::FileHashes;
use tapeti_core::programs::group_ranges;
use tapeti_core::types::{Block, Body, Uid};
use tapeti_core::writer::Version;

use crate::dialogs::Dialog;
use crate::settings::Settings;

pub type Side = usize;

pub fn other(side: Side) -> Side {
    1 - side
}

static NEXT_GEN: AtomicU64 = AtomicU64::new(1);

fn next_gen() -> u64 {
    NEXT_GEN.fetch_add(1, Ordering::Relaxed)
}

/// What a block's row is tinted with after Compare tapes or Find match.
/// `CompareResult` has no `Match`: find-match is a different question asked
/// of the same comparison, answered as a third colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Diff,
    Match,
    Ignored,
}

/// How much a note from the decoder asks of the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteClass {
    /// Look at this: signal that was not decoded, a read that gave up.
    Problem,
    /// What happened, with nothing to act on.
    Info,
}

/// One thing the decoder had to say, in its own words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingNote {
    pub class: NoteClass,
    pub text: String,
    /// The block it is about — by uid, so it follows the block through edits and
    /// disappears with it. `None` is about the recording as a whole.
    pub block: Option<Uid>,
}

/// What a tape that was decoded from audio knows about where it came from.
/// Plain data: `recording.rs` fills it from the decoder's result, and nothing here
/// names the decoder, so the store is the same with and without it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recording {
    pub name: String,
    /// The file, for decoding it again; and how it was decoded this time.
    pub path: PathBuf,
    pub choice: DecodeChoice,
    pub notes: Vec<RecordingNote>,
    /// The decoder's whole account, as its own front-ends word it.
    pub report: Vec<String>,
    /// What it measured: an axis ("signal", "scan", "channel"…) and its sentences.
    pub measured: Vec<(String, Vec<String>)>,
    /// Where each block lies in the recording: from and to, in milliseconds.
    pub extents: HashMap<Uid, (u32, u32)>,
    /// The grid the decoder counts the recording on, in positions a second: what
    /// turns a segment of it, in milliseconds here, back into a window it can be
    /// asked for. `None` where the decoder named none.
    pub rate_hz: Option<u32>,
    /// Other recordings that blocks of this tape came from, decoded and inserted
    /// at the cursor. Each keeps its own file, grid, notes and extents: a
    /// position in one recording means nothing in another, and the fields above
    /// hold only the tape's own recording. A tape that came from a file and had
    /// a recording inserted has only these and an empty `path`: a segment of an
    /// inserted block can be decoded again, but there is no recording of the
    /// whole tape to decode again.
    pub inserted: Vec<Recording>,
}

impl Recording {
    /// Take in what a second recording, inserted into this tape, knows about its
    /// blocks. The measurements stay those of the recording the tape came from.
    pub fn absorb(&mut self, other: Recording) {
        self.notes.extend(other.notes.into_iter().filter(|n| n.block.is_some()));
        self.extents.extend(other.extents);
    }

    /// The tape's own recording, then the inserted ones.
    pub fn sources(&self) -> impl Iterator<Item = &Recording> {
        std::iter::once(self).chain(self.inserted.iter())
    }

    /// The recording `uid`'s block came from, which is the one its position is in.
    pub fn source_of(&self, uid: Uid) -> Option<&Recording> {
        self.sources().find(|r| r.extents.contains_key(&uid))
    }

    /// Where `uid`'s block lies in the recording it came from.
    pub fn extent(&self, uid: Uid) -> Option<(u32, u32)> {
        self.source_of(uid).map(|r| r.extents[&uid])
    }

    /// Whether there is a recording of the whole tape, to decode again.
    pub fn is_of_the_tape(&self) -> bool {
        !self.path.as_os_str().is_empty()
    }

    /// Take in what a decode of (part of) the recording at `path` found: into the
    /// source that is that file, or as a newly inserted one.
    pub fn absorb_from(&mut self, path: &std::path::Path, other: Recording) {
        let own = self.is_of_the_tape() && self.path == path;
        match self.inserted.iter_mut().find(|r| r.path == path) {
            _ if own => self.absorb(other),
            Some(source) => source.absorb(other),
            None => self.inserted.push(other),
        }
    }
}

#[derive(Clone)]
struct Snapshot {
    blocks: Vec<Block>,
    gen: u64,
    cursor: i32,
    selected: HashSet<Uid>,
    /// What the tape was called and saved against when the snapshot was taken:
    /// emptying a tape resets its identity, and undo brings that back too.
    name: String,
    path: Option<PathBuf>,
    loaded_version: Option<Version>,
    file_hashes: Option<FileHashes>,
    saved_gen: u64,
}

pub struct TapeState {
    pub name: String,
    /// Absolute path when opened or saved through a dialog.
    pub path: Option<PathBuf>,
    pub blocks: Vec<Block>,
    /// Version of `blocks`; compared with `saved_gen` for `dirty`.
    gen: u64,
    saved_gen: u64,
    /// Index of the current block, -1 for none.
    pub cursor: i32,
    pub selected: HashSet<Uid>,
    /// Uids of collapsed group/loop start blocks.
    pub collapsed: HashSet<Uid>,
    pub loaded_version: Option<Version>,
    /// Checksums of the file as read or last saved; `None` for a tape that is no
    /// file (new, a snapshot). `load` clears them: the caller that read a file sets them.
    pub file_hashes: Option<FileHashes>,
    /// Compare/find-match colours, by uid. Empty when there is nothing to show.
    pub compare: HashMap<Uid, Mark>,
    /// Set when the tape was decoded from a recording; kept until another tape
    /// is loaded. Not part of undo: it is keyed by uid, so it needs no history.
    pub recording: Option<Recording>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

impl TapeState {
    /// Everything there is to say about the tape's consistency: the core's check
    /// of the blocks, then what the decoder reported, for the blocks that are
    /// still here. `base` is the number of the first block, as the core wants it.
    /// The list's marks and the consistency dialog both read this.
    pub fn issues(&self, base: i32) -> Vec<Issue> {
        let mut issues = check_consistency(&self.blocks, base);
        for note in self.recording.iter().flat_map(Recording::sources).flat_map(|r| &r.notes) {
            let severity = match note.class {
                NoteClass::Problem => Severity::Warning,
                NoteClass::Info => continue,
            };
            let block = match note.block {
                None => -1,
                Some(uid) => match self.blocks.iter().position(|b| b.uid == uid) {
                    Some(i) => i as i32,
                    None => continue,
                },
            };
            issues.push(Issue { block, severity, message: format!("Recording: {}", note.text) });
        }
        issues
    }

    pub fn empty(name: &str) -> TapeState {
        let gen = next_gen();
        TapeState {
            name: name.to_string(),
            path: None,
            blocks: Vec::new(),
            gen,
            saved_gen: gen,
            cursor: -1,
            selected: HashSet::new(),
            collapsed: HashSet::new(),
            loaded_version: None,
            file_hashes: None,
            compare: HashMap::new(),
            recording: None,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    pub fn dirty(&self) -> bool {
        self.gen != self.saved_gen
    }

    /// Version of the blocks array; the row cache rebuilds when it changes.
    pub fn generation(&self) -> u64 {
        self.gen
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn cursor_block(&self) -> Option<&Block> {
        usize::try_from(self.cursor).ok().and_then(|i| self.blocks.get(i))
    }

    pub fn has_cursor(&self) -> bool {
        self.cursor_block().is_some()
    }

    /// A tape that came from nowhere it could be saved back to: rescued after a crash.
    pub fn mark_unsaved(&mut self) {
        self.saved_gen = 0;
    }

    /// Record that the current blocks are what is on disk. A snapshot remembers
    /// the tape's identity, so that emptying it and undoing that puts the whole
    /// thing back; a save re-bases that identity over the history too, because
    /// the file on disk is these blocks under this name. Undoing past a save is
    /// dirty again, and does not take the name back with it.
    pub fn mark_saved(&mut self) {
        self.saved_gen = self.gen;
        for snap in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            snap.saved_gen = self.gen;
            snap.name.clone_from(&self.name);
            snap.path.clone_from(&self.path);
            snap.loaded_version = self.loaded_version;
            snap.file_hashes.clone_from(&self.file_hashes);
        }
    }

    /// The tape's identity and history position, to put back on undo.
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            blocks: self.blocks.clone(),
            gen: self.gen,
            cursor: self.cursor,
            selected: self.selected.clone(),
            name: self.name.clone(),
            path: self.path.clone(),
            loaded_version: self.loaded_version,
            file_hashes: self.file_hashes.clone(),
            saved_gen: self.saved_gen,
        }
    }

    /// Put a snapshot back, handing over what it replaced for the other stack.
    fn restore(&mut self, snap: Snapshot) -> Snapshot {
        let current = self.snapshot();
        self.blocks = snap.blocks;
        self.gen = snap.gen;
        self.cursor = snap.cursor;
        self.selected = snap.selected;
        self.name = snap.name;
        self.path = snap.path;
        self.loaded_version = snap.loaded_version;
        self.file_hashes = snap.file_hashes;
        self.saved_gen = snap.saved_gen;
        current
    }

    /// A tape with nothing left on it is a new tape, not a file with no blocks:
    /// the name on the pane would go on promising the one that was loaded, and
    /// saving it would write an empty file. Undo puts the name back.
    fn reset_to_new(&mut self) {
        self.name = "new".to_string();
        self.path = None;
        self.loaded_version = None;
        self.file_hashes = None;
        self.collapsed.clear();
        self.saved_gen = self.gen;
    }

    /// Replace the tape wholesale (a load), dropping the history with it.
    pub fn load(
        &mut self,
        name: String,
        path: Option<PathBuf>,
        blocks: Vec<Block>,
        version: Option<Version>,
    ) {
        let cursor = if blocks.is_empty() { -1 } else { 0 };
        let gen = next_gen();
        *self = TapeState {
            name,
            path,
            blocks,
            gen,
            saved_gen: gen,
            cursor,
            selected: HashSet::new(),
            collapsed: HashSet::new(),
            loaded_version: version,
            file_hashes: None,
            compare: HashMap::new(),
            recording: None,
            undo: Vec::new(),
            redo: Vec::new(),
        };
    }

    /// As [`load`](Self::load), for blocks that exist nowhere as a tape file yet
    /// — a decoded recording: the tape starts out unsaved, so closing it asks
    /// first. Generations start at 1, so 0 is never the current one.
    pub fn load_unsaved(&mut self, name: String, blocks: Vec<Block>, recording: Option<Recording>) {
        self.load(name, None, blocks, None);
        self.saved_gen = 0;
        self.recording = recording;
    }

    /// Start index -> end index of every group and loop.
    pub fn ranges(&self) -> HashMap<usize, usize> {
        group_ranges(&self.blocks).into_iter().map(|(s, e)| (s as usize, e as usize)).collect()
    }

    /// What acts as one unit for drag, delete and copy when `index` is the
    /// grabbed block: the selection if the block is selected, else the block
    /// itself, always expanded to whole collapsed groups.
    pub fn unit_indices(&self, index: i32) -> Vec<usize> {
        let ranges = self.ranges();
        let mut set: HashSet<usize> = HashSet::new();
        let add = |i: usize, set: &mut HashSet<usize>| {
            set.insert(i);
            if let Some(end) = ranges.get(&i) {
                if self.collapsed.contains(&self.blocks[i].uid) {
                    for k in i..=*end {
                        set.insert(k);
                    }
                }
            }
        };
        let index = usize::try_from(index).ok().filter(|i| *i < self.blocks.len());
        match index {
            Some(i) if self.selected.contains(&self.blocks[i].uid) => {
                for k in 0..self.blocks.len() {
                    if self.selected.contains(&self.blocks[k].uid) {
                        add(k, &mut set);
                    }
                }
            }
            Some(i) => add(i, &mut set),
            None => {}
        }
        let mut out: Vec<usize> = set.into_iter().collect();
        out.sort_unstable();
        out
    }
}

/// What a `commit` closure may override; `None` keeps the store's own rule
/// (cursor clamped, selection filtered to surviving uids).
#[derive(Default)]
pub struct Edit {
    pub cursor: Option<i32>,
    pub selected: Option<HashSet<Uid>>,
}

impl Edit {
    pub fn cursor(c: i32) -> Edit {
        Edit { cursor: Some(c), selected: None }
    }
    pub fn at(c: i32, selected: HashSet<Uid>) -> Edit {
        Edit { cursor: Some(c), selected: Some(selected) }
    }
}

/// How a click changes the selection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SelectMode {
    Single,
    Toggle,
    Range,
    /// Right-click inside a selection: leave it alone.
    Keep,
}

/// A place in the order a tape plays in, good for as long as the tape is this version of it.
struct Stepping {
    gen: u64,
    order: Vec<u32>,
    pos: usize,
}

pub struct Store {
    pub tapes: [TapeState; 2],
    pub active: Side,
    pub hex: bool,
    pub locked: bool,
    pub block_compare: BlockCompareMode,
    pub tape_compare: TapeCompareMode,
    /// false = plain square wave, true = the Spectrum MIC response.
    pub audio_mic: bool,
    /// Where `step_next` is in each tape's play order.
    stepping: [Option<Stepping>; 2],
    /// The disassembler's symbol table, as typed. Kept for the session, so
    /// closing a data window does not lose it.
    pub symbols: String,
    pub clipboard: Vec<Block>,
    pub settings: Settings,
    pub dialog: Option<Dialog>,
    status: String,
    status_at: Option<Instant>,
    /// Bumped whenever something outside the blocks changes what a row shows.
    pub view_gen: u64,
    /// Tape recordings asked for and not yet handed to a decoder: `files.rs` puts
    /// them here from wherever a file is opened, and `App::frame` takes them at
    /// the top of a frame (`recording.rs`). Plain data, so the store stays free of
    /// threads; always empty in a build without the `recordings` feature.
    pub recordings: Vec<RecordingRequest>,
}

/// How a recording is to be decoded: what the dialogs offer. The default is the
/// loaders the tape names, whichever channel decodes best, no filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeChoice {
    /// A loader by the decoder's name for it, read with for every block; `None` is its
    /// default, the ROM's until a block names a custom loader.
    pub loader: Option<&'static str>,
    pub channel: ChannelChoice,
    /// Band-pass the signal first: for a recording with hum or hiss on it.
    pub filter: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChannelChoice {
    /// Each of the three in turn, keeping the decode that delivers most; the mix when kept as
    /// raw signal.
    #[default]
    Best,
    Mix,
    Left,
    Right,
}

/// What a finished decode does to the pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    /// Become the pane's tape, as opening a file does.
    Tape,
    /// Go in at the cursor.
    Cursor,
    /// Replace the blocks of the tape that is there — decoding its own recording
    /// again. An edit like any other: it can be undone.
    Replace,
    /// Replace the run of blocks from `first` to `last` with a decode of only
    /// their segment of the recording, `from_ms..to_ms`. The blocks are named by
    /// uid because the decode takes time, and the tape may be edited meanwhile.
    Segment { first: Uid, last: Uid, from_ms: u32, to_ms: u32 },
}

/// A recording to decode into `side`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingRequest {
    pub side: Side,
    pub path: PathBuf,
    pub into: Landing,
    pub choice: DecodeChoice,
    /// The user has already agreed to what the decode will cost in memory.
    pub confirmed: bool,
}

impl Store {
    pub fn new(settings: Settings) -> Store {
        Store {
            tapes: [TapeState::empty("new"), TapeState::empty("new")],
            active: 0,
            hex: false,
            locked: false,
            block_compare: BlockCompareMode::Data,
            tape_compare: TapeCompareMode::DataBlocks,
            audio_mic: true,
            symbols: String::new(),
            stepping: [None, None],
            clipboard: Vec::new(),
            settings,
            dialog: None,
            status: String::new(),
            status_at: None,
            view_gen: 0,
            recordings: Vec::new(),
        }
    }

    pub fn tape(&self, side: Side) -> &TapeState {
        &self.tapes[side]
    }

    pub fn tape_mut(&mut self, side: Side) -> &mut TapeState {
        &mut self.tapes[side]
    }

    pub fn active_tape(&self) -> &TapeState {
        &self.tapes[self.active]
    }

    // ---- status ------------------------------------------------------------

    pub fn set_status(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.status_at = Some(Instant::now());
    }

    /// The status line, cleared six seconds after it was set.
    pub fn status(&mut self) -> &str {
        if let Some(at) = self.status_at {
            if at.elapsed().as_secs_f32() > 6.0 {
                self.status.clear();
                self.status_at = None;
            }
        }
        &self.status
    }

    pub fn message(&mut self, title: &str, lines: Vec<String>) {
        self.dialog = Some(Dialog::message(title, lines));
    }

    pub fn toggle_lock(&mut self) {
        self.locked = !self.locked;
        let msg = if self.locked { "Tapes locked" } else { "Tapes unlocked" };
        self.set_status(msg);
    }

    /// Something that is not a block changed what the rows show.
    pub fn touch_view(&mut self) {
        self.view_gen += 1;
    }

    // ---- editing -----------------------------------------------------------

    /// Apply a structural change with undo support. The closure edits a copy of
    /// the blocks; returning an [`Edit`] overrides the cursor and selection.
    pub fn commit<F>(&mut self, side: Side, f: F) -> bool
    where
        F: FnOnce(&mut Vec<Block>) -> Edit,
    {
        if self.locked {
            self.set_status("Tape is locked. Unlock it in the status bar to edit.");
            return false;
        }
        let t = &mut self.tapes[side];
        let snap = t.snapshot();
        let was_empty = t.blocks.is_empty();
        let mut blocks = t.blocks.clone();
        let edit = f(&mut blocks);
        let last = blocks.len() as i32 - 1;
        let cursor = edit.cursor.unwrap_or_else(|| t.cursor.min(last)).min(last).max(-1);
        let selected = edit.selected.unwrap_or_else(|| {
            let alive: HashSet<Uid> = blocks.iter().map(|b| b.uid).collect();
            t.selected.intersection(&alive).copied().collect()
        });
        t.blocks = blocks;
        t.gen = next_gen();
        t.cursor = cursor;
        t.selected = selected;
        t.compare.clear();
        t.undo.push(snap);
        if t.undo.len() > 100 {
            t.undo.remove(0);
        }
        t.redo.clear();
        if t.blocks.is_empty() && !was_empty {
            t.reset_to_new();
            self.set_status("Nothing left on the tape: the pane is a new tape again");
        }
        true
    }

    pub fn undo(&mut self, side: Side) {
        let t = &mut self.tapes[side];
        let Some(snap) = t.undo.pop() else { return };
        let current = t.restore(snap);
        t.redo.push(current);
    }

    pub fn redo(&mut self, side: Side) {
        let t = &mut self.tapes[side];
        let Some(snap) = t.redo.pop() else { return };
        let current = t.restore(snap);
        t.undo.push(current);
    }

    // ---- selection ---------------------------------------------------------

    pub fn set_cursor(&mut self, side: Side, index: i32, mode: SelectMode) {
        self.active = side;
        let t = &mut self.tapes[side];
        let Ok(i) = usize::try_from(index) else {
            t.cursor = -1;
            t.selected.clear();
            return;
        };
        if i >= t.blocks.len() {
            t.cursor = -1;
            t.selected.clear();
            return;
        }
        let uid = t.blocks[i].uid;
        match mode {
            SelectMode::Single => {
                t.selected.clear();
                t.selected.insert(uid);
            }
            SelectMode::Keep => {}
            SelectMode::Toggle => {
                if !t.selected.remove(&uid) {
                    t.selected.insert(uid);
                }
            }
            SelectMode::Range => {
                let from = if t.cursor < 0 { i } else { t.cursor as usize };
                let (a, b) = if from < i { (from, i) } else { (i, from) };
                for k in a..=b {
                    t.selected.insert(t.blocks[k].uid);
                }
            }
        }
        t.cursor = index;
    }

    pub fn select_all(&mut self, side: Side) {
        let t = &mut self.tapes[side];
        t.selected = t.blocks.iter().map(|b| b.uid).collect();
    }

    pub fn select_uids(&mut self, side: Side, uids: Vec<Uid>) {
        self.tapes[side].selected = uids.into_iter().collect();
    }

    pub fn toggle_collapse(&mut self, side: Side, uid: Uid) {
        let c = &mut self.tapes[side].collapsed;
        if !c.remove(&uid) {
            c.insert(uid);
        }
    }

    pub fn collapse_all(&mut self, side: Side, collapse: bool) {
        let t = &mut self.tapes[side];
        let mut set = HashSet::new();
        if collapse {
            for (s, _) in group_ranges(&t.blocks) {
                set.insert(t.blocks[s as usize].uid);
            }
        }
        t.collapsed = set;
    }

    // ---- block operations --------------------------------------------------

    /// Swap every block for `blocks`, as one undoable edit: the tape decoded
    /// again. What was known about the old blocks is kept beside the new — it is
    /// keyed by uid, costs nothing while they are gone, and is there when undo
    /// brings them back. A locked tape refuses, and keeps what it had.
    pub fn replace_decoded(&mut self, side: Side, blocks: Vec<Block>, mut recording: Recording) -> bool {
        let cursor = if blocks.is_empty() { -1 } else { 0 };
        let done = self.commit(side, move |bl| {
            *bl = blocks;
            Edit { cursor: Some(cursor), selected: Some(HashSet::new()) }
        });
        if done {
            if let Some(old) = self.tapes[side].recording.take() {
                // Blocks that were inserted from other recordings are replaced too,
                // and undo brings them back as well.
                recording.inserted = old.inserted;
                recording.notes.extend(old.notes);
                for (uid, extent) in old.extents {
                    recording.extents.entry(uid).or_insert(extent);
                }
            }
            self.tapes[side].recording = Some(recording);
        }
        done
    }

    /// Put `blocks` where `run` was, as one undoable edit, and leave them selected
    /// with the cursor on the first: a segment of signal decoded into what it holds.
    /// A locked tape refuses.
    pub fn splice_decoded(&mut self, side: Side, run: std::ops::Range<usize>, blocks: Vec<Block>) -> bool {
        let uids: HashSet<Uid> = blocks.iter().map(|b| b.uid).collect();
        let cursor = run.start as i32;
        self.commit(side, move |bl| {
            bl.splice(run, blocks);
            Edit { cursor: Some(cursor), selected: Some(uids) }
        })
    }

    pub fn insert_blocks(&mut self, side: Side, at: usize, blocks: Vec<Block>) {
        let uids: HashSet<Uid> = blocks.iter().map(|b| b.uid).collect();
        self.commit(side, move |bl| {
            let idx = at.min(bl.len());
            for (k, b) in blocks.into_iter().enumerate() {
                bl.insert(idx + k, b);
            }
            Edit::at(idx as i32, uids)
        });
    }

    pub fn replace_block(&mut self, side: Side, uid: Uid, body: Body) {
        self.replace_blocks(side, vec![(uid, body)]);
    }

    /// Several blocks at once, as one step to undo: a program and the header that
    /// says how long it is.
    pub fn replace_blocks(&mut self, side: Side, bodies: Vec<(Uid, Body)>) {
        let cursor = self.tapes[side].cursor;
        self.commit(side, move |bl| {
            for (uid, body) in bodies {
                if let Some(b) = bl.iter_mut().find(|b| b.uid == uid) {
                    b.body = body;
                }
            }
            Edit::cursor(cursor)
        });
    }

    pub fn delete_indices(&mut self, side: Side, indices: Vec<usize>) {
        if indices.is_empty() {
            return;
        }
        let set: HashSet<usize> = indices.iter().copied().collect();
        let first = *indices.iter().min().unwrap();
        self.commit(side, move |bl| {
            let mut i = 0;
            bl.retain(|_| {
                let keep = !set.contains(&i);
                i += 1;
                keep
            });
            Edit::at(first.min(bl.len().saturating_sub(1)) as i32, HashSet::new())
        });
    }

    pub fn delete_unit(&mut self, side: Side) {
        let idx = self.tapes[side].unit_indices(self.tapes[side].cursor);
        self.delete_indices(side, idx);
    }

    pub fn copy_unit(&mut self, side: Side) {
        let t = &self.tapes[side];
        let idx = t.unit_indices(t.cursor);
        self.clipboard = idx.iter().map(|i| self.tapes[side].blocks[*i].clone_fresh()).collect();
        let n = idx.len();
        self.set_status(format!("{n} block(s) copied"));
    }

    pub fn cut_unit(&mut self, side: Side) {
        let t = &self.tapes[side];
        let idx = t.unit_indices(t.cursor);
        if idx.is_empty() {
            return;
        }
        self.clipboard = idx.iter().map(|i| self.tapes[side].blocks[*i].clone_fresh()).collect();
        self.delete_indices(side, idx);
    }

    pub fn paste(&mut self, side: Side) {
        if self.clipboard.is_empty() {
            return;
        }
        let t = &self.tapes[side];
        let at = if t.cursor < 0 { t.blocks.len() } else { t.cursor as usize + 1 };
        let blocks: Vec<Block> = self.clipboard.iter().map(Block::clone_fresh).collect();
        self.insert_blocks(side, at, blocks);
    }

    pub fn duplicate_unit(&mut self, side: Side) {
        let t = &self.tapes[side];
        let idx = t.unit_indices(t.cursor);
        let Some(last) = idx.last().copied() else { return };
        let blocks: Vec<Block> = idx.iter().map(|i| t.blocks[*i].clone_fresh()).collect();
        self.insert_blocks(side, last + 1, blocks);
    }

    /// Move a unit of blocks so they land before index `to` in `to_side`.
    pub fn move_blocks(&mut self, from: Side, indices: Vec<usize>, to_side: Side, to: usize, copy: bool) {
        if indices.is_empty() {
            return;
        }
        if from == to_side && !copy {
            let set: HashSet<usize> = indices.iter().copied().collect();
            let moving: Vec<Block> = indices.iter().map(|i| self.tapes[from].blocks[*i].clone()).collect();
            let uids: HashSet<Uid> = moving.iter().map(|b| b.uid).collect();
            self.commit(from, move |bl| {
                let before: Vec<Block> = bl[..to]
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !set.contains(i))
                    .map(|(_, b)| b.clone())
                    .collect();
                let after: Vec<Block> = bl[to..]
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !set.contains(&(i + to)))
                    .map(|(_, b)| b.clone())
                    .collect();
                let cursor = before.len() as i32;
                *bl = before;
                bl.extend(moving);
                bl.extend(after);
                Edit::at(cursor, uids)
            });
            return;
        }
        let clones: Vec<Block> = indices.iter().map(|i| self.tapes[from].blocks[*i].clone_fresh()).collect();
        if !copy {
            self.delete_indices(from, indices);
        }
        self.insert_blocks(to_side, to, clones);
        self.active = to_side;
    }

    pub fn move_unit(&mut self, side: Side, delta: i32) {
        let t = &self.tapes[side];
        let idx = t.unit_indices(t.cursor);
        let (Some(first), Some(last)) = (idx.first().copied(), idx.last().copied()) else { return };
        if delta < 0 && first == 0 {
            return;
        }
        if delta > 0 && last + 1 >= t.blocks.len() {
            return;
        }
        // Skip over a whole collapsed group when moving past its start or end.
        let ranges = t.ranges();
        let to = if delta < 0 {
            let mut to = first - 1;
            for (s, e) in &ranges {
                if *e == first - 1 && t.collapsed.contains(&t.blocks[*s].uid) {
                    to = *s;
                }
            }
            to
        } else {
            let mut to = last + 2;
            if let Some(end) = ranges.get(&(last + 1)) {
                if t.collapsed.contains(&t.blocks[last + 1].uid) {
                    to = end + 1;
                }
            }
            to
        };
        self.move_blocks(side, idx, side, to, false);
    }

    /// Wrap the selection (or the cursor block) in a group.
    pub fn group_selection(&mut self, side: Side, name: &str) {
        let t = &self.tapes[side];
        let idx = t.unit_indices(t.cursor);
        let (Some(first), Some(last)) = (idx.first().copied(), idx.last().copied()) else { return };
        let start = Block::new(Body::GroupStart { name: name.to_string() });
        let end = Block::new(Body::GroupEnd);
        let uid = start.uid;
        self.commit(side, move |bl| {
            bl.insert(last + 1, end);
            bl.insert(first, start);
            Edit::at(first as i32, HashSet::from([uid]))
        });
    }

    /// As `group_selection`, with a loop: twice round, which the loop's editor changes.
    pub fn loop_selection(&mut self, side: Side) {
        let t = &self.tapes[side];
        let idx = t.unit_indices(t.cursor);
        let (Some(first), Some(last)) = (idx.first().copied(), idx.last().copied()) else { return };
        let start = Block::new(Body::LoopStart { count: 2 });
        let end = Block::new(Body::LoopEnd);
        let uid = start.uid;
        self.commit(side, move |bl| {
            bl.insert(last + 1, end);
            bl.insert(first, start);
            Edit::at(first as i32, HashSet::from([uid]))
        });
    }

    /// What is selected is not, and what is not is — over the rows the list
    /// shows. A collapsed group or loop is one row, so it comes out selected or
    /// not as a whole: inverting never leaves a block selected that has nothing
    /// to show it on.
    pub fn invert_selection(&mut self, side: Side) {
        let t = &mut self.tapes[side];
        let ranges = t.ranges();
        let mut selected: HashSet<Uid> = HashSet::new();
        let mut i = 0;
        while i < t.blocks.len() {
            let end = match ranges.get(&i) {
                Some(end) if t.collapsed.contains(&t.blocks[i].uid) => *end,
                _ => i,
            };
            if !t.selected.contains(&t.blocks[i].uid) {
                selected.extend(t.blocks[i..=end].iter().map(|b| b.uid));
            }
            i = end + 1;
        }
        t.selected = selected;
    }

    // ---- stepping through the play order --------------------------------------

    /// Move the cursor to the block that plays next, following loops, jumps and
    /// calls as a player would, without playing the tape. Continuing from where
    /// the last step landed keeps the loop-pass count; starting anywhere else
    /// begins at that block's first turn.
    pub fn step_next(&mut self, side: Side) {
        let t = &self.tapes[side];
        let carried = self.stepping[side].take().filter(|st| {
            st.gen == t.gen && st.order.get(st.pos).is_some_and(|i| i64::from(*i) == i64::from(t.cursor))
        });
        let mut st = carried.unwrap_or_else(|| {
            let order = playback_order(&t.blocks, FlowOptions::default());
            // Not in the order at all (after a jump over it, say): start the tape.
            let pos = order.iter().position(|i| i64::from(*i) == i64::from(t.cursor));
            Stepping { gen: t.gen, pos: pos.unwrap_or(usize::MAX), order }
        });
        st.pos = st.pos.wrapping_add(1);
        let Some(next) = st.order.get(st.pos).map(|i| *i as usize) else {
            self.set_status("The tape ends here".to_string());
            return;
        };
        // A block inside a collapsed group has no row to put the cursor on.
        let inside: Vec<Uid> = t
            .ranges()
            .iter()
            .filter(|(start, end)| **start < next && next <= **end)
            .map(|(start, _)| t.blocks[*start].uid)
            .collect();
        let turn = st.order[..=st.pos].iter().filter(|i| **i as usize == next).count();
        let zero = self.settings.zero_based;
        for uid in inside {
            self.tapes[side].collapsed.remove(&uid);
        }
        self.set_cursor(side, next as i32, SelectMode::Single);
        self.stepping[side] = Some(st);
        self.touch_view();
        let again = if turn > 1 { format!(" (time {turn})") } else { String::new() };
        self.set_status(format!("Plays next: #{}{again}", crate::fmt::block_no(next, zero)));
    }

    /// Forget the loop passes and calls walked so far: the next step starts afresh.
    pub fn step_reset(&mut self, side: Side) {
        self.stepping[side] = None;
        self.set_status("Stepping starts afresh from the cursor".to_string());
    }

    // ---- compare -----------------------------------------------------------

    pub fn run_compare_tapes(&mut self) {
        let (l, r, identical) = compare_tapes(
            &self.tapes[0].blocks,
            &self.tapes[1].blocks,
            self.block_compare,
            self.tape_compare,
        );
        for (side, res) in [(0usize, l), (1usize, r)] {
            let t = &mut self.tapes[side];
            t.compare = t
                .blocks
                .iter()
                .zip(res)
                .filter_map(|(b, c)| match c {
                    CompareResult::Diff => Some((b.uid, Mark::Diff)),
                    CompareResult::Ignored => Some((b.uid, Mark::Ignored)),
                    CompareResult::Same => None,
                })
                .collect();
        }
        let msg = if identical {
            "Tapes are identical (with the current compare settings)"
        } else {
            "Tapes differ: differing blocks shown in magenta"
        };
        self.set_status(msg);
    }

    pub fn run_find_match(&mut self, side: Side) {
        let Some(needle) = self.tapes[side].cursor_block().cloned() else { return };
        let cursor = self.tapes[side].cursor as usize;
        let mut total = 0;
        for s in [0usize, 1] {
            let skip = if s == side { Some(cursor) } else { None };
            let m = find_matches(&needle, &self.tapes[s].blocks, self.block_compare, skip);
            total += m.len();
            let t = &mut self.tapes[s];
            t.compare = m.iter().map(|i| (t.blocks[*i as usize].uid, Mark::Match)).collect();
        }
        let msg = if total > 0 {
            format!("{total} matching block(s) shown in green")
        } else {
            "No matching blocks found".to_string()
        };
        self.set_status(msg);
    }

    pub fn clear_compare(&mut self) {
        for t in &mut self.tapes {
            t.compare.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tapeti_core::types::create_body;

    fn store_with(ids: &[u8]) -> Store {
        let mut store = Store::new(Settings::default());
        let blocks: Vec<Block> = ids.iter().map(|id| Block::new(create_body(*id))).collect();
        store.tape_mut(0).load("t.tzx".into(), None, blocks, None);
        store
    }

    fn ids(store: &Store, side: Side) -> Vec<u8> {
        store.tape(side).blocks.iter().map(Block::id).collect()
    }

    #[test]
    fn a_fresh_tape_is_clean_and_an_edit_makes_it_dirty() {
        let mut store = store_with(&[0x10, 0x20]);
        assert!(!store.tape(0).dirty());
        store.delete_indices(0, vec![1]);
        assert!(store.tape(0).dirty());
        assert_eq!(ids(&store, 0), vec![0x10]);
    }

    #[test]
    fn emptying_a_tape_makes_it_a_new_one() {
        let mut store = store_with(&[0x10, 0x20]);
        store.tape_mut(0).path = Some(PathBuf::from("/tapes/t.tzx"));
        store.tape_mut(0).loaded_version = Some(Version { major: 1, minor: 20 });
        store.delete_indices(0, vec![0, 1]);

        let t = store.tape(0);
        assert_eq!(t.name, "new");
        assert_eq!(t.path, None);
        assert_eq!(t.loaded_version, None);
        assert_eq!(t.cursor, -1);
        assert!(!t.dirty(), "an empty tape has nothing to save, so nothing to ask about");

        store.undo(0);
        let t = store.tape(0);
        assert_eq!(ids(&store, 0), vec![0x10, 0x20]);
        assert_eq!(t.name, "t.tzx");
        assert_eq!(t.path, Some(PathBuf::from("/tapes/t.tzx")));
        assert_eq!(t.loaded_version, Some(Version { major: 1, minor: 20 }));
        assert!(!t.dirty(), "back to what was loaded");

        store.redo(0);
        assert_eq!(store.tape(0).name, "new");
        assert!(store.tape(0).blocks.is_empty());
        assert!(!store.tape(0).dirty());
    }

    #[test]
    fn undoing_past_a_save_is_dirty() {
        let mut store = store_with(&[0x10, 0x20]);
        store.delete_indices(0, vec![0]);
        store.tape_mut(0).mark_saved();
        assert!(!store.tape(0).dirty());
        store.undo(0);
        assert_eq!(ids(&store, 0), vec![0x10, 0x20]);
        assert!(store.tape(0).dirty(), "the file on disk has one block, the tape has two");
    }

    #[test]
    fn undo_back_to_the_saved_version_is_clean_again() {
        let mut store = store_with(&[0x10, 0x20]);
        store.delete_indices(0, vec![0]);
        assert!(store.tape(0).dirty());
        store.undo(0);
        assert!(!store.tape(0).dirty());
        assert_eq!(ids(&store, 0), vec![0x10, 0x20]);
        store.redo(0);
        assert!(store.tape(0).dirty());
        assert_eq!(ids(&store, 0), vec![0x20]);
    }

    #[test]
    fn saving_rebases_dirty_on_the_current_version() {
        let mut store = store_with(&[0x10]);
        store.insert_blocks(0, 1, vec![Block::new(create_body(0x20))]);
        store.tape_mut(0).mark_saved();
        assert!(!store.tape(0).dirty());
        store.undo(0);
        assert!(store.tape(0).dirty(), "undoing past the save point is a change again");
    }

    #[test]
    fn a_locked_tape_refuses_structural_edits() {
        let mut store = store_with(&[0x10, 0x20]);
        store.locked = true;
        store.delete_indices(0, vec![0]);
        assert_eq!(ids(&store, 0), vec![0x10, 0x20]);
        assert!(!store.tape(0).dirty());
    }

    #[test]
    fn a_collapsed_group_acts_as_one_unit() {
        // group start, data, group end, pause
        let mut store = store_with(&[0x21, 0x10, 0x22, 0x20]);
        let start_uid = store.tape(0).blocks[0].uid;
        store.set_cursor(0, 0, SelectMode::Single);
        assert_eq!(store.tape(0).unit_indices(0), vec![0], "expanded: the start block alone");
        store.toggle_collapse(0, start_uid);
        assert_eq!(store.tape(0).unit_indices(0), vec![0, 1, 2], "collapsed: the whole group");
        store.delete_unit(0);
        assert_eq!(ids(&store, 0), vec![0x20]);
    }

    #[test]
    fn the_selection_is_what_moves_when_a_selected_block_is_grabbed() {
        let mut store = store_with(&[0x10, 0x11, 0x12, 0x13]);
        store.set_cursor(0, 1, SelectMode::Single);
        store.set_cursor(0, 2, SelectMode::Range);
        assert_eq!(store.tape(0).unit_indices(2), vec![1, 2]);
        store.move_blocks(0, vec![1, 2], 0, 0, false);
        assert_eq!(ids(&store, 0), vec![0x11, 0x12, 0x10, 0x13]);
        assert_eq!(store.tape(0).cursor, 0);
    }

    #[test]
    fn move_up_and_down_step_over_neighbours() {
        let mut store = store_with(&[0x10, 0x11, 0x12]);
        store.set_cursor(0, 2, SelectMode::Single);
        store.move_unit(0, -1);
        assert_eq!(ids(&store, 0), vec![0x10, 0x12, 0x11]);
        store.move_unit(0, 1);
        assert_eq!(ids(&store, 0), vec![0x10, 0x11, 0x12]);
        store.set_cursor(0, 0, SelectMode::Single);
        store.move_unit(0, -1);
        assert_eq!(ids(&store, 0), vec![0x10, 0x11, 0x12], "the first block cannot move up");
    }

    #[test]
    fn move_down_jumps_a_whole_collapsed_group() {
        let mut store = store_with(&[0x10, 0x21, 0x11, 0x22]);
        let group = store.tape(0).blocks[1].uid;
        store.toggle_collapse(0, group);
        store.set_cursor(0, 0, SelectMode::Single);
        store.move_unit(0, 1);
        assert_eq!(ids(&store, 0), vec![0x21, 0x11, 0x22, 0x10]);
    }

    #[test]
    fn grouping_wraps_the_selection() {
        let mut store = store_with(&[0x10, 0x11, 0x12]);
        store.set_cursor(0, 0, SelectMode::Single);
        store.set_cursor(0, 1, SelectMode::Range);
        store.group_selection(0, "Loader");
        assert_eq!(ids(&store, 0), vec![0x21, 0x10, 0x11, 0x22, 0x12]);
        assert_eq!(store.tape(0).cursor, 0);
    }

    #[test]
    fn cut_and_paste_move_blocks_through_the_clipboard() {
        let mut store = store_with(&[0x10, 0x11, 0x12]);
        store.set_cursor(0, 0, SelectMode::Single);
        store.cut_unit(0);
        assert_eq!(ids(&store, 0), vec![0x11, 0x12]);
        store.set_cursor(0, 1, SelectMode::Single);
        store.paste(0);
        assert_eq!(ids(&store, 0), vec![0x11, 0x12, 0x10]);
    }

    /// Pasted blocks are copies: editing one must not touch the original.
    #[test]
    fn pasted_blocks_get_fresh_uids() {
        let mut store = store_with(&[0x10]);
        store.set_cursor(0, 0, SelectMode::Single);
        store.copy_unit(0);
        store.paste(0);
        let uids: Vec<Uid> = store.tape(0).blocks.iter().map(|b| b.uid).collect();
        assert_eq!(uids.len(), 2);
        assert_ne!(uids[0], uids[1]);
    }

    #[test]
    fn duplicate_puts_the_copy_after_the_unit() {
        let mut store = store_with(&[0x10, 0x11]);
        store.set_cursor(0, 0, SelectMode::Single);
        store.duplicate_unit(0);
        assert_eq!(ids(&store, 0), vec![0x10, 0x10, 0x11]);
    }

    #[test]
    fn dragging_between_panes_copies_or_moves() {
        let mut store = store_with(&[0x10, 0x11]);
        store.move_blocks(0, vec![0], 1, 0, true);
        assert_eq!(ids(&store, 0), vec![0x10, 0x11], "a copy leaves the source alone");
        assert_eq!(ids(&store, 1), vec![0x10]);
        store.move_blocks(0, vec![1], 1, 1, false);
        assert_eq!(ids(&store, 0), vec![0x10]);
        assert_eq!(ids(&store, 1), vec![0x10, 0x11]);
        assert_eq!(store.active, 1, "the pane dropped into becomes active");
    }

    #[test]
    fn click_modes_follow_the_web_selection_rules() {
        let mut store = store_with(&[0x10, 0x11, 0x12]);
        store.set_cursor(0, 0, SelectMode::Single);
        assert_eq!(store.tape(0).selected.len(), 1);
        store.set_cursor(0, 2, SelectMode::Range);
        assert_eq!(store.tape(0).selected.len(), 3);
        store.set_cursor(0, 1, SelectMode::Toggle);
        assert_eq!(store.tape(0).selected.len(), 2, "toggle removes a selected block");
        store.set_cursor(0, 1, SelectMode::Keep);
        assert_eq!(store.tape(0).selected.len(), 2, "keep leaves the selection alone");
        store.set_cursor(0, 1, SelectMode::Single);
        assert_eq!(store.tape(0).selected.len(), 1);
    }

    #[test]
    fn deleting_drops_the_deleted_uids_from_the_selection() {
        let mut store = store_with(&[0x10, 0x11, 0x12]);
        store.select_all(0);
        store.delete_indices(0, vec![1]);
        assert_eq!(store.tape(0).selected.len(), 0, "a delete clears the selection");
        store.select_all(0);
        assert_eq!(store.tape(0).selected.len(), 2);
    }

    #[test]
    fn collapse_all_collapses_every_group_and_loop() {
        let mut store = store_with(&[0x21, 0x10, 0x22, 0x24, 0x11, 0x25]);
        store.collapse_all(0, true);
        assert_eq!(store.tape(0).collapsed.len(), 2);
        store.collapse_all(0, false);
        assert!(store.tape(0).collapsed.is_empty());
    }

    #[test]
    fn comparing_two_tapes_marks_what_differs() {
        let mut store = store_with(&[0x10, 0x11]);
        let copy: Vec<Block> = store.tape(0).blocks.iter().map(Block::clone_fresh).collect();
        store.tape_mut(1).load("r.tzx".into(), None, copy, None);
        store.run_compare_tapes();
        assert!(store.tape(0).compare.values().all(|m| *m != Mark::Diff));
        store.delete_indices(1, vec![1]);
        store.run_compare_tapes();
        assert!(store.tape(0).compare.values().any(|m| *m == Mark::Diff));
        store.clear_compare();
        assert!(store.tape(0).compare.is_empty());
    }

    #[test]
    fn find_match_marks_the_blocks_that_match_the_cursor() {
        // A pause is not a data block, so "data" compare never calls it a match.
        let mut store = store_with(&[0x10, 0x20, 0x10]);
        store.set_cursor(0, 0, SelectMode::Single);
        store.run_find_match(0);
        // The needle itself is skipped; the other data block matches.
        assert_eq!(store.tape(0).compare.len(), 1);
        assert_eq!(store.tape(0).compare.values().next(), Some(&Mark::Match));
    }
}
