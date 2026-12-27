# The game ↔ host interface of `alchemii-game.wasm`

One build of a game, `alchemii build <disc> --target web`, produces `alchemii-game.wasm`
(and `alchemii-game-play.wasm` with `--play`). The same file runs in two hosts:

- **Browser host**: `crates/cli/web/*.mjs`. A dedicated machine worker instantiates the
  module (`machine.mjs`), a graphics worker draws through WebGPU, an audio worklet plays sound,
  and the page owns the menus.
- **Native host**: `crates/wasm-host` (the `alchemii-wasm-host` executable). It embeds
  Wasmtime, runs the module on the desktop session's guest thread, and implements the same
  imports with the desktop parts: Metal (Vulkan elsewhere), cpal, SDL3 pads, DSU, real Remotes,
  the Rune window, HOME screen and `HostLink`.

The hosts share nothing but the module and this interface. Everything here is the module's
`alchemii` import namespace and its exports. The browser's JavaScript protocols
(`postMessage` shapes, the `SharedArrayBuffer` rings, OPFS) stay inside the browser host and
are not part of it.

## Module facts

| | |
| --- | --- |
| Target | `wasm32-unknown-unknown`, `+simd128,+bulk-memory`, no threads, no atomics |
| Memory | One linear memory, **defined and exported** by the module as `memory`. Not shared. It only grows |
| Size | Melee play build ≈ 40–60 MB of code; working memory reserved at boot ≈ 96 MB plus guest RAM |
| Threads | The module is single-threaded. All exports are called from one host thread, never reentrantly except as noted |
| Imports | Only `alchemii.*` (below). No WASI, no `env`, no JavaScript glue |
| Panics | Abort with `unreachable`. The host treats a trap as a fatal stop |

### Memory ownership

Every pointer argument is an offset into the module's `memory`. A pointer the module passes to
an import is **borrowed for the call only**: the host copies what it needs before returning and
keeps no reference (memory can move when it grows). A pointer the module passes for output is an
exclusive buffer of exactly the stated length. The host never writes module memory except
through such output pointers, or through the scratch buffer from `alchemii_buffer`.

## Core imports (both hosts, both sessions)

| Import | Signature | Meaning |
| --- | --- | --- |
| `open_file` | `(name: ptr, len) -> i32` | Open a disc file by UTF‑8 name; `""` is the disc image or WAD itself, other names are files of an extracted disc folder. Returns a handle ≥ 0 or < 0 if missing |
| `file_size` | `(file: i32) -> i64` | Size of a handle, −1 if unknown. Negative handles are *side files* (below) |
| `read_file` | `(file, offset: u64, out: ptr, len) -> i32` | Fill `out` exactly; 0 on success, nonzero on any failure (short read included). Synchronous |
| `send` | `(kind: u32, data: ptr, len) -> i32` | One outbound message (kinds below). 0 accepted |
| `wall_seconds` | `() -> f64` | Monotonic seconds, for calibration timing |
| `clock_ms` | `() -> f64` | Monotonic milliseconds, for the real-Remote driver |
| `render_submit` | `(kind: u32, data: ptr, len) -> usize` | One graphics packet (see Graphics). Returns the reply length for packets that have one, after the reply is complete |
| `render_receive` | `(out: ptr, len)` | Copy the last reply into `out` |

Side files (`file_size`/`read_file` with a negative handle; never opened by name):

| Handle | Contents |
| --- | --- |
| −1 | Run options, JSON (browser session) |
| −2 | Wii storage entries, JSON array of `alchemii_wii::storage::Change` (browser session) |
| −3 | Memory card A image, raw (browser session) |
| −5 | A save-state slot file to load, during `alchemii_command(5)` (browser session) |

`send` kinds:

