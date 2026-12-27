// Save-state files (spec 06e section 3): `<name>.ppstate` in the game's folder under `states`. An
// empty file is no state (the resume file stays open for a synchronous write on leaving).

// How many kept places stay.
const PLACES = 2;
const PLACE = /^kept-(\d+)\.ppstate$/;

/** The folder of a build's game under `states`. */
export function gameFolder(build) {
    const name = build.id.replace(/[^A-Za-z0-9]/g, "_");
    return build.discNumber ? `${name}-${build.discNumber + 1}` : name;
}

/** The game a state file belongs to and its machine-state version, or undefined for no state. */
export async function peekState(blob) {
    const read = async (at, size) => new Uint8Array(await blob.slice(at, at + size).arrayBuffer());
    const word = bytes => new DataView(bytes.buffer).getUint32(0);
    const text = bytes => new TextDecoder().decode(bytes);
    try {
        const start = await read(0, 12);
        if (text(start.subarray(0, 6)) !== "PPSLOT") return undefined;
        const size = new DataView(start.buffer).getUint32(8);
        if (size > 65_536) return undefined;
        const { game } = JSON.parse(text(await read(12, size)));
        const picture = word(await read(12 + size, 4));
        const magic = await read(16 + size + picture, 8);
        if (text(magic.subarray(0, 7)) !== "PPSTATE" || magic.length < 8) return undefined;
        return { game, version: magic[7] };
    } catch {
        return undefined;
    }
}

const ofGame = (state, build) => state?.game?.identifier === build.id && state.game.number === build.discNumber;

/** The kept places a player left behind (section 5), over `states`' plain file calls. */
function places({ names, blob, write, remove }) {
    const list = async () => (await names())
        .map(name => ({ name, time: Number(PLACE.exec(name)?.[1] ?? NaN) }))
        .filter(place => !Number.isNaN(place.time))
        .sort((a, b) => a.time - b.time);
    return {
        /** The newest place: its bytes, or undefined. */
        async readPlace() {
            const place = (await list()).at(-1);
            return place && new Uint8Array(await (await blob(place.name)).arrayBuffer());
        },
        /**
         * Keeps a resume state under a name nothing writes over, and only the newest ones.
         * Those of the format before version 8 stay. Whether it is a state at all.
         */
        async keepPlace(bytes) {
            if (!await peekState(new Blob([bytes]))) return false;
            const before = await list();
            const time = Math.max(Date.now(), (before.at(-1)?.time ?? 0) + 1);
            await write(`kept-${time}.ppstate`, bytes);
            const compact = [];
            for (const place of before) {
                if ((await peekState(await blob(place.name)))?.version >= 8) compact.push(place);
            }
            for (const place of compact.slice(0, Math.max(0, compact.length - (PLACES - 1)))) await remove(place.name);
            return true;
        },
    };
}

/** Whether the newest kept place of a build's game under `scope` is one of that game. */
export async function hasKeptPlace(scope, build) {
    try {
        const root = await navigator.storage.getDirectory();
        const states = await (await root.getDirectoryHandle(scope)).getDirectoryHandle("states");
        const folder = await states.getDirectoryHandle(gameFolder(build));
        let newest, time = -1;
        for await (const [name, handle] of folder.entries()) {
            const kept = Number(PLACE.exec(name)?.[1] ?? -1);
            if (kept > time) [newest, time] = [handle, kept];
        }
        return !!newest && ofGame(await peekState(await newest.getFile()), build);
    } catch {
        return false;
    }
}

export function memoryStates() {
    const files = new Map(), pictures = new Map();
    const file = name => name.replace(/\.ppstate$/, "");
    return {
        ...places({
            names: async () => [...files.keys()].map(name => `${name}.ppstate`),
            blob: async name => new Blob([files.get(file(name)).bytes]),
            write: async (name, bytes) => files.set(file(name), { bytes: bytes.slice(), time: Date.now() }),
            remove: async name => files.delete(file(name)),
        }),
        async writePicture(slot, time, bytes) { pictures.set(slot, { bytes: bytes.slice(), time }); },
        async readPicture(slot, time) {
            const picture = pictures.get(slot);
            return picture?.time === time ? picture.bytes : null;
        },
        async writeState(name, bytes) { files.set(name, { bytes: bytes.slice(), time: Date.now() }); },
        async readState(name) { const file = files.get(name); return file?.bytes.length ? file : undefined; },
        async removeState(name) { files.delete(name); pictures.delete(Number(name.slice(5))); },
        async stateTimes(count) {
            return Array.from({ length: count }, (_, i) => files.get(`slot-${i + 1}`)?.time ?? null);
        },
        async stateWriter(name) {
            return { write: bytes => files.set(name, { bytes: bytes.slice(), time: Date.now() }), close() {} };
        },
    };
}

