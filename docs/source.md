# Finding your way around the code

Start in [the desktop entry point](../blood/pkg/rewiind/start.blood). For a first look at how a game gets built, follow [the build command](../blood/pkg/commands/build.blood) into [the recompiler](../blood/pkg/recompiler).

Some comments mention files that aren’t on this branch:

- `crates/…` paths other than `nod-ffi` and `wasm-engine` point to [the Rust version](https://github.com/younters/ReWiind/tree/archive/rust/crates) that a package was ported from.
- Numbers such as “spec 01b” refer to design and hardware notes that aren’t published.

## From a disc image to a running game

1. [disc](../blood/pkg/disc) opens the image through the [Rust disc reader](../crates/nod-ffi). [boot](../blood/pkg/boot) sets up memory for the game.
2. [ppc](../blood/pkg/ppc) decodes PowerPC instructions. The recompiler identifies functions and translates them for the selected target.
3. The desktop app loads a compiled library. [program](../blood/pkg/program) runs it, [machine](../blood/pkg/machine) coordinates the CPU and devices, and [jit](../blood/pkg/jit) handles code discovered during play. The game still needs access to its original data.
4. [gx](../blood/pkg/gx) and [gpu](../blood/pkg/gpu) process graphics commands. The renderer uses Metal on macOS, Vulkan on Linux and Windows, and WebGPU in the browser.

The [draw planner](../blood/pkg/gpu/pipeline.blood) uses the game’s graphics commands and the GPU’s capabilities to decide how many passes a draw needs. For example, the Wii can blend colours using one alpha value and store another. A GPU with dual-source blending can do both in one pass. On other GPUs, the renderer groups the two passes when the result is independent of the order. Otherwise it keeps the original triangle order.

When the game reads a depth value, the desktop renderer [copies a small area](../blood/pkg/gpu/commands.blood) around that pixel. Nearby reads reuse the copy until a draw changes the pixels they need. A read outside that area, or a request for colour in the same field, can trigger a full copy.

The [presenter](../blood/pkg/gpu/presenter.blood) combines interlaced fields, scales the picture and applies the selected [CRT effect](../blood/pkg/shader/crt.blood). The original image height determines the scanline spacing. The output pixels determine the phosphor pattern. ReWiind draws the interface last so the text stays clear. The browser has a [software implementation](../web/picture-filter.mjs) for canvases without WebGPU.

### Choosing a backend

- On x86-64 Windows and Linux, ReWiind [generates LLVM IR](../blood/pkg/recompiler/llvm.blood). Clang compiles it to native machine code. Both Windows downloads include Clang and LLD. On Linux, install them through your package manager. `--compiler rewiind` tries [ReWiind’s code generator](../blood/pkg/codegen) there too; the system’s linker still joins the objects.
- On Apple Silicon and ARM64 Linux, [ReWiind’s code generator](../blood/pkg/codegen) handles native game libraries. [ReWiind’s linker](../blood/pkg/linker) joins the objects, so a build runs no other tool. Clang compiles functions the code generator can’t handle, and then the system’s linker joins everything. `REWIIND_LINKER=system` always uses that linker, and `REWIIND_LIBRARY_SYMBOLS=1` keeps every function’s name for profilers. See [native.blood](../blood/pkg/recompiler/native.blood) for compiler selection.
- For [browser builds](web.md), [wasm_emit](../blood/pkg/wasm_emit) writes WebAssembly objects directly. [The web build command](../blood/pkg/commands/web.blood) links them to the runtime with `wasm-ld`. The [web demo](web-demo.md) does the same inside the browser.
- The [optional Wasmtime adapter](../crates/wasm-engine) runs WebAssembly games in the desktop app. Native game builds and browser playback work without it. Build it with `cargo build --locked --release -p rewiind-wasm-engine` and set `REWIIND_WASM_ENGINE` to the resulting dynamic library. Both hosts use the [same module interface](wasm-host-abi.md).

## Library, menus and input

[home](../blood/pkg/home) manages the library and launches games. [screens](../blood/pkg/screens) draws the library, settings and HOME screen. [desktop](../blood/pkg/desktop) owns the windows, gamepads, Wii Remotes, phone input and audio. [web](../web) contains the browser page and workers. [web_screens](../blood/pkg/web_screens) connects the shared screens to that page.

For development, `rewiind steer <library> <disc>` runs a game without a window and takes one command per line on standard input: controller input, a number of fields to run, pictures and states. [steer.blood](../blood/pkg/desktop/steer.blood) lists them. Its `route` command writes the input as a script that `rewiind play --headless --input` repeats.

To [play together](install.md#play-together), each side runs the whole game and [netplay](../blood/pkg/netplay) exchanges what the players hold. A field runs once everybody’s input for it is there. Packets repeat what the other side hasn’t confirmed, and the sides compare checksums of their consoles. The package knows nothing about connections. On the desktop, [peers](../blood/pkg/peers) joins the players with [libdatachannel](../scripts/libraries/peers.py), and [the page](../web/together-link.mjs) uses the browser’s own WebRTC. Everything that another side sends counts as hostile until it is checked.

To try two players on one computer, set `REWIIND_TOGETHER=host:PORT:KEY:1` for one `rewiind play --headless` and `REWIIND_TOGETHER=join:PORT:KEY` for another. Use any number as the key, and give each its own `--storage`. `REWIIND_TOGETHER=open:1` prints a link instead and meets through the room service, or through another one if you set `REWIIND_TOGETHER_SITE`. `link:LINK` joins it.

The [desktop menu](../blood/pkg/desktop/file_menu.blood) uses a native status icon on each platform. The [Sync screen](../blood/pkg/screens/remote_search.blood) starts Bluetooth discovery separately from the [input driver](../blood/pkg/desktop/hid_remotes.blood). The library stops reading input while the game is running. On Linux, it keeps a passive HID handle open during the switch so the system can keep the Remote connected. USB passthrough is separate. The game claims the dongle on startup and returns it to Linux on exit.

The [HOME menu](../blood/pkg/screens/home_page.blood) and the library share the [settings pages](../blood/pkg/screens/settings_view.blood). The [controller layout](../blood/pkg/screens/port_pages.blood) serves the desktop status menu too. When changing a route, check it with a pointer and with the D-pad. Open a player from HOME, edit the assignment and go back. Check the selected family, focus and unsaved changes at each step.

The [release checker](../blood/pkg/home/releases.blood) looks for packages matching the current system. The [Message Board](../blood/pkg/screens/updates.blood) keeps track of unread updates. [Upgrade backups](../blood/pkg/desktop/upgrade.blood) use the same [save data format](../blood/pkg/desktop/save_data.blood) as manual exports.

## Refresh the screenshots

The [screenshot renderer](../blood/pkg/screens_shots/main.blood) draws the same menus as the desktop app with sample titles and controllers. You don’t need a game or a paired Remote. The [Twin artwork](brand) includes the wordmarks and platform icons.

After building the desktop app, run these commands from the repository root on Linux. The guide shows the Linux Bluetooth adapter picker and Vulkan upscaling options.

```sh
export BLOOD_CC="$PWD/scripts/blood/blood-clang"
export LIBRARY_PATH="$PWD/blood/pkg/program/lib"
(cd blood && blood build screens_shots.main.main --release --lto thin -o ../target/shots)
./target/shots docs/images readme
mkdir -p target/settings-previews
./target/shots target/settings-previews light
cp target/settings-previews/set-list-light.png docs/images/rewiind-settings.png
cp target/settings-previews/game-set-display-light.png docs/images/rewiind-display.png
cp target/settings-previews/set-filters-upscaling-light.png docs/images/rewiind-upscaling.png
cp target/settings-previews/set-controls-light.png docs/images/rewiind-controllers.png
cp target/settings-previews/set-sync-remotes-light.png docs/images/rewiind-search.png
cp target/settings-previews/game-set-port-pads-light.png docs/images/rewiind-player.png
cp target/settings-previews/game-set-remotes-light.png docs/images/rewiind-motion.png
cp target/settings-previews/set-bluetooth-light.png docs/images/rewiind-bluetooth.png
cp target/settings-previews/menu-sync-light.png docs/images/rewiind-sync.png
cp target/settings-previews/saves-light.png docs/images/rewiind-saves.png
cp target/settings-previews/saves-earlier-light.png docs/images/rewiind-earlier.png
cp target/settings-previews/messages-update-light.png docs/images/rewiind-updates.png
cp target/settings-previews/messages-download-light.png docs/images/rewiind-downloads.png
```

Compare the [installation guide](install.md) with the new images. Files starting with `set-` show the library. Those starting with `game-set-` show settings during play. The extra Sync button on HOME appears with USB passthrough.

## Testing changes

After [building the desktop app](build.md), run these checks from the repository root. On Linux, use the two environment variables above.

```sh
python3 scripts/blood/exports.py --check
(cd blood && blood check && blood test)
```

Run `node --test tests/display-filters.test.mjs` to check the browser's display preferences, colour balance and field handling. When testing a CRT change, try a small window, full screen and an increased internal resolution. Switch CRT effects while paused. Try changing the upscaler with each effect active. Turn the effect off and check that the chosen upscaler stays selected. Resize a 4:3 picture to wide and tall windows and check all four edges.

To test Linux Bluetooth discovery and pairing without a radio, install Clang, GLib development headers, pkg-config, D-Bus and the Python D-Bus and GObject bindings. Run the [BlueZ test](../tests/bluez-pairing.py) and [tray test](../tests/status-linux.py) on private buses. The tray test also uses Xvfb, xauth and the desktop build dependencies.

```sh
dbus-run-session -- env REWIIND_PRIVATE_TEST_BUS=1 python3 tests/bluez-pairing.py
xvfb-run -a dbus-run-session -- env REWIIND_PRIVATE_TEST_BUS=1 python3 tests/status-linux.py
```

For the optional Linux helper, follow the [shared radio setup](shared-radio.md) and run its socket tests. In USB passthrough mode, try **Sync Wii Remote** in the HOME bar and in Controller Settings. Both should queue one request and leave HOME paused. Check that selecting the top bar still asks before discarding edits.

On macOS, the [Bluetooth bridge test](../tests/bluetooth-macos.m) uses simulated devices to check passive reconnects, explicit searches and cancellation. Run it from the repository root.

```sh
xcrun clang -fobjc-arc -Werror -framework Foundation -framework IOBluetooth \
  tests/bluetooth-macos.m blood/pkg/screens/remote_search.c -o target/test-bluetooth
./target/test-bluetooth
```

For a hardware check, sync a Wii Remote from the library, navigate with the D-pad, launch a game with **A** and return to the library. Launch another game with the same Remote. Check that a short press of HOME and Esc both follow **HOME Button in Games**, that holding either opens ReWiind’s menu and that A and B work there. On Linux, repeat with a specific system adapter. Test dedicated USB passthrough separately because the adapter returns to Linux when the game exits. Minimize and restore both windows during a graphics test and check that the picture returns.

When changing the machine interface, update [the ABI](../blood/pkg/machine/abi.blood) and [the import signatures](../blood/pkg/commands/imports.blood) together. Run `python3 scripts/blood/exports.py` to regenerate the desktop, test player and browser wrappers. Use [the packaging guide](packaging.md) to test an archive.

For a bug report, include your platform, the commit you built, the command or steps you used, and what you expected to happen. For an issue with one game, include the title, region and revision. Remove personal paths from logs. Keep disc images, translated game code, console backups, keys and saves out of the report.

The [Rust archive](https://github.com/younters/ReWiind/tree/archive/rust) preserves the earlier implementation. Some comments still refer to its crate names and design notes.
