import { encoder } from "./machine.mjs";
import { memoryStates, openStates } from "./states.mjs";
import {
    applyChanges, changesJson, decodeStorage, emptyState, encodeFrame, encodeSnapshot, maxSlotBytes, packWii, slotNames,
} from "./storage-format.mjs";

// The log of changes is folded into a new snapshot once it outgrows both this and the snapshot.
const logSlack = 4 * 1024 * 1024;

function saveBytes(state, title) {
    if (!title) return state.card.length;
    const directory = `/title/${title.slice(0, 8)}/${title.slice(8)}/data/`;
    let bytes = 0;
    for (const [path, record] of state.wii)
        if (path.startsWith(directory)) bytes += record.File?.contents.length ?? record.SparseFile?.length ?? 0;
    return bytes;
}

const decode = new TextDecoder();
function same(a, b) {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
    return true;
}

// A page without OPFS can still exchange backups when it knows the archive's scope.
export function temporaryStorage(scope, settingsScope = scope) {
    let state = emptyState();
    const setSettings = settings => {
        if (settingsScope === scope) state.settings = settings;
        else state.titleSettings[settingsScope] = settings;
    };
    return {
        ...memoryStates(),
        temporary: true,
        get settings() { return state.titleSettings[settingsScope] ?? state.settings; },
        get wii() { return encoder.encode(changesJson(state.wii.values())); },
        get wiiRecords() { return packWii(state.wii.values()); },
        get card() { return state.card; },
        saveBytes: title => saveBytes(state, title),
        change(data) { applyChanges(state, JSON.parse(decode.decode(data))); },
        setCard(data) { state.card = data.slice(); },
        setSettings,
        saveSettings: setSettings,
        ...(scope && {
            export() { return encodeSnapshot(scope, state, 1); },
            import(bytes) { state = decodeStorage(scope, bytes).state; },
        }),
        commit() {},
    };
}

function write(slot, bytes, at) {
    for (let offset = 0; offset < bytes.length;) {
        const count = slot.write(bytes.subarray(offset), { at: at + offset });
        if (count <= 0) throw new Error("Could not write OPFS storage");
        offset += count;
    }
    slot.truncate(at + bytes.length);
    slot.flush();
}

// After a reload in Chrome, the worker of the page before can hold its files a little longer.
// Another tab with the game holds them until it closes, so this gives up after some seconds.
async function openAlone(file) {
    for (let left = 100; ; left--) {
        try {
            return await file.createSyncAccessHandle();
        } catch (error) {
            if (error.name !== "NoModificationAllowedError" || !left) throw error;
            await new Promise(resolve => setTimeout(resolve, 50));
        }
    }
}

