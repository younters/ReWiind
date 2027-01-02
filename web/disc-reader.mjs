import { BLOCK, FAILED, READY, views } from "./disc-cache.mjs";
import { readDisc } from "./disc-range.mjs";

// Fills the slots that DiscCache (disc-cache.mjs) asks for. A needed block starts at once and is
// asked for again until readDisc gives up. Blocks read ahead go two at a time with one try each;
// when one fails nobody hears of it, and the game asks for it if it needs it.
const AT_ONCE = 2;
let disc, shared;
let running = 0;
const queue = [];

async function fill({ slot, index }, patience) {
    const start = index * BLOCK;
    const count = Math.min(BLOCK, disc.length - start);
    let message;
    try {
        const bytes = await readDisc(disc, start, start + count - 1, patience);
        shared.blocks.set(bytes, slot * BLOCK);
    } catch (error) {
        message = String(error?.message ?? error);
    }
    return message;
}

function finish(slot, state) {
    Atomics.store(shared.states, slot, state);
    Atomics.notify(shared.states, slot);
}

async function ahead(job) {
    running++;
    finish(job.slot, await fill(job, { totalMs: 0 }) === undefined ? READY : FAILED);
    running--;
    pump();
}

function pump() {
    while (running < AT_ONCE && queue.length) ahead(queue.shift());
}

async function need(job) {
    const message = await fill(job);
    if (message !== undefined) {
        const text = new TextEncoder().encode(message).subarray(0, shared.message.length);
        shared.message.set(text);
        Atomics.store(shared.messageLength, 0, text.length);
    }
    finish(job.slot, message === undefined ? READY : FAILED);
    if (job.tell) postMessage({ message });
}

self.onmessage = ({ data }) => {
    if (data.port) {
        data.port.onmessage = self.onmessage;
    } else if (data.disc) {
        disc = data.disc;
        shared = views(data.buffer);
    } else if (data.need) {
        need(data.need);
    } else if (data.now !== undefined) {
        // The game waits for a block that is still queued.
        const at = queue.findIndex(({ slot }) => slot === data.now);
        if (at >= 0) ahead(queue.splice(at, 1)[0]);
    } else {
        queue.push(...data.ahead);
        pump();
    }
};