| Kind | Payload | Browser host does | Native host does |
| --- | --- | --- | --- |
| 1 | UTF‑8 error text for the last failing export | Shows it | Returns it as the session error |
| 2, 3 | Capture results / audio, JSON | Test captures | Unused |
| 4 | Run report, JSON | Saves it | Writes `--report` |
| 5 | Wii storage changes, JSON array of `Change` | Applies to OPFS | Applies to the title's storage folder (`StorageArea`) |
| 6 | Memory card A image | Saves to OPFS | (browser session only) |
| 7 | Launch target title (16 hex digits) or an input recording | Switches title | Title switch through the launcher |
| 8 | Disc banner, JSON | Page title | Unused |
| 9–11 | Pointer calibration view / saved entries / mark picture | Page menus | Unused (native calibration runs in the host) |
| 12 | Game description, JSON (`alchemii_describe`) | Unused | Reads disc identity and config |
| 13 | Memory card image: 1 byte slot (0 A, 1 B), then the image | Unused | Writes the card file |
| 14 | One diagnostic line | Unused | stderr |
| 15 | Save state: a slot file (browser session) or a machine state (machine session), spec 06e | Stores it in host storage | Wraps it in a slot file |
| 16 | UTF‑8 sentence for the player | Shows it | (browser session only) |

Web-only names, made neutral: "OPFS" is just *host storage*; the module never sees it and only
emits kinds 5, 6 and 13. "postMessage" never crosses the boundary. HID relay (`hid_read`,
`hid_write`) is the WebHID transport for real Remotes driven *inside* the module; a host that
drives Remotes itself (native) returns −1 / 1 and supplies them as `host_remote` input instead.

## Graphics: the render stream

The module renders nothing itself in GPU mode. Its machine emits `alchemii_render` commands
through `runtime::desktop::worker_graphics::Graphics`, which encodes them with
`alchemii_render::stream::Writer::for_worker` (the packed worker stream) and calls
`render_submit(kind, bytes)`:

| Kind | Name | Payload | Reply |
| --- | --- | --- | --- |
| 0 | COMMANDS | Stream bytes, about 256 KiB at a time | none |
| 1 | CAPTURE | Stream bytes ending with `Present` | Field RGB, width·height·3 |
| 2 | PEEK | EFB peek: format u32, address u32, 5 × u16 PE registers | u32 |
| 3 | COPY | JSON `Range` of an EFB copy the guest reads | u32 width, u32 height, RGBA |
| 4 | RESET | Stream bytes starting with `Reset` | none |
| 7 | WINDOW_FIELD | JSON `WindowField` for the next present | none |
| 10 | CONFIGURE | 1 byte: bit 0 fast depth, bit 1 fast transform | none |
| 11 | FIELD | Stream bytes ending with `Present` | none |

(5, 6, 8, 9 are browser page ↔ graphics worker packets and never come from the module.)

The stream is decoded by `alchemii_render::stream::Reader::for_worker`, which also expands kept
runs. The browser's graphics worker (`crates/webgpu/src/bin/worker`) feeds the decoded commands
to `alchemii_gpu::Renderer<WebGpu>`. The native host feeds the same decoded commands to the
desktop GPU worker (`runtime::desktop::gpu::Worker`, a `alchemii_render::Sink` over
`Renderer<Metal>` or `Renderer<Vulkan>`), so presentation, the display filter, MetalFX, the
HOME overlay and `HostLink` frames are the native game's own. There is no WebGPU replay and no
third renderer.

The module's sink declares retained textures, retained copies, frame copies and kept runs, as the
desktop GPU worker does. A host that answers PEEK/COPY must do so from completed GPU work
(both hosts block the guest until the reply is ready).

## Two sessions in one module

The module exports two drivers over the same machine code. A host uses one.

### Browser session (page-driven)

The page decides everything; the module samples input itself. Exports:

| Export | Meaning |
| --- | --- |
| `alchemii_init() -> i32` | Read options (−1), open and verify the disc, boot. 0 ok, −2 disc mismatch, −1 error |
| `alchemii_step() -> i32` | One slice of ≤ 200 000 cycles plus disc reads and periodic saves. 1 running, 0 stopped, −1 error |
| `alchemii_command(action) -> i32` | 0 finish, 1 save now, 2 report, 3 input recording, 4 save state at the end of the field (kind 15), 5 load the state in side file −5, 6 save state now, 7 load it as a resume (spec 06e §7) |
| `alchemii_metric(which) -> u64` | 0 time, 1 translated, 2 fallback, 3 fields, 4 core Hz, 5 mode, 6 idle skipped, 7 fast-idle signature |
| `alchemii_real_remote`, `alchemii_real_poll`, `alchemii_calibrate`, `alchemii_observe`, `alchemii_display_aspect` | Page menus and calibration |

