import assert from "node:assert/strict";
import { test } from "node:test";
import { AUDIO_SLOTS, AUDIO_WORDS, BLOCK_WORDS } from "../web/shared.mjs";

test("sound reaches the module after its memory has grown", async () => {
    let Processor;
    const heard = [];
    const memory = { buffer: new ArrayBuffer(64) };
    const exports = {
        memory,
        audio_init() {}, audio_volume() {}, audio_samples: () => 0, audio_fill: () => 32, audio_buffered: () => 0,
        audio_push() {
            heard.push(new Int16Array(memory.buffer, 0, 2).slice());
            // Growing leaves the earlier buffer without bytes.
            memory.buffer = memory.buffer.transfer(memory.buffer.byteLength + 64);
        },
    };
    const { Instance } = WebAssembly;
    globalThis.AudioWorkletProcessor = class {};
    globalThis.sampleRate = 48_000;
    globalThis.registerProcessor = (_, made) => { Processor = made; };
    WebAssembly.Instance = function () { return { exports }; };
    try {
        await import("../web/audio-worklet.mjs");
        const audio = new SharedArrayBuffer(4 * AUDIO_WORDS);
        const processor = new Processor({ processorOptions: { module: {}, audio, control: new SharedArrayBuffer(4 * 64) } });
        const ring = new Int32Array(audio);
        for (let block = 0; block < 3; block++) {
            const slot = 1 + (block & (AUDIO_SLOTS - 1)) * BLOCK_WORDS;
            ring[slot] = block + 1;
            ring[slot + 2] = (20 + block) << 16 | (10 + block);
        }
        ring[0] = 3;
        processor.process([], [[new Float32Array(4), new Float32Array(4)]]);
        assert.deepEqual(heard.map(pair => [...pair]), [[10, 20], [11, 21], [12, 22]]);
    } finally {
        WebAssembly.Instance = Instance;
        for (const name of ["AudioWorkletProcessor", "sampleRate", "registerProcessor"]) delete globalThis[name];
    }
});
