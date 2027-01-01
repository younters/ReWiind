import { pipelineCache } from "./pipeline-cache.mjs";
import {
    APPLY_DISPLAY, BOX, CAPTURE, COMMANDS, CONFIGURE, COPY, FIELD, PAUSE_DISPLAY, PEEK, PIXELS,
    PREPARE_DISPLAY, PREPARE_START, RESET, WINDOW_FIELD, graphicsRing,
} from "./graphics-ring.mjs";
import { FieldSchedule } from "./field-schedule.mjs";
import { ADVANCE_US, PERIOD_US, REFRESH_US, showAdvance, wake } from "./shared.mjs";

// Bytes of a field's commands: a picture of 640 by 480 in them, and more than what only clears one.
const WHOLE_PICTURE = 600_000, A_FEW_COMMANDS = 1500;
const decoder = new TextDecoder();
const encoder = new TextEncoder();
// Presented fields the GPU may still be working on before the worker stops taking commands.
const FIELDS_IN_FLIGHT = 2;

self.onmessage = async ({ data: { buffer, canvas, port, control, version, scope } }) => {
    const ring = graphicsRing(buffer);
    const input = ring.consumer(port);
    const pacing = new Int32Array(control);
    let failed = false;
    const fail = self.graphicsFailure = error => {
        if (failed) return;
        failed = true;
        ring.fail();
        postMessage({ type: "unavailable", message: String(error?.message ?? error) });
    };
    addEventListener("unhandledrejection", event => fail(event.reason));
    addEventListener("error", event => fail(event.error ?? event.message));

    try {
        if (!navigator.gpu) throw new Error("WebGPU is unavailable in the graphics worker");
        const { default: init, Graphics } = await import("./graphics-bindings.js");
        const module_or_path = new URL(`./graphics-bindings_bg.wasm?v=${version}`, import.meta.url);
        const started = performance.now();
        const response = await fetch(module_or_path);
        if (!response.ok) throw new Error(`WebGPU worker download returned HTTP ${response.status}`);
        const transferBytes = Number(response.headers.get("content-length")) || 0;
        const { memory } = await init({ module_or_path: response });
        const compileMs = performance.now() - started;
        // The renderer's Wasm heap, for the page's stats (it only grows).
        setInterval(() => postMessage({ type: "memory", bytes: memory.buffer.byteLength }), 2000);
        const renderer = await Graphics.create(canvas);
        // Device loss can leave a pending map or fence unresolved: openWebgpu tells graphicsFailure of it, which wakes
        // the producer. The context is not asked for here again, as Firefox refuses a second getContext in a worker.
        const pipelines = pipelineCache(scope);
        postMessage({
            type: "ready", notifyByPort: !Atomics.waitAsync, transferBytes, compileMs,
            maxTextureSize: renderer.max_texture_size(), samples: Array.from(renderer.samples()),
        });
        let first = true, wide = false, native;
        // Whether the game has drawn yet, for the page's line about the start. The first fields of most games are a
        // blank picture from memory. Reading the canvas back instead would hold up the graphics.
        let drawn = false, sent = 0, lit = false;
        const look = bytes => {
            sent += bytes.length;
            if (bytes.length < WHOLE_PICTURE) return;
            let bright = 0;
            for (let at = bytes.length >> 3; at < bytes.length; at += 997) bright += bytes[at] > 24;
            lit ||= bright > bytes.length / 997 / 100;
        };
        const looked = () => {
            // A complete GX scene can be a single triangle. Count actual draws
            // too, keeping the byte checks for games that write pixels directly.
            drawn = lit || sent > A_FEW_COMMANDS && sent < WHOLE_PICTURE || renderer.draws() > 0;
            sent = 0;
            lit = false;
            if (drawn) postMessage({ type: "drawn" });
        };
        let placed;
        // Settings say when the picture is too large for its place to be upscaled.
        const tellShown = () => {
            const sizes = renderer.shown_size();
            if (placed?.join() === sizes.join()) return;
            placed = sizes;
            postMessage({ type: "picture-shown", sizes });
        };
        const showPhase = {};
        let observationToken, observationBusy = false;
        let next, launch, hz;
        let pictureFilter = {};
        const scheduler = new FieldSchedule(field => {
            // The canvas keeps its last good field after any failure.
            if (failed) {
                field.free();
                return;
            }
            try {
                const aspect = pictureFilter.display_widescreen === undefined ? field.wide : pictureFilter.display_widescreen === "on";
                if (!renderer.show(field, canvas, pictureFilter)) return;
                tellShown();
                if (first || wide !== aspect) {
                    postMessage({ type: first ? "first-field" : "field-aspect", wide: aspect });
                    wide = aspect;
                    first = false;
                }
                if (field.native && (native?.[0] !== field.native[0] || native?.[1] !== field.native[1])) {
                    native = field.native;
                    postMessage({ type: "native-picture-size", size: native });
                }
                const previous = Atomics.load(pacing, ADVANCE_US);
                if (previous >= 0) {
                    const refresh = Atomics.load(pacing, REFRESH_US);
                    const period = Atomics.load(pacing, PERIOD_US);
                    const shown = Math.round((performance.timeOrigin + performance.now()) * 1000);
                    const advance = showAdvance(showPhase, refresh, period, shown, previous);
                    Atomics.compareExchange(pacing, ADVANCE_US, previous, advance);
                }
                wake(pacing);
                if (observationToken !== undefined && !observationBusy) {
                    const observation = renderer.take_observation();
                    if (observation) {
                        observationBusy = true;
                        postMessage({ type: "pointer-frame", observation, token: observationToken }, [observation.buffer]);
                    }
                }
            } catch (error) {
                fail(error);
            }
        }, field => field.free());
        self.onmessage = ({ data }) => {
            if (data.type === "picture-size" || data.type === "picture-filter") {
                if (data.type === "picture-size") {
                    if (canvas.width === data.width && canvas.height === data.height) return;
                    canvas.width = data.width;
                    canvas.height = data.height;
                } else {
                    const { display_fit, display_filter, sharpness, display_crt, crt_strength, display_widescreen } = data.display;
                    if (pictureFilter.display_fit === display_fit && pictureFilter.display_filter === display_filter
                        && pictureFilter.sharpness === sharpness && pictureFilter.display_crt === display_crt
                        && pictureFilter.crt_strength === crt_strength && pictureFilter.display_widescreen === display_widescreen) return;
                    pictureFilter = { display_fit, display_filter, sharpness, display_crt, crt_strength, display_widescreen };
                    if (!first && wide !== (display_widescreen === "on")) {
                        wide = display_widescreen === "on";
                        postMessage({ type: "field-aspect", wide });
                    }
                }
                try {
                    if (renderer.show(undefined, canvas, pictureFilter)) tellShown();
                } catch (error) {
                    fail(error);
                }
            } else if (data.type === "observe-pointer") {
                observationToken = data.interval ? data.token : undefined;
                observationBusy = false;
                renderer.set_observation(data.interval);
            } else if (data.type === "pointer-frame-consumed" && data.token === observationToken) {
                observationBusy = false;
            }
        };
        const reply = async pending => {
            const bytes = await pending;
            await renderer.check_field(true);
            input.respond(bytes);
        };
        for (;;) {
            const { kind, bytes } = await input.packet();
            if (kind === COMMANDS || kind === FIELD || kind === CAPTURE || kind === RESET) {
                if (kind === RESET) {
                    pipelines.restart();
                    first = true;
                    drawn = false;
                    sent = 0;
                    lit = false;
                    scheduler.reset(launch?.frame_pacing ?? "default");
                    hz = launch?.hz;
                    if (launch) pictureFilter = launch;
                    launch = next = undefined;
                }
                scheduler.hold();
                const boundary = renderer.commands(bytes);
                const check = renderer.check_field(false);
                if (check) await check;
                scheduler.resume();
                if (boundary) {
                    scheduler.reset(next?.frame_pacing);
                    next = undefined;
                }
                if (!drawn) look(bytes);
                const field = renderer.take_display();
                if (field && !drawn) looked();
                if (field) scheduler.push(field, field.cycle, hz);
                if (kind === CAPTURE) await reply(renderer.capture());
                // Keep at most a few presented fields on the GPU (see Graphics.settled).
                const settled = renderer.settled(FIELDS_IN_FLIGHT);
                if (settled) await settled;
                if (field) {
                    pipelines.field(renderer);
                    renderer.service_pipelines();
                }
                if (kind === FIELD) input.fieldDone();
            } else if (kind === CONFIGURE) {
                if (bytes.length !== 1) throw new Error("Invalid WebGPU configuration");
                renderer.configure((bytes[0] & 1) !== 0, (bytes[0] & 2) !== 0);
            } else if (kind === PEEK) {
                await reply(renderer.peek(bytes));
            } else if (kind === COPY) {
                await reply(renderer.copy(bytes));
            } else if (kind === BOX) {
                await reply(renderer.box());
            } else if (kind === PIXELS) {
                await reply(renderer.pixels());
            } else if (kind === WINDOW_FIELD) {
                renderer.window_field(bytes);
            } else if (kind === PREPARE_START || kind === PREPARE_DISPLAY) {
                try {
                    const settings = JSON.parse(decoder.decode(bytes));
                    const { scale, anisotropy, msaa, display_widescreen, widescreen_hud } = settings;
                    const hud = display_widescreen === "auto" ? (widescreen_hud === "stretch" ? 2 : 1) : 0;
                    if (kind === PREPARE_START) {
                        await renderer.prepare_start(scale, anisotropy, msaa, hud);
                        launch = settings;
                    } else {
                        await renderer.prepare_display(scale, anisotropy, msaa, hud);
                        next = settings;
                    }
                    input.respond(Uint8Array.of(0));
                } catch (error) {
                    // An in-game edit may still use the old image. A failed
                    // launch must release the device before switching to software.
                    if (kind === PREPARE_START) throw error;
                    input.respond(encoder.encode(String(error?.message ?? error)));
                }
            } else if (kind === APPLY_DISPLAY) {
                renderer.apply_display();
            } else if (kind === PAUSE_DISPLAY) {
                scheduler.reset();
            } else {
                throw new Error(`Unknown WebGPU work request ${kind}`);
            }
        }
    } catch (error) {
        fail(error);
    }
};
