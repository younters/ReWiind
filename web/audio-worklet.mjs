import {
    AUDIO_ACTIVE, AUDIO_EPOCH, AUDIO_FILL, AUDIO_MUTE, AUDIO_SLOTS, AUDIO_START, AUDIO_VOLUME,
    BLOCK_WORDS, wake,
} from "./shared.mjs";

class ReWiindAudio extends AudioWorkletProcessor {
    constructor({ processorOptions: { module, audio, control } }) {
        super();
        this.ring = new Int32Array(audio);
        this.control = new Int32Array(control);
        this.stream = new WebAssembly.Instance(module).exports;
        this.volume = 1000;
        this.mute = 0;
        this.restart(Atomics.load(this.control, AUDIO_EPOCH));
    }

    restart(epoch) {
        this.epoch = epoch;
        this.stream.audio_init(sampleRate, 60);
        this.head = Atomics.load(this.control, AUDIO_START);
        this.stream.audio_volume(this.volume / 1000, this.mute);
    }

    ingest() {
        const end = Atomics.load(this.ring, 0);
        const available = (end - this.head) >>> 0;
        if (available > AUDIO_SLOTS) this.head = (end - AUDIO_SLOTS) | 0;
        while (this.head !== end) {
            const stamp = (this.head + 1) | 0;
            const slot = 1 + (this.head & (AUDIO_SLOTS - 1)) * BLOCK_WORDS;
            if (Atomics.load(this.ring, slot) === stamp) {
                const rate = Atomics.load(this.ring, slot + 1);
                // A view of its own each time: the module's memory may have grown since the last block.
                const samples = new Int16Array(this.stream.memory.buffer, this.stream.audio_samples(), 16);
                for (let i = 0; i < 8; i++) {
                    const pair = Atomics.load(this.ring, slot + 2 + i);
                    samples[2 * i] = pair;
                    samples[2 * i + 1] = pair >> 16;
                }
                if (Atomics.load(this.ring, slot) === stamp) this.stream.audio_push(rate);
            }
            this.head = stamp;
        }
    }

    process(_, [[left, right]]) {
        const epoch = Atomics.load(this.control, AUDIO_EPOCH);
        if (this.epoch !== epoch) this.restart(epoch);
        this.ingest();
        const volume = Atomics.load(this.control, AUDIO_VOLUME);
        const mute = Atomics.load(this.control, AUDIO_MUTE);
        if (this.volume !== volume || this.mute !== mute) {
            this.volume = volume;
            this.mute = mute;
            this.stream.audio_volume(volume / 1000, mute);
        }
        for (let offset = 0; offset < left.length;) {
            const count = Math.min(4096, left.length - offset);
            const address = this.stream.audio_fill(count);
            const output = new Float32Array(this.stream.memory.buffer, address, 2 * count);
            for (let i = 0; i < count; i++) {
                left[offset + i] = output[2 * i];
                right[offset + i] = output[2 * i + 1];
            }
            offset += count;
        }
        Atomics.store(this.control, AUDIO_ACTIVE, 1);
        Atomics.store(this.control, AUDIO_FILL, Math.round(this.stream.audio_buffered() * 1000));
        wake(this.control);
        return true;
    }
}

registerProcessor("rewiind-audio", ReWiindAudio);
