# Packaging ReWiind

The [packager](../scripts/package.py) writes to `target/packages/`. Repeating a build replaces the file and its SHA-256 checksum. Publish these eight desktop downloads on GitHub.

| Platform | Architecture | Files |
| --- | --- | --- |
| macOS | Apple Silicon | `.dmg` |
| Windows | x86-64 | `.zip` |
| Linux | ARM64 and x86-64 | `.tar.gz`, `.deb` and `.rpm` for each |

## macOS

[Build the app](build.md#macos) on Apple Silicon. Use the same SDL3 library and its license for packaging.

```sh
python3 -m venv target/packaging-env
target/packaging-env/bin/python -m pip install dmgbuild==2.0.0
sdl="$(brew --prefix sdl3)"
SDL3_LIB="$sdl/lib/libSDL3.dylib" ./scripts/build.sh
target/packaging-env/bin/python scripts/package.py macos 0.1.6 \
  --sdl "$sdl/lib/libSDL3.dylib" --sdl-license "$sdl/LICENSE.txt"
```

The disk image contains `ReWiind.app` and an Applications shortcut. The app includes SDL3 and keeps the license files in `Contents/Resources/Licenses`. The minimum macOS version is the higher of the app and SDL3 deployment targets. For a macOS 15 build, use an SDL3 library built for macOS 15 or earlier.

Open the DMG, drag the app to a test folder and eject the image. From that folder, run `plutil -extract LSMinimumSystemVersion raw ReWiind.app/Contents/Info.plist` and `codesign --verify --deep --strict ReWiind.app`. Open the copy and test a game. Preview builds use an ad hoc signature. A Developer ID signature and notarization are needed for the usual Gatekeeper checks.

## Linux

The [container recipe](../scripts/linux/Dockerfile) produces a tarball, a Debian package and an RPM. Run it on ARM64 or x86-64 with a local Docker builder. This command packages the committed files at `HEAD`.

```sh
git archive HEAD | docker build -f scripts/linux/Dockerfile \
  --build-arg VERSION=0.1.6 --output type=local,dest=target/packages -
```

For a [native build](build.md#linux) from the working tree, run these commands after `./scripts/build.sh`. The [installer script](../scripts/linux/installers.py) uses `dpkg-deb` and `rpmbuild` on the same architecture as the executable. Pass `--format deb` or `--format rpm` to build just one.

```sh
python3 scripts/package.py linux 0.1.6
python3 scripts/linux/installers.py target/packages/ReWiind-0.1.6-linux-arm64.tar.gz
```

Use `x86_64` in the filename on Intel and AMD machines. Follow the [installation guide](install.md#linux), launch ReWiind from the desktop menu and drag a game onto the library. Check that the ReWiind tray icon and **F10** both open the menu. Verify that **Controllers… → Wii Remotes → Sync Wii Remote** starts a Bluetooth search and that **Back** stops it. Check for `70-rewiind-wii-remote.rules` under `lib/udev/rules.d` in the archive and `/usr/lib/udev/rules.d` in each installed package. Check that the [experimental helper](shared-radio.md) is in `share/rewiind/` under the same prefix as `bin/rewiind`. Normal startup does not require Python.

## Windows

Follow the [Windows cross-build instructions](build.md#windows). With `--package 0.1.6` the script downloads and checks the [pinned SDL3 and LLVM-MinGW archives](../scripts/windows/dependencies.py). It copies the compiler, linker, runtime libraries and license files needed for a game build into the ZIP.

Extract the full archive to an empty folder on Windows. Open `ReWiind.exe` without arguments and drop a game onto the window. Test on a system without a developer toolchain on its PATH to confirm the bundled compiler works. The x64 executable also runs under emulation on Windows on ARM.

## Local web builds

To reuse a [browser runtime built from source](web.md#build-the-runtime-from-source) on another machine, run `python3 scripts/package.py web 0.1.6`. The script combines the relocatable objects into `runtime.o` and writes a portable `web-host` directory. Test the extracted copy with `REWIIND_WEB_HOST` pointing to that directory and `wasm-ld` on your PATH.

## Before publishing

Keep `VERSION` and `release_tag()` in [catalog.blood](../blood/pkg/home/catalog.blood) in sync with the GitHub tag and the Windows manifest. The app recognizes `vX.Y.Z` and `vX.Y.Z-preview.N`. Use a new version number for each set of packages so package managers can upgrade them.

1. Verify each checksum with `shasum -a 256 -c FILE.sha256` on macOS or `sha256sum -c FILE.sha256` on Linux. On Windows use `Get-FileHash FILE.zip` in PowerShell.
2. Set `REWIIND_TEST_DIRECTORY` to an empty directory. Check the app icon, library and both themes. Follow the [display and controller checks](source.md#testing-changes).
3. Compile a game you own. Test input, audio, saving, quitting and reloading on the target system. Check that the display can sleep after pausing, switching windows or closing a game.
4. Review the archive and its licenses. Check for personal paths, test files, disc images, saves, keys and generated game code.
5. Open the new app with a test profile from the previous version. Restore **Save data → Earlier copies → Before 0.1.6** and compare the saves and settings. Reopen the app to check that it kept the first copy.
6. Upload all eight packages to a draft release. Keep the [expected filenames](../blood/pkg/home/releases.blood) and verify every upload before publishing. The Message Board ignores drafts and incomplete uploads. Check the published notice from an older build that supports updates.
