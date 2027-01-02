// The same imports are used by Node and the dedicated browser worker.
import { markOf, samePair } from "./code-loader.mjs";
import { INPUT_ENTRY_BYTES } from "./shared.mjs";
const decode = new TextDecoder();
export const encoder = new TextEncoder();
export class DiscError extends Error {}
const unused = () => 0;
const machineSessionStubs = Object.fromEntries([
    "host_controller", "host_remote", "host_remote_extension", "host_picture_settings",
    "host_mouse_remote_connection", "host_remote_output", "host_rumble", "host_switches",
    "host_audio", "host_present", "host_window_aspect", "host_yield_requested", "host_log",
    "host_wii_storage", "host_reply",
].map(name => [name, unused]));

export async function instantiate(module, files, options, host = {}) {
    const sideFiles = new Map([
        [-1, encoder.encode(JSON.stringify(options))],
        [-3, host.card ?? new Uint8Array()],
    ]);
    // Let the module choose one storage representation. Building both can cost
    // hundreds of megabytes for a Wii library.
    const sideFile = id => {
        // Packets of a session over the network, as they come.
        if (id === -7) return packets;
        if (!sideFiles.has(id)) {
            if (id === -6) sideFiles.set(id, host.wiiRecords);
            if (id === -2) sideFiles.set(id, host.wii ?? new Uint8Array());
        }
        return sideFiles.get(id);
    };
    let memory;
    let error, observation, packets = new Uint8Array();
    const bytes = (address, length) => new Uint8Array(memory.buffer, address >>> 0, length);
    const read = (id, offset, output) => {
        const position = Number(offset);
        if (!Number.isSafeInteger(position) || position < 0) return 1;
        if (id >= 0) return files.read(id, position, output) ? 0 : 1;
        const source = sideFile(id);
        if (!source || position + output.length > source.length) return 1;
        output.set(source.subarray(position, position + output.length));
        return 0;
    };
    const imports = {
        rewiind: {
            open_file: (address, length) => files.open(decode.decode(bytes(address, length))),
            file_size: id => BigInt(id < 0 ? (sideFile(id)?.length ?? -1) : files.size(id)),
            read_file: (id, offset, address, length) => read(id, offset, bytes(address, length)),
            send: (kind, address, length) => {
                const data = bytes(address, length);
                if (kind === 1) error = decode.decode(data);
                else return host.send?.(kind, data) ?? 0;
                return 0;
            },
            render_submit: (kind, address, length) => host.graphics.submit(kind, bytes(address, length)),
            render_receive: (address, length) => host.graphics.receive(bytes(address, length)),
            input: (index, address) => host.input?.(index, bytes(address, INPUT_ENTRY_BYTES - 1)) ?? 0,
            frame: (width, height, flags, address, length, cycle) =>
                host.frame?.(width, height, flags, bytes(address, length), cycle),
            audio: (rate, address) =>
                host.audio?.(rate, new Int16Array(memory.buffer, address >>> 0, 16)),
            rumble: mask => host.rumble?.(mask),
            wall_seconds: () => performance.now() / 1000,
            observed_pixels: (address, length) => {
                if (!observation || length !== observation.length - 16) return 0;
                bytes(address, length).set(observation.subarray(16));
                return 1;
            },
            hid_read: (address, length) => host.hidRead?.(bytes(address, length)) ?? -1,
            hid_write: (device, id, address, length) =>
                host.hidWrite?.(device, id, bytes(address, length)) ?? 1,
            clock_ms: () => performance.now(),
            // The machine session's imports (docs/wasm-host-abi.md): only the native host
            // drives a module that way, but instantiation needs every import.
            ...machineSessionStubs,
        },
    };
    const mark = markOf(module);
    let { exports } = await WebAssembly.instantiate(module, imports);
    memory = exports.memory;
    let shared;
    const checked = status => {
        if (status === -2) throw new DiscError(error ?? "Disc verification failed");
        if (status < 0) throw new Error(error ?? "Machine stopped");
        return status;
    };
    // A session of several players (docs/wasm-host-abi.md): `exchange` takes the packets that came and has those to send and how it
    // stands go out as kinds 17 and 18.
    const together = {
        open: () => checked(exports.rewiind_together_open()),
        exchange(bytes = new Uint8Array()) {
            packets = bytes;
            try { return checked(exports.rewiind_together_exchange()); } finally { packets = new Uint8Array(); }
        },
        view: () => checked(exports.rewiind_together_view()),
        begin: () => checked(exports.rewiind_together_command(0, 0)),
        leave: () => checked(exports.rewiind_together_command(1, 0)),
        lose: peer => checked(exports.rewiind_together_command(2, peer)),
    };
    if (host.meet) await host.meet(together);
    checked(exports.rewiind_init());
    sideFiles.clear();
    return {
        /** 0 at the end of the game, 2 while a session waits for the others, and 3 once it ended. */
        step: () => checked(exports.rewiind_step()),
        together,
        finish: () => checked(exports.rewiind_command(0)),
        save: () => checked(exports.rewiind_command(1)),
        report: () => checked(exports.rewiind_command(2)),
        record: () => checked(exports.rewiind_command(3)),
        // Save states (spec 06e section 7); kind 15 carries the slot file.
        saveState: () => checked(exports.rewiind_command(4)),
        saveStateNow: () => checked(exports.rewiind_command(6)),
        // `resume` keeps the game's own saves as they are now.
        loadState: (bytes, resume = false) => {
            sideFiles.set(-5, bytes);
            try {
                return checked(exports.rewiind_command(resume ? 7 : 5));
            } finally {
                sideFiles.delete(-5);
            }
        },
        displayAspect: enabled => checked(exports.rewiind_display_aspect(Number(enabled))),
        calibrate: (action, x, y) => checked(exports.rewiind_calibrate(action, x, y)),
        observe: data => {
            const header = new DataView(data.buffer, data.byteOffset, 16);
            observation = data;
            try {
                checked(exports.rewiind_observe(
                    header.getBigUint64(0, true), header.getUint32(8, true), header.getUint32(12, true)));
            } finally {
                observation = undefined;
            }
        },
        // Goes on with `code`, the second file of a Play build, which has all functions (docs/web.md). Everything of
        // the run is in the memory, so that nothing here keeps the first file. Not during a step. After a failure the run
        // goes on as before.
        complete: async code => {
            if (!samePair(mark, code)) throw new Error("The code belongs to another build of the game.");
            const all = await WebAssembly.instantiate(code, { rewiind: { ...imports.rewiind, memory } });
            all.exports.rewiind_complete();
            exports = all.exports;
        },
        // The regions of a large game that it wanted since the last call and that have no function yet.
        wanted: () => {
            const regions = [];
            for (let region; (region = exports.rewiind_wanted());) regions.push(region);
            return regions;
        },
        // Puts packs of a large game's code in, each `{ module, regions }`. Not during a step. What fails stays away,
        // and the game goes on without it.
        bring: packs => {
            shared ??= { memory, ...Object.fromEntries(Object.entries(exports)
                .filter(([name]) => name.startsWith("pack.")).map(([name, own]) => [name.slice(5), own])) };
            let failed;
            for (const { module: pack, regions } of packs) {
                try {
                    if (!samePair(mark, pack)) throw new Error("The code belongs to another build of the game.");
                    new WebAssembly.Instance(pack, { pack: shared });
                    for (let i = 0; i < regions.length; i += 2) exports.rewiind_arrived(regions[i], regions[i + 1]);
                } catch (error) {
                    failed = error;
                }
            }
            exports.rewiind_settle();
            if (failed) throw failed;
        },
        // Whether the build had a profile, whose code a worker can warm.
        warms: () => !!exports.rewiind_has_warm_profile(),
        // How large the picture is drawn, and whether the game thinks that the television is wide.
        picture: () => ({ scale: Number(exports.rewiind_metric(8)), wide: Number(exports.rewiind_metric(9)) === 1 }),
        memoryBytes: () => memory.buffer.byteLength,
        metric: index => Number(exports.rewiind_metric(index)),
        // Real Remotes by player slot for the page's menus (older builds lack the exports).
        realRemote: (slot, which) => exports.rewiind_real_remote?.(slot, which) ?? 0,
        realPoll: () => exports.rewiind_real_poll?.(),
    };
}
