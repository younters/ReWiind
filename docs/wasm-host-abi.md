# WebAssembly host interface

ReWiind’s [web build](web.md) translates the game directly into WebAssembly and links it with the runtime. A single-game build writes `rewiind-game.wasm`. A library built with `--site` and `--play` also includes the optimized version as [two files](web.md#how-a-game-starts), `rewiind-game-play-start.wasm` and `rewiind-game-play-code.wasm`.

Two hosts can load a game module.

- In a browser, [machine.mjs](../web/machine.mjs) instantiates the module inside a worker. A separate worker draws through WebGPU. An audio worklet plays sound, and the page handles menus.
- On the desktop, [module_host](../blood/pkg/module_host) runs it through the [Wasmtime adapter](../crates/wasm-engine). The app handles input, graphics and sound.

The tables below describe calls between the module and its host. The [C declarations](../blood/pkg/web/page.c) give the exact import types. Messages between browser workers, shared buffers and the browser’s private file system stay on the JavaScript side.

## Module facts

| | |
| --- | --- |
| Target | `wasm32-unknown-unknown`, `+simd128,+bulk-memory`, no threads, no atomics |
| Memory | One linear memory, **defined and exported** by the module as `memory`. Not shared. It only grows. `rewiind-game-play-code.wasm` imports the memory of the first file as `rewiind.memory` and has no data of its own. Both have a custom section, `rewiind.pair`, which is the same only for files of one build |
| Threads | The module is single-threaded. All exports are called from one host thread, never reentrantly except as noted |
| Imports | Only `rewiind.*` (below). No WASI, no `env`, no JavaScript glue |
| Panics | Abort with `unreachable`. The host treats a trap as a fatal stop |

### Memory ownership

Pointers are byte offsets into the module’s linear memory. The host can read a buffer only during the import that received it. Copy any data you need to keep before returning, since growing memory can invalidate a view. Write only to an output buffer the module supplied or to the scratch space returned by `rewiind_buffer`.

## Core imports (both hosts, both sessions)

| Import | Signature | Meaning |
| --- | --- | --- |
| `open_file` | `(name: ptr, len) -> i32` | Open a disc file by UTF‑8 name. `""` refers to the disc image or WAD itself. Other names are files of an extracted disc folder. Returns a handle ≥ 0 or < 0 if missing |
| `file_size` | `(file: i32) -> i64` | Size of a handle, −1 if unknown. Negative handles are *side files* (below) |
| `read_file` | `(file, offset: u64, out: ptr, len) -> i32` | Fill `out` exactly. 0 on success, nonzero on any failure (short read included). Synchronous |
| `send` | `(kind: u32, data: ptr, len) -> i32` | One outbound message (kinds below). 0 accepted |
| `clock_ms` | `() -> f64` | Monotonic milliseconds for Wii Remotes and pointer calibration |
| `render_submit` | `(kind: u32, data: ptr, len) -> usize` | One graphics packet (see Graphics). Returns the reply length for packets that have one, after the reply is complete |
| `render_receive` | `(out: ptr, len)` | Copy the last reply into `out` |

A negative file handle selects one of these buffers. The host supplies it directly to `file_size` and `read_file`.

| Handle | Contents |
| --- | --- |
| −1 | Run options, JSON (browser session) |
| −2 | Wii storage entries, JSON array of `wii storage changes` (browser session) |
| −3 | Memory card A image, raw (browser session) |
| −4 | Boot ROM when the machine session requests one |
| −5 | Save state to load or resume with `rewiind_command(5)` or `rewiind_command(7)` |
| −6 | Optional Wii storage with raw file contents, used at browser startup |
| −7 | Packets from other players: for each the side it came from (u8), its length (u16 BE) and the packet |

For handle −6, prefix each part with its length in bytes as an unsigned 32-bit big-endian integer. The first part is the JSON array used for −2, with empty arrays for `File.contents` and `SparseFile.prefix`. Each file or sparse file contributes one more part containing those bytes, in array order. Include a zero-length part for an empty file. Directories have no payload. A host that only implements −2 returns −1 for the size of −6, and the module reads the JSON array instead.

The first argument to `send` identifies the payload.

| Kind | Payload | Browser host does | Native host does |
| --- | --- | --- | --- |
| 1 | UTF‑8 error text for the last failing export | Shows it | Returns it as the session error |
| 2, 3 | Capture results / audio, JSON | Test captures | Unused |
| 4 | Run report, JSON | Saves it | Writes `--report` |
| 5 | Wii storage changes, JSON array of `Change` | Applies to OPFS | Applies to the title's storage folder (`StorageArea`) |
| 6 | Memory card A image | Saves to OPFS | (browser session only) |
| 7 | Launch target title (16 hex digits) or an input recording | Switches title | Unused |
| 8 | Disc banner, JSON | Page title | Unused |
| 9–11 | Pointer calibration view / saved entries / mark picture | Page menus | Unused (native calibration runs in the host) |
| 12 | Game description, JSON (`rewiind_describe`) | Unused | Reads disc identity and config |
| 13 | A one-byte memory card slot (0 A, 1 B), then the image | Unused | Writes the card file |
| 14 | One diagnostic line | Unused | stderr |
| 15 | A save slot file (browser session) or a machine state (machine session) | Stores it in host storage | Wraps it in a slot file |
| 16 | UTF‑8 sentence for the player | Shows it | (browser session only) |
| 17 | Packets for other players, as in side file −7 with the side they go to | Sends them | (browser session only) |
| 18 | How the session with other players stands, JSON | Shows it | (browser session only) |

The browser uses `hid_read` and `hid_write` to pass WebHID data to the module’s Wii Remote driver. The desktop runtime drives its own Remotes and sends input through `host_remote`.

## Graphics

In GPU mode, the module sends packed render commands to the host with
`render_submit(kind, bytes)`.

| Kind | Name | Payload | Reply |
| --- | --- | --- | --- |
| 0 | COMMANDS | Stream bytes, about 256 KiB at a time | none |
| 1 | CAPTURE | Stream bytes ending with `Present` | Field RGB, width·height·3 |
| 2 | PEEK | PE_CONTROL and the address (u32 each), then five u16 PE registers | u32 |
| 3 | COPY | JSON `Range` of an EFB copy the guest reads | u32 width, u32 height, RGBA |
| 4 | RESET | Stream bytes starting with `Reset` | none |
| 7 | WINDOW_FIELD | JSON `WindowField` for the next present | none |
| 10 | CONFIGURE | One byte with bit 0 for fast depth and bit 1 for fast transforms | none |
| 11 | FIELD | Stream bytes ending with `Present` | none |
| 12 | BOX | none | The pixel engine's bounding box: left, right, top, bottom and whether it is rough (u16 each); then the plane that draws with a frozen depth take it from: the depth of the first pixel, its change to the next column and line (f64 each), and whether the plane's triangle may be drawn (u64) |
| 13 | PIXELS | none | The embedded frame buffer for a saved state, 640 by 528: RGBA of every pixel, then every depth (f32) |

(5, 6, 8, 9 are browser page ↔ graphics worker packets and never come from the module.)

The browser worker in `blood/pkg/webgpu_worker` draws through WebGPU. On the
desktop, the guest uses the same Metal or Vulkan renderer as a native build.

The host must finish the relevant GPU work before replying to PEEK, COPY, BOX or PIXELS. The game waits for the result.

## Two ways to run the module

Choose one session per instance. The browser runs a loop inside the module. The desktop runs its own loop and calls into the module for each slice.

### Browser session (page-driven)

The page provides input and requests work through [these exports](../blood/pkg/web/calls.blood). The [run loop](../blood/pkg/web/run.blood) implements the commands and metrics.

| Export | Meaning |
| --- | --- |
| `rewiind_init() -> i32` | Read options (−1), open and verify the disc, boot. 0 ok, −2 disc unavailable or mismatched, −1 error |
| `rewiind_step() -> i32` | One slice of ≤ 200 000 cycles plus disc reads and periodic saves. 1 running, 0 stopped, 2 waiting for other players, 3 their session ended, −1 error |
| `rewiind_command(action) -> i32` | 0 finish, 1 save now, 2 report, 3 input recording, 4 save state at the end of the field (kind 15), 5 load the state in side file −5, 6 save state now, 7 resume a saved state |
| `rewiind_together_open() -> i32` | Before `rewiind_init`, for a game with other players: opens the session that the options ask for. Same results as `rewiind_init` |
| `rewiind_together_exchange() -> i32` | Takes the packets in side file −7 and sends those that are due (kind 17). 0 waits for the others, 1 gets the host’s saves, 2 ready, 3 playing, 4 over, −1 error |
| `rewiind_together_view() -> i32` | Sends how the session stands (kind 18) |
| `rewiind_together_command(action, value) -> i32` | 0 begin the game, 1 leave, 2 the connection to the side `value` is lost |
| `rewiind_metric(which) -> u64` | 0 time, 1 translated, 2 fallback, 3 fields, 4 core Hz, 5 mode, 6 idle cycles skipped, 8 render scale, 9 whether the game thinks that the television is wide |
| `rewiind_complete()` | Call it on an instance of the second file, made with the memory of the first, before anything else. The run goes on with all code. If it fails, the first instance can go on |
| `rewiind_warm_profile()` | Warm the direct regions when the build supplies a profile |
| `rewiind_has_warm_profile() -> i32` | Whether it does |
| `rewiind_real_remote`, `rewiind_real_poll`, `rewiind_calibrate`, `rewiind_observe`, `rewiind_display_aspect` | Page menus and calibration |

The page stores eight 53-byte input records. Records 0–3 correspond to GameCube ports and 4–7 to Remotes. `input(index, out)` returns a presence flag and copies the remaining 52 bytes for a connected device. The other browser imports are `frame`, `audio` (eight stereo pairs of 16-bit samples), `rumble`, `observed_pixels`, `hid_read` and `hid_write`.

### Machine session (host-driven)

The [desktop host](../blood/pkg/module_host) handles pacing, input, calibration, saves and menus. To send data to the [module](../blood/pkg/web/hosted_calls.blood), call `rewiind_buffer(len)`, fill the returned buffer and pass `len` to the next export. The buffer is valid until that call. [module_abi.blood](../blood/pkg/desktop/module_abi.blood) defines the wire formats and constants.

| Export | Meaning |
| --- | --- |
| `rewiind_abi() -> u32` | Interface version, 1 |
| `rewiind_buffer(len) -> ptr` | Scratch buffer for host → module bytes |
| `rewiind_describe() -> i32` | Sends kind 12 with `{abi, identifier, number, revision, dol_hash, profile, pvr, core_hz, bus_hz, cycles_per_instruction, pal, fast_float}` |
| `rewiind_machine_boot(len) -> i32` | Boot request JSON in the buffer (below). Opens the disc through `open_file`, verifies it against the build, boots and installs code. 0 success, −2 disc unavailable or mismatched, −1 other error (kind 1) |
| `rewiind_machine_graphics(render_scale, flags) -> i32` | Send the machine's render stream through `render_submit`. Bit 0 enables fast depth and bit 1 enables fast transforms. Without this call the machine uses its software renderer |
| `rewiind_machine_run(budget: u64) -> i32` | Run up to `budget` cycles, then complete pending disc and Wii reads. 0 budget used, 1 halted, 2 STM stop, 3 launch, −1 fatal (kind 1) |
| `rewiind_machine_metric(which) -> u64` | 0 time, 1 translated, 2 fallback, 3 idle skips plus fast idle loops, 4 title of the last launch, 5 and 6 the last STM stop's action and argument (or a halt's value) |
| `rewiind_machine_plug(index, kind, motion_plus)` | Plug a Remote extension (`ExtensionKind` as its index) |
| `rewiind_machine_aspect(enabled)` | Display aspect detection on or off |
| `rewiind_machine_fallback(force)` | Force the interpreter fallback (`--fallback`) |
| `rewiind_machine_enable_report(samples)` | Collect report samples (`--report`) |
| `rewiind_machine_storage(flush) -> i32` | Sends pending Wii storage changes (kind 5) if any |
| `rewiind_machine_card(slot, op) -> i32` | Use 0 to check the card (−1 absent, 0 unchanged, 1 changed), 1 to send the image (kind 13) or 2 to mark it saved |
| `rewiind_machine_insert_card(slot, len) -> i32` | Insert the card image held in the buffer |
| `rewiind_machine_state(op, len) -> i32` | Use 0 to send the machine state (kind 15), 1 to load from the buffer or 2 to resume. Returns 0 on success or −1 on failure |
| `rewiind_machine_diagnostics()` | Sends and clears diagnostic lines (kind 14) |
| `rewiind_machine_report(len) -> i32` | Report JSON (kind 4). The buffer holds `{transport, fields, error, fast, audio_underruns}` |

