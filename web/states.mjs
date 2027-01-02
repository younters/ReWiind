// Save-state files (spec 06e section 3): `<name>.ppstate` in the game's folder under `states`. An
// empty file is no state (the resume file stays open for a synchronous write on leaving).
//
// A state is never written over itself. It alternates between `<name>.ppstate` and
// `<name>.b.ppstate`, and a new one ends in a trailer written after the rest is flushed: its
// generation, its length and a mark. The newest complete file is the state. A `<name>.ppstate`
// without a trailer is from before this and is the oldest.

// How many kept places stay.
const PLACES = 2;
// `.c` places end in a trailer. Those without it are older.
const PLACE = /^kept-(\d+)(\.c)?\.ppstate$/;

const MARK = new TextEncoder().encode("RWSTATE1");
const TRAILER = 16 + MARK.length;

/** The generation in the last bytes of a file of `size` bytes, or undefined for no whole trailer. */
function generationOf(tail, size) {
    if (tail.length !== TRAILER || !MARK.every((byte, i) => tail[16 + i] === byte)) return undefined;
    const view = new DataView(tail.buffer, tail.byteOffset);
    return view.getFloat64(8) === size - TRAILER ? view.getFloat64(0) : undefined;
}

/** What a file holds: `{ generation, length }`. `legacy` files need no trailer. */
function contents(tail, size, legacy) {
    if (!size) return undefined;
    const generation = generationOf(tail, size);
    if (generation !== undefined) return { generation, length: size - TRAILER };
    return legacy ? { generation: 0, length: size } : undefined;
}

async function inspect(file, legacy) {
    const tail = new Uint8Array(await file.slice(Math.max(0, file.size - TRAILER)).arrayBuffer());
    return contents(tail, file.size, legacy);
}

function inspectOpen(handle, legacy) {
    const size = handle.getSize();
    const tail = new Uint8Array(Math.min(size, TRAILER));
    if (handle.read(tail, { at: size - tail.length }) !== tail.length) throw new Error("Could not read the save state");
    return contents(tail, size, legacy);
}

/** Which of a state's two files is current, or -1. */
const newest = found => found[1] && !(found[0]?.generation >= found[1].generation) ? 1 : found[0] ? 0 : -1;

// More than a state needs. Those of Wii games have about 60 MB.
const STATE_ROOM = 160e6;

/** Whether there is so much space that room for a state takes none from the saves. */
async function isAmple() {
    try {
        const { quota, usage } = await navigator.storage.estimate();
        return quota - usage > 4 * STATE_ROOM;
    } catch {
        return false;
    }
}

const stateFiles = name => [`${name}.ppstate`, `${name}.b.ppstate`];

async function find(folder, name) {
    try {
        return await folder.getFileHandle(name);
    } catch (error) {
        if (error.name === "NotFoundError") return undefined;
        throw error;
    }
}

/** A state's two files and the current one. */
async function lookUp(folder, name) {
    const handles = [], files = [], found = [];
    for (const [i, file] of stateFiles(name).entries()) {
        handles[i] = await find(folder, file);
        files[i] = await handles[i]?.getFile();
        found[i] = files[i] && await inspect(files[i], i === 0);
    }
    return { handles, files, found, current: newest(found) };
}

function writeBytes(handle, bytes, at) {
    for (let offset = 0; offset < bytes.length;) {
        const count = handle.write(bytes.subarray(offset), { at: at + offset });
        if (count <= 0) throw new Error("Could not write the save state");
        offset += count;
    }
}

/** Writes a state into a file that is not the current one, and commits it. */
function writeCommitted(handle, bytes, generation) {
    const trailer = new Uint8Array(TRAILER);
    const view = new DataView(trailer.buffer);
    view.setFloat64(0, generation);
    view.setFloat64(8, bytes.length);
    trailer.set(MARK, 16);
    handle.truncate(0);
    try {
        writeBytes(handle, bytes, 0);
        handle.flush();
        writeBytes(handle, trailer, bytes.length);
        handle.flush();
    } catch (error) {
        try { handle.truncate(0); } catch { /* keep the original error */ }
        throw error;
    }
}

const nextGeneration = found => Math.max(Date.now(), (found?.generation ?? 0) + 1);

// What the browsers call a file that another page has open. Safari's name can also mean something else, which waiting doesn't cure.
const HELD = ["NoModificationAllowedError", "InvalidStateError"];

// After a reload in Chrome, the worker of the page before can hold its files a little longer.
// Another tab with the game holds them until it closes, so this gives up after some seconds.
export async function openAlone(file) {
    for (let left = 100; ; left--) {
        try {
            return await file.createSyncAccessHandle();
        } catch (error) {
            if (!HELD.includes(error.name) || !left) throw error;
            await new Promise(resolve => setTimeout(resolve, 50));
        }
    }
}

