<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/brand/rewiind-dark.svg">
  <img src="docs/brand/rewiind.svg" alt="ReWiind" width="360">
</picture>

ReWiind runs GameCube and Wii games on your computer or in a browser. It recompiles the PowerPC code from your disc image and reads the game data from that image as you play.

- Browse your games in ReWiind’s library or add the Wii Menu from one of your own disc dumps.
- Play with a gamepad, a keyboard and mouse, or a Wii Remote. MotionPlus and DSU motion input are supported.
- Save to a virtual memory card or Wii storage, or pick up where you left off with a save state.
- Set the resolution, aspect ratio and filtering for each game.

[<img src="docs/images/rewiind-library.png" alt="ReWiind library with sample games and Twin icons in the empty slots" width="49%">](docs/images/rewiind-library.png)
[<img src="docs/images/rewiind-home.png" alt="Dark HOME menu with the ReWiind button selected" width="49%">](docs/images/rewiind-home.png)

The screenshots use sample data. Compatibility and performance vary by title.

## Getting started

ReWiind is available as source while we test the desktop builds. There are no prebuilt downloads yet. The [build guide](docs/build.md) covers Apple Silicon Macs and experimental Linux builds. The Windows port is incomplete.

After building, open the library and choose the folder containing your disc images.

```sh
./target/rewiind home
```

You can also [run a game from the terminal](docs/build.md#running-a-game) or [build a local browser version](docs/web.md).

## Development

This branch also includes an experimental [Wii U interpreter and loader](docs/wii-u.md) in Blood. It runs titles from the command line, in a window on macOS or without one.

The current implementation uses [Blood](https://github.com/anomalyco/blood). The recompiler can emit native ARM64 code, use LLVM IR for desktop builds, or produce WebAssembly for the browser. Raspberry Pi is a performance target for the ARM64 backend.

[Source guide](docs/source.md) · [Rust archive](https://github.com/younters/ReWiind/tree/archive/rust) · [MIT license](LICENSE) · [Third-party notices](NOTICE.md)

ReWiind is independent of Nintendo. You supply your own games. This repository includes no games, firmware or console keys.
