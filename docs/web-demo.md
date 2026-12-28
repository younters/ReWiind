# The web demo

A static site where a player drops a disc image on the page, the browser builds the game, and the browser keeps it. No server sees the disc or the game. The site itself has no games.

## What happens to a game

1. `web/demo/build-worker.mjs` runs `compiler.wasm`, which is ReWiind's own recompiler (`blood/pkg/web_compiler`), on the file. It makes the same objects as `rewiind build --target web --play`.
2. `web/link-game.mjs` adds the objects to `base.wasm`, the runtime that `scripts/build-web-host.py` linked in advance with room for a game. It takes the place of `wasm-ld`.
3. The module and the disc go into the browser's storage.
4. `web/demo/service-worker.js` answers for `/titles/<key>/`: the page's files come from the site's `title` folder, the module and `build.json` from storage.

A site with a new compiler builds each game again from the stored disc when it is next played.

| Kept in | What |
| --- | --- |
| Origin private file system (OPFS) | Discs, built games, saves and save states |
| `localStorage` | The list of games, their names and pictures, preferences |
| IndexedDB | Display settings, and compiled modules where the browser allows it |

It reads plain ISO and GCM images, WBFS, WAD, and RVZ with Zstandard, which is Dolphin's usual choice. GCZ and other RVZ compressions are not supported in the browser. The browser needs WebGPU, OPFS, service workers and shared memory.

## Phones

The QR code opens `/remote`. The page and the phone meet in a room, a Durable Object of the `rewiind-rooms` Worker, and then talk directly over WebRTC. If their networks allow no direct way, input goes through the room.

- Each tab makes its own room from 128 random bits, and separate secrets for the page and for phones. The QR code has the room and the phones' secret after the `#`, which browsers do not send to the site.
- A room knows only its own page and up to four phones. A phone's secret cannot open another room or take over the page's place.
- The room belongs to the tab, so phones stay paired from the menu to a game, back, and through a reload. A duplicated tab gets a room of its own.
- A phone that has left is forgotten after a minute, and an empty room after half an hour.
- A phone that reloads its page connects again by itself, and a button at the top makes a new connection as the same player.

On a phone or tablet the site itself plays with the controller of `/remote` in a frame under the game, while the device is held upright. Its input goes from frame to frame and needs no room.

## Offline

The service worker keeps a copy of the site and answers with it when the network does not, so the library and its games open offline. Pairing a phone needs the internet, because the two find each other through the room. A phone that is paired directly stays connected when the internet goes.

WebRTC asks `stun.cloudflare.com` for the devices' public addresses.

## Build and deploy

```sh
python3 scripts/build-web-host.py target/web-host
python3 scripts/build-demo-site.py target/web-host    # makes cloudflare/site
cd cloudflare
wrangler pages dev -c wrangler.toml -c rooms/wrangler.toml    # try it here
wrangler deploy -c rooms/wrangler.toml    # first, since the site refers to it
wrangler pages deploy
```

`node web/compile-check.mjs target/web-host DISC OUT` builds a game with the browser's compiler in Node.
