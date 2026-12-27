# Source guide

Start with [the desktop entry point](../blood/pkg/rewiind/start.blood). It connects the command line to the library, settings screens and game session. The individual packages are under [blood/pkg](../blood/pkg).

| Area | Packages | Responsibility |
| --- | --- | --- |
| Front end | `commands`, `home`, `screens`, `desktop` | Parse commands, manage the catalog and connect a running game to the host |
| Loading | `disc`, `boot` | Read the image, find the executable and prepare memory |
| Translation | `ppc`, `recompiler`, `codegen`, `wasm_emit` | Decode PowerPC instructions, discover functions and emit native or WebAssembly objects |
| Execution | `program`, `machine`, `hw`, `jit` | Load game code, advance the CPU and devices, and handle code discovered during play |
| Graphics | `gx`, `gpu`, `shader`, `metal`, `vulkan`, `webgpu` | Turn console graphics commands into work for the host GPU |
| Browser | `web`, `web_audio`, `webgpu_worker`, `web_screens` | Provide the game module, audio worklet, graphics worker and menus |

Native builds produce a game library. ReWiind loads it and supplies the runtime functions it calls. The browser build links the translated objects with the WebAssembly runtime. Both paths still read the original disc image.

The [disc adapter](../crates/nod-ffi) connects Blood to the Rust library `nod`. The optional [Wasmtime adapter](../crates/wasm-engine) runs WebAssembly modules on the desktop. To use it, run `cargo build --locked --release -p rewiind-wasm-engine` and point `REWIIND_WASM_ENGINE` at the resulting dynamic library.

Some comments refer to numbered design notes or to crates from the original implementation. Those references describe where the behavior came from. The [archived source](https://github.com/younters/ReWiind/tree/archive/rust) is independent of this build.

## Testing changes

After building the desktop app, run these commands from the root.

```sh
python3 scripts/blood-exports.py --check
(cd blood && blood check && blood test)
```

If you change the machine interface, update [the ABI](../blood/pkg/machine/abi.blood) and [the import signatures](../blood/pkg/commands/imports.blood) together. Run `python3 scripts/blood-exports.py` to regenerate the wrappers for the desktop, test player and browser.

For a bug report, include the platform, ReWiind commit, command, expected result and what happened. For game-specific issues, give the title, region and revision. Remove personal paths from logs and leave out disc images, translated code, console backups, keys and saves.

For desktop distribution work, see [local packaging and verification](packaging.md). The [Twin artwork](brand) includes the README wordmarks, app icon and platform icon files.