Browser-session imports: `input(index, out) -> i32` (53-byte input entries from the page's
shared block, minus the presence byte; 0–3 GameCube ports, 4–7 Remotes), `frame(...)`
(software fields), `audio(rate, samples)` (8 stereo `i16` pairs), `rumble(mask)`,
`observed_pixels`, `hid_read`, `hid_write`.

### Machine session (host-driven)

The host owns pacing, input, calibration, saves and menus, exactly as for a native game. The
module is a remote `Machine`: the host calls machine operations as exports, and the machine
calls the host's `runtime::Host` trait back through imports. This is what lets the native host
reuse the desktop session (`runtime::desktop::window`) unchanged, through its
`SessionMachine` trait.

Host → module data goes through the scratch buffer: `alchemii_buffer(len) -> ptr` returns a
module buffer of at least `len` bytes, valid until the next export call; the host writes it and
passes `len` to the export.

Exports:

| Export | Meaning |
| --- | --- |
| `alchemii_abi() -> u32` | Interface version, 1 |
| `alchemii_buffer(len) -> ptr` | Scratch buffer for host → module bytes |
| `alchemii_describe() -> i32` | Sends kind 12: `{abi, identifier, number, revision, dol_hash, profile, pvr, core_hz, bus_hz, cycles_per_instruction, pal}` |
| `alchemii_machine_boot(len) -> i32` | Boot request JSON in the buffer (below). Opens the disc through `open_file`, verifies it against the build, boots and installs code. 0 ok, −1 error (kind 1) |
| `alchemii_machine_graphics(render_scale, flags) -> i32` | Send the machine's render stream through `render_submit`; flags bit 0 depth, bit 1 transform. Without this call the machine uses its software renderer |
| `alchemii_machine_run(budget: u64) -> i32` | Run up to `budget` cycles, then complete pending disc and Wii reads. 0 budget used, 1 halted, 2 STM stop, 3 launch, −1 fatal (kind 1) |
| `alchemii_machine_metric(which) -> u64` | 0 time, 1 translated, 2 fallback, 3 fast-idle signature, 4 title of the last launch, 5 and 6 the last STM stop's action and argument (or a halt's value) |
| `alchemii_machine_plug(index, kind, motion_plus)` | Plug a Remote extension (`ExtensionKind` as its index) |
| `alchemii_machine_aspect(enabled)` | Display aspect detection on or off |
| `alchemii_machine_fallback(force)` | Force the interpreter fallback (`--fallback`) |
| `alchemii_machine_enable_report(samples)` | Collect report samples (`--report`) |
| `alchemii_machine_storage(flush) -> i32` | Sends pending Wii storage changes (kind 5) if any |
| `alchemii_machine_card(slot, op) -> i32` | op 0: −1 no card, 0 unchanged, 1 changed; op 1: send image (kind 13); op 2: mark saved |
| `alchemii_machine_insert_card(slot, len) -> i32` | Insert the card image held in the buffer |
| `alchemii_machine_state(op, len) -> i32` | op 0: send the machine state (kind 15); op 1: load the machine state held in the buffer; op 2: load it as a resume. 0 ok, −1 error (kind 1); a module without op 2 answers −1 and sends no error. Optional: older modules lack it (spec 06e §7) |
| `alchemii_machine_diagnostics()` | Sends and clears diagnostic lines (kind 14) |
| `alchemii_machine_report(len) -> i32` | Report JSON (kind 4); the buffer holds `{transport, fields, error, fast, audio_underruns}` |

Boot request (`machine_abi::Boot`): `{settings, hardware, launched, directory, channel, rom}`.
`settings` is `desktop::MachineSettings`, the part of the desktop settings the machine itself
reads (fast modes, DSP images, region, language, widescreen, progressive), resolved by the host.
With `rom`, the boot ROM is side file −4.

