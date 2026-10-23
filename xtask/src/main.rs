// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Bundles Tapeti, the desktop app (desktop/), and packages it for the platform it is run on.
//!
//! ```text
//! cargo xtask bundle  [--debug] [--universal] [--no-build]
//! cargo xtask package [--debug] [--universal] [--no-build]
//! ```
//!
//! `bundle` is a release build, plus `Tapeti.app` on macOS. `package` also writes the
//! artifacts a release carries. Names follow the other zxtoolkit releases,
//! `Tapeti-v<version>-<platform>-<arch>.<ext>`, so a file still says what it is for once it
//! has been downloaded:
//!
//! ```text
//! macOS    Tapeti-v<version>-macos-<arch>.dmg and .zip
//! Linux    Tapeti-v<version>-linux-<arch>.AppImage (if appimagetool is there) and a
//!          .tar.gz, always
//! Windows  Tapeti-v<version>-windows-x86_64-portable.exe and, with the WiX `wix`
//!          command on PATH, an .msi that registers .tzx/.tap (and offers itself for
//!          .z80/.sna and recordings)
//! ```
//!
//! `--debug` builds unoptimised, `--universal` (macOS) builds both architectures and lipos
//! them into one binary, `--no-build` packages what is already in target/. A plain build is
//! `cargo build`; this is for what the platforms install. The release workflow runs it too,
//! so a release is the same steps a person runs.
//!
//! It never opens a window: running the app is the person's job. On macOS the binary is
//! wrapped in an .app even for `bundle`, because an unbundled binary gets the executable's
//! name in the menu bar, starts behind the terminal, and cannot declare the document types
//! that make "open with" work at all.

mod linux;
mod macos;
mod windows;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

type Result<T = ()> = std::result::Result<T, String>;

const USAGE: &str = "usage: cargo xtask bundle|package [--debug] [--universal] [--no-build]";

/// What one run builds and where it puts it.
pub struct Build {
    pub root: PathBuf,
    pub dist: PathBuf,
    pub icons: PathBuf,
    /// The desktop crate's version, the one the app reports through `CARGO_PKG_VERSION`.
    pub version: String,
    pub universal: bool,
    /// The binary to package.
    pub bin: PathBuf,
}

