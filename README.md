# VegaRS

A fast, native desktop non-linear video editor (NLE) written in Rust, inspired by the DAW-style workflow and keyboard ergonomics of classic Vegas Pro.

## Highlights

- **Vegas-Style Timeline**: Tool-less splitting (`S`), automatic crossfades on overlap, direct corner fade handles, grouping (`G`/`U`), time-stretch (`Ctrl + Drag`), and volume/opacity envelopes (`V`).
- **Familiar Transport**: `Space` (play/stop & return to cursor), `Enter` (play/pause in place), and `J`/`K`/`L` shuttle controls.
- **GPU Compositing (`wgpu`)**: Real-time multi-track playback with Event Pan/Crop, color grading, Gaussian blur, and Adjustment Events.
- **Real-Time Audio & Export**: Sample-accurate `cpal` audio engine with live waveforms, `.vrs` project files, and MP4 (`H.264` + `AAC`) rendering.

## Quick Start (Windows)

1. Download the latest archive from the [Releases](../../releases) page.
2. Extract the entire `.zip` folder (keep all bundled FFmpeg `.dll` files in the same directory as `vegars.exe`).
3. Launch `vegars.exe`. It also opens the project given to it: `vegars.exe film.vrs`, or drop the file on its icon.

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
3. The *Release* workflow builds the archive and prepares a **draft** release: read it, then publish it.

To try the packaging beforehand, run the workflow by hand from the *Actions* tab, or `./scripts/package.ps1` locally with PowerShell 7.

The release also holds `VegaRS-v…-win64-symbols.zip`. Users do not need it: put its `vegars.pdb` next to `vegars.exe` to get crash reports that name functions and lines.

## License

Licensed under the [GNU General Public License v3.0](LICENSE) (due to `libx264` / FFmpeg GPL components).