const WEBKIT = /AppleWebKit(?!.*Chrom)/;

/**
 * In Safari a write that needs more room than its file ever had since it was opened waits for the page. A page that closes waits for
 * its worker, so what is written then needs its room earlier. The file keeps its contents.
 */
export function reserve(handle, size) {
    const now = handle.getSize();
    if (size <= now || !WEBKIT.test(navigator.userAgent)) return;
    try {
        handle.truncate(size);
    } catch { /* the disk is nearly full */ } finally {
        handle.truncate(now);
    }
}

async function withHandle(folder, name, use) {
    const handle = await openAlone(await folder.getFileHandle(name, { create: true }));
    try { return use(handle); } finally { handle.close(); }
}

/** Writes a file that did not hold anything, and leaves none behind when that fails. */
async function writeNew(folder, name, write) {
    try {
        await withHandle(folder, name, write);
    } catch (error) {
        await folder.removeEntry(name).catch(() => { /* keep the original error */ });
        throw error;
    }
}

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
    const list = async () => placesIn(await names());
    // The places that are whole, oldest first.
    const whole = async () => {
        const found = [];
        for (const place of await list()) {
            const data = await blob(place.name);
            if (data) found.push({ ...place, data });
        }
        return found;
    };
    const bytesOf = async data => new Uint8Array(await data.arrayBuffer());
    return {
        /** The newest place: its bytes, or undefined. */
        async readPlace() {
            const place = (await whole()).at(-1);
            return place && bytesOf(place.data);
        },
        /**
         * Keeps a resume state under a name nothing writes over, and only the newest ones.
         * Those of the format before version 8 stay. Whether it is a state at all.
         */
        async keepPlace(bytes) {
            if (!await peekState(new Blob([bytes]))) return false;
            const before = await whole();
            const last = before.at(-1);
            if (last?.data.size === bytes.length) {
                const kept = await bytesOf(last.data);
                if (kept.every((byte, i) => byte === bytes[i])) return true;
            }
            const time = Math.max(Date.now(), ((await list()).at(-1)?.time ?? 0) + 1);
            await write(`kept-${time}.c.ppstate`, bytes);
            const compact = [];
            for (const place of before) {
                if ((await peekState(place.data))?.version >= 8) compact.push(place);
            }
            for (const place of compact.slice(0, Math.max(0, compact.length - (PLACES - 1)))) await remove(place.name);
            return true;
        },
    };
}

const placesIn = names => names
    .map(name => ({ name, time: Number(PLACE.exec(name)?.[1] ?? NaN) }))
    .filter(place => !Number.isNaN(place.time))
    .sort((a, b) => a.time - b.time);

/** A kept place's state, without its trailer, or undefined when it is not whole. */
async function placeBlob(handle, name) {
    const file = await handle.getFile();
    const found = await inspect(file, !PLACE.exec(name)[2]);
    return found && file.slice(0, found.length);
}

/** Whether the newest kept place of a build's game under `scope` is one of that game. */
export async function hasKeptPlace(scope, build) {
    try {
        const root = await navigator.storage.getDirectory();
        const states = await (await root.getDirectoryHandle(scope)).getDirectoryHandle("states");
        const folder = await states.getDirectoryHandle(gameFolder(build));
        const handles = new Map();
        for await (const [name, handle] of folder.entries()) handles.set(name, handle);
        for (const { name } of placesIn([...handles.keys()]).reverse()) {
            const data = await placeBlob(handles.get(name), name);
            if (data) return ofGame(await peekState(data), build);
        }
        return false;
    } catch {
        return false;
    }
}