The native host serves `open_file("")` as a decoded plain dump (`Disc::read_image`), the same
bytes `alchemii serve` gives a browser, so RVZ, WIA and other compressed sources work although
the module's own disc reader has no zstd. Directory discs are served file by file.
Image reads go through the session's disc cache (`Guest::reads_disc_image`), so read-ahead, the
memory setting and the game's read profile work as in a native game.

The fast DSP thread is not used by the module (no threads in wasm); the machine runs its DSP
in line. There is no finish export: dropping the instance ends the session.

Imports (the `runtime::Host` trait, one call per trait method):

| Import | Signature | Trait method |
| --- | --- | --- |
| `host_controller` | `(port, field: u64, time: u64, out: ptr) -> i32` | `controller`; 1 and 10 bytes (`buttons` u16 LE, stick, c-stick, triggers, analog buttons) when present |
| `host_remote` | `(index, field: u64, time: u64) -> usize` | `remote`; reply length of a JSON `remote::Input`, 0 for none; read with `host_reply` |
| `host_remote_extension` | `(index, field: u64) -> i32` | `remote_extension`; −1 none |
| `host_picture_settings` | `(field: u64, bits: u32)` | `picture_view`, sampled by the machine per field: bit 0 bar above, bit 1 widescreen, bit 2 pointer origin known, bits 16–31 that origin as a signed fraction of 32768 |
| `host_mouse_remote_connection` | `(connected)` | `mouse_remote_connection` |
| `host_remote_output` | `(index, leds, rumble)` | `remote_output` |
| `host_rumble` | `(channel, mode)` | `rumble` |
| `host_switches` | `() -> u32` | `switches`: bit 0 cover open, 1 disc present, 2 reset |
| `host_audio` | `(time: u64, rate, samples: ptr)` | `audio`, 8 stereo `i16` pairs in guest order |
| `host_present` | `(header: ptr, rgb: ptr, len)` | `present`; header is 5 × u64 LE: number, time, field cycles, width, height, then flags u64 (bit 0 even, 1 interlaced) |
| `host_window_aspect` | `(wide)` | `window_aspect` |
| `host_yield_requested` | `() -> i32` | `yield_requested` (called often; keep cheap) |
| `host_log` | `(kind, text: ptr, len)` | 0 `log`, 1 `transport_log` |
| `host_wii_storage` | `() -> usize` | `wii_storage`, JSON reply length |
| `host_reply` | `(out: ptr, len)` | copy the last `host_*` reply |

The browser host provides these imports as stubs (the module needs every import at
instantiation); the native host provides `hid_*`, `input`, `frame`, `audio`, `rumble` and
`observed_pixels` as stubs.

## Threading

- **Browser:** page (UI, input, WebHID, gamepads) → shared input block and control words →
  machine worker (the module; blocks in `render_submit` with `Atomics.wait`) → graphics ring →
  graphics worker (WebGPU, its own wasm) → canvas. Audio goes to an audio ring read by an
  AudioWorklet with its own small wasm (`audio-entry.rs.txt`).
- **Native:** main thread = Rune window (HOME, menus, `HostLink`); UI loop thread = pads, DSU,
  real Remotes, pacing state; guest thread = Wasmtime store and the module, which calls
  `host_*` into the same `DesktopHost` a native game uses; the GPU worker thread draws the
  decoded stream on Metal; cpal's thread plays audio. The module is only ever entered from the
  guest thread.

## Native host engine

Wasmtime with Cranelift. The module is compiled ahead of time once and the compiled artifact
is cached on disk next to the `.wasm` (`alchemii-game.<digest>.cwasm`, the digest covering the
module bytes and the engine's compatibility hash; older `.cwasm` files of the module are removed).
For Melee (149.5 MB module) the first compile takes 6.5 s and the cached file is 272 MB; later
starts load it directly. `alchemii build --desktop --wasm` compiles it at build time
(`alchemii-wasm-host --precompile <module>`), so even the first launch only loads it. A host of
another Wasmtime version or CPU finds no matching file, compiles once on its first launch and
saves the result. SIMD, bulk memory, multi-value and a single 32-bit memory are Wasmtime
defaults; the module uses no threads, so `shared-memory` is not needed.
