// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The dialogs.
//!
//! Each dialog owns its own widget state, and the store holds one `Option<Dialog>`. A
//! dialog is taken out of the store while it draws and put back unless it closed, which is
//! how a dialog gets to run a command without borrowing the store twice.

use egui::{Align, Layout, RichText, Ui};

use crate::state::{ChannelChoice, DecodeChoice};
use tapeti_core::audio::{playback_order, FlowOptions, RenderOptions, TSTATES_PER_SEC};
use tapeti_core::consistency::{check_consistency, Severity};
use tapeti_core::describe::{
    default_load_address, describe_block, empty_program, header_name, MAX_FILE_BYTES,
};
use tapeti_core::programs::detect_programs;
use tapeti_core::snapshot::{LoaderOptions, Snapshot, DEFAULT_SPEED, SPEED_BPS};
use tapeti_core::spectrum::screen::{render_screen, ScreenOptions, SCREEN_SIZE};
use tapeti_core::types::{block_name, create_body, Block, CREATABLE_IDS};
use tapeti_core::writer::{required_version, save_version, serialize_tzx, Version};
use tapeti_decode::entry::{tape_band, Kept, Summary};
use tapeti_decode::readers::Channel;
use tapeti_decode::waveform::filter::Filter;

use crate::actions::{self, Then};
use crate::app::App;
use crate::files;
use crate::fmt;
use crate::settings::Settings;
use crate::state::{SelectMode, Side};
use crate::theme::Tokens;
use crate::widgets as w;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Where {
    Before,
    After,
    End,
}

pub struct InsertState {
    pub side: Side,
    pub id: u8,
    pub where_: Where,
}

pub struct WavState {
    pub side: Side,
    pub rate: u32,
    pub bits: u16,
    /// false = the whole tape following loops and jumps.
    pub selection: bool,
}

pub struct ProgramsState {
    pub side: Side,
    pub filter: String,
    pub hi: usize,
    pub focus: bool,
}

pub struct EmulatorState {
    pub not_found: bool,
    pub then: Option<Then>,
    pub auto: bool,
    pub program: String,
    pub args: String,
    /// `None` = looked and found nothing.
    pub detected: Option<String>,
}

pub struct SnapshotState {
    pub side: Side,
    pub name: String,
    pub snap: Snapshot,
    pub insert_at_cursor: bool,
    pub speed: u8,
    pub border: u8,
    pub compress_all: bool,
    /// A loading screen to show instead of the snapshot's own: file name and 6912 bytes.
    pub screen: Option<(String, Vec<u8>)>,
    pub error: String,
    /// The picture, and whether it is of `screen`.
    tex: Option<(bool, egui::TextureHandle)>,
}

pub struct RecordingState {
    pub side: Side,
    pub name: String,
    pub bytes: Vec<u8>,
    pub summary: Summary,
    pub insert_at_cursor: bool,
    /// The loader to read with: `None` for the ones the tape names ([`DecodeChoice::loader`]).
    pub loader: Option<&'static str>,
    pub channel: ChannelChoice,
    pub filter: bool,
    /// The file, which a decode reads on a thread of its own; without one the recording can only
    /// be kept as raw signal.
    pub path: Option<std::path::PathBuf>,
    /// Decode it into blocks, rather than keep it as raw signal.
    pub decode: bool,
}

pub struct DataFileState {
    pub side: Side,
    pub file: String,
    pub bytes: Vec<u8>,
    /// The ten characters of the header.
    pub name: String,
    pub address: i64,
    pub with_header: bool,
}

pub enum Dialog {
    Message {
        title: String,
        lines: Vec<String>,
    },
    Confirm {
        title: String,
        lines: Vec<String>,
        then: Then,
    },
    /// Save, Don't Save or Cancel, for a tape with unsaved changes when the app quits.
    SaveChanges(Side),
    About,
    Insert(InsertState),
    TapeInfo(Side),
    Consistency(Side),
    Wav(WavState),
    Programs(ProgramsState),
    Emulator(EmulatorState),
    Snapshot(Box<SnapshotState>),
    Recording(Box<RecordingState>),
    DataFile(DataFileState),
    /// Decode the tape's recording again (`recording.rs`).
    Redecode(crate::recording::RedecodeState),
    /// Decode the signal of the selected blocks into the blocks it holds.
    DecodeRun(crate::recording::DecodeRunState),
}

