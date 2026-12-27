<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/brand/rewiind-dark.svg">
  <img src="docs/brand/rewiind.svg" alt="ReWiind" width="360">
</picture>

ReWiind is a GameCube and Wii recompiler. It translates PowerPC code from your disc image into native code for your computer or WebAssembly for a browser.

[<img src="docs/images/rewiind-library.png" alt="ReWiind library with sample games and the Twin logo on the Settings button" width="49%">](docs/images/rewiind-library.png)
[<img src="docs/images/rewiind-home.png" alt="The in-game HOME menu with the ReWiind button selected" width="49%">](docs/images/rewiind-home.png)

## Getting started

[Download the preview](https://github.com/younters/ReWiind/releases/tag/v0.1.1-preview.2) for Linux, Apple Silicon Macs or Windows x64. See the [installation guide](docs/install.md) for the right package and system requirements.

Open ReWiind and drop a disc image or a folder of games onto the library. ReWiind compiles each game in the background and saves the result. Select a game to play it. Keep the original image for data such as levels and textures.

For **16:9**, open **Display Settings…** from **File** on macOS or **Settings** in the Linux or Windows title bar. You can also select the Twin button at the bottom left, then **Display**. Under **Widescreen (16:9)** choose **Aspect only** for a widescreen game or **Full** to widen supported 4:3 scenes. Select **Save**.

## What works

- [x] Native x86-64 game builds on Windows and Linux
- [x] Direct ARM64 and WebAssembly code generation
- [x] Game library and an optional Wii Menu from your own dump
- [x] Gamepads, keyboard and mouse, and Wii Remotes
- [x] Wii MotionPlus and DSU motion input on desktop
- [x] Higher internal resolutions, upscaling and per-game display settings
- [x] [CRT filters and scanlines](docs/filters.md) with a live preview during desktop play
- [x] Virtual memory cards, Wii saves and save states

Compatibility and performance vary by game. The screenshots use sample games.

## Not yet

- [ ] Direct x86-64 code generation without LLVM
- [ ] Netplay
- [ ] Gecko codes

## Development

On x86-64, ReWiind translates PowerPC instructions into LLVM IR, which Clang compiles to native code. You only need the [Wasmtime adapter](docs/source.md#choosing-a-backend) to run WebAssembly games in the desktop app.

ReWiind is written in [Blood](https://github.com/anomalyco/blood). You can [build from source](docs/build.md), [build a game for the browser](docs/web.md) or [explore the code and run the tests](docs/source.md).

[Rust archive](https://github.com/younters/ReWiind/tree/archive/rust) · [MIT license](LICENSE) · [Third-party notices](NOTICE.md)

ReWiind is independent of Nintendo. You supply your own games. This repository includes no games, firmware or console keys.
