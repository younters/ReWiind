# The web demo

[Open the ReWiind demo](https://rewiind.pages.dev/) in a browser with WebGPU. You can play a sample right away or bring your own game. ReWiind compiles both on your device.

## Sample games

Select a game to see its controls, then choose **Play sample**. The first time you play, ReWiind downloads just that game and saves the build in your browser. Next time, select its tile to play.

| Game | Players | How to play |
| --- | --- | --- |
| Crater Crackdown | 1 | Break up asteroids. Turn with the left and right arrows, fire with Z and thrust with X. |
| Mazethingie | 1 | Press Z to start. Follow the maze from the bottom right to the top left with the arrow keys. |
| Triangle Transmission | 2–4 | Connect a controller for each player. Move and aim with the stick, then press A to shoot. Each hit makes you bigger and your opponent smaller. |

Right-click a game to reopen its page. **Credits** lists the authors, controls and licenses. **Remove** deletes the local copy of a sample and keeps its saves. You can download it again from the same tile.

## Add your own game

Drop your GameCube or Wii disc image onto the library, or select the disc icon to choose a file. Your image stays on your device. When the build finishes, select the game to play.

The demo accepts ISO, GCM, CISO, WBFS and WAD files. For RVZ, use Zstandard compression. The browser build can’t read GCZ files or other RVZ compression formats.

## Games and saves

The browser stores a copy of the disc and the compiled game. Leave room for the size of the image plus 300 MB per game. When the demo gets a new compiler, it rebuilds each game from that copy the next time you play.

Return to the same site in the same browser profile to see your library. Saves don’t sync with the desktop app. Removing a game from the library leaves its saves in place, but clearing site data can erase everything. Keep your original images and [back up your saves](web.md#keep-your-saves) before clearing storage or switching browsers.

The demo tries to cache the site for offline play. Open it online first. If the browser runs out of space or clears the cache, you’ll need to reconnect.

## Use a phone as a controller

Choose **Pair phone** in the library or the HOME menu and scan the QR code with your phone. Up to four phones can join. Keep the same browser tab open to stay paired as you switch games. Reloading the tab keeps the connection details. Duplicating it starts a separate room.

Pairing needs an internet connection. The devices can use different Wi-Fi networks. They try to send input directly over WebRTC. If that fails, the room relays the input. If a phone disconnects, reload its page to reconnect.

If you’re playing on the phone or tablet itself, hold it upright to see touch controls below the game. These controls work without pairing.

## Play together

Right-click a game to open its page and choose **Play together**. Send the link to up to three friends, who each need their own copy of the game on this site or in the [desktop app](install.md#play-together). They open the link, and you start the game once they’re there. Keep the tab visible while you play, because browsers slow hidden tabs down and everybody waits for the slowest player.

The [installation guide](install.md#play-together) explains whose saves the game uses and what the players can see of each other.

## How the demo works

The browser needs WebGPU, shared memory, service workers and the origin private file system (OPFS). Some private browsing modes disable storage or service workers.

1. The [build worker](../web/demo/build-worker.mjs) runs [ReWiind’s compiler](../blood/pkg/web_compiler) as WebAssembly. It produces the same object files as `rewiind build --target web --play`.
2. The [linker](../web/link-game.mjs) adds those objects to `base.wasm`, a copy of the runtime built with room for a game. The compiler cuts the result into the [two files](web.md#how-a-game-starts) that a library has.
3. The [service worker](../web/demo/service-worker.js) serves each game under `/titles/<key>/`. The player comes from the site’s `title` directory. The game’s files and `build.json` come from browser storage.

| Storage | Contents |
| --- | --- |
| OPFS | Disc images, built games, saves and save states |
| `localStorage` | Library entries, names, pictures and preferences |
| IndexedDB | Display settings and compiled modules where supported |

The QR code opens `/remote`. Each tab creates a room with a random 128-bit ID and separate secrets for the host and phones. The phone secret goes after the `#` in the link, so the browser leaves it out of the page request. WebRTC uses `stun.cloudflare.com` to discover public addresses.

The `rewiind-rooms` Worker runs each [room](../web/demo/server/rooms/rooms.mjs) as a Cloudflare Durable Object. It forgets a disconnected phone after a minute and removes an empty room after half an hour.

A game with friends meets in a room too. The secret after the `#` in the link is different from a phone’s. The room passes on what the browsers need for a direct WebRTC connection, and the input itself if there is no direct way.

## Build and deploy

Follow the [runtime setup](web.md#build-the-runtime-from-source) first. From the repository root, build the runtime and the static site.

```sh
python3 scripts/web/build-host.py target/web-host
python3 scripts/web/build-demo.py target/web-host
```

The sample build needs Node.js, curl and Docker. It downloads two release binaries, builds Triangle Transmission with devkitPPC and checks all three images with the browser compiler. [The build script](../scripts/web/samples.py) pins each download and its license by SHA-256. It caches inputs in `target/web-samples`. Only the compact discs and their notices go into the site alongside the catalog and credits.

To build a site with just the file picker and your own library, run `python3 scripts/web/build-demo.py target/web-host --no-samples`. This skips the downloads and Docker.

To check the compiler in Node.js, run `node web/compile-check.mjs target/web-host DISC OUT` with a disc image and an output directory. Keep your own game files private.

Use Wrangler to try the site and the room service together.

```sh
cd web/demo/server
wrangler pages dev -c wrangler.toml -c rooms/wrangler.toml
```

For the first deployment, run `wrangler deploy -c rooms/wrangler.toml` from `web/demo/server` so Pages can connect to the room service. For site updates, including sample changes, deploy just the Pages project.

```sh
cd web/demo/server
wrangler pages deploy
```
