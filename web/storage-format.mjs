// The web player's storage records (settings, the memory card, Wii files), shared by the machine
// worker (storage.mjs) and the site's Data management (home.mjs).
//
// A slot file (`storage-a`, `storage-b`) is a snapshot frame followed by frames of later changes.
// A frame is `PRP2`, sequence, payload size, checksum, then the payload: the size of a JSON text,
// the text, and the file contents it points into. A torn or damaged frame ends the log, so the
// frames before it stay. A new snapshot goes into the other slot, which wins once it is complete.
// Version 1 (`PRPS`, one JSON record and the card) is still read.

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const frameMagic = 0x50525032; // PRP2
const frameHeader = 16;
const oldMagic = 0x50525053; // PRPS
const oldHeader = 20;
export const maxSlotBytes = 512 * 1024 * 1024;
export const slotNames = ["storage-a", "storage-b"];
// How many copies of one file stay.
const copies = 3;
const bytesKey = "\u0000bytes";

function checksum(bytes) {
    let hash = 2166136261;
    for (let i = 0; i < bytes.length; i++) hash = Math.imul(hash ^ bytes[i], 16777619);
    return hash >>> 0;
}

export const emptyState = () => ({ settings: {}, titleSettings: {}, wii: new Map(), kept: [], card: new Uint8Array() });

// File contents are held as bytes; the runtime and version 1 give arrays of numbers.
function compact(change) {
    const [kind, record] = Object.entries(change)[0];
    const field = kind === "File" ? "contents" : kind === "SparseFile" ? "prefix" : undefined;
    return field && Array.isArray(record[field]) ? { [kind]: { ...record, [field]: Uint8Array.from(record[field]) } } : change;
}

/** Boot input for new modules. Only metadata needs a JSON parser. File contents and
 * sparse prefixes follow it in entry order, each preceded by its byte length. */
export function packWii(changes) {
    const files = [];
    const entries = Array.from(changes, change => {
        const [kind, entry] = Object.entries(change)[0];
        const key = kind === "File" ? "contents" : kind === "SparseFile" ? "prefix" : null;
        if (!key) return change;
        files.push(entry[key]);
        return { [kind]: { ...entry, [key]: [] } };
    });
    const header = encoder.encode(JSON.stringify(entries));
    const bytes = new Uint8Array(files.reduce((n, file) => n + 4 + file.length, 4 + header.length));
    const view = new DataView(bytes.buffer);
    let at = 0;
    for (const part of [header, ...files]) {
        view.setUint32(at, part.length);
        bytes.set(part, at + 4);
        at += 4 + part.length;
    }
    return bytes;
}

/** Boot input for modules that read only JSON. */
export function changesJson(changes) {
    const list = Array.from(changes, change => {
        const [kind, record] = Object.entries(change)[0];
        const members = Object.entries(record).map(([key, value]) =>
            `${JSON.stringify(key)}:${value instanceof Uint8Array ? `[${value.join(",")}]` : JSON.stringify(value)}`);
        return `{${JSON.stringify(kind)}:{${members.join(",")}}}`;
    });
    return `[${list.join(",")}]`;
}

function pushKept(state, copy) {
    const earlier = state.kept.filter(other => other.path === copy.path);
    const old = new Set(earlier.slice(0, Math.max(0, earlier.length + 1 - copies)));
    state.kept = [...state.kept.filter(other => !old.has(other)), copy];
}

/**
 * Applies the runtime's storage changes, and adds what each did to `ops` for the log. `Keep`
 * copies a file that a loaded state's game is about to write over (spec 06e section 6).
 */
export function applyChanges(state, changes, ops = []) {
    for (const change of changes) {
        const [kind, record] = Object.entries(change)[0] ?? [];
        if (kind === "Keep" && typeof record?.path === "string") {
            const contents = record.path === "memory-card" ? state.card : state.wii.get(record.path);
            if (!contents) continue;
            const copy = { path: record.path, time: Date.now(), contents };
            pushKept(state, copy);
            ops.push(["kept", copy]);
            continue;
        }
        if (!["Removed", "Directory", "File", "SparseFile"].includes(kind) || typeof record?.path !== "string") {
            throw new Error("Invalid Wii storage change");
        }
        const stored = compact(change);
        applyChange(state, stored);
        ops.push(["change", stored]);
    }
}

function applyChange(state, change) {
    const [kind, record] = Object.entries(change)[0];
    if (kind !== "Removed") {
        state.wii.set(record.path, change);
        return;
    }
    for (const path of state.wii.keys()) {
        if (path === record.path || path.startsWith(record.path + "/")) state.wii.delete(path);
    }
}

function applyOp(state, [kind, first, second]) {
    if (kind === "change") applyChange(state, first);
    else if (kind === "kept") pushKept(state, first);
    else if (kind === "card" && first instanceof Uint8Array) state.card = first;
    else if (kind === "settings" && first === null) state.settings = second;
    else if (kind === "settings") state.titleSettings[first] = second;
    else throw new Error("Invalid storage log record");
}

