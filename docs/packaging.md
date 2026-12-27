# Packaging ReWiind

The [packager](../scripts/package.py) writes an archive and its SHA-256 checksum to `target/packages/`. Running it again with the same version, system and architecture replaces those files. Publishing is a separate step.

## macOS

[Build the app](build.md#macos) on Apple Silicon. Use the same SDL3 library and its license for packaging.

```sh
sdl="$(brew --prefix sdl3)"
SDL3_LIB="$sdl/lib/libSDL3.dylib" ./scripts/build.sh
python3 scripts/package.py macos 0.1.0 \
  --sdl "$sdl/lib/libSDL3.dylib" --sdl-license "$sdl/LICENSE.txt"
```

The ZIP contains `ReWiind.app` with a private copy of SDL3 and a folder of license files. The minimum macOS version is the higher of the app and SDL3 deployment targets. For a macOS 15 build, use an SDL3 library built for macOS 15 or earlier.

Extract the ZIP and run `plutil -extract LSMinimumSystemVersion raw ReWiind.app/Contents/Info.plist` and `codesign --verify --deep --strict ReWiind.app`. Preview builds use an ad hoc signature. A Developer ID signature and notarization are needed for the usual Gatekeeper checks.

## Linux

The [container recipe](../scripts/linux/Dockerfile) produces a tarball, an Arch package, a Debian package and an RPM. Run it on ARM64 or x86-64 with a local Docker builder. This command packages the committed files at `HEAD`.

```sh
git archive HEAD | docker build -f scripts/linux/Dockerfile \
  --build-arg VERSION=0.1.0 --output type=local,dest=target/packages -
```

For a [native build](build.md#linux) from the working tree, run these commands after `./scripts/build.sh`. The [installer script](../scripts/linux/installers.py) uses `makepkg`, `dpkg-deb` and `rpmbuild` on the same architecture as the executable. Pass `--format arch`, `--format deb` or `--format rpm` to build just one.

```sh
python3 scripts/package.py linux 0.1.0
python3 scripts/linux/installers.py target/packages/ReWiind-0.1.0-linux-arm64.tar.gz
```

Use `x86_64` in the filename on Intel and AMD machines. Install with your [package manager](install.md#linux), launch ReWiind from the desktop menu and drag a game onto the library. Check that Settings opens from the title bar and with F10 in full screen.

## Windows

Follow the [Windows cross-build instructions](build.md#windows). With `--package 0.1.0` the script downloads and checks the [pinned SDL3 and LLVM-MinGW archives](../scripts/windows/dependencies.py). It copies the compiler, linker, runtime libraries and license files needed for a game build into the ZIP.

Extract the full archive to an empty folder on Windows. Open `ReWiind.exe` without arguments and drop a game onto the window. Test on a system without a developer toolchain on its PATH to confirm the bundled compiler works. The x64 executable also runs under emulation on Windows on ARM.

## Web

After [building the browser runtime](web.md#build-the-runtime-from-source), run `python3 scripts/package.py web 0.1.0`. The script combines the relocatable objects into `runtime.o` and writes a portable `web-host` directory. Test the extracted copy with `REWIIND_WEB_HOST` pointing to that directory and `wasm-ld` on your PATH.

## Before publishing

1. Verify each checksum with `shasum -a 256 -c FILE.sha256` on macOS or `sha256sum -c FILE.sha256` on Linux. On Windows use `Get-FileHash FILE.zip` in PowerShell.
2. Try a fresh profile by setting `REWIIND_TEST_DIRECTORY` to an empty directory. Check the app icon, the library, light and dark modes, and the display settings.
3. Compile a game you own. Test input, audio, saving, quitting and reloading on the target system.
4. Review the archive and its licenses. Check for personal paths, test files, disc images, saves, keys and generated game code.
