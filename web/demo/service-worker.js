// Gives each game that was built in this browser its own title page (docs/web-demo.md): the site has the page's
// files once, in `title`, and this browser has the game's module and manifest.
"use strict";
const HEADERS = {
    "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "require-corp",
    "Cross-Origin-Resource-Policy": "same-origin", "X-Content-Type-Options": "nosniff",
};
const BUILT = { "build.json": ["json", "application/json"], "rewiind-game.wasm": ["wasm", "application/wasm"] };

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", event => event.waitUntil(self.clients.claim()));

async function built(key, name) {
    const [ending, type] = BUILT[name];
    try {
        const root = await navigator.storage.getDirectory();
        const folder = await root.getDirectoryHandle("rewiind-games");
        const file = await (await folder.getFileHandle(`build-${key}.${ending}`)).getFile();
        return new Response(file, {
            headers: { ...HEADERS, "Content-Type": type, "Content-Length": String(file.size), "Cache-Control": "no-store" },
        });
    } catch {
        return new Response("This game isn't in this browser.", { status: 404, headers: HEADERS });
    }
}

async function shared(name) {
    // Pages serves index.html as its folder.
    const response = await fetch(new URL(`title/${name === "index.html" ? "" : name}`, self.registration.scope));
    const headers = new Headers(response.headers);
    for (const [header, value] of Object.entries(HEADERS)) headers.set(header, value);
    // A new response has no address of its own, so the page's modules find each other under `titles`.
    return new Response(response.body, { status: response.status, headers });
}

self.addEventListener("fetch", event => {
    const url = new URL(event.request.url);
    if (url.origin !== location.origin) return;
    // Only `rewiind serve` has discs, a DSU relay and local phone rooms.
    if (url.pathname.startsWith("/__rewiind/")) {
        event.respondWith(new Response(null, { status: 404, headers: HEADERS }));
        return;
    }
    const found = /^\/titles\/([0-9a-f]{64})\/([\w.-]*)$/.exec(url.pathname);
    if (!found) return;
    const [, key, name] = found;
    event.respondWith(Object.hasOwn(BUILT, name) ? built(key, name) : shared(name || "index.html"));
});
