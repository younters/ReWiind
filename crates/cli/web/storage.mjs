import { encoder } from "./machine.mjs";
import { memoryStates, openStates } from "./states.mjs";

const decode = new TextDecoder();
const magic = 0x50525053; // PRPS
const version = 1;
const header = 20;
const maxBytes = 64 * 1024 * 1024;

function checksum(bytes) {
    let hash = 2166136261;
    for (const byte of bytes) hash = Math.imul(hash ^ byte, 16777619);
    return hash >>> 0;
}

function pack(scope, state, generation) {
    const { settings, titleSettings } = state;
    const data = encoder.encode(JSON.stringify({ scope, settings, titleSettings, wii: [...state.wii.values()], kept: state.kept }));
    const bytes = new Uint8Array(header + data.length + state.card.length);
    if (bytes.length > maxBytes) throw new Error("Storage archive exceeds 64 MiB");
    bytes.set(data, header);
    bytes.set(state.card, header + data.length);
    const view = new DataView(bytes.buffer);
    view.setUint32(0, magic);
    view.setUint32(4, version);
    view.setUint32(8, generation);
    view.setUint32(12, data.length);
    view.setUint32(16, checksum(bytes.subarray(header)) ^ generation ^ data.length);
    return bytes;
}

function unpack(scope, bytes) {
    if (bytes.length < header || bytes.length > maxBytes) throw new Error("Invalid storage archive size");
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const generation = view.getUint32(8);
    const size = view.getUint32(12);
    if (view.getUint32(0) !== magic || view.getUint32(4) !== version
        || size > bytes.length - header
        || view.getUint32(16) !== (checksum(bytes.subarray(header)) ^ generation ^ size) >>> 0) {
        throw new Error("Invalid or incomplete storage archive");
    }
    const { scope: savedScope, settings, titleSettings = {}, wii, kept = [] } =
        JSON.parse(decode.decode(bytes.subarray(header, header + size)));
    if (savedScope !== scope) throw new Error("Storage archive belongs to a different disc build");
    const object = value => value && typeof value === "object" && !Array.isArray(value);
    if (!object(settings) || !object(titleSettings) || !Object.values(titleSettings).every(object) || !Array.isArray(wii) || !Array.isArray(kept)) {
        throw new Error("Invalid settings or Wii storage in archive");
    }
    const state = { settings, titleSettings, wii: new Map(), kept, card: bytes.slice(header + size) };
    apply(state, wii);
    return { state, generation };
}

// How many copies of one file stay.
const copies = 3;

// Copies a file that a loaded state's game is about to write over (spec 06e section 6). The
// copies are part of the archive.
function keep(state, path) {
    const contents = path === "memory-card" ? [...state.card] : state.wii.get(path);
    if (!contents) return;
    const earlier = state.kept.filter(copy => copy.path === path);
    const old = new Set(earlier.slice(0, Math.max(0, earlier.length + 1 - copies)));
    state.kept = [...state.kept.filter(copy => !old.has(copy)), { path, time: Date.now(), contents }];
}

function apply(state, changes) {
    for (const change of changes) {
        const [kind, record] = Object.entries(change)[0] ?? [];
        if (kind === "Keep" && typeof record?.path === "string") {
            keep(state, record.path);
            continue;
        }
        if (!["Removed", "Directory", "File", "SparseFile"].includes(kind) || typeof record?.path !== "string") {
            throw new Error("Invalid Wii storage change");
        }
        if (kind === "Removed") {
            for (const path of state.wii.keys()) {
                if (path === record.path || path.startsWith(record.path + "/")) state.wii.delete(path);
            }
        } else {
            state.wii.set(record.path, change);
        }
    }
}

function saveBytes(state, title) {
    if (!title) return state.card.length;
    const directory = `/title/${title.slice(0, 8)}/${title.slice(8)}/data/`;
    let bytes = 0;
    for (const [path, record] of state.wii)
        if (path.startsWith(directory)) bytes += record.File?.contents.length ?? record.SparseFile?.length ?? 0;
    return bytes;
}

export function temporaryStorage() {
    const state = { settings: {}, wii: new Map(), kept: [], card: new Uint8Array() };
    return {
        ...memoryStates(),
        get settings() { return state.settings; },
        get wii() { return encoder.encode(JSON.stringify([...state.wii.values()])); },
        get card() { return state.card; },
        saveBytes: title => saveBytes(state, title),
        change(data) { apply(state, JSON.parse(decode.decode(data))); },
        setCard(data) { state.card = data.slice(); },
        setSettings(settings) { state.settings = settings; },
        saveSettings(settings) { state.settings = settings; },
        commit() {},
    };
}

export async function openStorage(scope, settingsScope, build) {
    const root = await navigator.storage.getDirectory();
    const dir = await root.getDirectoryHandle(scope, { create: true });
    const states = await openStates(dir, build);
    const slots = [];
    let state = { settings: {}, titleSettings: {}, wii: new Map(), kept: [], card: new Uint8Array() };
    let generation = 0;
    let dirty = false;
    let incomplete = false;
    try {
        for (const name of ["storage-a", "storage-b"]) {
            const file = await dir.getFileHandle(name, { create: true });
            const slot = await file.createSyncAccessHandle();
            slots.push(slot);
            const size = slot.getSize();
            if (!size) continue;
            incomplete = true;
            if (size < header || size > maxBytes) continue;
            const bytes = new Uint8Array(size);
            if (slot.read(bytes, { at: 0 }) !== size) continue;
            let archive;
            try {
                archive = unpack(scope, bytes);
            } catch {
                // A partial write leaves the prior slot available.
                continue;
            }
            if (archive.generation > generation) ({ state, generation } = archive);
        }
        if (incomplete && !generation) throw new Error("No complete OPFS storage record");
    } catch (error) {
        for (const slot of slots) slot.close();
        throw error;
    }
    const commit = () => {
        if (!dirty) return;
        const next = generation + 1;
        const bytes = pack(scope, state, next);
        const slot = slots[next % 2];
        for (let offset = 0; offset < bytes.length;) {
            const count = slot.write(bytes.subarray(offset), { at: offset });
            if (count <= 0) throw new Error("Could not write OPFS storage");
            offset += count;
        }
        slot.truncate(bytes.length);
        slot.flush();
        generation = next;
        dirty = false;
    };
    return {
        ...states,
        get settings() { return state.titleSettings[settingsScope] ?? state.settings; },
        get wii() { return encoder.encode(JSON.stringify([...state.wii.values()])); },
        get card() { return state.card; },
        saveBytes: title => saveBytes(state, title),
        change(data) { apply(state, JSON.parse(decode.decode(data))); dirty = true; },
        setCard(data) { state.card = data.slice(); dirty = true; },
        setSettings(settings) {
            if (settingsScope === scope) state.settings = settings;
            else state.titleSettings[settingsScope] = settings;
            dirty = true;
        },
        saveSettings(settings) {
            const previous = state;
            state = settingsScope === scope
                ? { ...state, settings }
                : { ...state, titleSettings: { ...state.titleSettings, [settingsScope]: settings } };
            const pending = dirty;
            dirty = true;
            try {
                commit();
            } catch (error) {
                state = previous;
                dirty = pending;
                // The prior generation is in the other slot. Invalidate this candidate if
                // the write reached its checksum before the failure.
                try { slots[(generation + 1) % 2].truncate(0); } catch { /* keep the original error */ }
                throw error;
            }
        },
        export() { return pack(scope, state, generation); },
        import(bytes) { state = unpack(scope, bytes).state; dirty = true; },
        commit,
        close() { for (const slot of slots) slot.close(); },
    };
}
