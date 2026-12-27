# Running in a browser

Start with the [desktop build](build.md). Install the Rust WebAssembly target, a Clang with WebAssembly support and `wasm-ld` from LLD. On macOS, install Homebrew's `llvm` and `lld` packages. Set `BLOOD_CC` to the WebAssembly-capable Clang if the script cannot find it.

Build the browser runtime once, then rebuild it whenever you change the runtime or the files in [web](../web).

```sh
rustup target add wasm32-unknown-unknown
python3 scripts/build-web-host.py target/web-host
```

Use a plain disc image for the file picker. The browser reads the image in chunks. It checks the disc ID, revision and executable hash against the build.

```sh
./target/alchemii build "/path/to/disc.iso" --target web --out out/web
./target/alchemii serve out/web
```

Open the printed address in a browser with WebGPU, select the same image and press **Start**. Click the canvas to give it keyboard focus. Keep the generated folder local. It contains code translated from the game.

For a headless check with Node.js, run the following from the same directory.

```sh
node out/web/node-check.mjs "/path/to/disc.iso" out/capture --frames 60
```

The desktop app looks for `web-host` next to its executable. To keep it elsewhere, set `ALCHEMII_WEB_HOST` to the directory containing `link.json`. See the [host interface](wasm-host-abi.md) for the calls between JavaScript and the module.