impl Dialog {
    pub fn data_file(side: Side, file: &str, bytes: Vec<u8>) -> Dialog {
        Dialog::DataFile(DataFileState {
            side,
            file: file.to_string(),
            name: header_name(file),
            address: i64::from(default_load_address(bytes.len())),
            bytes,
            with_header: true,
        })
    }
    pub fn snapshot(side: Side, name: &str, snap: Snapshot, insert_at_cursor: bool) -> Dialog {
        Dialog::Snapshot(Box::new(SnapshotState {
            side,
            name: name.to_string(),
            border: snap.border,
            snap,
            insert_at_cursor,
            speed: DEFAULT_SPEED,
            compress_all: false,
            screen: None,
            error: String::new(),
            tex: None,
        }))
    }
    pub fn recording(
        side: Side,
        name: &str,
        bytes: Vec<u8>,
        summary: Summary,
        insert_at_cursor: bool,
        path: Option<std::path::PathBuf>,
    ) -> Dialog {
        Dialog::Recording(Box::new(RecordingState {
            side,
            name: name.to_string(),
            bytes,
            summary,
            insert_at_cursor,
            loader: None,
            channel: ChannelChoice::Best,
            filter: false,
            decode: path.is_some(),
            path,
        }))
    }
    pub fn message(title: &str, lines: Vec<String>) -> Dialog {
        Dialog::Message { title: title.to_string(), lines }
    }
    pub fn confirm(title: &str, lines: Vec<String>, then: Then) -> Dialog {
        Dialog::Confirm { title: title.to_string(), lines, then }
    }
    pub fn about() -> Dialog {
        Dialog::About
    }
    pub fn insert(side: Side) -> Dialog {
        Dialog::Insert(InsertState { side, id: 0x10, where_: Where::After })
    }
    pub fn tape_info(side: Side) -> Dialog {
        Dialog::TapeInfo(side)
    }
    pub fn consistency(side: Side) -> Dialog {
        Dialog::Consistency(side)
    }
    pub fn wav(side: Side) -> Dialog {
        Dialog::Wav(WavState { side, rate: 44_100, bits: 16, selection: false })
    }
    pub fn programs(side: Side) -> Dialog {
        Dialog::Programs(ProgramsState { side, filter: String::new(), hi: 0, focus: true })
    }
    pub fn emulator(not_found: bool, then: Option<Then>, settings: &Settings) -> Dialog {
        Dialog::Emulator(EmulatorState {
            not_found,
            then,
            auto: settings.emulator_program.is_empty(),
            program: settings.emulator_program.clone(),
            args: settings.emulator_args.clone(),
            detected: crate::emulator::detect_emulator(),
        })
    }
}

/// What the frame should do with the dialog afterwards.
enum Outcome {
    Keep,
    Close,
}

/// The close button in the title row, under an id of its own so a test can click it.
pub fn close_button_id() -> egui::Id {
    egui::Id::new("tapeti-dialog-close")
}

/// Draw the open dialog, if any.
pub fn draw(app: &mut App, ctx: &egui::Context) {
    let Some(mut dialog) = app.store.dialog.take() else { return };
    let tok = app.tokens;
    let (title, width) = match &dialog {
        Dialog::Message { title, .. } | Dialog::Confirm { title, .. } => (title.clone(), 460.0),
        Dialog::SaveChanges(_) => ("Save changes?".into(), 460.0),
        Dialog::About => ("About Tapeti".into(), 460.0),
        Dialog::Insert(_) => ("Insert block".into(), 420.0),
        Dialog::TapeInfo(side) => (format!("{} tape info", if *side == 0 { "Left" } else { "Right" }), 540.0),
        Dialog::Consistency(side) => {
            (format!("Consistency check — {} tape", if *side == 0 { "left" } else { "right" }), 560.0)
        }
        Dialog::Wav(_) => ("Export WAV".into(), 440.0),
        Dialog::Programs(_) => ("Programs".into(), 460.0),
        Dialog::Emulator(_) => ("Emulator".into(), 560.0),
        Dialog::Snapshot(_) => ("Import snapshot".into(), 520.0),
        Dialog::Recording(_) => ("Import recording".into(), 480.0),
        Dialog::DataFile(_) => ("Insert file as data".into(), 440.0),
        Dialog::Redecode(_) => ("Decode recording again".into(), 440.0),
        Dialog::DecodeRun(_) => ("Decode signal into blocks".into(), 440.0),
    };

    let response = egui::Modal::new(egui::Id::new("tapeti-dialog"))
        .frame(
            egui::Frame::window(&ctx.global_style()).fill(tok.surface).inner_margin(egui::Margin::same(14)),
        )
        .show(ctx, |ui| {
            ui.set_width(width);
            let title_row =
                ui.horizontal(|ui| ui.label(RichText::new(&title).size(14.0).strong())).response.rect;
            ui.add_space(6.0);
            let body = match &mut dialog {
                Dialog::Message { lines, .. } => lines_with_ok(ui, lines),
                Dialog::Confirm { lines, then, .. } => confirm_body(ui, app, lines, then.clone()),
                Dialog::SaveChanges(side) => save_changes_body(ui, app, *side),
                Dialog::About => about_body(ui, &tok),
                Dialog::Insert(s) => insert_body(ui, app, s),
                Dialog::TapeInfo(side) => tape_info_body(ui, app, *side, &tok),
                Dialog::Consistency(side) => consistency_body(ui, app, *side, &tok),
                Dialog::Wav(s) => wav_body(ui, app, s, &tok),
                Dialog::Programs(s) => programs_body(ui, app, s, &tok),
                Dialog::Emulator(s) => emulator_body(ui, app, s, &tok),
                Dialog::Snapshot(s) => snapshot_body(ui, app, s, &tok),
                Dialog::Recording(s) => recording_body(ui, app, s, &tok),
                Dialog::DataFile(s) => data_file_body(ui, app, s, &tok),
                Dialog::Redecode(s) => {
                    if crate::recording::redecode_body(ui, &mut app.store, s, &tok) {
                        Outcome::Close
                    } else {
                        Outcome::Keep
                    }
                }
                Dialog::DecodeRun(s) => {
                    if crate::recording::decode_run_body(ui, &mut app.store, s, &tok) {
                        Outcome::Close
                    } else {
                        Outcome::Keep
                    }
                }
            };
            // The close button is drawn after the body, at the right edge the body left: a body
            // wider than `width` (tape info's SHA-1) widens the dialog, so drawing it with the
            // title would leave it at the dialog's original, narrower edge.
            let right = ui.min_rect().right().max(title_row.right());
            let at = egui::Rect::from_center_size(
                egui::pos2(right - 12.0, title_row.center().y),
                egui::vec2(24.0, 20.0),
            );
            let closed = ui
                .scope_builder(egui::UiBuilder::new().max_rect(at), |ui| {
                    crate::icons::button_with_id(ui, close_button_id(), &crate::icons::X, "Close", true)
                        .clicked()
                })
                .inner;
            // The close button's `Close` overrides the body's outcome, since the body reports
            // `Keep` on every frame nothing in it was clicked. Combining the two checks into
            // one variable instead of this if/else would make the close button never fire.
            if closed {
                Outcome::Close
            } else {
                body
            }
        });

    let dismissed = response.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let outcome = if dismissed { Outcome::Close } else { response.inner };
    if matches!(outcome, Outcome::Keep) {
        app.store.dialog = Some(dialog);
    }
}

