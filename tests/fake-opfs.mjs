// An in-memory origin private file system for Node tests. `file.fail` injects the errors a full
// or failing disk gives: { write: bytesStillAccepted, truncate: true, flush: flushesStillGood,
// grow: true }.

const quota = () => new DOMException("No space left", "QuotaExceededError");
const missing = () => new DOMException("missing", "NotFoundError");
let clock = 1_000;

export class FakeFile {
    kind = "file";
    data = new Uint8Array();
    time = ++clock;
    locked = false;
    written = 0;
    // The largest size that it was asked to have.
    most = 0;
    fail = {};
    constructor(name) { this.name = name; }
    async getFile() { return new File([this.data.slice()], this.name, { lastModified: this.time }); }
    // Asynchronous writes from the library page publish their bytes on close.
    async createWritable() {
        if (this.locked) throw new DOMException("locked", "NoModificationAllowedError");
        let staged = new Uint8Array();
        return {
            write: async bytes => {
                if (this.fail.writable) {
                    this.fail.writable--;
                    throw quota();
                }
                staged = bytes.slice();
            },
            close: async () => {
                if (this.fail.close) throw new Error("close failed");
                this.data = staged;
                this.time = ++clock;
            },
            abort: async () => {},
        };
    }
    async createSyncAccessHandle() {
        if (this.locked) throw new DOMException("locked", "NoModificationAllowedError");
        this.locked = true;
        const file = this;
        // The most bytes that the file had since it was opened. In Safari more need the page (`pageBusy`).
        let room = file.data.length;
        const resize = size => {
            if (size === file.data.length) return;
            if (size > room) {
                if (file.fail.grow) throw quota();
                if (file.pageBusy) throw new Error("this waits for the page");
                room = size;
            }
            const next = new Uint8Array(size);
            next.set(file.data.subarray(0, size));
            file.data = next;
            file.time = ++clock;
        };
        return {
            getSize: () => file.data.length,
            read(buffer, { at }) {
                const part = file.data.subarray(at, at + buffer.length);
                buffer.set(part);
                return part.length;
            },
            write(bytes, { at }) {
                if (file.fail.write === 0) throw quota();
                const count = Math.min(bytes.length, file.fail.write ?? bytes.length);
                if (file.fail.write !== undefined) file.fail.write -= count;
                file.written += count;
                if (at + count > file.data.length) resize(at + count);
                file.data.set(bytes.subarray(0, count), at);
                file.time = ++clock;
                return count;
            },
            truncate(size) {
                file.most = Math.max(file.most, size);
                if (file.fail.truncate) throw quota();
                resize(size);
            },
            flush() {
                if (file.fail.flush === 0) throw quota();
                if (file.fail.flush !== undefined) file.fail.flush--;
            },
            close() { file.locked = false; },
        };
    }
}

export class FakeFolder {
    kind = "directory";
    children = new Map();
    /** Names that cannot be created, as with no space left. */
    full = () => false;
    async child(name, Kind, create) {
        if (!this.children.has(name)) {
            if (!create) throw missing();
            if (this.full(name)) throw quota();
            this.children.set(name, new Kind(name));
        }
        return this.children.get(name);
    }
    getDirectoryHandle(name, { create } = {}) { return this.child(name, FakeFolder, create); }
    getFileHandle(name, { create } = {}) { return this.child(name, FakeFile, create); }
    async removeEntry(name) { if (!this.children.delete(name)) throw missing(); }
    async *entries() { yield* [...this.children]; }
    async *keys() { yield* [...this.children.keys()]; }
}

export function installOpfs() {
    const root = new FakeFolder();
    Object.defineProperty(globalThis, "navigator", {
        configurable: true, value: { storage: { getDirectory: async () => root, estimate: async () => ({ quota: 1e10, usage: 0 }) } },
    });
    return root;
}

/** A save-state file as `peekState` reads it, ending in `size` bytes of `fill`. */
export function slotFile(game, fill, size = 64, version = 9) {
    const header = new TextEncoder().encode(JSON.stringify({ game }));
    const bytes = new Uint8Array(12 + header.length + 4 + 8 + size).fill(fill);
    bytes.set(new TextEncoder().encode("PPSLOT\0\0"));
    const view = new DataView(bytes.buffer);
    view.setUint32(8, header.length);
    bytes.set(header, 12);
    view.setUint32(12 + header.length, 0);
    bytes.set(new TextEncoder().encode("PPSTATE"), 16 + header.length);
    bytes[23 + header.length] = version;
    return bytes;
}
