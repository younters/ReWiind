// Single producer, single consumer. Published cursors are byte offsets modulo
// 2^32. Both peers can advance through a packet larger than the ring.
const WRITTEN = 0;
const READ = 1;
const REPLY = 2;
const FAILED = 3;
const FIELDS_DONE = 4;
const HEADER_SIZE = 32;
// The machine waits while this many fields it sent are not drawn yet. Most fields are small,
// so the ring itself could hold a long queue of them, all to be drawn before a read-back.
const FIELDS_QUEUED = 2;
const RING_SIZE = 4 * 1024 * 1024;
const REPLY_SIZE = 16 * 1024 * 1024;

export const COMMANDS = 0;
export const CAPTURE = 1;
export const PEEK = 2;
export const COPY = 3;
export const RESET = 4;
export const PREPARE_DISPLAY = 5;
export const APPLY_DISPLAY = 6;
export const WINDOW_FIELD = 7;
export const PREPARE_START = 8;
export const PAUSE_DISPLAY = 9;
export const CONFIGURE = 10;
// COMMANDS that end with a presented field.
export const FIELD = 11;
export const BOX = 12;
export const PIXELS = 13;

export class GraphicsFailure extends Error {}

export function allocateGraphicsRing() {
    return new SharedArrayBuffer(HEADER_SIZE + RING_SIZE + REPLY_SIZE);
}