// Before each game had its own folder, all of them wrote into `states` itself, and the games of a
// Wii site shared it. Each game takes what is its own from there.
async function adopt(shared, folder, build) {
    const found = [];
    for await (const [name, handle] of shared.entries()) {
        if (handle.kind === "file" && name.endsWith(".ppstate")) found.push([name, handle]);
    }
    for (const [name, handle] of found) {
        const file = await handle.getFile();
        if (!ofGame(await peekState(file), build)) continue;
        const own = name === "kept.ppstate" ? `kept-${file.lastModified}.ppstate` : name;
        if (await folder.getFileHandle(own).then(() => true, () => false)) continue;
        const slot = /^slot-(\d+)\.ppstate$/.exec(name)?.[1];
        const old = `slot-${slot}-${file.lastModified}.png`;
        // A moved file keeps its time, which is a slot's date.
        if (handle.move) await handle.move(folder, own);
        else await copy(file, folder, own);
        if (slot) {
            // A picture carries the time of its slot's file.
            const time = (await (await folder.getFileHandle(own)).getFile()).lastModified;
            const picture = await shared.getFileHandle(old).then(handle => handle.getFile(), () => undefined);
            if (picture) {
                await copy(picture, folder, `slot-${slot}-${time}.png`);
                await shared.removeEntry(old);
            }
        }
        if (!handle.move) await shared.removeEntry(name);
    }
}

async function copy(file, folder, name) {
    const bytes = new Uint8Array(await file.arrayBuffer());
    const handle = await (await folder.getFileHandle(name, { create: true })).createSyncAccessHandle();
    try { writeAll(handle, bytes); } finally { handle.close(); }
}

function writeAll(handle, bytes) {
    for (let offset = 0; offset < bytes.length;) {
        const count = handle.write(bytes.subarray(offset), { at: offset });
        if (count <= 0) throw new Error("Could not write the save state");
        offset += count;
    }
    handle.truncate(bytes.length);
    handle.flush();
}

/** The states of a build's game in the storage folder `dir`. */
export async function openStates(dir, build) {
    const shared = await dir.getDirectoryHandle("states", { create: true });
    const own = await shared.getDirectoryHandle(gameFolder(build), { create: true });
    await adopt(shared, own, build).catch(error => console.warn("earlier save states", error));
    // The small picture of a slot's state, `slot-<n>-<the state's time>.png`: one that stayed
    // behind when its state was replaced is not the new state's.
    const removePictures = async slot => {
        for await (const name of own.keys()) {
            if (name.startsWith(`slot-${slot}-`) && name.endsWith(".png")) await own.removeEntry(name);
        }
    };
    return {
        ...places({
            names: async () => {
                const names = [];
                for await (const name of own.keys()) names.push(name);
                return names;
            },
            blob: async name => (await own.getFileHandle(name)).getFile(),
            write: (name, bytes) => copy(new Blob([bytes]), own, name),
            remove: name => own.removeEntry(name),
        }),
        async writePicture(slot, time, bytes) {
            await removePictures(slot);
            const file = await own.getFileHandle(`slot-${slot}-${time}.png`, { create: true });
            const handle = await file.createSyncAccessHandle();
            try { writeAll(handle, bytes); } finally { handle.close(); }
        },
        async readPicture(slot, time) {
            try {
                const file = await (await own.getFileHandle(`slot-${slot}-${time}.png`)).getFile();
                return file.size ? new Uint8Array(await file.arrayBuffer()) : null;
            } catch {
                return null;
            }
        },
        async writeState(name, bytes) {
            const file = await own.getFileHandle(`${name}.ppstate`, { create: true });
            const handle = await file.createSyncAccessHandle();
            try { writeAll(handle, bytes); } finally { handle.close(); }
        },
        async readState(name) {
            try {
                const file = await (await own.getFileHandle(`${name}.ppstate`)).getFile();
                if (!file.size) return undefined;
                return { bytes: new Uint8Array(await file.arrayBuffer()), time: file.lastModified };
            } catch {
                return undefined;
            }
        },
        async removeState(name) {
            try { await own.removeEntry(`${name}.ppstate`); } catch { /* none */ }
            const slot = /^slot-(\d+)$/.exec(name)?.[1];
            if (slot) await removePictures(slot).catch(() => { /* none */ });
        },
        async stateTimes(count) {
            const times = [];
            for (let slot = 1; slot <= count; slot++) {
                try {
                    const file = await (await own.getFileHandle(`slot-${slot}.ppstate`)).getFile();
                    times.push(file.size ? file.lastModified : null);
                } catch {
                    times.push(null);
                }
            }
            return times;
        },
        // An open file for a synchronous write while the page is closing.
        async stateWriter(name) {
            const file = await own.getFileHandle(`${name}.ppstate`, { create: true });
            const handle = await file.createSyncAccessHandle();
            return { write: bytes => writeAll(handle, bytes), close: () => handle.close() };
        },
    };
}
