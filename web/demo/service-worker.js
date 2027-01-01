// Gives each game that was built in this browser its own title page (docs/web-demo.md): the site has the page's
// files once, in `title`, and this browser has the game's module and manifest.
"use strict";
// The site's version and files, which scripts/web/build-demo.py fills in.
const VERSION = "", FILES = [];
const CACHE = `rewiind-site-${VERSION}`;
const PATIENCE_MS = 5000;
const HEADERS = {
    "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "require-corp",
    "Cross-Origin-Resource-Policy": "same-origin", "X-Content-Type-Options": "nosniff",
};
const BUILT = {
    "build.json": [() => ".json", "application/json"],
    // The address says which build. Another one is not served in its place.
    "rewiind-game-play-start.wasm": [build => `-${build}-start.wasm`, "application/wasm"],
    "rewiind-game-play-code.wasm": [build => `-${build}-code.wasm`, "application/wasm"],
    // What earlier versions of the site built.
    "rewiind-game.wasm": [() => ".wasm", "application/wasm"],
};

// A copy of the site, for playing without the internet. Without room for it the site works all the same.
async function copy() {
    const cache = await caches.open(CACHE);
    await cache.addAll(FILES.map(name => new Request(new URL(name, self.registration.scope), { cache: "no-cache" })));
}
async function forgetOthers() {
    for (const name of await caches.keys()) if (name.startsWith("rewiind-site-") && name !== CACHE) await caches.delete(name);
}
self.addEventListener("install", event => {
    self.skipWaiting();
    event.waitUntil(copy().catch(() => {}));
});
self.addEventListener("activate", event => event.waitUntil(Promise.all([self.clients.claim(), forgetOthers()])));

/** The site's own answer, or the copy if there is none or it takes long. */
async function answer(request) {
    const kept = () => caches.open(CACHE).then(cache => cache.match(request, { ignoreSearch: true, ignoreMethod: true })).catch(() => undefined);
    const asked = fetch(request);
    asked.catch(() => {});
    let timer;
    const late = new Promise(resolve => { timer = setTimeout(resolve, PATIENCE_MS); });
    try {
        return await Promise.race([asked, late]) ?? await kept() ?? await asked;
    } catch (error) {
        const own = await kept();
        if (own) return own;
        throw error;
    } finally {
        clearTimeout(timer);
    }
}

async function built(key, name, build) {
    const [ending, type] = BUILT[name];
    for (let tries = 0; ; tries++) {
        try {
            const root = await navigator.storage.getDirectory();
            const folder = await root.getDirectoryHandle("rewiind-games");
            const file = await (await folder.getFileHandle(`build-${key}${ending(build)}`)).getFile();
            return new Response(file, {
                headers: { ...HEADERS, "Content-Type": type, "Content-Length": String(file.size), "Cache-Control": "no-store" },
            });
        } catch (error) {
            if (error.name === "NotFoundError" || tries === 3) return new Response("This game isn't in this browser.", { status: 404, headers: HEADERS });
            // The storage of a browser that has just started may not be ready.
            await new Promise(resolve => setTimeout(resolve, 200));
        }
    }
}

async function shared(name) {
    // Pages serves index.html as its folder.
    const response = await answer(new URL(`title/${name === "index.html" ? "" : name}`, self.registration.scope).href);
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
    if (!found) {
        if (["GET", "HEAD"].includes(event.request.method) && !event.request.headers.has("Range")) event.respondWith(answer(event.request));
        return;
    }
    const [, key, name] = found;
    event.respondWith(Object.hasOwn(BUILT, name) ? built(key, name, url.searchParams.get("v")) : shared(name || "index.html"));
});