The boot request is a JSON object with fields `settings`, `hardware`, `launched`, `directory`, `channel` and `rom`. The host resolves the settings before boot. When `rom` is true, the module reads the boot ROM from handle −4.

The desktop host decodes compressed disc images before it serves `open_file("")`. That lets the module use sources such as RVZ and WIA without a compression library of its own. For extracted discs, it opens each file by name. The desktop disc cache handles read-ahead.

The module runs the DSP on the same thread as the rest of the machine. Drop the instance to end the session.

### Desktop imports

| Import | Signature | Trait method |
| --- | --- | --- |
| `host_controller` | `(port, field: u64, time: u64, out: ptr) -> i32` | `controller`. Returns 1 and writes 10 bytes (`buttons` u16 LE, stick, c-stick, triggers, analog buttons) when present |
| `host_remote` | `(index, field: u64, time: u64) -> usize` | `remote` returns the length of the JSON input or 0 for none. Read it with `host_reply` |
| `host_remote_extension` | `(index, field: u64) -> i32` | `remote_extension`. −1 none |
| `host_picture_settings` | `(field: u64, bits: u32)` | `picture_view`, sampled by the machine per field. Bit 0 bar above, bit 1 widescreen, bit 2 pointer origin known, bits 3–8 horizontal gain, 9–15 vertical gain, 16–31 signed origin divided by 32768 |
| `host_mouse_remote_connection` | `(connected)` | `mouse_remote_connection` |
| `host_remote_output` | `(index, leds, rumble)` | `remote_output` |
| `host_rumble` | `(channel, mode)` | `rumble` |
| `host_switches` | `() -> u32` | `switches` uses bit 0 for cover open, 1 disc present, 2 reset |
| `host_audio` | `(time: u64, rate, samples: ptr)` | `audio`, 8 stereo `i16` pairs in guest order |
| `host_present` | `(header: ptr, rgb: ptr, len)` | `present` receives a header with six little-endian u64 values for number, time, field cycles, width, height and flags (bit 0 even, 1 interlaced) |
| `host_window_aspect` | `(wide)` | `window_aspect` |
| `host_yield_requested` | `() -> i32` | Keep `yield_requested` inexpensive. The module calls it frequently |
| `host_log` | `(kind, text: ptr, len)` | 0 `log`, 1 `transport_log` |
| `host_wii_storage` | `() -> usize` | `wii_storage`, JSON reply length |
| `host_reply` | `(out: ptr, len)` | copy the last `host_*` reply |

WebAssembly requires all imports at instantiation. The browser supplies stubs for the desktop calls. The desktop supplies stubs for `hid_*`, `input`, `frame`, `audio`, `rumble` and `observed_pixels`.
