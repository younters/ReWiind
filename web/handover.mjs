// Site-local OPFS records. Each navigation consumes its own request.
export const homeTitle = "0000000100000002";

export async function siteScope(root) {
    const path = new TextEncoder().encode(root.pathname);
    const bytes = new Uint8Array(await crypto.subtle.digest("SHA-256", path));
    return "alchemii-site-" + Array.from(bytes, byte => byte.toString(16).padStart(2, "0")).join("");
}

export async function writeHandover(scope, title) {
    const root = await navigator.storage.getDirectory();
    const site = await root.getDirectoryHandle(scope, { create: true });
    const token = crypto.randomUUID();
    const file = await site.getFileHandle(`handover-${token}.json`, { create: true });
    const data = new TextEncoder().encode(JSON.stringify({ title, reason: "launch" }));
    const access = await file.createSyncAccessHandle();
    try {
        if (access.write(data, { at: 0 }) !== data.length) throw new Error("Incomplete hand-over write");
        access.truncate(data.length);
        access.flush();
    } finally {
        access.close();
    }
    return token;
}

export async function readHandover(scope, token) {
    if (!/^[a-f0-9-]{36}$/.test(token)) throw new Error("Invalid hand-over token.");
    const root = await navigator.storage.getDirectory();
    const site = await root.getDirectoryHandle(scope);
    const name = `handover-${token}.json`;
    const file = await (await site.getFileHandle(name)).getFile();
    const record = JSON.parse(await file.text());
    await site.removeEntry(name);
    if (record.reason !== "launch" || !/^[0-9a-f]{16}$/.test(record.title)) {
        throw new Error("Invalid hand-over record.");
    }
    return record.title;
}
