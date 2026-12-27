# Alchemii

Alchemii runs GameCube and Wii games on your computer. It translates PowerPC code from a disc image into native code for the desktop or WebAssembly for a browser. The original image stays on your drive and supplies the game data as you play.

- Use the native homescreen or upload your Wii dump
- Use a gamepad, a keyboard and mouse, DSU app, or a Wii Remote. MotionPlus supported. 
- Save to a virtual memory card or Wii storage, or pick up where you left off with a save state.
- Adjust the resolution, aspect ratio and filtering for each game.
- RPi used as a performance target for native arm code
- First class support for both native and the web browser. Games compile to LLVM IR, native ARM assembly, or native WebASM. 

[<img src="docs/images/library.png" alt="Alchemii library with fictional game titles" width="49%">](docs/images/library.png)
[<img src="docs/images/display.png" alt="Display settings for a test game in dark mode" width="49%">](docs/images/display.png)

Alchemii is still in development. Compatibility and speed vary by game. The screenshots show the app with sample data.

## Getting started

Follow the [build guide](docs/build.md) for macOS or Linux. Once you have the desktop app, open the library and choose the folder with your disc images.

```sh
./target/alchemii home
```

You can also [run a game from the terminal](docs/build.md#running-a-game) or [build a local browser version](docs/web.md).

The current implementation is written in [Blood](https://github.com/anomalyco/blood). See the [source guide](docs/source.md) for the layout and the [Rust archive](https://github.com/younters/Alchemii/tree/archive/rust) for the earlier implementation.

Alchemii is an independent project and has no affiliation with Nintendo. You supply your own games. This repository includes no games, firmware or console key files.

[MIT license](LICENSE) · [Credits and third-party notices](NOTICE.md)
