// Install in the paused graphics worker, before the canvas is configured.
// This is a diagnostic run only. Read back the actual canvas after successful
// shows without waiting for a map or extending the presentation queue.
export function observeCanvas(frames) {
    const numbers = new Map(frames.map(({ number, time }) => [time, number]));
    const context = GPUCanvasContext.prototype;
    const configure = context.configure;
    const current = context.getCurrentTexture;
    let device, texture;
    context.configure = function (options) {
        device = options.device;
        const usage = (options.usage ?? GPUTextureUsage.RENDER_ATTACHMENT) | GPUTextureUsage.COPY_SRC;
        return configure.call(this, { ...options, usage });
    };
    context.getCurrentTexture = function () {
        texture = current.call(this);
        return texture;
    };

    const copies = [];
    const ready = import(new URL("graphics-bindings.js", location.href).href).then(({ Graphics }) => {
        // Interlaced output can omit the first field, so count by VI cycle
        // from the matching capture, never by the number of shows.
        const show = Graphics.prototype.show;
        Graphics.prototype.show = function (field) {
            const cycle = field.cycle;
            const number = numbers.get(cycle);
            const ok = show.call(this, field);
            if (!ok || number === undefined) return ok;
            const { width, height } = texture;
            const bytesPerRow = Math.ceil(width / 64) * 256;
            const target = device.createBuffer({
                size: bytesPerRow * height,
                usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ,
            });
            const encoder = device.createCommandEncoder();
            encoder.copyTextureToBuffer({ texture }, { buffer: target, bytesPerRow }, [width, height]);
            device.queue.submit([encoder.finish()]);
            copies.push(target.mapAsync(GPUMapMode.READ).then(async () => {
                const digest = await crypto.subtle.digest("SHA-256", target.getMappedRange().slice(0));
                return { number, cycle, width, height, digest: new Uint8Array(digest).toHex() };
            }).finally(() => target.destroy()));
            return ok;
        };
    });
    globalThis.readCanvasProbe = () => ready.then(() => Promise.all(copies));
}

// Compare identical scripted runs except for the Remote input under test.
// A missing field could hide the earliest change. Reject that comparison.
export function firstChange(control, trial, input) {
    if (control.length !== trial.length || !control.length || trial[0].number >= input) {
        throw new Error("Input probe needs matching shows including a pre-input control");
    }
    let changed;
    for (let i = 0; i < trial.length; i++) {
        const a = control[i], b = trial[i];
        if (a.number !== b.number || a.cycle !== b.cycle || b.number !== trial[0].number + i) {
            throw new Error("Missing or misaligned show in input probe");
        }
        if (a.digest !== b.digest || a.width !== b.width || a.height !== b.height) {
            if (b.number < input) throw new Error("Output differs before the scripted input");
            changed ??= b.number;
        }
    }
    if (changed === undefined) throw new Error("No response in the sampled shows");
    return { input, firstShow: changed, latencyFields: changed - input };
}
