<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/brand/rewiind-dark.svg">
  <img src="docs/brand/rewiind.svg" alt="ReWiind" width="360">
</picture>

ReWiind is a GameCube and Wii recompiler. It translates PowerPC code from your disc image into native code for your computer or WebAssembly for a browser.

**[Try the web demo](https://rewiind.pages.dev/)** in a browser with WebGPU. Pick one of [three GameCube homebrew games](docs/web-demo.md#sample-games) or drop in your own disc image. ReWiind compiles the game on your device and keeps your games and saves in [browser storage](docs/web-demo.md#games-and-saves).

[<img src="docs/images/rewiind-library.png" alt="ReWiind library with sample games and the Twin logo on the Settings button" width="49%">](docs/images/rewiind-library.png)
[<img src="docs/images/rewiind-home.png" alt="The in-game HOME menu with three player shortcuts above Controller Settings" width="49%">](docs/images/rewiind-home.png)

## Getting started

[Download Preview 8](https://github.com/younters/ReWiind/releases/tag/v0.1.7-preview.8) for [Linux](docs/install.md#linux), [Apple Silicon Macs](docs/install.md#macos) or [Windows x64](docs/install.md#windows). On Windows, choose **Setup** for a Start menu shortcut or **ZIP** for a portable copy.

Open ReWiind and drop a disc image or a folder of games onto the library. ReWiind compiles each game in the background and saves the result. Select a game to play it. Keep the original image for data such as levels and textures.

During play, press **Esc** or **HOME** to open the [in-game menu](docs/install.md#settings-and-menus). Choose **Controller Settings** at the bottom to pair a Wii Remote or assign a device to each player. Select the top bar to resume.

The envelope in the library tells you about [new versions](docs/install.md#updating-rewiind). When you first open an update, ReWiind [backs up your saves and settings](docs/install.md#saves-and-recovery).

## What works

- [x] Linux (ARM64 and x86-64), Windows x64, Apple Silicon Macs and the web
- [x] Direct ARM64 and WebAssembly code generation, plus LLVM IR for x86-64
- [x] Game library and an optional Wii Menu from your own dump
- [x] Gamepads, keyboard and mouse, DSU gamepads with gyro, and [real Wii Remotes with MotionPlus](docs/install.md#wii-remotes-and-motion)
- [x] [Per-game display settings](docs/install.md#display-settings), including 16:9, higher internal resolutions and upscaling
- [x] Two [CRT effects](docs/filters.md) with a live preview during desktop play
- [x] Virtual memory cards, Wii saves and save states

Compatibility and performance vary by game. The screenshots use sample games.

## Not yet

- [ ] Direct x86-64 code generation without LLVM
- [ ] Netplay
- [ ] Gecko codes
- [ ] Wii U support
- [ ] Verified remote passthrough on Windows

## Development

This branch also includes an experimental [Wii U interpreter and loader](docs/wii-u.md) in Blood. It runs titles from the library or the command line, in a window on macOS or Linux, or without a window.

I use LLMs for almost all of the development on ReWiind, performed with strict clean room rules. I wanted games to run in the browser and on desktops, including the Raspberry Pi. I’ve been testing popular games and a few that are particularly hard to get right. I don’t have a compatibility list yet. If you hit a problem, [open an issue](https://github.com/younters/ReWiind/issues) with the game, your system and what happened. If I can get the disc, I’ll try to reproduce it.

The direct ARM64 and WebAssembly compilers skip Clang for code generation. That makes a big difference when I’m testing changes on the Pi. On x86-64, ReWiind generates LLVM IR and uses Clang to compile it. You can also use the [Wasmtime adapter](docs/source.md#choosing-a-backend) to run a WebAssembly build on the desktop. I’d like to add a direct x86-64 backend to cut down on dependencies and compile time.

I rewrote ReWiind in [Blood](https://github.com/anomalyco/blood) so I could iterate faster. The earlier Rust version is still available in the archive. You can [build from source](docs/build.md), [build a game for the browser](docs/web.md) or [explore the code and run the tests](docs/source.md).

[Rust archive](https://github.com/younters/ReWiind/tree/archive/rust) · [MIT license](LICENSE) · [Third-party notices](NOTICE.md)

ReWiind is independent of Nintendo. The desktop app uses your own games. This repository includes no disc images, firmware or console keys.
