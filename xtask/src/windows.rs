// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The portable .exe and the .msi a Windows release carries.

use std::path::PathBuf;
use std::process::Command;

use crate::{copy, mkdir, remove, run_cmd, write, Build, Result};

/// The recordings Windows offers Tapeti for, as macOS's `RECORDING_TYPES` does.
const RECORDING_EXTENSIONS: [&str; 5] = ["wav", "voc", "iff", "8svx", "csw"];

/// WiX v4+ source: one component with the exe, a Start menu shortcut, the two file
/// associations and "Open with" entries for snapshots and recordings. Windows has no bundle
/// to declare them in: they are registry entries an installer writes, which is why there is
/// an .msi at all.
fn wxs(version: &str) -> String {
    let open_with = |prog_id: &str, exts: &[&str]| -> String {
        exts.iter()
            .map(|ext| {
                format!(
                    r#"
        <RegistryValue Root="HKLM" Key="Software\Classes\.{ext}\OpenWithProgids" Name="{prog_id}"
                       Type="string" Value="" />"#
                )
            })
            .collect()
    };
    let snapshots = open_with("Tapeti.snapshot", &["z80", "sna"]);
    let recordings = open_with("Tapeti.recording", &RECORDING_EXTENSIONS);
    format!(
        r##"<?xml version="1.0" encoding="utf-8"?>
<Wix xmlns="http://wixtoolset.org/schemas/v4/wxs">
  <Package Name="Tapeti" Manufacturer="Tapeti" Version="{version}" Language="1033"
           UpgradeCode="7d6f1f6e-5f1a-4a1e-9a2b-5f2d1d5a4e10" Scope="perMachine">
    <MajorUpgrade DowngradeErrorMessage="A newer version of Tapeti is already installed." />
    <MediaTemplate EmbedCab="yes" />
    <Icon Id="TapetiIcon" SourceFile="icon.ico" />
    <Property Id="ARPPRODUCTICON" Value="TapetiIcon" />
    <StandardDirectory Id="ProgramFiles6432Folder">
      <Directory Id="INSTALLFOLDER" Name="Tapeti" />
    </StandardDirectory>
    <StandardDirectory Id="ProgramMenuFolder" />
    <ComponentGroup Id="TapetiFiles" Directory="INSTALLFOLDER">
      <Component Id="TapetiExe" Guid="2f1c7d4a-9b3e-4c55-8a71-3c0f6b9d2a41">
        <File Id="TapetiExeFile" Source="tapeti.exe" KeyPath="yes">
          <Shortcut Id="StartMenuShortcut" Directory="ProgramMenuFolder" Name="Tapeti"
                    Icon="TapetiIcon" Advertise="yes" />
        </File>
        <ProgId Id="Tapeti.tzx" Description="TZX tape image" Icon="TapetiExeFile">
          <Extension Id="tzx" ContentType="application/x-tzx">
            <!-- TargetFile is what a non-advertised verb runs; without it WiX0045. -->
            <Verb Id="open" Command="Open" TargetFile="TapetiExeFile" Argument="&quot;%1&quot;" />
          </Extension>
        </ProgId>
        <ProgId Id="Tapeti.tap" Description="TAP tape image" Icon="TapetiExeFile">
          <Extension Id="tap" ContentType="application/x-tap">
            <Verb Id="open" Command="Open" TargetFile="TapetiExeFile" Argument="&quot;%1&quot;" />
          </Extension>
        </ProgId>
        <!-- Snapshots are an emulator's files: be in their "Open with" list, not their
             default. An Extension element would claim them, so these are plain keys. -->
        <RegistryValue Root="HKLM" Key="Software\Classes\Tapeti.snapshot" Type="string"
                       Value="ZX Spectrum snapshot" />
        <RegistryValue Root="HKLM" Key="Software\Classes\Tapeti.snapshot\shell\open\command" Type="string"
                       Value="&quot;[#TapetiExeFile]&quot; &quot;%1&quot;" />{snapshots}
        <!-- Recordings the same way: a .wav belongs to the user's player. -->
        <RegistryValue Root="HKLM" Key="Software\Classes\Tapeti.recording" Type="string"
                       Value="Tape recording" />
        <RegistryValue Root="HKLM" Key="Software\Classes\Tapeti.recording\shell\open\command" Type="string"
                       Value="&quot;[#TapetiExeFile]&quot; &quot;%1&quot;" />{recordings}
      </Component>
    </ComponentGroup>
    <Feature Id="Main">
      <ComponentGroupRef Id="TapetiFiles" />
    </Feature>
  </Package>
</Wix>
"##
    )
}

pub fn packages(b: &Build) -> Result<Vec<PathBuf>> {
    let mut made = Vec::new();
    let portable = b.out(&format!("Tapeti-v{}-windows-x86_64-portable.exe", b.version));
    copy(&b.bin, &portable)?;
    made.push(portable);

    // The staging directory is what the .wxs paths are relative to.
    let staging = b.out("msi");
    remove(&staging)?;
    mkdir(&staging)?;
    copy(&b.bin, &staging.join("tapeti.exe"))?;
    copy(&b.icons.join("icon.ico"), &staging.join("icon.ico"))?;
    write(&staging.join("tapeti.wxs"), &wxs(&b.version))?;
    let msi = b.out(&format!("Tapeti-v{}-windows-x86_64.msi", b.version));
    let mut wix = Command::new("wix");
    wix.args(["build", "tapeti.wxs", "-arch", "x64", "-o"]).arg(&msi).current_dir(&staging);
    match run_cmd(&mut wix) {
        Ok(()) => made.push(msi),
        Err(e) => {
            println!("\nNo .msi: {e}.");
            println!(
                "Install it with `dotnet tool install --global wix`; the portable exe above needs no installer."
            );
        }
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    /// The keys are written as Windows reads them, and only the tape formats are claimed.
    #[test]
    fn the_registry_keys_have_single_backslashes() {
        let wxs = super::wxs("1.2.3");
        assert!(wxs.contains(r#"Key="Software\Classes\.wav\OpenWithProgids" Name="Tapeti.recording""#));
        assert!(wxs.contains(r#"Key="Software\Classes\.sna\OpenWithProgids" Name="Tapeti.snapshot""#));
        assert!(wxs.contains(r#"Version="1.2.3""#));
        assert!(!wxs.contains(r"\\"));
        // An Extension element claims its type; only the two tape formats may have one.
        assert_eq!(wxs.matches("<Extension ").count(), 2);
    }
}
