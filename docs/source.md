# Finding your way around the code

Start in [the desktop entry point](../blood/pkg/rewiind/start.blood). For a first look at how a game gets built, follow [the build command](../blood/pkg/commands/build.blood) into [the recompiler](../blood/pkg/recompiler).

## From a disc image to a running game

1. [disc](../blood/pkg/disc) opens the image through the [Rust disc reader](../crates/nod-ffi). [boot](../blood/pkg/boot) sets up memory for the game.
2. [ppc](../blood/pkg/ppc) decodes PowerPC instructions. The recompiler identifies functions and translates them for the selected target.
3. The desktop app loads a compiled library. [program](../blood/pkg/program) runs it, [machine](../blood/pkg/machine) coordinates the CPU and devices, and [jit](../blood/pkg/jit) handles code discovered during play. The game still needs access to its original data.
4. [gx](../blood/pkg/gx) and [gpu](../blood/pkg/gpu) process graphics commands. The renderer uses Metal on macOS, Vulkan on Linux and Windows, and WebGPU in the browser.

The [presenter](../blood/pkg/gpu/presenter.blood) combines interlaced fields before it runs a [CRT filter](../blood/pkg/shader/crt.blood). The original image height determines the scanline spacing. The output pixels determine the phosphor pattern. ReWiind draws the interface last so the text stays clear. The browser has a [software implementation](../web/picture-filter.mjs) for canvases without WebGPU.

### Choosing a backend

- On x86-64 Windows and Linux, ReWiind [generates LLVM IR](../blood/pkg/recompiler/llvm.blood). Clang compiles it to native machine code. The Windows ZIP includes the compiler. On Linux, install Clang and LLD through your package manager.
- On Apple Silicon and ARM64 Linux, [ReWiind’s code generator](../blood/pkg/codegen) handles native game libraries. Clang compiles functions it can’t handle. See [native.blood](../blood/pkg/recompiler/native.blood) for compiler selection.
- For [browser builds](web.md), [wasm_emit](../blood/pkg/wasm_emit) writes WebAssembly objects directly. [The web build command](../blood/pkg/commands/web.blood) links them to the runtime with `wasm-ld`.
- The [optional Wasmtime adapter](../crates/wasm-engine) runs WebAssembly games in the desktop app. Native game builds and browser playback work without it. Build it with `cargo build --locked --release -p rewiind-wasm-engine` and set `REWIIND_WASM_ENGINE` to the resulting dynamic library. Both hosts use the [same module interface](wasm-host-abi.md).

## Library, menus and input

[home](../blood/pkg/home) manages the library and launches games. [screens](../blood/pkg/screens) draws the library, settings and HOME screen. [desktop](../blood/pkg/desktop) owns the windows, gamepads, Wii Remotes, phone input and audio. [web](../web) contains the browser page and workers. [web_screens](../blood/pkg/web_screens) connects the shared screens to that page.

The [desktop menu](../blood/pkg/desktop/file_menu.blood) uses a native status icon on each platform. The [Sync screen](../blood/pkg/screens/remote_search.blood) starts Bluetooth discovery separately from the [input driver](../blood/pkg/desktop/hid_remotes.blood). The library releases the Remote before starting a game, then resumes listening when the game closes.

The [Twin artwork](brand) includes the wordmarks and platform icons. The [screenshot renderer](../blood/pkg/screens_shots/main.blood) uses sample titles and doesn’t need any games. After building the desktop app, regenerate the README images and the Controllers screenshot from the repository root.

```sh
(cd blood && blood build screens_shots.main.main --release -o ../target/shots)
./target/shots docs/images readme
mkdir -p target/controller-previews
./target/shots target/controller-previews controllers-light
cp target/controller-previews/set-controls-light.png docs/images/rewiind-controllers.png
```

## Testing changes

After [building the desktop app](build.md), run these checks from the repository root.

```sh
python3 scripts/blood-exports.py --check
(cd blood && blood check && blood test)
```

Run `node --test tests/display-filters.test.mjs` to check the browser's display preferences, colour balance and field handling. When testing a CRT change, try a small window, full screen and an increased internal resolution. Switch filters while paused, then switch them off and check the original picture.

To test Linux Bluetooth discovery and pairing without a radio, install Clang, GLib development headers, pkg-config, D-Bus and the Python D-Bus and GObject bindings. Run the [BlueZ test](../tests/bluez-pairing.py) and [tray test](../tests/status-linux.py) on private buses. The tray test also uses Xvfb, xauth and the desktop build dependencies.

```sh
dbus-run-session -- env REWIIND_PRIVATE_TEST_BUS=1 python3 tests/bluez-pairing.py
xvfb-run -a dbus-run-session -- env REWIIND_PRIVATE_TEST_BUS=1 python3 tests/status-linux.py
```

For a hardware check, sync a Wii Remote from the library, navigate with the D-pad, launch a game with **A** and return to the library. Verify that the same Remote works again. Minimize and restore both windows during a graphics test and check that the picture returns.

When changing the machine interface, update [the ABI](../blood/pkg/machine/abi.blood) and [the import signatures](../blood/pkg/commands/imports.blood) together. Run `python3 scripts/blood-exports.py` to regenerate the desktop, test player and browser wrappers. Use [the packaging guide](packaging.md) to test an archive.

For a bug report, include your platform, the commit you built, the command or steps you used, and what you expected to happen. For an issue with one game, include the title, region and revision. Remove personal paths from logs. Keep disc images, translated game code, console backups, keys and saves out of the report.

The [Rust archive](https://github.com/younters/ReWiind/tree/archive/rust) preserves the earlier implementation. Some comments still refer to its crate names and design notes.