/// The rule and the button row at the bottom of a dialog.
///
/// The buttons go right to left inside a `horizontal`, one row high: a bare
/// right-to-left layout centres its row in all the height left in the dialog and
/// counts it as used, so the modal never shrinks below the tallest dialog shown
/// before it, leaving whitespace under a short one's buttons.
pub fn footer<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(6.0);
    ui.horizontal(|ui| ui.with_layout(Layout::right_to_left(Align::Center), add).inner).inner
}

fn lines_with_ok(ui: &mut Ui, lines: &[String]) -> Outcome {
    for l in lines {
        ui.label(l);
    }
    footer(ui, |ui| if ui.button("OK").clicked() { Outcome::Close } else { Outcome::Keep })
}

fn confirm_body(ui: &mut Ui, app: &mut App, lines: &[String], then: Then) -> Outcome {
    for l in lines {
        ui.label(l);
    }
    footer(ui, |ui| {
        let cancel = ui.button("Cancel").clicked();
        let ok = ui.button("OK").clicked();
        if ok {
            app.pending = Some(then);
            return Outcome::Close;
        }
        if cancel {
            return Outcome::Close;
        }
        Outcome::Keep
    })
}

/// The quit's question about one tape.
///
/// Save goes through Save As for a tape with no file; if that is cancelled or fails,
/// so is the quit. Cancel, the close button and Escape all stop the quit.
fn save_changes_body(ui: &mut Ui, app: &mut App, side: Side) -> Outcome {
    let t = app.store.tape(side);
    ui.label(format!(
        "Do you want to save the changes to the {} tape \"{}\" before quitting?",
        if side == 0 { "left" } else { "right" },
        t.name
    ));
    ui.label("Your changes will be lost if you don't save them.");
    footer(ui, |ui| {
        let cancel = ui.button("Cancel").clicked();
        let discard = ui.button("Don't Save").clicked();
        let save = ui.button("Save").clicked();
        if save {
            if crate::actions::save(app, side) {
                app.pending = Some(Then::Quit);
            }
            return Outcome::Close;
        }
        if discard {
            app.quit_discard[side] = true;
            app.pending = Some(Then::Quit);
            return Outcome::Close;
        }
        if cancel {
            return Outcome::Close;
        }
        Outcome::Keep
    })
}

/// The notice the GPL asks an interactive program to show: holder, licence, no warranty.
const LICENCE: &str = "Copyright (C) 2026 AJ Banck. Tapeti is free software under the GNU General Public \
                       License, version 2 or (at your option) any later version, and comes with \
                       absolutely no warranty.";
const TAPER: &str =
    "Parts derive from Taper, Copyleft (C) 1997-2001 ThunderWare Research Center, written by \
                     Martijn van der Heide.";

fn about_body(ui: &mut Ui, tok: &Tokens) -> Outcome {
    ui.label("An editor for ZX Spectrum TZX and TAP tape images.");
    ui.add_space(4.0);
    w::note(ui, tok, format!("Version {}", env!("CARGO_PKG_VERSION")));
    ui.add_space(4.0);
    w::note(ui, tok, LICENCE);
    w::note(ui, tok, TAPER);
    // Shown only once a crash log exists: this is for someone reporting a crash,
    // not general information text everyone else would see.
    if let Some(path) = crate::crashlog::path().filter(|p| p.exists()) {
        ui.add_space(4.0);
        let text = RichText::new(format!("Crash log: {}", path.display())).size(11.0).color(tok.muted);
        ui.add(egui::Label::new(text).selectable(true));
    }
    footer(ui, |ui| if ui.button("OK").clicked() { Outcome::Close } else { Outcome::Keep })
}

/// Not a block ID: the Insert dialog's entry for an empty BASIC program.
const BASIC_PROGRAM: u8 = 0;

