# Building ReWiind

Use [Blood 0.0.20](https://github.com/anomalyco/blood/releases/tag/v0.0.20), a recent stable Rust toolchain with Cargo, Git and Python 3.12 or newer. Put `blood` on your PATH or set `REWIIND_BLOOD` to its absolute path. The workspace pins the UI packages that go with this compiler.

ReWiind links a small Rust library for disc access. The first macOS or Linux build downloads and checks a copy of Mbed TLS for the phone controller server.

## macOS

Use an Apple Silicon Mac with recent Xcode command line tools. The C compiler needs C23 support including `#embed`. Install SDL3 with Homebrew, or set `SDL3_LIB` to the full path of your installed `libSDL3.dylib`.

```sh
brew install sdl3
./scripts/build.sh
```

Keep SDL3 installed when running the command-line executable. Desktop graphics use Metal. To make an app bundle with its own copy of SDL3, see [local packaging](packaging.md#macos).

## Linux

You can build on ARM64 or x86-64. The [container build](packaging.md#linux) uses Debian 13. To build on your own Debian 13 installation, install these dependencies and run the script from the repository root. You’ll also need a Vulkan 1.3 driver to open the app.

```sh
sudo apt install build-essential clang lld llvm pkg-config git python3 curl libsdl3-dev libgtk-3-dev liblzma-dev zlib1g-dev libharfbuzz-dev libfontconfig-dev libfreetype-dev
./scripts/build.sh
```

The program is made for your computer’s processor. To copy it to another computer, set `BLOOD_CPU=generic` when you build. The script selects [the Linux compiler wrapper](../scripts/blood/blood-clang). Set `REWIIND_CLANG` to choose a particular Clang binary. If Blood rejects a system header that resolves under `/usr/lib/linux/uapi`, use the container build. It installs the architecture headers under a standard include directory inside the container.

## Windows

We build Windows x64 on macOS. Install LLVM, LLD, MinGW-w64 and NSIS, then add the Windows GNU target to Rust.

```sh
brew install llvm lld mingw-w64 makensis
rustup target add x86_64-pc-windows-gnu
python3 scripts/windows/build.py --package 0.1.7
```

The [cross-build script](../scripts/windows/build.py) compiles the Blood, C, C++ and Rust sources and links the Twin icon. With `--package`, it makes a [Windows installer and portable ZIP](packaging.md#windows). Both include the game compiler. You can omit `--package` and skip NSIS if you only need the app binary. The app uses DirectWrite for text and Vulkan for graphics.

Wii games read memory through mapped views that differ on each system. [The test of the views](../tests/guest-view.c) is a small program that you can also compile for Windows and run there. Its first lines have the commands.

## Running a game

On macOS or Linux, run these commands from the repository root. Replace the example paths with your own.

```sh
./target/rewiind home --folder "$HOME/Games"
./target/rewiind inspect "/path/to/disc.iso" --json
./target/rewiind run "/path/to/disc.iso" --desktop --play
```

The library builds each new game in the background. Keep the source image available for later disc reads. The command line can also run a fixed number of frames without opening a window.

```sh
./target/rewiind run "/path/to/disc.iso" --out out/test --desktop --play -- --headless --frames 60
```

Back up your saves before testing a new build. See [where ReWiind stores settings and saves](install.md#where-data-lives) on each system.
