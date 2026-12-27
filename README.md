<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/brand/rewiind-dark.svg">
  <img src="docs/brand/rewiind.svg" alt="ReWiind" width="360">
</picture>

ReWiind is a GameCube and Wii recompiler. It translates PowerPC code from your disc image into native code for your computer or WebAssembly for a browser.

[<img src="docs/images/rewiind-library.png" alt="ReWiind library with sample games and the Twin logo on the Settings button" width="49%">](docs/images/rewiind-library.png)
[<img src="docs/images/rewiind-home.png" alt="The in-game HOME menu with the ReWiind button selected" width="49%">](docs/images/rewiind-home.png)

## Getting started

[Download the preview](https://github.com/younters/ReWiind/releases/tag/v0.1.2-preview.3) for Linux, Apple Silicon Macs or Windows x64. See the [installation guide](docs/install.md) for the right package and system requirements.

Open ReWiind and drop a disc image or a folder of games onto the library. ReWiind compiles each game in the background and saves the result. Select a game to play it. Keep the original image for data such as levels and textures.

## What works

- [x] Support for Web, x86 and ARM on Linux, Windows, and MacOS
- [x] LLVM IR, Direct ARM64, and Direct WebAssembly code generation
- [x] Game library and an optional Wii Menu from your own dump
- [x] Gamepads, keyboard and mouse, DSU gamepads with gyro, and [real Wii Remotes with MotionPlus](docs/install.md#wii-remotes-and-motion)
- [x] Higher internal resolutions, upscaling and [per-game display settings](docs/install.md#display-settings)
- [x] [CRT filters and scanlines](docs/filters.md) with a live preview during desktop play
- [x] Virtual memory cards, Wii saves and save states

Compatibility and performance vary by game. The screenshots use sample games.

## Not yet

- [ ] Direct x86-64 code generation without LLVM
- [ ] Netplay
- [ ] Gecko codes

## Development

ReWiind development is almost entirely driven by LLMs through clean room development. WYSIWG. ReWiind was designed to support web and desktops as first class platforms, including RPi. Development was done on a variety of games. I don't have a compatibility list setup: I tried to target popular and difficult games, but please open an issue if something doesn't work as expected. If I can find the game on disc, I should be able to get it supported. ReWiind has a direct Wasm and ARM compiler that skips Clang. It's very extra, but allows more control of performance on the Pi and drastically quicker compiling times. Our ARM compiler is not as necessary, but drastically improves development time for testing loops on the RPi. On x86-64, ReWiind translates PowerPC instructions into LLVM IR, which Clang compiles to native code. OR you can just stay on WebASM and use the [Wasmtime adapter](docs/source.md#choosing-a-backend) to run WebAssembly built games from the desktop app. I'll get around to building a native x86 backend when I get the hardware. Again, it's not needed but reduces dependences and provides a better end user experience.

ReWiind is written in [Blood](https://github.com/anomalyco/blood). The is like the Xth iteration of this project, and I've added the recent Rust work in a branch if you'd like to build off of it. I rewrote in Blood for faster development iteration and to avoid any questions about LLM association. You can [build from source](docs/build.md), [build a game for the browser](docs/web.md) or [explore the code and run the tests](docs/source.md).

[Rust archive](https://github.com/younters/ReWiind/tree/archive/rust) · [MIT license](LICENSE) · [Third-party notices](NOTICE.md)

ReWiind is independent of Nintendo. You supply your own games. This repository includes no games, firmware or console keys.