fn insert_body(ui: &mut Ui, app: &mut App, s: &mut InsertState) -> Outcome {
    let mut go = false;
    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
        // The BASIC program entry, appended last, inserts two blocks: header and data.
        for id in CREATABLE_IDS.into_iter().chain([BASIC_PROGRAM]) {
            let label = match id {
                BASIC_PROGRAM => "     BASIC program (header and data, to edit as text)".to_string(),
                _ => format!("{id:02X}  {}", block_name(id).unwrap_or("Unknown")),
            };
            let r = ui.selectable_label(s.id == id, RichText::new(label).monospace());
            if r.clicked() {
                s.id = id;
            }
            if r.double_clicked() {
                s.id = id;
                go = true;
            }
        }
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.radio_value(&mut s.where_, Where::Before, "Before cursor");
        ui.radio_value(&mut s.where_, Where::After, "After cursor");
        ui.radio_value(&mut s.where_, Where::End, "At end");
    });
    let outcome = footer(ui, |ui| {
        let cancel = ui.button("Cancel").clicked();
        go |= ui.button("Insert").clicked();
        if cancel {
            return Outcome::Close;
        }
        Outcome::Keep
    });
    if go {
        let t = app.store.tape(s.side);
        let at = match s.where_ {
            _ if t.cursor < 0 => t.blocks.len(),
            Where::End => t.blocks.len(),
            Where::After => t.cursor as usize + 1,
            Where::Before => t.cursor as usize,
        };
        let blocks = match s.id {
            BASIC_PROGRAM => empty_program().into_iter().map(Block::new).collect(),
            id => vec![Block::new(create_body(id))],
        };
        app.store.insert_blocks(s.side, at, blocks);
        return Outcome::Close;
    }
    outcome
}

fn tape_info_body(ui: &mut Ui, app: &mut App, side: Side, tok: &Tokens) -> Outcome {
    let hex = app.store.hex;
    let t = app.store.tape(side);
    let errors =
        check_consistency(&t.blocks, 1).into_iter().filter(|i| i.severity == Severity::Error).count();
    let dur = (errors == 0).then(|| crate::tape::tape_duration(&t.blocks));
    let v = save_version(&t.blocks, t.loaded_version);
    let size = serialize_tzx(&t.blocks, Some(v)).map(|b| b.len());
    let data_bytes: usize = t.blocks.iter().filter_map(|b| b.body.data()).map(<[u8]>::len).sum();
    let version = |v: Version| format!("{}.{:02}", v.major, v.minor);

    let rich_row = |ui: &mut Ui, k: &str, v: RichText| {
        ui.horizontal(|ui| {
            // A fixed, left-aligned column: `add_sized` would centre the label in it
            // whatever its own `halign` says.
            ui.allocate_ui_with_layout(egui::vec2(190.0, 18.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_width(190.0);
                ui.label(RichText::new(k).color(tok.muted));
            });
            ui.label(v);
        });
    };
    let row = |ui: &mut Ui, k: &str, v: String| rich_row(ui, k, RichText::new(v));
    let hash_row = |ui: &mut Ui, k: &str, v: &str| rich_row(ui, k, RichText::new(v).monospace());
    row(ui, "File", t.name.clone());
    row(ui, "Blocks", fmt::num(t.blocks.len() as i64, hex));
    let file = t.loaded_version.map_or_else(|| "none (not loaded from a TZX file)".into(), version);
    row(ui, "TZX version of the file", file);
    row(ui, "TZX version the blocks need", version(required_version(&t.blocks)));
    row(ui, "TZX version when saved", version(v));
    let size = match &size {
        Ok(n) => format!("{} bytes", fmt::num(*n as i64, hex)),
        Err(e) => format!("cannot be saved: {}", crate::files::cannot_write(&app.store, e)),
    };
    row(ui, "File size", size);
    row(ui, "Data payload", format!("{} bytes", fmt::num(data_bytes as i64, hex)));
    row(
        ui,
        "Estimated length",
        match &dur {
            Some((secs, order)) => format!("{} ({} blocks played)", fmt::time(*secs), order.len()),
            None => "n/a — fix consistency errors first".into(),
        },
    );
    match &t.file_hashes {
        Some(h) => {
            hash_row(ui, "CRC32", &h.crc32);
            hash_row(ui, "MD5", &h.md5);
            hash_row(ui, "SHA-1", &h.sha1);
        }
        None => row(ui, "Checksums", "none (not read from a TZX or TAP file)".into()),
    }
    if t.file_hashes.is_some() && t.dirty() {
        w::note(
            ui,
            tok,
            "The checksums are of the file as opened or last saved; the tape has changed since.",
        );
    }
    if errors > 0 {
        ui.colored_label(tok.danger, format!("{errors} consistency error(s) — see Check consistency."));
    }
    if let Some(recording) = &t.recording {
        if recording.is_of_the_tape() {
            recording_section(ui, recording, tok);
        }
        // Inserted recordings that still have a block on the tape.
        let inserted: Vec<&str> = recording
            .inserted
            .iter()
            .filter(|r| t.blocks.iter().any(|b| r.extents.contains_key(&b.uid)))
            .map(|r| r.name.as_str())
            .collect();
        if !inserted.is_empty() {
            ui.add_space(6.0);
            w::note(ui, tok, format!("Blocks inserted from {}", inserted.join(", ")));
        }
    }
    w::note(ui, tok, "Durations are computed from block timings and pauses at 3.5 MHz.");
    footer(ui, |ui| if ui.button("OK").clicked() { Outcome::Close } else { Outcome::Keep })
}

/// A tape decoded from audio: what the decoder measured, then its account of
/// the decode, both in its own words.
fn recording_section(ui: &mut Ui, recording: &crate::state::Recording, tok: &Tokens) {
    ui.add_space(8.0);
    ui.label(RichText::new(format!("Decoded from {}", recording.name)).strong());
    egui::ScrollArea::vertical().id_salt("recording").max_height(200.0).show(ui, |ui| {
        for (axis, lines) in &recording.measured {
            ui.horizontal_top(|ui| {
                ui.add_sized(
                    [80.0, 18.0],
                    egui::Label::new(RichText::new(axis).color(tok.muted)).halign(Align::LEFT),
                );
                ui.vertical(|ui| {
                    for (n, line) in lines.iter().enumerate() {
                        let text = RichText::new(line).size(12.0);
                        ui.add(egui::Label::new(if n == 0 { text } else { text.color(tok.muted) }).wrap());
                    }
                });
            });
        }
        if !recording.report.is_empty() {
            ui.add_space(6.0);
        }
        for line in &recording.report {
            ui.add(egui::Label::new(RichText::new(line).size(12.0)).wrap());
        }
    });
}

