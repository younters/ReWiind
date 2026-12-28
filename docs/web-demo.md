# The web demo

[Open the ReWiind demo](https://rewiind.pages.dev/) in a browser with WebGPU. Drop your GameCube or Wii disc image onto the library, or select the disc icon to choose a file. ReWiind compiles the game on your device without uploading the image. When the build finishes, select the game to play.

The demo accepts ISO, GCM, CISO, WBFS and WAD files. For RVZ, use Zstandard compression. The browser build can’t read GCZ files or other RVZ compression formats.

## Games and saves

The browser stores a copy of the disc and the compiled game. Leave room for the size of the image plus 300 MB per game. When the demo gets a new compiler, it rebuilds each game from that copy the next time you play.

Return to the same site in the same browser profile to see your library. Saves don’t sync with the desktop app. Removing a game from the library leaves its saves in place, but clearing site data can erase everything. Keep your original images and [back up your saves](web.md#keep-your-saves) before clearing storage or switching browsers.

The demo tries to cache the site for offline play. Open it online first. If the browser runs out of space or clears the cache, you’ll need to reconnect.

## Use a phone as a controller

Choose **Pair phone** in the library or the HOME menu and scan the QR code with your phone. Up to four phones can join. Keep the same browser tab open to stay paired as you switch games. Reloading the tab keeps the connection details. Duplicating it starts a separate room.

Pairing needs an internet connection. The devices can use different Wi-Fi networks. They try to send input directly over WebRTC. If that fails, the room relays the input. If a phone disconnects, reload its page to reconnect.

If you’re playing on the phone or tablet itself, hold it upright to see touch controls below the game. These controls work without pairing.

## How the demo works

The browser needs WebGPU, shared memory, service workers and the origin private file system (OPFS). Some private browsing modes disable storage or service workers.

1. The [build worker](../web/demo/build-worker.mjs) runs [ReWiind’s compiler](../blood/pkg/web_compiler) as WebAssembly. It produces the same object files as `rewiind build --target web --play`.
2. The [linker](../web/link-game.mjs) adds those objects to `base.wasm`, a copy of the runtime built with room for a game.
3. The [service worker](../web/demo/service-worker.js) serves each game under `/titles/<key>/`. The player comes from the site’s `title` directory. The game module and `build.json` come from browser storage.

| Storage | Contents |
| --- | --- |
| OPFS | Disc images, built games, saves and save states |
| `localStorage` | Library entries, names, pictures and preferences |
| IndexedDB | Display settings and compiled modules where supported |

The QR code opens `/remote`. Each tab creates a room with a random 128-bit ID and separate secrets for the host and phones. The phone secret goes after the `#` in the link, so the browser leaves it out of the page request. WebRTC uses `stun.cloudflare.com` to discover public addresses.

The `rewiind-rooms` Worker runs each [room](../cloudflare/rooms/rooms.mjs) as a Cloudflare Durable Object. It forgets a disconnected phone after a minute and removes an empty room after half an hour.

## Build and deploy

Follow the [runtime setup](web.md#build-the-runtime-from-source) first. From the repository root, build the runtime and the static site.

```sh
python3 scripts/build-web-host.py target/web-host
python3 scripts/build-demo-site.py target/web-host
```

To check the compiler in Node.js, run `node web/compile-check.mjs target/web-host DISC OUT` with a disc image and an output directory. Keep the generated game files private.

Use Wrangler to try the site and the room service together.

```sh
cd cloudflare
wrangler pages dev -c wrangler.toml -c rooms/wrangler.toml
```

To publish from `cloudflare`, deploy the room service first so Pages can connect to it.

```sh
wrangler deploy -c rooms/wrangler.toml
wrangler pages deploy
```