export function encodeFrame(sequence, value) {
    const blobs = [];
    let blobSize = 0;
    const text = encoder.encode(JSON.stringify(value, (key, item) => {
        if (!(item instanceof Uint8Array)) return item;
        blobs.push(item);
        blobSize += item.length;
        return { [bytesKey]: [blobSize - item.length, item.length] };
    }));
    const size = 4 + text.length + blobSize;
    if (frameHeader + size > maxSlotBytes) throw new Error("Storage is larger than 512 MiB");
    const bytes = new Uint8Array(frameHeader + size);
    const view = new DataView(bytes.buffer);
    view.setUint32(frameHeader, text.length);
    bytes.set(text, frameHeader + 4);
    let at = frameHeader + 4 + text.length;
    for (const blob of blobs) {
        bytes.set(blob, at);
        at += blob.length;
    }
    view.setUint32(0, frameMagic);
    view.setUint32(4, sequence);
    view.setUint32(8, size);
    view.setUint32(12, checksum(bytes.subarray(frameHeader)) ^ sequence ^ size);
    return bytes;
}

// The frame at `at`, or undefined where none is whole.
function readFrame(bytes, at) {
    if (bytes.length - at < frameHeader + 4) return undefined;
    const view = new DataView(bytes.buffer, bytes.byteOffset + at);
    const sequence = view.getUint32(4);
    const size = view.getUint32(8);
    if (view.getUint32(0) !== frameMagic || size < 4 || size > bytes.length - at - frameHeader) return undefined;
    const payload = bytes.subarray(at + frameHeader, at + frameHeader + size);
    if (view.getUint32(12) !== (checksum(payload) ^ sequence ^ size) >>> 0) return undefined;
    const length = view.getUint32(frameHeader);
    if (length > size - 4) return undefined;
    const data = payload.subarray(4 + length);
    let used = 0;
    const value = JSON.parse(decoder.decode(payload.subarray(4, 4 + length)), (key, item) => {
        const range = item && typeof item === "object" ? item[bytesKey] : undefined;
        if (!range) return item;
        const [start, count] = range;
        // Each byte belongs to one file, so that a small record cannot fill the memory.
        if (!(start >= 0 && count >= 0 && start + count <= data.length && (used += count) <= data.length)) {
            throw new Error("Invalid storage record");
        }
        return data.slice(start, start + count);
    });
    return { sequence, value, end: at + frameHeader + size };
}

const object = value => value && typeof value === "object" && !Array.isArray(value) && !(value instanceof Uint8Array);

function loadState(scope, { scope: saved, settings, titleSettings = {}, wii, kept = [], card }) {
    if (saved !== scope) throw new Error("Storage archive belongs to a different disc build");
    if (!object(settings) || !object(titleSettings) || !Object.values(titleSettings).every(object) || !Array.isArray(wii) || !Array.isArray(kept)
        || !(card instanceof Uint8Array)) {
        throw new Error("Invalid settings or Wii storage in archive");
    }
    const state = { settings, titleSettings, wii: new Map(), card, kept: [] };
    applyChanges(state, wii);
    state.kept = kept.map(copy => ({
        ...copy, contents: copy.path === "memory-card" ? Uint8Array.from(copy.contents) : compact(copy.contents),
    }));
    return state;
}

/** The whole state as one frame: a slot file's start, and what Export gives. */
export function encodeSnapshot(scope, state, sequence) {
    const { settings, titleSettings, kept, card } = state;
    return encodeFrame(sequence, { scope, settings, titleSettings, wii: [...state.wii.values()], kept, card });
}

function decodeOld(scope, bytes) {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const generation = view.getUint32(8);
    const size = view.getUint32(12);
    if (view.getUint32(4) !== 1 || size > bytes.length - oldHeader
        || view.getUint32(16) !== (checksum(bytes.subarray(oldHeader)) ^ generation ^ size) >>> 0) {
        throw new Error("Invalid or incomplete storage archive");
    }
    const record = JSON.parse(decoder.decode(bytes.subarray(oldHeader, oldHeader + size)));
    const state = loadState(scope, { ...record, card: bytes.slice(oldHeader + size) });
    return { state, generation, sequence: generation, end: bytes.length, snapshotEnd: bytes.length, old: true };
}

/**
 * A slot file or an exported archive. `generation` orders the slots, `sequence` is the last
 * frame's, `end` is where the next frame goes.
 */