fn consistency_body(ui: &mut Ui, app: &mut App, side: Side, tok: &Tokens) -> Outcome {
    let hex = app.store.hex;
    let zero = app.store.settings.zero_based;
    let base = fmt::block_no(0, zero) as i32;
    let issues = app.store.tape(side).issues(base);
    let mut goto = None;
    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
        if issues.is_empty() {
            ui.label("No problems found.");
        }
        for is in &issues {
            let colour = match is.severity {
                Severity::Error => tok.danger,
                Severity::Warning => tok.warn,
                Severity::Info => tok.muted,
            };
            let prefix = if is.block >= 0 {
                let b = &app.store.tape(side).blocks[is.block as usize];
                format!("#{} {}: ", fmt::block_no(is.block as usize, zero), describe_block(b, hex))
            } else {
                String::new()
            };
            let r = ui.add(
                egui::Label::new(RichText::new(format!("{prefix}{}", is.message)).color(colour))
                    .sense(egui::Sense::click()),
            );
            if r.clicked() && is.block >= 0 {
                goto = Some(is.block);
            }
        }
    });
    if let Some(block) = goto {
        app.store.set_cursor(side, block, SelectMode::Single);
        app.scroll_to_cursor(side);
    }
    footer(ui, |ui| if ui.button("OK").clicked() { Outcome::Close } else { Outcome::Keep })
}

fn wav_body(ui: &mut Ui, app: &mut App, s: &mut WavState, tok: &Tokens) -> Outcome {
    let hex = app.store.hex;
    let t = app.store.tape(s.side);
    let sel = t.unit_indices(t.cursor);
    let order: Vec<u32> = if s.selection {
        sel.iter().map(|i| *i as u32).collect()
    } else {
        playback_order(&t.blocks, FlowOptions::default())
    };
    let secs = order.iter().map(|i| crate::tape::block_duration(&t.blocks[*i as usize])).sum::<u64>() as f64
        / f64::from(TSTATES_PER_SEC)
        + 1.0;

    let rates = [48000u32, 44100, 22050, 11025, 8000];
    ui.horizontal(|ui| {
        ui.label("Sample rate");
        let opts: Vec<(u32, String)> = rates.iter().map(|r| (*r, format!("{r} Hz"))).collect();
        w::combo(ui, "wav-rate", &mut s.rate, &opts, 110.0, true);
        ui.label("Resolution");
        let bits = [(16u16, "16 bit".to_string()), (8, "8 bit".to_string())];
        w::combo(ui, "wav-bits", &mut s.bits, &bits, 90.0, true);
    });
    ui.horizontal(|ui| {
        ui.label("Waveform");
        let modes = [(true, "MIC emulation".to_string()), (false, "Square wave".to_string())];
        let mut mic = app.store.audio_mic;
        if w::combo(ui, "wav-mode", &mut mic, &modes, 150.0, true) {
            app.store.audio_mic = mic;
        }
    });
    ui.radio_value(&mut s.selection, false, "Whole tape (following loops/jumps)");
    ui.add_enabled_ui(!sel.is_empty(), |ui| {
        ui.radio_value(&mut s.selection, true, format!("Selection ({} block(s))", sel.len()));
    });
    w::note(
        ui,
        tok,
        format!(
            "About {} of audio, {} KB.",
            fmt::time(secs),
            fmt::num((secs * f64::from(s.rate) * f64::from(s.bits) / 8.0 / 1024.0).round() as i64, hex)
        ),
    );

    let mut go = false;
    let outcome = footer(ui, |ui| {
        let cancel = ui.button("Cancel").clicked();
        go = ui.add_enabled(!order.is_empty(), egui::Button::new("Export")).clicked();
        if cancel {
            return Outcome::Close;
        }
        Outcome::Keep
    });
    if go {
        export_wav(app, s, &order);
        return Outcome::Close;
    }
    outcome
}

fn export_wav(app: &mut App, s: &WavState, order: &[u32]) {
    let t = app.store.tape(s.side);
    let opts = RenderOptions { sample_rate: s.rate, mic: app.store.audio_mic, amplitude: 1.0 };
    let samples = crate::tape::render_tape(&t.blocks, opts, order);
    let wav = tapeti_core::audio::encode_wav(&samples, s.rate, s.bits);
    let name = files::stem(&t.name) + ".wav";
    if let Some(path) = files::save_bytes(&name, ("WAV audio", &["wav"]), &wav) {
        let saved = files::file_name(&path);
        app.store.set_status(format!("Saved {saved}"));
    }
}

