// The files of a game that this browser built (docs/web-demo.md). Each build has its own names, and the manifest, which
// names the build, comes last. So a page finds a whole build at any time, also when a new one stops half-way.

/** Writes `parts` as one file of `folder`. A failure leaves no file. Only in a worker. */
export async function keep(folder, name, parts, wrote = () => {}) {
    const handle = await folder.getFileHandle(name, { create: true });
    const access = await handle.createSyncAccessHandle();
    let at = 0;
    try {
        access.truncate(0);
        for await (const bytes of parts) {
            if (access.write(bytes, { at }) !== bytes.length) throw new DOMException("", "QuotaExceededError");
            wrote(at += bytes.length);
        }
        access.flush();
    } catch (error) {
        access.close();
        await folder.removeEntry(name).catch(() => {});
        throw error;
    }
    access.close();
}

// What is there stays until the new one is whole, where the browser can do that.
async function replace(folder, name, bytes) {
    const handle = await folder.getFileHandle(name, { create: true });
    if (!handle.createWritable) return keep(folder, name, [bytes]);
    const file = await handle.createWritable();
    try {
        await file.write(bytes);
    } catch (error) {
        await file.abort().catch(() => {});
        throw error;
    }
    await file.close();
}

const manifestName = key => `build-${key}.json`;
const fileName = (key, build, which) => `build-${key}-${build}-${which}.wasm`;

// One tab at a time changes a game's files.
const alone = (key, work) => globalThis.navigator?.locks ? navigator.locks.request(`rewiind-build-${key}`, work) : work();

async function names(folder, key) {
    const own = [];
    for await (const name of folder.keys()) if (name.startsWith(`build-${key}`)) own.push(name);
    return own;
}

async function removeBut(folder, key, kept) {
    for (const name of await names(folder, key)) if (!kept.has(name)) await folder.removeEntry(name).catch(() => {});
}

async function published(folder, key) {
    try {
        const { playStart } = JSON.parse(await (await (await folder.getFileHandle(manifestName(key))).getFile()).text());
        // Earlier versions of the site kept one file.
        return new Set([manifestName(key), ...playStart ? [fileName(key, playStart, "start"), fileName(key, playStart, "code")] : [`build-${key}.wasm`]]);
    } catch {
        return new Set();
    }
}

/** Keeps a build. `manifest.playStart` is its name; `code` has the pieces of the second file, if there is one. */
export function keepBuild(folder, key, manifest, start, code) {
    return alone(key, async () => {
        const old = await published(folder, key);
        // What an interrupted build left.
        await removeBut(folder, key, old);
        const files = [["start", [start]], ...code ? [["code", code]] : []].map(([which, parts]) => [fileName(key, manifest.playStart, which), parts]);
        try {
            for (const [name, parts] of files) if (!old.has(name)) await keep(folder, name, parts);
            await replace(folder, manifestName(key), new TextEncoder().encode(JSON.stringify(manifest)));
        } catch (error) {
            await removeBut(folder, key, old);
            throw error;
        }
        await removeBut(folder, key, new Set([manifestName(key), ...files.map(([name]) => name)]));
    });
}

export const removeBuild = (folder, key) => alone(key, () => removeBut(folder, key, new Set()));