export function memoryStates() {
    const files = new Map(), pictures = new Map();
    const file = name => name.replace(/\.ppstate$/, "");
    let generation = 0, attempted;
    const put = (name, bytes) => files.set(name, { bytes: bytes.slice(), time: Date.now(), id: ++generation });
    return {
        async markResume(id) { attempted = id; },
        async resumeAttempted(id) { return attempted === id; },
        ...places({
            names: async () => [...files.keys()].map(name => `${name}.ppstate`),
            blob: async name => new Blob([files.get(file(name)).bytes]),
            write: async (name, bytes) => put(file(name), bytes),
            remove: async name => files.delete(file(name)),
        }),
        async writePicture(slot, time, bytes) { pictures.set(slot, { bytes: bytes.slice(), time }); },
        async readPicture(slot, time) {
            const picture = pictures.get(slot);
            return picture?.time === time ? picture.bytes : null;
        },
        async writeState(name, bytes) { put(name, bytes); },
        async readState(name) { const file = files.get(name); return file?.bytes.length ? file : undefined; },
        async removeState(name) { files.delete(name); pictures.delete(Number(name.slice(5))); },
        async stateTimes(count) {
            return Array.from({ length: count }, (_, i) => files.get(`slot-${i + 1}`)?.time ?? null);
        },
        async stateWriter(name) {
            return { write: bytes => put(name, bytes), close() {} };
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
        const there = await find(folder, own);
        if (there) {
            // A copy that was cut off is made again.
            if (await find(folder, own.replace(/\.ppstate$/, ".b.ppstate"))) continue;
            if (!await isCutOff(await there.getFile(), file)) continue;
            await folder.removeEntry(own);
        }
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

async function isCutOff(part, whole) {
    if (part.size >= whole.size) return false;
    const [a, b] = await Promise.all([part, whole.slice(0, part.size)].map(async blob => new Uint8Array(await blob.arrayBuffer())));
    return a.every((byte, i) => byte === b[i]);
}

async function copy(file, folder, name) {
    const bytes = new Uint8Array(await file.arrayBuffer());
    await writeNew(folder, name, handle => writeAll(handle, bytes));
}

function writeAll(handle, bytes) {
    writeBytes(handle, bytes, 0);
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
            blob: async name => placeBlob(await own.getFileHandle(name), name),
            write: (name, bytes) => writeNew(own, name, handle => writeCommitted(handle, bytes, Date.now())),
            remove: name => own.removeEntry(name),
        }),
        async writePicture(slot, time, bytes) {
            await removePictures(slot);
            await writeNew(own, `slot-${slot}-${time}.png`, handle => writeAll(handle, bytes));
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
            const { found, current } = await lookUp(own, name);
            await withHandle(own, stateFiles(name)[current === 1 ? 0 : 1],
                handle => writeCommitted(handle, bytes, nextGeneration(found[current])));
        },
        async readState(name) {
            // A read error must not be mistaken for an empty slot or a fresh start.
            const { files, found, current } = await lookUp(own, name);
            if (current < 0) return undefined;
            const file = files[current], { generation, length } = found[current];
            return {
                bytes: new Uint8Array(await file.slice(0, length).arrayBuffer()),
                time: file.lastModified,
                // Which state this is, across launches.
                id: generation || file.lastModified,
            };
        },
        // The resume state handed to a game: one that is still the current state at the next
        // launch was not followed by a newer one, and is not loaded on its own again.
        async markResume(id) {
            await withHandle(own, "resume.attempt", handle => writeAll(handle, new TextEncoder().encode(String(id))));
        },
        async resumeAttempted(id) {
            const file = await find(own, "resume.attempt");
            return !!file && await (await file.getFile()).text() === String(id);
        },
        async removeState(name) {
            try {
                // The current file last, so that an older state never comes back.
                const { handles, current } = await lookUp(own, name);
                for (const i of current === 0 ? [1, 0] : [0, 1]) {
                    if (handles[i]) await own.removeEntry(stateFiles(name)[i]);
                }
            } catch { return; }
            const slot = /^slot-(\d+)$/.exec(name)?.[1];
            if (slot) await removePictures(slot).catch(() => { /* none */ });
        },
        async stateTimes(count) {
            const times = [];
            for (let slot = 1; slot <= count; slot++) {
                try {
                    const { files, current } = await lookUp(own, `slot-${slot}`);
                    times.push(current < 0 ? null : files[current].lastModified);
                } catch {
                    times.push(null);
                }
            }
            return times;
        },
        // Open files for a synchronous write while the page is closing. Writing nothing
        // leaves no state.
        async stateWriter(name) {
            const handles = [];
            const look = () => handles.map((handle, i) => inspectOpen(handle, i === 0));
            const target = found => handles[newest(found) === 1 ? 0 : 1];
            const close = () => { for (const handle of handles) handle.close(); };
            try {
                for (const file of stateFiles(name)) {
                    handles.push(await openAlone(await own.getFileHandle(file, { create: true })));
                }
            } catch (error) {
                close();
                throw error;
            }
            const ample = await isAmple();
            // Never in the current file, and in one that is no state without its trailer if there is none.
            const makeRoom = found => { if (ample) reserve(target(found), STATE_ROOM); };
            makeRoom(look());
            const write = bytes => {
                const found = look();
                const current = newest(found);
                if (!bytes.length) {
                    for (const i of current === 0 ? [1, 0] : [0, 1]) {
                        handles[i].truncate(0);
                        handles[i].flush();
                    }
                    makeRoom([]);
                    return;
                }
                writeCommitted(target(found), bytes, nextGeneration(found[current]));
            };
            return { write, close };
        },
    };
}
