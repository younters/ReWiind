// The graphics worker's loader. The web build ships it as graphics-bindings.js with the
// worker (crates/webgpu) as graphics-bindings_bg.wasm. graphics-worker.mjs drives it through
// `init` and a `Graphics` class, the interface the wasm-bindgen worker had.
import { openWebgpu, webgpuImports } from "./webgpu-imports.mjs";

const decoder = new TextDecoder();
// Filled by Graphics.create; the WebGPU imports read it only when called.
const gpu = {};
let exports, memory;
const jobs = new Map();
let nextJob = 1;

const bytesAt = (pointer, length) => new Uint8Array(memory.buffer, pointer, length).slice();
const text = (pointer, length) => decoder.decode(bytesAt(pointer, length));

const gpuImports = {
    now: () => performance.now(),
    warn: (pointer, length) => console.warn(text(pointer, length)),
    failure: (pointer, length) => self.graphicsFailure?.(new Error(text(pointer, length))),
    fail: (pointer, length) => {
        throw new Error(text(pointer, length));
    },
    complete: (job, status, pointer, length) => {
        const pending = jobs.get(job);
        jobs.delete(job);
        if (!pending) return;
        if (status === 0) pending.resolve(bytesAt(pointer, length));
        else pending.reject(new Error(text(pointer, length)));
    },
};

export default async function init({ module_or_path }) {
    const response = module_or_path instanceof Response ? module_or_path : await fetch(module_or_path);
    const imports = { ...webgpuImports(gpu, () => memory, () => exports), gpu: gpuImports };
    const { instance } = await WebAssembly.instantiateStreaming(response, imports);
    exports = instance.exports;
    memory = exports.memory;
    return { memory };
}

// A job id for a worker call that completes through `gpu.complete`, possibly within the call.
function job(start) {
    const id = nextJob++;
    const promise = new Promise((resolve, reject) => jobs.set(id, { resolve, reject }));
    start(id);
    return promise;
}

// A job whose worker call returns 0 when there is nothing to wait for: then undefined, as an
// `Option<Promise>` is.
function optionalJob(start) {
    const id = nextJob++;
    const promise = new Promise((resolve, reject) => jobs.set(id, { resolve, reject }));
    if (start(id)) return promise;
    jobs.delete(id);
    return undefined;
}

function input(bytes) {
    const pointer = exports.rewiind_gpu_input(bytes.length);
    new Uint8Array(memory.buffer, pointer, bytes.length).set(bytes);
    return bytes.length;
}

function failed() {
    return new Error(text(exports.rewiind_gpu_message(), exports.rewiind_gpu_message_length()));
}

class GraphicsField {
    constructor(id) {
        this.id = id;
        this.cycle = exports.rewiind_gpu_field_cycle(id);
        this.wide = exports.rewiind_gpu_field_wide(id) !== 0;
        const native = exports.rewiind_gpu_field_native_size?.(id);
        this.native = native ? [native >>> 16, native & 0xffff] : undefined;
    }

    free() {
        if (this.id) exports.rewiind_gpu_free_field(this.id);
        this.id = 0;
    }
}

export class Graphics {
    static async create(canvas) {
        Object.assign(gpu, await openWebgpu(canvas));
        await job(id => exports.rewiind_gpu_create(id, canvas.width, canvas.height));
        return new Graphics();
    }

    max_texture_size() { return exports.rewiind_gpu_max_texture_size(); }
    // What `sample_counts` gives on the WebGPU back end.
    samples() { return Uint32Array.of(1, 4); }

    async prepare_start(scale, anisotropy, msaa, hud, mode = 0) {
        await job(id => exports.rewiind_gpu_prepare_start(id, scale, anisotropy, msaa, hud, mode));
    }

    async prepare_display(scale, anisotropy, msaa, hud) {
        await job(id => exports.rewiind_gpu_prepare_display(id, scale, anisotropy, msaa, hud));
    }

    apply_display() { exports.rewiind_gpu_apply_display(); }

    window_field(bytes) {
        if (exports.rewiind_gpu_window_field(input(bytes)) < 0) throw failed();
    }

    commands(bytes) {
        const result = exports.rewiind_gpu_commands(input(bytes));
        if (result < 0) throw failed();
        return result === 1;
    }

    configure(depth, transform) { exports.rewiind_gpu_configure(depth, transform); }

    check_field(reply) {
        return optionalJob(id => exports.rewiind_gpu_check_field(reply, id));
    }

    take_pipeline_description() {
        const pointer = exports.rewiind_gpu_take_pipeline_description();
        if (!pointer) return undefined;
        return new Uint32Array(memory.buffer, pointer, exports.rewiind_gpu_description_words()).slice();
    }

    service_pipelines() { exports.rewiind_gpu_service_pipelines(); }
    general_draws() { return exports.rewiind_gpu_general_draws(); }
    draws() { return exports.rewiind_gpu_draws?.() ?? this.general_draws(); }

    warm_pipeline(words) {
        exports.rewiind_gpu_warm_pipeline(input(new Uint8Array(words.buffer, words.byteOffset, words.byteLength)) / 4);
    }

    take_display() {
        const id = exports.rewiind_gpu_take_display();
        return id ? new GraphicsField(id) : undefined;
    }

    show(field, canvas, settings) {
        const id = field?.id ?? 0;
        if (field) field.id = 0;
        // The frozen graphics replay requests the original full-canvas blit.
        if (!canvas) return exports.rewiind_gpu_show(id, 0, 0, 0, 0, 0) !== 0;
        // The last word packs fit, aspect, CRT preset and strength. Sharpness
        // belongs to the upscaler and stays independent of the CRT controls.
        const filter = ["nearest", "bilinear", "sharp-bilinear", "spatial"].indexOf(settings.display_filter);
        const preset = 1 + ["tv", "monitor"].indexOf(settings.display_crt);
        const strength = settings.crt_strength === "strong" ? 1 : settings.crt_strength === "light" ? 2 : 0;
        const aspect = settings.display_widescreen === "on" ? 1 : settings.display_widescreen === "off" ? 2 : 0;
        const flags = Number(settings.display_fit === "whole") | aspect << 1 | preset << 3 | strength << 6;
        return exports.rewiind_gpu_show(id, canvas.width, canvas.height, Math.max(0, filter), settings.sharpness ?? 0.5, flags) !== 0;
    }

    // The last picture's size and its place's on the canvas: [width, height, width, height].
    shown_size() {
        return [0, 1].map(place => exports.rewiind_gpu_shown_size(place))
            .flatMap(size => [size >>> 16, size & 0xffff]);
    }

    settled(inFlight) {
        return optionalJob(id => exports.rewiind_gpu_settled(inFlight, id));
    }

    set_observation(interval) { exports.rewiind_gpu_set_observation(interval); }

    take_observation() {
        const pointer = exports.rewiind_gpu_take_observation();
        return pointer ? bytesAt(pointer, exports.rewiind_gpu_observation_length()) : undefined;
    }

    capture() {
        return job(id => exports.rewiind_gpu_capture(id));
    }

    peek(bytes) {
        const length = input(bytes);
        return job(id => exports.rewiind_gpu_peek(id, length));
    }

    copy(bytes) {
        const length = input(bytes);
        return job(id => exports.rewiind_gpu_copy(id, length));
    }

    box() {
        return job(id => exports.rewiind_gpu_box(id));
    }

    pixels() {
        return job(id => exports.rewiind_gpu_pixels(id));
    }
}