export function decodeStorage(scope, bytes) {
    if (bytes.length < oldHeader || bytes.length > maxSlotBytes) throw new Error("Invalid storage archive size");
    if (new DataView(bytes.buffer, bytes.byteOffset).getUint32(0) === oldMagic) return decodeOld(scope, bytes);
    const first = readFrame(bytes, 0);
    if (!first) throw new Error("Invalid or incomplete storage archive");
    const state = loadState(scope, first.value);
    let { sequence, end } = first;
    for (;;) {
        let frame;
        try { frame = readFrame(bytes, end); } catch { break; }
        if (!frame || frame.sequence !== sequence + 1 || !Array.isArray(frame.value?.ops)) break;
        for (const op of frame.value.ops) applyOp(state, op);
        ({ sequence, end } = frame);
    }
    return { state, generation: first.sequence, sequence, end, snapshotEnd: first.end, old: false };
}

// Site-wide storage for Options → Data management. Export a single complete snapshot per
// title. Older site exports with both slots remain readable.

function toBase64(bytes) {
    const parts = [];
    for (let i = 0; i < bytes.length; i += 0x6000) parts.push(btoa(String.fromCharCode(...bytes.subarray(i, i + 0x6000))));
    return parts.join("");
}
function fromBase64(text) {
    const decoded = atob(text);
    const bytes = new Uint8Array(decoded.length);
    for (let i = 0; i < decoded.length; i++) bytes[i] = decoded.charCodeAt(i);
    return bytes;
}
const isScope = name => /^[\w.-]+$/.test(name) && !/^\.+$/.test(name) && name !== "rewiind-games";

export async function collectSite(root) {
    const scopes = Object.create(null);
    for await (const [name, handle] of root.entries()) {
        if (handle.kind !== "directory" || !isScope(name)) continue;
        const slots = [];
        for (const [index, slot] of slotNames.entries()) {
            let file;
            try {
                file = await handle.getFileHandle(slot);
            } catch (error) {
                if (error.name === "NotFoundError") continue;
                throw error;
            }
            const blob = await file.getFile();
            if (blob.size) slots[index] = new Uint8Array(await blob.arrayBuffer());
        }
        if (!slots.length) continue;
        const found = newest(name, slots);
        if (!found) throw new Error(`Could not read the saves for ${name}. No backup was made.`);
        const bytes = encodeSnapshot(name, found.state, found.sequence);
        scopes[name] = { [slotNames[0]]: toBase64(bytes) };
    }
    return scopes;
}

function newest(scope, slots) {
    let best;
    for (const [index, bytes] of slots.entries()) {
        if (!bytes?.length) continue;
        try {
            const found = decodeStorage(scope, bytes);
            if (!best || found.generation > best.generation) best = { ...found, index };
        } catch { /* the other slot may do */ }
    }
    return best;
}

// FileSystemWritableFileStream replaces its target only on close. Keep all the streams
// staged until every title has room. If closing one fails, the original active slots remain.
async function stage(handle, bytes) {
    const writable = await handle.createWritable();
    try {
        await writable.write(bytes);
        return writable;
    } catch (error) {
        await writable.abort().catch(() => {});
        throw error;
    }
}

/** Validate the whole import, then write to each title's inactive slot. */
export async function restoreSite(root, scopes) {
    if (!object(scopes)) throw new Error("This isn't a ReWiind site storage file.");
    const imported = [];
    for (const [name, files] of Object.entries(scopes)) {
        if (name === "rewiind-games") continue;
        let found;
        try {
            if (!isScope(name) || !object(files)) throw new Error();
            found = newest(name, slotNames.map(slot => typeof files[slot] === "string" ? fromBase64(files[slot]) : undefined));
        } catch { /* reported below */ }
        if (!found) throw new Error(`The site storage file has a damaged record (${name}). Nothing was changed.`);
        imported.push([name, found]);
    }
    const pending = [];
    try {
        for (const [name, found] of imported) {
            const dir = await root.getDirectoryHandle(name, { create: true });
            const handles = [], slots = [];
            for (const slot of slotNames) {
                const handle = await dir.getFileHandle(slot, { create: true });
                handles.push(handle);
                slots.push(new Uint8Array(await (await handle.getFile()).arrayBuffer()));
            }
            const current = newest(name, slots);
            const target = current ? 1 - current.index : 1;
            const sequence = Math.max(current?.sequence ?? 0, found.sequence) + 1;
            const bytes = encodeSnapshot(name, found.state, sequence);
            const writable = await stage(handles[target], bytes);
            pending.push({ dir, target, writable, previous: slots[target], handle: handles[target] });
        }
        for (const entry of pending) {
            await entry.writable.close();
            entry.closed = true;
        }
    } catch (error) {
        for (const entry of pending) if (!entry.closed) await entry.writable.abort().catch(() => {});
        let incomplete = false;
        for (const { closed, dir, target, handle, previous } of pending) {
            if (!closed) continue;
            try {
                await (await stage(handle, previous)).close();
            } catch {
                // Removing only the newly imported slot makes the previous active one current again.
                try { await dir.removeEntry(slotNames[target]); } catch { incomplete = true; }
            }
        }
        if (incomplete) throw new Error(`Only part of the backup was restored. Check your saves. ${error.message}`);
        throw error;
    }
    return imported.length;
}
