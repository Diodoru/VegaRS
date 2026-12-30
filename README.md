# VegaRS

A fast, native desktop non-linear video editor (NLE) written in Rust, inspired by the DAW-style workflow and keyboard ergonomics of classic Vegas Pro.

## Highlights

- **Vegas-Style Timeline**: Tool-less splitting (`S`), automatic crossfades on overlap, direct corner fade handles, grouping (`G`/`U`), time-stretch (`Ctrl + Drag`), and volume/opacity envelopes (`V`).
- **Familiar Transport**: `Space` (play/stop & return to cursor), `Enter` (play/pause in place), and `J`/`K`/`L` shuttle controls.
- **GPU Compositing (`wgpu`)**: Real-time multi-track playback with Event Pan/Crop, color grading, Gaussian blur, and Adjustment Events.
- **Real-Time Audio & Export**: Sample-accurate `cpal` audio engine with live waveforms, `.vrs` project files, and MP4 (`H.264` + `AAC`) rendering.

## Quick Start (Windows)

1. Download `VegaRS-v…-installeur.exe` from the [Releases](../../releases) page.
2. Run it. No administrator rights needed.
3. Open **VegaRS** from the Start menu, or double-click a `.vrs` project.

The installer is not signed: if Windows warns you, click *More info*, then *Run anyway*. To update, run the newer installer over the old version: your projects and settings are kept.

Prefer not to install anything? Extract the whole `VegaRS-v…-win64.zip` instead, and launch `vegars.exe` from its folder.

Windows 10 or 11, 64-bit. The interface is in French.

## Building from Source

**Prerequisites**: Rust toolchain, LLVM/Clang (`LIBCLANG_PATH`), and FFmpeg shared development libraries (`FFMPEG_DIR`).

```bash
git clone https://github.com/Diodoru/VegaRS.git
cd VegaRS
cargo run -p vegars --release
```

## Releasing (maintainers)

1. Set the version in `Cargo.toml` (`[workspace.package]`) and merge it into `main`.
2. Push the matching tag: `git tag v1.2.0` then `git push origin v1.2.0`.
3. The *Release* workflow builds the installer and the archive, and prepares a **draft** release: read it, then publish it.

To try the packaging beforehand, run the workflow by hand from the *Actions* tab, or `./scripts/package.ps1` then `./scripts/test-installer.ps1` locally with PowerShell 7.

The release also holds `VegaRS-v…-win64-symbols.zip`. Users do not need it: put its `vegars.pdb` next to `vegars.exe` to get crash reports that name functions and lines.

## License

Licensed under the [GNU General Public License v3.0](LICENSE) (due to `libx264` / FFmpeg GPL components).
