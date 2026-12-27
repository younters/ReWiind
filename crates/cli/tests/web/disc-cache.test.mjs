// The served disc's block cache and its reader (disc-cache.mjs, disc-reader.mjs) as two threads
// against a server in a third, since a read blocks its thread.
//   node --test crates/cli/tests/web/disc-cache.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { Worker } from "node:worker_threads";
import { BLOCK, DiscCache } from "../../web/disc-cache.mjs";

const byte = offset => (offset * 7 + Math.floor(offset / BLOCK) * 13) & 0xff;

// Serves a made-up disc. `plan[index]` is what the requests for that block get, in turn: "good",
// "reset", a status, or a number of milliseconds to wait first; "good" when it runs out.
const server = `
const { createServer } = require("node:http");
const { parentPort, workerData: { length, block, plan, log } } = require("node:worker_threads");
const seen = new Int32Array(log);
createServer(async (request, response) => {
    const [, first, last] = /^bytes=(\\d+)-(\\d+)$/.exec(request.headers.range).map(Number);
    const index = first / block;
    const answer = (plan[index] ?? [])[Atomics.add(seen, index, 1)] ?? "good";
    if (answer === "reset") return request.socket.destroy();
    if (answer.status) return response.writeHead(answer.status).end();
    if (answer.wait) await new Promise(resolve => setTimeout(resolve, answer.wait));
    const bytes = Uint8Array.from({ length: last - first + 1 }, (_, at) => (first + at) * 7 + index * 13);
    response.writeHead(206, { "Content-Range": "bytes " + first + "-" + last + "/" + length, "Content-Length": bytes.length });
    response.end(bytes);
}).listen(0, "127.0.0.1", function() { parentPort.postMessage(this.address().port); });`;
const reader = `
const { parentPort } = require("node:worker_threads");
globalThis.self = globalThis;
globalThis.postMessage = message => parentPort.postMessage(message);
const early = [];
parentPort.on("message", data => self.onmessage ? self.onmessage({ data }) : early.push(data));
import(${JSON.stringify(new URL("../../web/disc-reader.mjs", import.meta.url).href)})
    .then(() => early.forEach(data => self.onmessage({ data })));`;

async function withDisc(blocks, plan, body) {
    const length = blocks * BLOCK - 1000;
    const log = new SharedArrayBuffer(4 * blocks);
    const serving = new Worker(server, { eval: true, workerData: { length, block: BLOCK, plan, log } });
    const port = await new Promise(resolve => serving.once("message", resolve));
    const reading = new Worker(reader, { eval: true });
    const waits = [];
    const cache = new DiscCache({ url: `http://127.0.0.1:${port}/`, length }, message => reading.postMessage(message),
        slow => waits.push(slow), { slowMs: 1_500 });
    const started = new Promise(resolve => reading.once("message", resolve));
    cache.start();
    try {
        await body({ cache, waits, started, length, requests: new Int32Array(log) });
    } finally {
        await Promise.all([serving.terminate(), reading.terminate()]);
    }
}

function check(cache, offset, count) {
    const output = new Uint8Array(count);
    assert.equal(cache.read(offset, output), true);
    for (let at = 0; at < count; at++) {
        if (output[at] !== byte(offset + at)) assert.fail(`byte ${offset + at}`);
    }
}

const sleep = ms => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);

test("reads return the disc's bytes, also across blocks and at the end", async () => {
    await withDisc(300, {}, async ({ cache, started, length, requests }) => {
        assert.deepEqual(await started, { message: undefined });
        check(cache, 0, 32);
        check(cache, BLOCK - 10, 2 * BLOCK + 20);
        check(cache, length - 5, 5);
        assert.equal(cache.read(length - 5, new Uint8Array(6)), false);
        // Reads all over the disc, more blocks than there are slots.
        let seed = 1;
        for (let n = 0; n < 400; n++) {
            seed = (seed * 48271) % 0x7fffffff;
            const offset = seed % (length - 3000);
            check(cache, offset, 1 + seed % 3000);
        }
        assert(requests.some(count => count > 1), "no block was given up");
        assert(cache.slots.size <= 128);
    });
});

test("a sequential read finds its blocks read ahead, once each", async () => {
    await withDisc(60, {}, async ({ cache, started, requests }) => {
        await started;
        for (let index = 0; index < 60; index++) {
            check(cache, index * BLOCK, 100);
            if (index === 0) sleep(1_000);
            else sleep(5);
        }
        check(cache, 0, 100);
        assert(requests.every(count => count === 1), `${requests}`);
        assert(cache.stats.discWaits <= 5, `${cache.stats.discWaits} waits`);
    });
});

test("a failed read ahead stays silent and is asked for again when it is needed", async () => {
    await withDisc(10, { 3: ["reset"], 4: [{ status: 500 }], 5: ["reset", "reset"] }, async ({ cache, started, requests }) => {
        await started;
        check(cache, 0, 10);
        sleep(500);
        for (let index = 1; index < 10; index++) check(cache, index * BLOCK, 10);
        assert(requests[3] >= 2 && requests[4] >= 2 && requests[5] >= 3, `${requests}`);
    });
});

test("a refusal of the block that the game needs fails the read", async () => {
    const refused = Array(9).fill({ status: 404 });
    await withDisc(10, { 7: refused }, async ({ cache, started }) => {
        await started;
        check(cache, 6 * BLOCK, 10);
        assert.throws(() => cache.read(7 * BLOCK, new Uint8Array(1)), { message: "Disc range returned HTTP 404." });
    });
    await withDisc(10, { 0: refused }, async ({ started }) => {
        assert.deepEqual(await started, { message: "Disc range returned HTTP 404." });
    });
});

test("a long wait is told, and its end", async () => {
    await withDisc(200, { 150: [{ wait: 3_000 }] }, async ({ cache, waits, started }) => {
        await started;
        check(cache, 0, 10);
        assert.deepEqual(waits, []);
        check(cache, 150 * BLOCK, 10);
        assert.deepEqual(waits, [true, false]);
        assert(cache.stats.discWaitMs >= 2_900);
    });
});