/// A file that is no tape was inserted: it becomes a data block, with the header
/// `SAVE "name" CODE` would have put in front.
fn data_file_body(ui: &mut Ui, app: &mut App, s: &mut DataFileState, tok: &Tokens) -> Outcome {
    let hex = app.store.hex;
    let too_big = s.bytes.len() > MAX_FILE_BYTES;
    egui::Grid::new("datafile-grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("File");
        ui.label(format!("{} ({} bytes)", s.file, fmt::num(s.bytes.len() as i64, hex)));
        ui.end_row();

        ui.label("");
        w::check(ui, "With a header in front", &mut s.with_header, true);
        ui.end_row();

        ui.label("Name");
        ui.add_enabled(
            s.with_header,
            egui::TextEdit::singleline(&mut s.name).char_limit(10).desired_width(120.0),
        );
        ui.end_row();

        ui.label("Start address");
        w::num(ui, "datafile-address", &mut s.address, 0, 0xffff, hex, 80.0, s.with_header);
        ui.end_row();
    });
    if too_big {
        let most = fmt::num(MAX_FILE_BYTES as i64, hex);
        ui.label(RichText::new(format!("A data block holds {most} bytes at most.")).color(tok.danger));
    } else {
        w::note(ui, tok, "Goes in at the cursor as a Bytes header and a standard speed data block: flag FF, the file, checksum.");
    }

    let mut go = false;
    let outcome = footer(ui, |ui| {
        let cancel = ui.button("Cancel").clicked();
        go = ui.add_enabled(!too_big, egui::Button::new("Insert")).clicked();
        if cancel {
            return Outcome::Close;
        }
        Outcome::Keep
    });
    if go {
        files::insert_data_file(&mut app.store, s.side, &s.name, &s.bytes, s.address as u16, s.with_header);
        return Outcome::Close;
    }
    outcome
}

const SPEED_NAMES: [&str; 4] = ["Normal", "High", "Turbo", "Ludicrous"];
const BORDER_NAMES: [&str; 8] = ["Black", "Blue", "Red", "Magenta", "Green", "Cyan", "Yellow", "White"];

/// A snapshot was opened: ask how the tape that loads it should be made.
fn snapshot_body(ui: &mut Ui, app: &mut App, s: &mut SnapshotState, tok: &Tokens) -> Outcome {
    let hex = app.store.hex;
    let machine = match (s.snap.is_128k, s.snap.is_scorpion) {
        (false, _) => "48K",
        (true, false) => "128K",
        (true, true) => "Scorpion 256K",
    };
    egui::Grid::new("snapshot-grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Snapshot");
        ui.label(format!("{} ({machine})", s.name));
        ui.end_row();

        ui.label("Loading speed");
        let speeds: Vec<(u8, String)> = (0u8..4)
            .map(|i| (i, format!("{} ({} bps)", SPEED_NAMES[usize::from(i)], SPEED_BPS[usize::from(i)])))
            .collect();
        w::combo(ui, "snapshot-speed", &mut s.speed, &speeds, 200.0, true);
        ui.end_row();

        ui.label("Border");
        let borders: Vec<(u8, String)> =
            (0u8..8).map(|i| (i, format!("{i} {}", BORDER_NAMES[usize::from(i)]))).collect();
        w::combo(ui, "snapshot-border", &mut s.border, &borders, 200.0, true);
        ui.end_row();

        ui.label("Method");
        let methods = [
            (false, "Cleanest: nothing but the picture on screen while loading".to_string()),
            (true, "Fastest: pack every block".to_string()),
        ];
        w::combo(ui, "snapshot-method", &mut s.compress_all, &methods, 360.0, true);
        ui.end_row();

        ui.label("Loading screen");
        ui.horizontal(|ui| {
            ui.label(s.screen.as_ref().map_or("The snapshot's own", |(name, _)| name.as_str()));
            if ui.button("Choose…").clicked() {
                if let Some((name, bytes)) = files::pick_any_file() {
                    if bytes.len() == SCREEN_SIZE {
                        s.error.clear();
                        s.screen = Some((name, bytes));
                    } else {
                        s.error = format!(
                            "A loading screen is {} bytes; {name} has {}.",
                            fmt::num(SCREEN_SIZE as i64, hex),
                            fmt::num(bytes.len() as i64, hex)
                        );
                    }
                }
            }
            if s.screen.is_some() && ui.button("Reset").clicked() {
                s.screen = None;
            }
        });
        ui.end_row();

        ui.label("");
        let custom = s.screen.is_some();
        if s.tex.as_ref().is_none_or(|(of_custom, _)| *of_custom != custom) {
            let bytes = s.screen.as_ref().map_or(s.snap.screen(), |(_, b)| b.as_slice());
            let px = render_screen(bytes, 0, ScreenOptions::default());
            let image = egui::ColorImage::from_rgba_unmultiplied([256, 192], &px);
            let tex = ui.ctx().load_texture("snapshot-screen", image, egui::TextureOptions::NEAREST);
            s.tex = Some((custom, tex));
        }
        if let Some((_, tex)) = &s.tex {
            ui.image((tex.id(), egui::vec2(256.0, 192.0)));
        }
        ui.end_row();
    });
    if !s.error.is_empty() {
        ui.label(RichText::new(&s.error).color(tok.danger));
    }
    let mut note =
        String::from("The snapshot becomes a BASIC loader followed by its memory as packed blocks");
    if s.speed == 0 {
        note.push_str(" at ROM speed, which still need the custom loader");
    }
    note.push_str(
        ". The loader runs at BE00 and finishes in the bottom three pixel lines of the screen, \
         so those and the bottom attribute row are lost.",
    );
    if s.speed == 3 {
        note.push_str(" 6000 bps is for emulators and direct playback, not for recording to tape.");
    }
    w::note(ui, tok, note);

    let mut go = false;
    let outcome = footer(ui, |ui| {
        let cancel = ui.button("Cancel").clicked();
        go = ui.button("Import").clicked();
        if cancel {
            return Outcome::Close;
        }
        Outcome::Keep
    });
    if go {
        let opts = LoaderOptions {
            name: &s.name,
            speed: s.speed,
            border: s.border,
            compress_all: s.compress_all,
            screen: s.screen.as_ref().map(|(_, b)| b.as_slice()),
        };
        files::import_snapshot(&mut app.store, s.side, &s.snap, &opts, s.insert_at_cursor);
        return Outcome::Close;
    }
    outcome
}

