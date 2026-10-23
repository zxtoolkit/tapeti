// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The AppImage and the tarball a Linux release carries.

use std::env;
use std::path::PathBuf;
use std::process::Command;

use crate::{copy, copy_executable, mkdir, remove, run_cmd, write, write_executable, Build, Result};

const DESKTOP_ENTRY: &str = "[Desktop Entry]
Type=Application
Name=Tapeti
Comment=ZX Spectrum TZX/TAP tape editor
Exec=tapeti %F
Icon=tapeti
Categories=Utility;AudioVideo;Development;
MimeType=application/x-tzx;application/x-tap;application/x-z80;application/x-sna;audio/x-wav;audio/x-voc;audio/x-8svx;
Terminal=false
";

/// The AppDir an AppImage is made of, and the tarball for people who would rather have a
/// binary. The .desktop file is where Linux learns about .tzx and .tap.
pub fn packages(b: &Build) -> Result<Vec<PathBuf>> {
    let appdir = b.out("Tapeti.AppDir");
    let icons = appdir.join("usr").join("share").join("icons").join("hicolor").join("128x128").join("apps");
    remove(&appdir)?;
    mkdir(&appdir.join("usr").join("bin"))?;
    mkdir(&icons)?;
    copy_executable(&b.bin, &appdir.join("usr").join("bin").join("tapeti"))?;
    write(&appdir.join("tapeti.desktop"), DESKTOP_ENTRY)?;
    let png = b.icons.join("128x128.png");
    copy(&png, &appdir.join("tapeti.png"))?;
    copy(&png, &appdir.join(".DirIcon"))?;
    copy(&png, &icons.join("tapeti.png"))?;
    write_executable(
        &appdir.join("AppRun"),
        "#!/bin/sh\nexec \"$(dirname \"$0\")/usr/bin/tapeti\" \"$@\"\n",
    )?;

    let mut made = Vec::new();
    let arch = env::consts::ARCH;
    let tar = b.out(&format!("Tapeti-v{}-linux-{arch}.tar.gz", b.version));
    run_cmd(Command::new("tar").arg("-czf").arg(&tar).arg("-C").arg(&appdir).args([
        "usr/bin/tapeti",
        "tapeti.desktop",
        "tapeti.png",
    ]))?;
    made.push(tar);

    // appimagetool is not a build dependency: without it the tarball is the download.
    let tool = env::var_os("APPIMAGETOOL").unwrap_or_else(|| "appimagetool".into());
    let appimage = b.out(&format!("Tapeti-v{}-linux-{arch}.AppImage", b.version));
    remove(&appimage)?;
    let mut cmd = Command::new(&tool);
    cmd.arg("--appimage-extract-and-run").arg(&appdir).arg(&appimage).env("ARCH", arch);
    match run_cmd(&mut cmd) {
        Ok(()) => made.push(appimage),
        Err(e) => {
            println!("\nNo AppImage: {e}.");
            println!("Set APPIMAGETOOL to its path to get one; the tarball above is complete without it.");
        }
    }
    Ok(made)
}
