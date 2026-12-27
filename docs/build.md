# Building Alchemii

Use [Blood 0.0.20](https://github.com/anomalyco/blood/releases/tag/v0.0.20), a recent stable Rust toolchain with Cargo, Git and Python 3.12 or newer. Put `blood` on your PATH or set `ALCHEMII_BLOOD` to its absolute path. The workspace pins the UI packages that go with this compiler.

The first build downloads dependencies, including a checksum-verified copy of mbedTLS for the phone controller server. The app links a small Rust library for disc access.

## macOS

Use an Apple Silicon Mac with recent Xcode command line tools. The C compiler needs C23 support including `#embed`. Install SDL3 with Homebrew, or set `SDL3_LIB` to the full path of your installed `libSDL3.dylib`.

```sh
brew install sdl3
./scripts/build.sh
```

Keep SDL3 installed. The executable uses it at runtime. Desktop graphics use Metal.

## Linux

The Linux build is experimental. It needs a C23-capable Clang, LLD, SDL3, font libraries and a Vulkan driver. On Debian 13, install the build dependencies and run the script from the repository root.

```sh
sudo apt install build-essential clang lld llvm python3 libsdl3-dev liblzma-dev libbz2-dev zlib1g-dev libharfbuzz-dev libfontconfig-dev libfreetype-dev
./scripts/build.sh
```

The script selects [the Linux compiler wrapper](../scripts/blood-clang). Set `ALCHEMII_CLANG` to choose a particular Clang binary. Windows builds are still incomplete.

## Running a game

Run these commands from the repository root. Replace the example paths with your own.

```sh
./target/alchemii home --folder "$HOME/Games"
./target/alchemii inspect "/path/to/disc.iso" --json
./target/alchemii run "/path/to/disc.iso" --desktop --play
```

The library builds a game on first launch. Keep the source image available for later disc reads. The command line can also run a fixed number of frames without opening a window.

```sh
./target/alchemii run "/path/to/disc.iso" --out out/test --desktop --play -- --headless --frames 60
```

Settings and Wii storage live under `~/Library/Application Support/Alchemii` on macOS and `$XDG_DATA_HOME/Alchemii` on Linux (normally `~/.local/share/Alchemii`). Back up your saves before testing a new build.