/// A recording was opened: ask whether to decode it or keep it as raw signal, which channel and
/// whether to filter it, and say what keeping it makes.
fn recording_body(ui: &mut Ui, app: &mut App, s: &mut RecordingState, tok: &Tokens) -> Outcome {
    let hex = app.store.hex;
    let sum = &s.summary;
    let audio = sum.kept == Kept::DirectRecording;
    let band = tape_band(sum.rate_hz);
    egui::Grid::new("recording-grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Recording");
        ui.label(&s.name);
        ui.end_row();

        ui.label("Format");
        let rate = if sum.format == "OUT" {
            "T-states at 3.5 MHz".to_string()
        } else {
            format!("{} Hz", fmt::num(i64::from(sum.rate_hz), hex))
        };
        let channels = if sum.channels == 2 { "stereo" } else { "mono" };
        ui.label(format!("{}, {rate}, {channels}", sum.format));
        ui.end_row();

        ui.label("Length");
        ui.label(fmt::duration(sum.seconds()));
        ui.end_row();

        ui.label("Open as");
        let options = [(true, "Blocks, decoded".to_string()), (false, "Raw signal".to_string())];
        w::combo(ui, "recording-decode", &mut s.decode, &options, 160.0, s.path.is_some());
        ui.end_row();

        if s.decode {
            ui.label("Loader");
            w::combo(ui, "recording-loader", &mut s.loader, &crate::recording::loader_options(), 220.0, true);
            ui.end_row();
        }

        if audio && sum.channels == 2 {
            ui.label("Channel");
            let mut options = vec![
                (ChannelChoice::Mix, "Both, mixed".to_string()),
                (ChannelChoice::Left, "Left".to_string()),
                (ChannelChoice::Right, "Right".to_string()),
            ];
            if s.decode {
                options.insert(0, (ChannelChoice::Best, "Whichever reads best".to_string()));
                w::combo(ui, "recording-channel", &mut s.channel, &options, 160.0, true);
            } else {
                // Raw signal keeps one reading: the best one is the mix, until another is picked.
                let mut shown = raw_channel(s.channel);
                w::combo(ui, "recording-channel", &mut shown, &options, 160.0, true);
                if shown != raw_channel(s.channel) {
                    s.channel = shown;
                }
            }
            ui.end_row();
        }

        if audio {
            ui.label("Filter");
            let label = match band {
                Filter::Butterworth { low_hz, high_hz, .. } => {
                    format!("Band-pass, {low_hz:.0} Hz to {:.1} kHz", high_hz / 1000.0)
                }
                _ => "Band-pass".to_string(),
            };
            w::check(ui, &label, &mut s.filter, true);
            ui.end_row();
        }

        if !s.decode {
            ui.label("Kept as");
            let blocks = match (sum.kept, sum.blocks) {
                (Kept::Csw, _) => "a CSW block".to_string(),
                (Kept::DirectRecording, 1) => "a Direct Recording block".to_string(),
                (Kept::DirectRecording, n) => format!("{n} Direct Recording blocks"),
            };
            ui.label(format!("{blocks}, a TZX file of {} bytes", fmt::num(sum.tzx_size as i64, hex)));
            ui.end_row();
        }
    });
    if sum.missing_bytes > 0 {
        let short = format!(
            "The file is {} bytes shorter than its header says; what it holds is kept.",
            fmt::num(sum.missing_bytes as i64, hex)
        );
        ui.label(RichText::new(short).color(tok.danger));
    }
    if !sum.skipped.is_empty() {
        w::note(ui, tok, format!("Passed over: {}.", sum.skipped.join(", ")));
    }
    let note = if s.decode {
        format!(
            "{} The decode runs in the background; hiss and noise between blocks become their pauses.",
            crate::recording::loader_about(s.loader)
        )
    } else if audio {
        "The recording is kept as it is, one bit per sample. It loads in an emulator whatever \
         loader made it, but shows no headers or programs until it is decoded. Hiss can become \
         stray pulses; the filter cleans it, and changes what is kept."
            .to_string()
    } else {
        "The pulses are kept exactly as they are. The tape loads in an emulator whatever loader \
         made it, but shows no headers or programs until it is decoded."
            .to_string()
    };
    w::note(ui, tok, note);

    let mut go = false;
    let outcome = footer(ui, |ui| {
        let cancel = ui.button("Cancel").clicked();
        go = ui.button("Import").clicked();
        if cancel {
            return Outcome::Close;
        }
        Outcome::Keep
    });
    if go && s.decode {
        if let Some(path) = &s.path {
            let choice = DecodeChoice { loader: s.loader, channel: s.channel, filter: audio && s.filter };
            files::decode_recording(&mut app.store, s.side, path, choice, s.insert_at_cursor);
            return Outcome::Close;
        }
    }
    if go {
        let filter = if audio && s.filter { band } else { Filter::None };
        files::import_recording(
            &mut app.store,
            s.side,
            &s.name,
            &s.bytes,
            match raw_channel(s.channel) {
                ChannelChoice::Left => Channel::Left,
                ChannelChoice::Right => Channel::Right,
                _ => Channel::Mix,
            },
            filter,
            s.insert_at_cursor,
        );
        return Outcome::Close;
    }
    outcome
}