export async function openStorage(scope, settingsScope, build) {
    const root = await navigator.storage.getDirectory();
    const dir = await root.getDirectoryHandle(scope, { create: true });
    const states = await openStates(dir, build);
    const slots = [];
    let state = emptyState();
    // The slot in use, its last frame and where the next goes.
    let active = 0, generation = 0, sequence = 0, end = 0, snapshotEnd = 0;
    // Set until the slot in use is one that changes can be added to.
    let needSnapshot = true;
    let compactAt = 0;
    let incomplete = false;
    // What the next commit writes.
    let ops = [], pendingBytes = 0, cardChanged = false;
    const changedSettings = new Set();
    let dirty = false;
    try {
        for (const [index, name] of slotNames.entries()) {
            const file = await dir.getFileHandle(name, { create: true });
            const slot = await openAlone(file);
            slots.push(slot);
            const size = slot.getSize();
            if (!size) continue;
            incomplete = true;
            if (size > maxSlotBytes) continue;
            const bytes = new Uint8Array(size);
            for (let at = 0; at < size;) {
                const read = slot.read(bytes.subarray(at), { at });
                // A short read isn't evidence that an older generation is current.
                if (!read) throw new Error("Could not read the complete storage record");
                at += read;
            }
            let found;
            try {
                found = decodeStorage(scope, bytes);
            } catch {
                // A partial write leaves the prior slot available.
                continue;
            }
            if (found.generation <= generation) continue;
            ({ state, generation, sequence, end, snapshotEnd } = found);
            active = index;
            needSnapshot = found.old;
        }
        if (incomplete && !generation) throw new Error("No complete OPFS storage record");
    } catch (error) {
        for (const slot of slots) slot.close();
        throw error;
    }
    const written = () => {
        ops = [];
        pendingBytes = 0;
        cardChanged = false;
        changedSettings.clear();
        dirty = false;
    };
    // Writes `next` whole into the slot not in use, which then is the one in use.
    const snapshot = next => {
        const bytes = encodeSnapshot(scope, next, sequence + 1);
        const slot = slots[1 - active];
        try {
            write(slot, bytes, 0);
        } catch (error) {
            // A record that reached the slot whole must not win over the one in use.
            try { slot.truncate(0); } catch { /* keep the original error */ }
            throw error;
        }
        active = 1 - active;
        generation = ++sequence;
        end = snapshotEnd = bytes.length;
        needSnapshot = false;
        compactAt = 0;
    };
    const append = () => {
        const log = [...ops];
        if (cardChanged) log.push(["card", state.card]);
        for (const key of changedSettings) log.push(["settings", key, key === null ? state.settings : state.titleSettings[key]]);
        const frame = encodeFrame(sequence + 1, { ops: log });
        if (end + frame.length > maxSlotBytes) return snapshot(state);
        try {
            write(slots[active], frame, end);
        } catch (error) {
            try { slots[active].truncate(end); } catch { /* keep the original error */ }
            throw error;
        }
        sequence++;
        end += frame.length;
    };
    const commit = () => {
        if (!dirty) return;
        if (needSnapshot) snapshot(state);
        else append();
        written();
        if (end - snapshotEnd <= Math.max(logSlack, snapshotEnd) || end < compactAt) return;
        try {
            snapshot(state);
        } catch (error) {
            // The changes are already durable. Try again after more of them.
            compactAt = end + logSlack;
            console.warn("storage compaction", error);
        }
    };
    const settingsKey = settingsScope === scope ? null : settingsScope;
    const ownSettings = () => settingsKey === null ? state.settings : state.titleSettings[settingsKey];
    const putSettings = settings => {
        if (settingsKey === null) state.settings = settings;
        else if (settings === undefined) delete state.titleSettings[settingsKey];
        else state.titleSettings[settingsKey] = settings;
    };
    const setSettings = settings => {
        putSettings(settings);
        changedSettings.add(settingsKey);
        dirty = true;
    };
    return {
        ...states,
        get settings() { return state.titleSettings[settingsScope] ?? state.settings; },
        get wii() { return encoder.encode(changesJson(state.wii.values())); },
        get wiiRecords() { return packWii(state.wii.values()); },
        get card() { return state.card; },
        saveBytes: title => saveBytes(state, title),
        change(data) {
            // Bound the history of repeated writes while a storage error lasts.
            // The in-memory state already holds the latest contents of every file.
            if (pendingBytes > logSlack) {
                needSnapshot = true;
                ops = [];
            }
            applyChanges(state, JSON.parse(decode.decode(data)), needSnapshot ? [] : ops);
            pendingBytes += data.length;
            dirty = true;
        },
        setCard(data) {
            if (same(state.card, data)) return;
            state.card = data.slice();
            cardChanged = dirty = true;
        },
        setSettings,
        saveSettings(settings) {
            const previous = ownSettings();
            const changed = changedSettings.has(settingsKey), pending = dirty;
            setSettings(settings);
            try {
                commit();
            } catch (error) {
                putSettings(previous);
                if (!changed) changedSettings.delete(settingsKey);
                dirty = pending;
                throw error;
            }
        },
        export() { return encodeSnapshot(scope, state, Math.max(sequence, 1)); },
        // Replaces everything at once: a failed write leaves what was there.
        import(bytes) {
            const next = decodeStorage(scope, bytes).state;
            snapshot(next);
            state = next;
            written();
        },
        commit,
        close() { for (const slot of slots) slot.close(); },
    };
}