export function graphicsRing(buffer) {
    const words = new Int32Array(buffer, 0, HEADER_SIZE / 4);
    const data = new Uint8Array(buffer, HEADER_SIZE, RING_SIZE);
    const reply = new Uint8Array(buffer, HEADER_SIZE + RING_SIZE);
    const load = index => Atomics.load(words, index) >>> 0;
    const publish = (index, value) => {
        Atomics.store(words, index, value);
        Atomics.notify(words, index);
    };
    const check = () => {
        if (load(FAILED)) throw new GraphicsFailure("The WebGPU worker stopped");
    };
    const fail = () => {
        publish(FAILED, 1);
        for (const index of [WRITTEN, READ, REPLY, FIELDS_DONE]) Atomics.notify(words, index);
    };

    function blockingWait(index, old) {
        check();
        if (Atomics.wait(words, index, old | 0, 30_000) === "timed-out") {
            fail();
            throw new GraphicsFailure("The WebGPU worker timed out");
        }
        check();
    }

    return {
        fail,
        producer(port, notifyByPort) {
            const header = new DataView(new ArrayBuffer(8));
            const head = new Uint8Array(header.buffer);
            let replyLength = 0;
            let fields = load(FIELDS_DONE);
            const stats = {
                gpuPackets: 0, gpuBytes: 0, gpuWaitMs: 0, gpuRingWaitMs: 0,
                gpuReadbacks: 0, gpuReadbackBytes: 0, gpuPeekWaitMs: 0, gpuCopyReads: 0, gpuCopyWaitMs: 0,
                gpuEfbReads: 0, gpuEfbWaitMs: 0, gpuCaptureWaitMs: 0,
            };
            function waitFor(index, old) {
                const started = performance.now();
                blockingWait(index, old);
                return performance.now() - started;
            }
            function write(src, pad, notify) {
                for (let at = 0; at < src.length;) {
                    check();
                    const written = load(WRITTEN);
                    const read = load(READ);
                    const free = RING_SIZE - ((written - read) >>> 0);
                    if (!free) {
                        const waited = waitFor(READ, read);
                        stats.gpuWaitMs += waited;
                        stats.gpuRingWaitMs += waited;
                        continue;
                    }
                    const start = written & (RING_SIZE - 1);
                    const remaining = src.length - at;
                    const count = Math.min(free, remaining, RING_SIZE - start);
                    data.set(src.subarray(at, at + count), start);
                    at += count;
                    const next = written + (at === src.length ? count + pad : count);
                    if (notify || at < src.length) {
                        publish(WRITTEN, next);
                        if (notifyByPort) port.postMessage(0);
                    } else {
                        Atomics.store(words, WRITTEN, next);
                    }
                }
            }
            return {
                submit(kind, bytes) {
                    check();
                    const sync = [CAPTURE, PEEK, COPY, BOX, PIXELS, PREPARE_DISPLAY, PREPARE_START].includes(kind);
                    if (sync) publish(REPLY, 0);
                    stats.gpuPackets++;
                    stats.gpuBytes += bytes.length;
                    header.setUint32(0, kind, true);
                    header.setUint32(4, bytes.length, true);
                    const pad = (-bytes.length) & 7;
                    write(head, 0, bytes.length === 0);
                    write(bytes, pad, true);
                    if (kind === FIELD) {
                        fields++;
                        for (let done; (fields - (done = load(FIELDS_DONE)) | 0) >= FIELDS_QUEUED + 1;) {
                            const waited = waitFor(FIELDS_DONE, done);
                            stats.gpuWaitMs += waited;
                            stats.gpuRingWaitMs += waited;
                        }
                    }
                    if (!sync) return 0;
                    let waited = 0;
                    while (!(replyLength = load(REPLY))) waited += waitFor(REPLY, 0);
                    if (kind === CAPTURE) stats.gpuCaptureWaitMs += waited;
                    else if ([PEEK, COPY, BOX, PIXELS].includes(kind)) {
                        stats.gpuReadbacks++;
                        stats.gpuReadbackBytes += replyLength;
                        stats.gpuWaitMs += waited;
                        if (kind === COPY) {
                            stats.gpuCopyReads++;
                            stats.gpuCopyWaitMs += waited;
                        } else {
                            stats.gpuEfbReads++;
                            stats.gpuEfbWaitMs += waited;
                            stats.gpuPeekWaitMs += waited;
                        }
                    }
                    check();
                    return replyLength;
                },
                resetStats() {
                    for (const key of Object.keys(stats)) stats[key] = 0;
                },
                waitForFields() {
                    for (let done; (done = load(FIELDS_DONE)) !== (fields >>> 0);) {
                        blockingWait(FIELDS_DONE, done);
                    }
                    check();
                },
                stats() { return { ...stats }; },
                receive(destination) {
                    check();
                    if (destination.length !== replyLength) throw new Error("GPU reply length changed");
                    destination.set(reply.subarray(0, replyLength));
                    replyLength = 0;
                },
            };
        },
        consumer(port) {
            const header = new Uint8Array(8);
            const fields = new DataView(header.buffer);
            let packetWake;
            if (!Atomics.waitAsync) port.onmessage = () => packetWake?.();
            function wait(old) {
                if (Atomics.waitAsync) return Atomics.waitAsync(words, WRITTEN, old | 0).value;
                return new Promise(resolve => {
                    packetWake = resolve;
                    if (load(WRITTEN) !== old || load(FAILED)) resolve();
                });
            }
            async function read(output) {
                for (let at = 0; at < output.length;) {
                    check();
                    const read = load(READ);
                    const written = load(WRITTEN);
                    const ready = (written - read) >>> 0;
                    if (!ready) {
                        await wait(written);
                        continue;
                    }
                    const start = read & (RING_SIZE - 1);
                    const count = Math.min(ready, output.length - at, RING_SIZE - start);
                    output.set(data.subarray(start, start + count), at);
                    publish(READ, read + count);
                    at += count;
                }
            }
            let scratch = new Uint8Array();
            return {
                async packet() {
                    await read(header);
                    const length = fields.getUint32(4, true);
                    if (length > 128 * 1024 * 1024) throw new Error("GPU command batch is too large");
                    const padded = (length + 7) & ~7;
                    if (scratch.length < padded) scratch = new Uint8Array(padded);
                    await read(scratch.subarray(0, padded));
                    return { kind: fields.getUint32(0, true), bytes: scratch.subarray(0, length) };
                },
                fieldDone() {
                    publish(FIELDS_DONE, load(FIELDS_DONE) + 1);
                },
                respond(bytes) {
                    if (bytes.length === 0 || bytes.length > reply.length) throw new Error("Invalid GPU reply");
                    reply.set(bytes);
                    publish(REPLY, bytes.length);
                },
            };
        },
    };
}
