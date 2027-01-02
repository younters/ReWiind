# Running a game in the browser

To play without installing anything, [open the web demo](https://rewiind.pages.dev/) in a browser with WebGPU. Choose a [sample game](web-demo.md#sample-games) or drop a disc image onto the library. See [the demo guide](web-demo.md) for supported formats, storage and phone controls.

You can also build a game on your computer and serve it yourself. ReWiind translates PowerPC code directly into WebAssembly objects. `wasm-ld` links them with the browser runtime to make `rewiind-game.wasm`. You can reuse the same runtime for every game.

## Build the runtime from source

On macOS or Linux, start with a [desktop build](build.md) and run these commands from the repository root. You’ll need the Rust WebAssembly target for the disc reader, `wasm-ld` from LLD and a compiler that can build the runtime’s small C adapters for WebAssembly.

On Apple Silicon, `brew install llvm lld` supplies the tools. The [runtime script](../scripts/web/build-host.py) looks for Homebrew’s Clang and `llvm-ar` there. On Linux, make sure `clang`, `llvm-ar` and `wasm-ld` are on your PATH. Set `BLOOD_CC` to select a different Clang with WebAssembly support.

```sh
rustup target add wasm32-unknown-unknown
python3 scripts/web/build-host.py target/web-host
```

Repeat this step after changing the runtime or [page files](../web). The [game compiler](../blood/pkg/wasm_emit) writes WebAssembly directly. Clang is only needed when building the runtime. ReWiind looks for `web-host` next to its executable. If you build it elsewhere, set `REWIIND_WEB_HOST` to the folder containing `link.json`.

## Build and play one game

Use a disc image you dumped yourself. The browser reads the [same formats as the web demo](web-demo.md#add-your-own-game), such as ISO and RVZ with Zstandard compression.

```sh
./target/rewiind build "/path/to/disc.iso" --target web --out out/web
./target/rewiind serve out/web
```

Open the printed address in a browser with WebGPU. Under **Image**, choose the same ISO and click **Start**. Click inside the game to give it keyboard focus. The page checks the disc ID, revision and executable against the build.

On HOME, open **Controller Settings** at the bottom to choose a player or change the keyboard and gamepad mappings. Select the top bar to resume. **Esc** goes back one screen. The phone option appears when a room is available.

Open **Settings → Display** to choose **Upscaling** and a [CRT effect](filters.md) independently. Save to update the picture during play. WebGPU uses the desktop CRT shader. Both effects also work with the software renderer, though a large canvas can slow it down. **Widescreen (16:9)** changes the picture immediately. Restart a Wii game to let it read that choice at boot.

ReWiind also makes compressed copies of the module when `brotli` or `gzip` is available. You can serve the uncompressed module without either tool.

Keep the output and the adjacent `.rewiind-web-cache` private. They contain translated game code.

## Put several games in one library

Use a separate folder for a library. Repeat the build command with another image and the same `--site` directory to add a game.

```sh
./target/rewiind build "/path/to/disc.iso" --target web --site out/library
./target/rewiind serve out/library
```

With `--site`, adding `--play` builds a second, optimized version alongside the standard one. A single-game `--out out/web --play` build instead puts its page in `out/web/play-v2`. Serve that directory to run it.

### How a game starts

The optimized version of a large game can take seconds to load. So a library has it as two files.

| File | Contents |
| --- | --- |
| `rewiind-game-play-start.wasm` | The runtime, the game’s tables and up to 32 MB of its code |
| `rewiind-game-play-code.wasm` | The runtime and all of the game’s code |

The game starts with the first file while a [worker](../web/code-worker.mjs) loads and compiles the second. The [player](../web/machine.mjs) then switches to it between two slices. Both use the same memory, so the game goes on where it was. The page then lets go of the first file, and a new start gets it from the browser’s cache. Until the switch, the interpreter runs any code that the first file lacks. Both files have the same mark, and the player refuses a second file from another build. If the second file doesn’t load, the game goes on slowly and the page says so. A game with less code has only the first file.

If the first file lacks more than 100 MB of code, one file with all of it would take too much time and memory. Such a game has a `packs` folder in its place.

| File | Contents |
| --- | --- |
| `packs/1.bin`, `packs/2.bin` and so on | About 256 KB of the game’s code each, in pieces of about 32 KB, compressed with gzip |
| `packs/index.bin` | Which parts of the game each piece has, where the piece is, and which pieces it calls |

When the game gets to code that isn’t there, the interpreter runs it while a [worker](../web/pack-worker.mjs) gets its pack. The worker joins all pieces that are wanted at the same time into one WebAssembly module, which shares the first file’s memory, function table and globals. The player puts the module in between two slices. Pieces that these call go in as well once their pack is here.

Once the game is past its start, the worker also downloads the other packs, the nearest first and up to 64 MB in a visit. A pack that the game waits for goes before these. The worker doesn’t download ahead if the browser is set to save data.

The browser keeps the packs in its storage, so the next visit doesn’t ask for them again. A new build of the game replaces them. Without storage, which needs a secure address or `localhost`, or if it’s full, only the browser’s cache has them. Any web server can serve the files as they are, without special headers for the packs.

The code that a game needs for its start and menus comes while it runs them, and by the first scene most of what that needs is there. If you resume in the middle of a game and this browser doesn’t have its packs yet, the game first runs slowly until they’re here. On a connection of 10 Mbit/s this can take around 10 seconds.

Code that has run stays in memory until you close the page. With the largest game tried, the page took about 1.9 GB after five minutes in Chrome, and the browser’s graphics process another 0.6 GB. A phone or a computer with little memory may not manage such a game.

The build [picks the code](../blood/pkg/recompiler/start_order.blood) for the first file by following calls and addresses from the game’s entry point. It doesn’t need to run the game.

## Keep your saves

Use the same browser profile and site address, including the port, to get back to your saves. Wii titles in a library share storage. If the player says saves will last only in this tab, export them before closing it. A temporary session starts without your previous saves. Importing its backup replaces the destination’s saves, so back those up first.

In the player, use **Export storage** and **Import storage**, or open **Saves and settings** in the HOME menu and choose **Export to file** or **Import from file**. For a library, open **Save data** and choose **Back up everything** or **Restore everything**. The backup includes in-game saves and settings. Keep disc images separately. Save slots and resume points stay in the browser.

If a write fails, leave the page open. Free some space and let ReWiind retry, or use **Export storage** to download the current saves while they’re still in memory. A failed download or interrupted slot replacement leaves the previous complete state available.

The player reads Preview 5 backups and writes a newer format. Keep a copy of your old backup if you plan to use an earlier build.

## Check a build without a browser

Node.js can run the module and save a short capture. The second path is a filename prefix.

```sh
node out/web/node-check.mjs "/path/to/disc.iso" out/capture --frames 60
```

For the optimized version in a library, run the `node-check.mjs` in the game’s folder with `--code-at FIELD`. It starts with the first file and switches to the second at that field. With `--code-at wanted`, each piece of a large game comes when the game gets to it. The capture is the same either way, and for every field.

To compare a `--play` build with `rewiind play --play` on the desktop, add `--config FILE` with a file that contains `{"play": true}`. Without it, the check runs the build with Play’s settings off.

For details on how the module talks to JavaScript and the desktop runtime, see the [host interface](wasm-host-abi.md).