/// The channel raw signal is kept from: one reading, so the best is the mix.
fn raw_channel(choice: ChannelChoice) -> ChannelChoice {
    match choice {
        ChannelChoice::Best => ChannelChoice::Mix,
        choice => choice,
    }
}

fn programs_body(ui: &mut Ui, app: &mut App, s: &mut ProgramsState, tok: &Tokens) -> Outcome {
    let zero = app.store.settings.zero_based;
    let programs = detect_programs(&app.store.tape(s.side).blocks);
    let q = s.filter.trim().to_lowercase();
    let shown: Vec<_> =
        programs.iter().filter(|p| q.is_empty() || p.name.to_lowercase().contains(&q)).collect();

    let edit = ui.add(
        egui::TextEdit::singleline(&mut s.filter).hint_text("Filter by name…").desired_width(f32::INFINITY),
    );
    if s.focus {
        edit.request_focus();
        s.focus = false;
    }
    if edit.changed() {
        s.hi = 0;
    }
    let mut pick = None;
    ui.input(|i| {
        if i.key_pressed(egui::Key::ArrowDown) {
            s.hi = (s.hi + 1).min(shown.len().saturating_sub(1));
        }
        if i.key_pressed(egui::Key::ArrowUp) {
            s.hi = s.hi.saturating_sub(1);
        }
        if i.key_pressed(egui::Key::Enter) {
            pick = shown.get(s.hi).map(|p| (*p).clone());
        }
    });
    let cur = s.hi.min(shown.len().saturating_sub(1));
    egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
        if shown.is_empty() {
            ui.label("No program matches");
        }
        for (i, p) in shown.iter().enumerate() {
            let text = format!(
                "{}    #{}–#{} · {} block{}",
                p.name,
                fmt::block_no(p.start as usize, zero),
                fmt::block_no(p.end as usize, zero),
                p.end - p.start + 1,
                if p.end == p.start { "" } else { "s" }
            );
            let r = ui.selectable_label(i == cur, text);
            if r.clicked() {
                s.hi = i;
            }
            if r.double_clicked() {
                pick = Some((*p).clone());
            }
        }
    });
    w::note(
        ui,
        tok,
        "Programs start at BASIC Program headers, at groups that contain one, and at Select block entries. Group blocks manually to fix a wrong split.",
    );
    let side = s.side;
    let outcome = footer(ui, |ui| {
        let cancel = ui.button("Cancel").clicked();
        if ui.add_enabled(!shown.is_empty(), egui::Button::new("Select")).clicked() {
            pick = shown.get(cur).map(|p| (*p).clone());
        }
        if cancel {
            return Outcome::Close;
        }
        Outcome::Keep
    });
    if let Some(p) = pick {
        actions::jump_to_program(app, side, &p);
        return Outcome::Close;
    }
    outcome
}

fn emulator_body(ui: &mut Ui, app: &mut App, s: &mut EmulatorState, tok: &Tokens) -> Outcome {
    if s.not_found {
        ui.label(RichText::new("Fuse was not found.").strong());
        ui.label("Choose the emulator program to use.");
        ui.add_space(4.0);
    }
    ui.radio_value(&mut s.auto, true, "Auto-detect Fuse");
    w::note(ui, tok, s.detected.clone().unwrap_or_else(|| "Not found".into()));
    ui.radio_value(&mut s.auto, false, "Program");
    ui.horizontal(|ui| {
        if ui
            .add(
                egui::TextEdit::singleline(&mut s.program)
                    .hint_text("Path or program name")
                    .desired_width(360.0),
            )
            .changed()
        {
            s.auto = false;
        }
        if ui.button("Browse…").clicked() {
            if let Some(p) = rfd::FileDialog::new().pick_file() {
                s.program = p.to_string_lossy().into_owned();
                s.auto = false;
            }
        }
    });
    ui.horizontal(|ui| {
        ui.label("Extra arguments");
        ui.add(
            egui::TextEdit::singleline(&mut s.args).hint_text("e.g. --machine plus2a").desired_width(300.0),
        );
    });
    w::note(
        ui,
        tok,
        "The tape file is passed as the last argument. On macOS an app (.app) is opened with `open -a`; extra arguments only reach it when it is not already running.",
    );
    let can_save = if s.auto { !s.not_found || s.detected.is_some() } else { !s.program.trim().is_empty() };
    let mut save = false;
    let outcome = footer(ui, |ui| {
        let cancel = ui.button("Cancel").clicked();
        let label = if s.then.is_some() { "Save and open" } else { "Save" };
        save = ui.add_enabled(can_save, egui::Button::new(label)).clicked();
        if cancel {
            return Outcome::Close;
        }
        Outcome::Keep
    });
    if save {
        app.store.settings.emulator_program =
            if s.auto { String::new() } else { s.program.trim().to_string() };
        app.store.settings.emulator_args = s.args.trim().to_string();
        app.store.settings.save();
        app.pending = s.then.clone();
        return Outcome::Close;
    }
    outcome
}