impl Build {
    pub fn out(&self, name: &str) -> PathBuf {
        self.dist.join(name)
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let packaging = match args.first().map(String::as_str) {
        Some("bundle") => false,
        Some("package") => true,
        Some("help" | "--help" | "-h") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    let flags = &args[1..];
    if let Some(bad) = flags.iter().find(|f| !["--debug", "--universal", "--no-build"].contains(&f.as_str()))
    {
        eprintln!("unknown flag {bad}\n{USAGE}");
        return ExitCode::FAILURE;
    }
    let has = |flag: &str| flags.iter().any(|f| f == flag);
    match run(packaging, !has("--debug"), has("--universal"), !has("--no-build")) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run(packaging: bool, release: bool, universal: bool, build: bool) -> Result {
    if universal && !cfg!(target_os = "macos") {
        return Err("--universal is a macOS build".into());
    }
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask/ sits in the workspace").to_owned();
    let dist = root.join("desktop").join("dist");
    mkdir(&dist)?;
    let bin = binary(&root, release, universal, build)?;
    println!("\nBinary: {} ({})", bin.display(), mb(&bin));
    let b = Build {
        icons: root.join("assets").join("icons"),
        version: cargo_version(&root.join("desktop").join("Cargo.toml"))?,
        root,
        dist,
        universal,
        bin,
    };

    let mut made = Vec::new();
    let sample = b.root.join("core").join("tests").join("samples").join("Tapeti demo.tzx");
    if cfg!(target_os = "macos") {
        let app = macos::app(&b)?;
        println!("Bundle: {}", app.display());
        if packaging {
            made.extend(macos::packages(&b, &app)?);
        }
        let exe = app.join("Contents").join("MacOS").join("tapeti");
        println!(
            "\nRun it — the bundle, so the menu bar says Tapeti:\n  \"{}\" \"{}\"\n\n\
             A second tape opens in the right pane:\n  \"{}\" tape-a.tzx tape-b.tzx",
            exe.display(),
            sample.display(),
            exe.display()
        );
    } else {
        if packaging {
            made.extend(if cfg!(windows) { windows::packages(&b)? } else { linux::packages(&b)? });
        }
        println!("\nRun it with:\n  \"{}\" \"{}\"", b.bin.display(), sample.display());
    }

    if !made.is_empty() {
        println!("\nPackaged:");
        for f in &made {
            println!("  {} ({})", f.display(), mb(f));
        }
    }
    // One line: the binary's own `--help` carries the flags.
    println!("\nScreenshots, measuring and the rest:\n  \"{}\" --help", b.bin.display());
    Ok(())
}

/// The binary to package, built unless `--no-build` said it is already there.
fn binary(root: &Path, release: bool, universal: bool, build: bool) -> Result<PathBuf> {
    let profile = if release { "release" } else { "debug" };
    let exe = if cfg!(windows) { "tapeti.exe" } else { "tapeti" };
    // The cargo that runs this task builds the app, so a cross build (the universal one) is
    // run with a cargo that has the other target installed.
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let cargo_build = |target: Option<&str>| {
        let mut cmd = Command::new(&cargo);
        cmd.current_dir(root).args(["build", "--package", "tapeti-desktop"]);
        if release {
            cmd.arg("--release");
        }
        if let Some(t) = target {
            cmd.args(["--target", t]);
        }
        run_cmd(&mut cmd)
    };
    let target_dir = root.join("target");
    if !universal {
        if build {
            println!("Building Tapeti ({profile})…");
            cargo_build(None)?;
        }
        return Ok(target_dir.join(profile).join(exe));
    }

    // A universal macOS binary is two builds and a lipo; Rust has no fat target.
    let targets = ["aarch64-apple-darwin", "x86_64-apple-darwin"];
    if build {
        for t in targets {
            println!("Building Tapeti ({profile}, {t})…");
            cargo_build(Some(t))?;
        }
    }
    let fat = target_dir.join(format!("universal-{profile}")).join(exe);
    mkdir(fat.parent().unwrap())?;
    let mut lipo = Command::new("lipo");
    lipo.arg("-create").arg("-output").arg(&fat);
    lipo.args(targets.map(|t| target_dir.join(t).join(profile).join(exe)));
    run_cmd(&mut lipo)?;
    Ok(fat)
}

/// The `version = "…"` of a Cargo.toml's `[package]`, read without a TOML parser: it is the
/// first such key, before any section that follows.
fn cargo_version(path: &Path) -> Result<String> {
    for line in read(path)?.lines() {
        if let Some(v) = line.strip_prefix("version = \"").and_then(|r| r.split('"').next()) {
            return Ok(v.to_string());
        }
        if line.starts_with('[') && line != "[package]" {
            break;
        }
    }
    Err(format!("no [package] version in {}", path.display()))
}

// ---- files and commands, with the path in every error ---------------------

fn mb(p: &Path) -> String {
    let len = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    format!("{:.1} MB", len as f64 / 1024.0 / 1024.0)
}

fn read(p: &Path) -> Result<String> {
    fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
}

pub fn write(p: &Path, contents: &str) -> Result {
    fs::write(p, contents).map_err(|e| format!("{}: {e}", p.display()))
}

pub fn copy(from: &Path, to: &Path) -> Result {
    fs::copy(from, to).map(drop).map_err(|e| format!("{} -> {}: {e}", from.display(), to.display()))
}

pub fn mkdir(p: &Path) -> Result {
    fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// Removes a file or a directory tree, if there is one.
pub fn remove(p: &Path) -> Result {
    let gone = match fs::symlink_metadata(p) {
        Err(_) => return Ok(()),
        Ok(m) if m.is_dir() => fs::remove_dir_all(p),
        Ok(_) => fs::remove_file(p),
    };
    gone.map_err(|e| format!("{}: {e}", p.display()))
}

/// Copies an executable and marks it as one.
pub fn copy_executable(from: &Path, to: &Path) -> Result {
    copy(from, to)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(to, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", to.display()))?;
    }
    Ok(())
}

pub fn write_executable(p: &Path, contents: &str) -> Result {
    write(p, contents)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}

pub fn symlink(target: &Path, link: &Path) -> Result {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link).map_err(|e| format!("{}: {e}", link.display()));
    #[cfg(not(unix))]
    return Err(format!("{}: no symbolic links to {} here", link.display(), target.display()));
}

/// Runs a command with its output on the terminal, failing if it does.
pub fn run_cmd(cmd: &mut Command) -> Result {
    let name = cmd.get_program().to_string_lossy().into_owned();
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("{name} failed ({s})")),
        Err(e) => Err(format!("{name} would not run: {e}")),
    }
}
