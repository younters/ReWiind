// The served disc's blocks in the browser, after the native player's cache (crates/disc/src/cache.rs):
// blocks of 128 KiB, the last used ones kept, and some read ahead: 1 MiB in a sequential read and
// 256 KiB after a jump. That is less than the native player's 4 MiB, since each block here is a
// request of its own. With answers 30 ms late, 4 MiB made the game wait more often than 1 MiB and
// read almost twice as much. A read waits only for the block it needs. Only host time changes: the
// bytes are those of a direct read.
//
// The machine worker alone decides which slot holds which block. It marks a slot LOADING before
// it asks disc-reader.mjs to fill it and takes no slot back that is LOADING; the reader alone ends
// that state. So neither side touches a slot's bytes while the other may.
export const BLOCK = 128 * 1024;
export const LOADING = 0, READY = 1, FAILED = -1;
const SLOTS = 128;
const AHEAD = 8;
const AHEAD_AFTER_JUMP = 2;
// Blocks on their way at most, so that a needed block always finds a slot.
const MOST_LOADING = 64;
const MESSAGE = 1024;
// A wait this long is worth a word to the player.
export const SLOW_MS = 5_000;
// The reader gives up by itself well before this. It is for a reader that no longer runs.
const LOST_MS = 180_000;

// The shared buffer: the slots' states, the length of an error message, the message, the blocks.
export function views(buffer) {
    const messageAt = 4 * (SLOTS + 1);
    return {
        states: new Int32Array(buffer, 0, SLOTS),
        messageLength: new Int32Array(buffer, 4 * SLOTS, 1),
        message: new Uint8Array(buffer, messageAt, MESSAGE),
        blocks: new Uint8Array(buffer, messageAt + MESSAGE),
    };
}

export class DiscCache {
    // `post` sends a message to disc-reader.mjs; `waiting` hears true when the game waits long
    // for the disc and false when that is over.
    constructor(disc, post, waiting, { slowMs = SLOW_MS } = {}) {
        this.length = disc.length;
        this.count = Math.ceil(disc.length / BLOCK);
        this.post = post;
        this.waiting = waiting;
        this.slowMs = slowMs;
        const slots = Math.min(SLOTS, this.count);
        const buffer = new SharedArrayBuffer(4 * (SLOTS + 1) + MESSAGE + slots * BLOCK);
        this.views = views(buffer);
        // Block to slot, the least recently used first.
        this.slots = new Map();
        this.free = Array.from({ length: slots }, (_, slot) => slots - 1 - slot);
        this.last = undefined;
        this.stats = { discBlockHits: 0, discRequests: 0, discBytes: 0, discWaits: 0, discWaitMs: 0 };
        post({ disc, buffer });
    }

    // Asks for the first block without waiting. The reader answers this one with a message, since
    // the machine worker must not block before the machine runs.
    start() {
        this.post({ need: { ...this.claim(0), tell: true } });
    }

    state(slot) {
        return Atomics.load(this.views.states, slot);
    }

    // Gives `index` a slot and marks it LOADING. None is free only while MOST_LOADING is not kept.
    claim(index) {
        let slot = this.slots.get(index);
        if (slot === undefined) slot = this.free.pop();
        if (slot === undefined) {
            for (const [old, candidate] of this.slots) {
                if (old === this.last || this.state(candidate) === LOADING) continue;
                slot = candidate;
                this.slots.delete(old);
                break;
            }
        }
        this.slots.delete(index);
        this.slots.set(index, slot);
        Atomics.store(this.views.states, slot, LOADING);
        this.stats.discRequests++;
        this.stats.discBytes += this.size(index);
        return { slot, index };
    }

    size(index) {
        return Math.min(BLOCK, this.length - index * BLOCK);
    }

    readAhead(index) {
        const wanted = [];
        let loading = 0;
        for (const slot of this.slots.values()) loading += this.state(slot) === LOADING;
        const sequential = index === 0 || this.slots.has(index - 1);
        const end = Math.min(index + (sequential ? AHEAD : AHEAD_AFTER_JUMP), this.count - 1);
        for (let next = index + 1; next <= end && loading < MOST_LOADING; next++) {
            const slot = this.slots.get(next);
            if (slot !== undefined && this.state(slot) !== FAILED) continue;
            wanted.push(this.claim(next));
            loading++;
        }
        if (wanted.length) this.post({ ahead: wanted });
    }

    // The slot that holds block `index`, after waiting for it if need be.
    need(index) {
        if (index === this.last) return this.slots.get(index);
        let slot = this.slots.get(index);
        if (slot === undefined || this.state(slot) !== READY) {
            const began = performance.now();
            const told = { slow: false };
            try {
                if (slot !== undefined && this.state(slot) === LOADING) {
                    this.post({ now: slot });
                    this.wait(slot, began, told);
                }
                // A block read ahead gets one try. Only this read may fail the game.
                if (slot === undefined || this.state(slot) === FAILED) {
                    const job = this.claim(index);
                    slot = job.slot;
                    this.post({ need: job });
                    this.wait(slot, began, told);
                    if (this.state(slot) === FAILED) throw new Error(this.message());
                }
            } finally {
                if (told.slow) this.waiting(false);
                this.stats.discWaits++;
                this.stats.discWaitMs += performance.now() - began;
            }
        }
        this.slots.delete(index);
        this.slots.set(index, slot);
        this.last = index;
        this.readAhead(index);
        return slot;
    }

    wait(slot, began, told) {
        while (Atomics.wait(this.views.states, slot, LOADING, 1_000) === "timed-out") {
            const waited = performance.now() - began;
            if (!told.slow && waited > this.slowMs) {
                told.slow = true;
                this.waiting(true);
            }
            if (waited > LOST_MS) throw new Error("Its reader stopped.");
        }
    }

    message() {
        // The decoder does not take shared memory.
        const length = Atomics.load(this.views.messageLength, 0);
        return new TextDecoder().decode(this.views.message.slice(0, length));
    }

    read(offset, output) {
        if (offset + output.length > this.length) return false;
        while (output.length) {
            const index = Math.floor(offset / BLOCK);
            const from = offset - index * BLOCK;
            const count = Math.min(output.length, this.size(index) - from);
            if (index === this.last) this.stats.discBlockHits++;
            const at = this.need(index) * BLOCK + from;
            output.set(this.views.blocks.subarray(at, at + count));
            offset += count;
            output = output.subarray(count);
        }
        return true;
    }
}
