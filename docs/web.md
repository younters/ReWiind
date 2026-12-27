# Running a game in the browser

ReWiind translates PowerPC code directly into WebAssembly objects. `wasm-ld` links those objects with the browser runtime to make `rewiind-game.wasm`. You can reuse the same runtime for every game.

## Use the prebuilt runtime

On macOS or Linux, [install ReWiind](install.md) and download `ReWiind-0.1.1-web-host.zip` from the [same preview](https://github.com/younters/ReWiind/releases/tag/v0.1.1-preview.2). Extract it and set `REWIIND_WEB_HOST` to the directory containing `link.json`. Install LLD for `wasm-ld`. The game build uses the [direct WebAssembly backend](../blood/pkg/wasm_emit) and needs no Clang step.

```sh
export REWIIND_WEB_HOST="/path/to/ReWiind-0.1.1-web-host/web-host"
```

In the commands below, replace `./target/rewiind` with `rewiind` on Linux or `/Applications/ReWiind.app/Contents/MacOS/rewiind` on macOS. The Windows preview can’t run the local server.

Skip to [building a game](#build-and-play-one-game) if you’re using the download.

## Build the runtime from source

Start with a [desktop build](build.md) and run the commands below from the repository root. You’ll need the Rust WebAssembly target for the disc reader, `wasm-ld` from LLD and a compiler that can build the runtime’s small C adapters for WebAssembly.

On Apple Silicon, `brew install llvm lld` supplies the tools. The [runtime script](../scripts/build-web-host.py) looks for Homebrew’s Clang there. On Linux, make sure `clang` and `wasm-ld` are on your PATH. Set `BLOOD_CC` if you need to select a different compiler for the adapters.

```sh
rustup target add wasm32-unknown-unknown
python3 scripts/build-web-host.py target/web-host
```

Repeat this step after changing the runtime or [page files](../web). ReWiind looks for `web-host` next to its executable. If you build it elsewhere, set `REWIIND_WEB_HOST` to the folder containing `link.json`.

## Build and play one game

Use a disc image you dumped yourself. A plain ISO works with the browser’s file picker.

```sh
./target/rewiind build "/path/to/disc.iso" --target web --out out/web
./target/rewiind serve out/web
```

Open the printed address in a browser with WebGPU. Under **Image**, choose the same ISO and click **Start**. Click inside the game to give it keyboard focus. The page checks the disc ID, revision and executable against the build.

Open **Display → Filters** to choose a [CRT preset](filters.md). Save to apply it without restarting the game. WebGPU uses the same shader as the desktop app. The software renderer also supports the presets, but large browser windows can be slower.

ReWiind also makes compressed copies of the module when `brotli` or `gzip` is available. You can serve the uncompressed module without either tool.

Keep the output and the adjacent `.rewiind-web-cache` private. They contain translated game code.

## Put several games in one library

Use a separate folder for a library. Repeat the build command with another image and the same `--site` directory to add a game.

```sh
./target/rewiind build "/path/to/disc.iso" --target web --site out/library
./target/rewiind serve out/library
```

With `--site`, adding `--play` builds a second, optimized module alongside the standard one. A single-game `--out out/web --play` build instead puts its page in `out/web/play-v2`. Serve that directory to run it.

## Check a build without a browser

Node.js can run the module and save a short capture. The second path is a filename prefix.

```sh
node out/web/node-check.mjs "/path/to/disc.iso" out/capture --frames 60
```

For details on how the module talks to JavaScript and the desktop runtime, see the [host interface](wasm-host-abi.md).
