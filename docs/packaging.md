# Local desktop packages

Use these steps to test an unpacked copy of ReWiind. The [packager](../scripts/package.py) writes a versioned archive and a SHA-256 file to `target/packages/`, which Git ignores. Running it again for the same platform, architecture and version replaces that pair. It never creates a Git tag, release or upload.

The examples use `0.1.0` as a local test version. The packages contain the desktop app. The [browser runtime](web.md) is a separate build.

## macOS

On Apple Silicon, [build the app](build.md#macos) and use the same SDL3 installation for packaging.

```sh
sdl="$(brew --prefix sdl3)"
SDL3_LIB="$sdl/lib/libSDL3.dylib" ./scripts/build.sh
python3 scripts/package.py macos 0.1.0 \
  --sdl "$sdl/lib/libSDL3.dylib" --sdl-license "$sdl/LICENSE.txt"
```

The ZIP contains `ReWiind.app` and license files. The app uses the bundled SDL3 library and the higher minimum macOS version of the executable and SDL3. To target an older system, build SDL3 for that deployment target too. Check the minimum in the extracted app with `plutil -extract LSMinimumSystemVersion raw ReWiind.app/Contents/Info.plist`.

The script signs the bundle ad hoc for local testing. Public distribution still needs a Developer ID signature and notarization. Test the app from Finder and try building a game with Xcode command line tools installed.

## Linux

The [container recipe](../scripts/linux/Dockerfile) builds a Debian 13 environment for ARM64 or x86-64. Use a local Docker builder. This command sends the committed files at `HEAD` and leaves uncommitted edits out.

```sh
git archive HEAD | docker build -f scripts/linux/Dockerfile \
  --build-arg VERSION=0.1.0 --output type=local,dest=target/packages -
```

For a [native build](build.md#linux) from the working tree, run `python3 scripts/package.py linux 0.1.0` after `./scripts/build.sh`.

Extract the tarball, change to its top-level folder and run `./bin/rewiind home`. The package uses system libraries, including SDL3, Fontconfig, HarfBuzz and FreeType. Install a Vulkan driver for the GPU and keep Clang and LLD available for game compilation. Cover downloads use `curl`. The desktop entry and icon under `share/` assume `rewiind` is on the desktop session’s PATH.

## Windows

The native Windows build is unfinished. The remaining work includes Windows host selection, native library linking and platform support for the desktop runtime. The commands below prepare the icon and package layout once there is a working Windows executable.

From the repository root, compile the [icon resource](../scripts/windows/rewiind.rc) with `llvm-rc /fo target/rewiind.res scripts/windows/rewiind.rc` and link the resulting resource into the executable. When the Windows build and TLS sources are in place, stage the executable with the matching SDL3 DLL and license.

```powershell
python scripts/package.py windows 0.1.0 --binary target/rewiind.exe --sdl C:/SDL3/SDL3.dll --sdl-license C:/SDL3/LICENSE.txt
```

The packager checks the Windows file types and CPU architectures. Test the ZIP on a clean Windows machine and verify its runtime dependencies before distribution.

## Test an archive

1. Check the SHA-256 file from the output directory. Use `shasum -a 256 -c FILE.sha256` on macOS, `sha256sum -c FILE.sha256` on Linux or `Get-FileHash FILE.zip` in PowerShell.
2. Extract into an empty directory. Check the app icon, open the library and try light and dark mode. Use a separate data folder for tests by setting `REWIIND_TEST_DIRECTORY` to an empty directory before launch.
3. Compile and run a game you own. Try input, audio, save, quit and reload. Repeat on each target architecture.
4. Review bundled libraries, license notices and package contents. Check for personal paths, test data, games, saves, keys and generated game code. Verify platform signatures on the final files.

Keep the archives local until testing and release review are complete.
