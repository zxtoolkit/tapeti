// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! `Tapeti.app`, and the .dmg and .zip a release carries of it.

use std::path::PathBuf;
use std::process::Command;

use crate::{copy, copy_executable, mkdir, remove, run_cmd, symlink, write, Build, Result};

/// The document types for recordings. Alternate rank, Viewer role: Tapeti turns up under
/// "Open With" and takes a recording dropped on its Dock icon, but never becomes what a
/// double-click on a .wav opens, and does not claim to save them. WAV has a system content
/// type; the others have none, so they go by extension in a dict of their own: Launch
/// Services ignores extensions in a dict that names content types. Must match
/// `RECORDING_EXTENSIONS` in desktop/src/files.rs.
const RECORDING_TYPES: &str = r#"
    <dict>
      <key>CFBundleTypeName</key><string>Tape recording</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key>
      <array><string>com.microsoft.waveform-audio</string></array>
    </dict>
    <dict>
      <key>CFBundleTypeName</key><string>Tape recording</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>CFBundleTypeExtensions</key>
      <array><string>voc</string><string>iff</string><string>8svx</string><string>csw</string></array>
    </dict>"#;

/// `Tapeti.app`: the document types live in its Info.plist, and nothing else can declare
/// them. That is what makes a tape open Tapeti when it is double-clicked.
pub fn app(b: &Build) -> Result<PathBuf> {
    let app = b.out("Tapeti.app");
    let contents = app.join("Contents");
    remove(&app)?;
    mkdir(&contents.join("MacOS"))?;
    mkdir(&contents.join("Resources"))?;
    copy_executable(&b.bin, &contents.join("MacOS").join("tapeti"))?;
    let icon = b.icons.join("icon.icns");
    if icon.exists() {
        copy(&icon, &contents.join("Resources").join("icon.icns"))?;
    }
    write(&contents.join("Info.plist"), &info_plist(&b.version))?;
    Ok(app)
}

fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Tapeti</string>
  <key>CFBundleDisplayName</key><string>Tapeti</string>
  <key>CFBundleIdentifier</key><string>com.zxtoolkit.tapeti</string>
  <key>CFBundleExecutable</key><string>tapeti</string>
  <key>CFBundleIconFile</key><string>icon.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>{version}</string>
  <key>CFBundleVersion</key><string>{version}</string>
  <!-- Mojave is winit's regularly-tested floor, and the first macOS with a dark mode
       for the theme switch to follow. The Intel slice itself is built for 10.12 and
       the Apple Silicon one starts at 11, so this key is what sets the floor. -->
  <key>LSMinimumSystemVersion</key><string>10.14</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>ZX Spectrum tape image</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSHandlerRank</key><string>Owner</string>
      <key>LSItemContentTypes</key>
      <array><string>com.zxtoolkit.tapeti.tzx</string><string>com.zxtoolkit.tapeti.tap</string></array>
    </dict>
    <!-- Snapshots are an emulator's files: Tapeti opens them (as the tape that loads
         them) from Open With or a drop on the Dock icon, and never becomes their
         default. By extension, because the types are not ours to declare. -->
    <dict>
      <key>CFBundleTypeName</key><string>ZX Spectrum snapshot</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>CFBundleTypeExtensions</key>
      <array><string>z80</string><string>sna</string></array>
    </dict>{RECORDING_TYPES}
  </array>
  <key>UTExportedTypeDeclarations</key>
  <array>
    <dict>
      <key>UTTypeIdentifier</key><string>com.zxtoolkit.tapeti.tzx</string>
      <key>UTTypeDescription</key><string>TZX tape image</string>
      <key>UTTypeConformsTo</key><array><string>public.data</string></array>
      <key>UTTypeTagSpecification</key>
      <dict><key>public.filename-extension</key><array><string>tzx</string></array></dict>
    </dict>
    <dict>
      <key>UTTypeIdentifier</key><string>com.zxtoolkit.tapeti.tap</string>
      <key>UTTypeDescription</key><string>TAP tape image</string>
      <key>UTTypeConformsTo</key><array><string>public.data</string></array>
      <key>UTTypeTagSpecification</key>
      <dict><key>public.filename-extension</key><array><string>tap</string></array></dict>
    </dict>
  </array>
</dict>
</plist>
"#
    )
}

/// A .dmg and a .zip of the bundle. `hdiutil create` lays the image out itself and opens no
/// Finder window.
pub fn packages(b: &Build, app: &PathBuf) -> Result<Vec<PathBuf>> {
    let arch = if b.universal { "universal" } else { std::env::consts::ARCH };
    let dmg = b.out(&format!("Tapeti-v{}-macos-{arch}.dmg", b.version));
    let zip = b.out(&format!("Tapeti-v{}-macos-{arch}.zip", b.version));
    let staging = b.out("dmg");
    remove(&staging)?;
    mkdir(&staging)?;
    run_cmd(Command::new("cp").arg("-R").arg(app).arg(staging.join("Tapeti.app")))?;
    symlink("/Applications".as_ref(), &staging.join("Applications"))?;
    remove(&dmg)?;
    run_cmd(
        Command::new("hdiutil")
            .args(["create", "-volname", "Tapeti", "-srcfolder"])
            .arg(&staging)
            .args(["-fs", "HFS+", "-format", "UDZO", "-ov", "-quiet"])
            .arg(&dmg),
    )?;
    remove(&staging)?;
    remove(&zip)?;
    run_cmd(Command::new("ditto").args(["-c", "-k", "--keepParent"]).arg(app).arg(&zip))?;
    Ok(vec![dmg, zip])
}
