//! The native host of a game module (docs/wasm-host-abi.md). The module a browser build
//! makes, `alchemii-game.wasm`, runs here under Wasmtime as the machine of the ordinary desktop
//! session: the session calls the module's machine exports, and the module's machine calls
//! the session's [`Host`] through the `host_*` imports. Its render stream goes to the desktop
//! GPU worker, so the window, HOME screen, input, sound and saves are a native game's.

use alchemii_disc::{Disc, SharedCache};
use alchemii_runtime::desktop::machine_abi::{self as abi, Boot, Description, ReportRequest};
use alchemii_runtime::desktop::session::{BootRequest, Guest, SessionMachine};
use alchemii_runtime::desktop::stream_sink::PacketSink;
use alchemii_runtime::desktop::worker_graphics::FIELD;
use alchemii_runtime::desktop::{DiscIdentity, FastMode, GpuWorker};
use alchemii_runtime::{AudioBlock, Config, Host, Profile, ReadRequest, Stop};
use alchemii_wii::storage::Change;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Instant;
use wasmtime::{Caller, Engine, Instance, Linker, Memory, Module, Store, TypedFunc};

type Result<T, E = String> = std::result::Result<T, E>;

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// A compiled game module and the disc it plays.
pub struct WasmGuest {
    engine: Engine,
    module: Module,
    disc: PathBuf,
    rom: Option<Vec<u8>>,
    started: Instant,
}

impl WasmGuest {
    /// Compiles `module` (or loads its cached compilation next to it) for the disc at `disc`.
    pub fn new(module: &Path, disc: &Path) -> Result<Self> {
        let started = Instant::now();
        let engine = engine()?;
        let (module, _) = compile(&engine, module)?;
        Ok(Self {
            engine,
            module,
            disc: disc.to_owned(),
            rom: None,
            started,
        })
    }

    /// The boot ROM the machine starts from, if any.
    pub fn set_rom(&mut self, rom: Option<Vec<u8>>) {
        self.rom = rom;
    }

    /// The disc identity and machine configuration the module was built for.
    pub fn describe(&self) -> Result<(DiscIdentity, Config, Description)> {
        let mut instance = self.instantiate(Box::new(NoHost))?;
        let describe = instance.export::<(), i32>("alchemii_describe")?;
        instance.call(&describe, ())?;
        let bytes = instance
            .take_message(abi::SEND_DESCRIPTION)
            .ok_or("the module did not describe itself")?;
        let description: Description = serde_json::from_slice(&bytes).map_err(text)?;
        if description.abi != abi::VERSION {
            return Err(format!(
                "the module has machine interface {}, this host {}",
                description.abi,
                abi::VERSION
            ));
        }
        let identity = DiscIdentity {
            identifier: Box::leak(description.identifier.clone().into_boxed_str()),
            number: description.number,
            revision: description.revision,
            dol_hash: description.dol_hash,
        };
        let config = Config {
            profile: if description.profile == "Wii" {
                Profile::Wii
            } else {
                Profile::GameCube
            },
            pvr: description.pvr,
            core_hz: description.core_hz,
            bus_hz: description.bus_hz,
            cycles_per_instruction: description.cycles_per_instruction,
            pal: description.pal,
        };
        Ok((identity, config, description))
    }

    fn instantiate(&self, host: Box<dyn Host>) -> Result<Instance_> {
        let mut store = Store::new(
            &self.engine,
            State {
                host,
                disc: self.disc.clone(),
                disc_cache: None,
                files: Vec::new(),
                rom: self.rom.clone(),
                started: self.started,
                memory: None,
                graphics: None,
                reply: Vec::new(),
                messages: VecDeque::new(),
                shown: false,
            },
        );
        let mut linker = Linker::new(&self.engine);
        imports(&mut linker)?;
        linker
            .define_unknown_imports_as_traps(&self.module)
            .map_err(text)?;
        let instance = linker.instantiate(&mut store, &self.module).map_err(text)?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or("the module exports no memory")?;
        store.data_mut().memory = Some(memory);
        Ok(Instance_ {
            store,
            instance,
            memory,
        })
    }
}

/// The engine every compilation and run uses: Cranelift at full optimisation for this CPU.
fn engine() -> Result<Engine> {
    let mut config = wasmtime::Config::new();
    config
        .cranelift_opt_level(wasmtime::OptLevel::Speed)
        .parallel_compilation(true);
    Engine::new(&config).map_err(text)
}

/// Compiles `module` for this machine ahead of its first launch (`alchemii build --wasm`), so
/// the launch only loads the cached code. Returns the cached file.
pub fn precompile(module: &Path) -> Result<PathBuf> {
    let (_, cached) = compile(&engine()?, module)?;
    if cached.is_file() {
        Ok(cached)
    } else {
        Err(format!("could not save {}", cached.display()))
    }
}

/// Where the compiled code of `bytes` for `engine` is kept: beside the module, named by the
/// module's hash and the engine's compatibility (Wasmtime version, settings, CPU features).
fn cached_path(engine: &Engine, path: &Path, bytes: &[u8]) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let mut compatibility = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&engine.precompile_compatibility_hash(), &mut compatibility);
    hasher.update(std::hash::Hasher::finish(&compatibility).to_le_bytes());
    let digest: String = hasher.finalize()[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    path.with_extension(format!("{digest}.cwasm"))
}

/// Compiles a module once: the compiled code is kept beside it, named by the module's hash
/// and the engine's compatibility.
fn compile(engine: &Engine, path: &Path) -> Result<(Module, PathBuf)> {
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let cached = cached_path(engine, path, &bytes);
    if cached.is_file() {
        // SAFETY: The file is this host's own compilation of these exact module bytes for
        // this engine, written below; Wasmtime checks the engine compatibility again.
        match unsafe { Module::deserialize_file(engine, &cached) } {
            Ok(module) => return Ok((module, cached)),
            Err(error) => eprintln!("wasm host: recompiling ({error})"),
        }
    }
    let started = Instant::now();
    let module = Module::new(engine, &bytes).map_err(text)?;
    eprintln!(
        "wasm host: compiled {} in {:.1} s",
        path.display(),
        started.elapsed().as_secs_f64()
    );
    if let Ok(compiled) = module.serialize() {
        // Old compilations of earlier modules go; a failed write only costs the next start.
        if let (Some(directory), Some(stem)) = (path.parent(), path.file_stem()) {
            let prefix = format!("{}.", stem.to_string_lossy());
            for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(&prefix) && name.ends_with(".cwasm") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let partial = cached.with_extension("partial");
        if std::fs::write(&partial, compiled).is_ok() {
            let _ = std::fs::rename(&partial, &cached);
        }
    }
    Ok((module, cached))
}

struct NoHost;
impl Host for NoHost {}

/// What the imports reach: the session's host, the disc files and the render stream.
struct State {
    host: Box<dyn Host>,
    disc: PathBuf,
    /// The session's disc cache, which the disc image is read through.
    disc_cache: Option<SharedCache>,
    files: Vec<Source>,
    rom: Option<Vec<u8>>,
    started: Instant,
    memory: Option<Memory>,
    graphics: Option<Box<dyn PacketSink>>,
    /// The last `host_*` reply, for `host_reply`.
    reply: Vec<u8>,
    /// `send` messages the session has not taken yet.
    messages: VecDeque<(u32, Vec<u8>)>,
    /// Whether the first field has been drawn, for the launch time line.
    shown: bool,
}

fn memory(caller: &Caller<'_, State>) -> Memory {
    caller
        .data()
        .memory
        .expect("memory is set at instantiation")
}

/// `length` bytes of module memory at `pointer`, or a trap.
fn slice(data: &[u8], pointer: u32, length: u32) -> wasmtime::Result<&[u8]> {
    let start = pointer as usize;
    data.get(start..start + length as usize)
        .ok_or_else(|| wasmtime::Error::msg("module pointer out of bounds"))
}

fn slice_mut(data: &mut [u8], pointer: u32, length: u32) -> wasmtime::Result<&mut [u8]> {
    let start = pointer as usize;
    data.get_mut(start..start + length as usize)
        .ok_or_else(|| wasmtime::Error::msg("module pointer out of bounds"))
}

fn read_bytes(caller: &Caller<'_, State>, pointer: u32, length: u32) -> wasmtime::Result<Vec<u8>> {
    Ok(slice(memory(caller).data(caller), pointer, length)?.to_vec())
}

fn write_bytes(caller: &mut Caller<'_, State>, pointer: u32, bytes: &[u8]) -> wasmtime::Result<()> {
    let memory = memory(caller);
    slice_mut(memory.data_mut(caller), pointer, bytes.len() as u32)?.copy_from_slice(bytes);
    Ok(())
}

/// A file the module opened. The disc image itself is decoded here, as `alchemii serve`
/// does for browsers, so the module always reads a plain dump whatever the source format.
enum Source {
    File(File),
    Image(Box<Disc>),
}

impl Source {
    fn size(&self) -> Option<u64> {
        match self {
            Self::File(file) => file.metadata().ok().map(|metadata| metadata.len()),
            Self::Image(disc) => Some(disc.image_size()),
        }
    }

    fn read(&mut self, offset: u64, output: &mut [u8]) -> bool {
        match self {
            Self::File(file) => read_at(file, offset, output),
            Self::Image(disc) => disc.read_image(offset, output).is_ok(),
        }
    }
}

fn open(state: &mut State, name: &str) -> i32 {
    let source = if name.is_empty() && !state.disc.is_dir() {
        File::open(&state.disc)
            .map_err(text)
            .and_then(|file| Disc::from_dump_source(Box::new(file)).map_err(text))
            .map(|mut disc| {
                if let Some(cache) = state.disc_cache.clone() {
                    disc.use_cache(cache);
                }
                Source::Image(Box::new(disc))
            })
    } else if state.disc.is_dir() && !name.split('/').any(|part| part == "..") {
        File::open(state.disc.join(name))
            .map(Source::File)
            .map_err(text)
    } else {
        return -1;
    };
    match source {
        Ok(source) => {
            state.files.push(source);
            state.files.len() as i32 - 1
        }
        Err(error) => {
            if name.is_empty() {
                eprintln!("wasm host: cannot open the disc: {error}");
            }
            -1
        }
    }
}

#[cfg(unix)]
fn read_at(file: &File, offset: u64, output: &mut [u8]) -> bool {
    std::os::unix::fs::FileExt::read_exact_at(file, output, offset).is_ok()
}

#[cfg(windows)]
fn read_at(file: &File, mut offset: u64, mut output: &mut [u8]) -> bool {
    while !output.is_empty() {
        match std::os::windows::fs::FileExt::seek_read(file, output, offset) {
            Ok(0) | Err(_) => return false,
            Ok(n) => {
                offset += n as u64;
                output = &mut output[n..];
            }
        }
    }
    true
}

fn imports(linker: &mut Linker<State>) -> Result<()> {
    let m = "alchemii";
    let wrap = |error: wasmtime::Error| error.to_string();
    // Files: the disc, its folder's files, and the boot ROM.
    linker
        .func_wrap(
            m,
            "open_file",
            |mut caller: Caller<'_, State>, name: u32, length: u32| {
                let name = read_bytes(&caller, name, length)?;
                let name = String::from_utf8_lossy(&name).into_owned();
                Ok(open(caller.data_mut(), &name))
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(m, "file_size", |caller: Caller<'_, State>, file: i32| {
            let state = caller.data();
            if file == abi::ROM_FILE {
                return state.rom.as_ref().map_or(-1, |rom| rom.len() as i64);
            }
            usize::try_from(file)
                .ok()
                .and_then(|file| state.files.get(file))
                .and_then(Source::size)
                .map_or(-1, |size| size as i64)
        })
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "read_file",
            |mut caller: Caller<'_, State>, file: i32, offset: u64, output: u32, length: u32| {
                let memory = memory(&caller);
                let (data, state) = memory.data_and_store_mut(&mut caller);
                let output = slice_mut(data, output, length)?;
                if file == abi::ROM_FILE {
                    let Some(rom) = &state.rom else { return Ok(1) };
                    let start = offset as usize;
                    let Some(bytes) = rom.get(start..start + output.len()) else {
                        return Ok(1);
                    };
                    output.copy_from_slice(bytes);
                    return Ok(0);
                }
                let Some(file) = usize::try_from(file)
                    .ok()
                    .and_then(|file| state.files.get_mut(file))
                else {
                    return Ok(1);
                };
                Ok(i32::from(!file.read(offset, output)))
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "send",
            |mut caller: Caller<'_, State>, kind: u32, data: u32, length: u32| {
                let bytes = read_bytes(&caller, data, length)?;
                caller.data_mut().messages.push_back((kind, bytes));
                Ok(0i32)
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(m, "wall_seconds", |caller: Caller<'_, State>| {
            caller.data().started.elapsed().as_secs_f64()
        })
        .map_err(wrap)?;
    linker
        .func_wrap(m, "clock_ms", |caller: Caller<'_, State>| {
            caller.data().started.elapsed().as_secs_f64() * 1000.0
        })
        .map_err(wrap)?;
    // The render stream.
    linker
        .func_wrap(
            m,
            "render_submit",
            |mut caller: Caller<'_, State>, kind: u32, pointer: u32, length: u32| {
                let memory = memory(&caller);
                let (data, state) = memory.data_and_store_mut(&mut caller);
                let graphics = state
                    .graphics
                    .as_mut()
                    .ok_or_else(|| wasmtime::Error::msg("render packet without graphics"))?;
                let reply = graphics
                    .packet(kind, slice(data, pointer, length)?)
                    .map_err(wasmtime::Error::msg)?;
                if kind == FIELD && !state.shown {
                    state.shown = true;
                    eprintln!(
                        "wasm host: first field {:.2} s after start",
                        state.started.elapsed().as_secs_f64()
                    );
                }
                Ok(reply as u32)
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "render_receive",
            |mut caller: Caller<'_, State>, pointer: u32, length: u32| {
                let memory = memory(&caller);
                let (data, state) = memory.data_and_store_mut(&mut caller);
                let reply = state.graphics.as_ref().map_or(&[][..], |g| g.reply());
                let output = slice_mut(data, pointer, length)?;
                let count = output.len().min(reply.len());
                output[..count].copy_from_slice(&reply[..count]);
                Ok(())
            },
        )
        .map_err(wrap)?;
    // The page session's imports: this host drives the machine session instead.
    linker
        .func_wrap(m, "input", |_: Caller<'_, State>, _: u32, _: u32| 0i32)
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "frame",
            |_: Caller<'_, State>, _: u32, _: u32, _: u32, _: u32, _: u32, _: f64| {},
        )
        .map_err(wrap)?;
    linker
        .func_wrap(m, "audio", |_: Caller<'_, State>, _: u32, _: u32| {})
        .map_err(wrap)?;
    linker
        .func_wrap(m, "rumble", |_: Caller<'_, State>, _: u32| {})
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "observed_pixels",
            |_: Caller<'_, State>, _: u32, _: u32| 0i32,
        )
        .map_err(wrap)?;
    linker
        .func_wrap(m, "hid_read", |_: Caller<'_, State>, _: u32, _: u32| -1i32)
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "hid_write",
            |_: Caller<'_, State>, _: u32, _: u32, _: u32, _: u32| 1i32,
        )
        .map_err(wrap)?;
    // The machine session's host: one import per `Host` method.
    linker
        .func_wrap(
            m,
            "host_controller",
            |mut caller: Caller<'_, State>, port: u32, field: u64, time: u64, output: u32| {
                let controller = caller
                    .data_mut()
                    .host
                    .controller(port as usize, field, time);
                let Some(controller) = controller else {
                    return Ok(0i32);
                };
                write_bytes(&mut caller, output, &abi::encode_controller(&controller))?;
                Ok(1)
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_remote",
            |mut caller: Caller<'_, State>, index: u32, field: u64, time: u64| {
                let state = caller.data_mut();
                state.reply.clear();
                if let Some(input) = state.host.remote(index as usize, field, time) {
                    state.reply = serde_json::to_vec(&input)?;
                }
                Ok(state.reply.len() as u32)
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_remote_extension",
            |mut caller: Caller<'_, State>, index: u32, field: u64| {
                caller
                    .data_mut()
                    .host
                    .remote_extension(index as usize, field)
                    .map_or(-1, |kind| abi::extension_code(kind) as i32)
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_picture_settings",
            |mut caller: Caller<'_, State>, field: u64, bits: u32| {
                let view = abi::picture_view(bits);
                caller
                    .data_mut()
                    .host
                    .sample_picture_settings(field, &mut || view);
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_mouse_remote_connection",
            |mut caller: Caller<'_, State>, connected: u32| {
                caller
                    .data_mut()
                    .host
                    .mouse_remote_connection(connected != 0);
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_remote_output",
            |mut caller: Caller<'_, State>, index: u32, leds: u32, rumble: u32| {
                caller
                    .data_mut()
                    .host
                    .remote_output(index as usize, leds as u8, rumble != 0);
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_rumble",
            |mut caller: Caller<'_, State>, channel: u32, mode: u32| {
                caller.data_mut().host.rumble(channel as usize, mode as u8);
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(m, "host_switches", |mut caller: Caller<'_, State>| {
            abi::switch_bits(caller.data_mut().host.switches())
        })
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_audio",
            |mut caller: Caller<'_, State>, time: u64, rate: u32, samples: u32| {
                let bytes = read_bytes(&caller, samples, 32)?;
                let mut block = AudioBlock {
                    time,
                    rate,
                    samples: [[0; 2]; 8],
                };
                for (pair, chunk) in block.samples.iter_mut().zip(bytes.as_chunks::<4>().0) {
                    *pair = [
                        i16::from_le_bytes([chunk[0], chunk[1]]),
                        i16::from_le_bytes([chunk[2], chunk[3]]),
                    ];
                }
                caller.data_mut().host.audio(block);
                Ok(())
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_present",
            |mut caller: Caller<'_, State>, header: u32, rgb: u32, length: u32| {
                let bytes = read_bytes(&caller, header, 48)?;
                let header: [u64; 6] = std::array::from_fn(|i| {
                    u64::from_le_bytes(bytes[8 * i..8 * i + 8].try_into().expect("eight bytes"))
                });
                let rgb = read_bytes(&caller, rgb, length)?;
                caller.data_mut().host.present(abi::frame(header, rgb));
                Ok(())
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_window_aspect",
            |mut caller: Caller<'_, State>, wide: u32| {
                caller.data_mut().host.window_aspect(wide != 0);
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(m, "host_yield_requested", |caller: Caller<'_, State>| {
            i32::from(caller.data().host.yield_requested())
        })
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_log",
            |mut caller: Caller<'_, State>, kind: u32, text: u32, length: u32| {
                let bytes = read_bytes(&caller, text, length)?;
                let line = String::from_utf8_lossy(&bytes);
                let host = &mut caller.data_mut().host;
                if kind == 1 {
                    host.transport_log(&line);
                } else {
                    host.log(&line);
                }
                Ok(())
            },
        )
        .map_err(wrap)?;
    linker
        .func_wrap(m, "host_wii_storage", |mut caller: Caller<'_, State>| {
            let state = caller.data_mut();
            let changes = state.host.wii_storage();
            state.reply = if changes.is_empty() {
                Vec::new()
            } else {
                serde_json::to_vec(&changes)?
            };
            Ok(state.reply.len() as u32)
        })
        .map_err(wrap)?;
    linker
        .func_wrap(
            m,
            "host_reply",
            |mut caller: Caller<'_, State>, pointer: u32, length: u32| {
                let reply = std::mem::take(&mut caller.data_mut().reply);
                let count = (length as usize).min(reply.len());
                write_bytes(&mut caller, pointer, &reply[..count])?;
                Ok(())
            },
        )
        .map_err(wrap)?;
    Ok(())
}

/// A running module instance.
struct Instance_ {
    store: Store<State>,
    instance: Instance,
    memory: Memory,
}

impl Instance_ {
    fn export<P: wasmtime::WasmParams, R: wasmtime::WasmResults>(
        &mut self,
        name: &str,
    ) -> Result<TypedFunc<P, R>> {
        self.instance
            .get_typed_func(&mut self.store, name)
            .map_err(|error| format!("module export {name}: {error}"))
    }

    /// Calls an export; a trap becomes the session's error.
    fn call<P: wasmtime::WasmParams, R: wasmtime::WasmResults>(
        &mut self,
        function: &TypedFunc<P, R>,
        parameters: P,
    ) -> Result<R> {
        function
            .call(&mut self.store, parameters)
            .map_err(|error| format!("game module stopped: {error:?}"))
    }

    fn take_message(&mut self, kind: u32) -> Option<Vec<u8>> {
        let messages = &mut self.store.data_mut().messages;
        let index = messages.iter().position(|(k, _)| *k == kind)?;
        messages.remove(index).map(|(_, bytes)| bytes)
    }

    /// The error text the last failing export sent.
    fn error(&mut self, fallback: &str) -> String {
        self.take_message(abi::SEND_ERROR).map_or_else(
            || fallback.into(),
            |bytes| String::from_utf8_lossy(&bytes).into(),
        )
    }

    /// Writes `bytes` to the module's scratch buffer and returns their length.
    fn buffer(&mut self, bytes: &[u8]) -> Result<u32> {
        let buffer = self.export::<u32, u32>("alchemii_buffer")?;
        let pointer = self.call(&buffer, bytes.len() as u32)?;
        let data = self.memory.data_mut(&mut self.store);
        slice_mut(data, pointer, bytes.len() as u32)
            .map_err(text)?
            .copy_from_slice(bytes);
        Ok(bytes.len() as u32)
    }
}

/// The exports a session calls often, looked up once.
struct Exports {
    run: TypedFunc<u64, i32>,
    metric: TypedFunc<u32, u64>,
    storage: TypedFunc<u32, i32>,
    card: TypedFunc<(u32, u32), i32>,
    /// `alchemii_machine_state`; modules built before save states lack it.
    state: Option<TypedFunc<(u32, u32), i32>>,
}

/// The machine inside a module instance.
pub struct WasmMachine {
    instance: Instance_,
    exports: Exports,
}

impl WasmMachine {
    fn metric(&mut self, which: u32) -> u64 {
        self.instance
            .call(&self.exports.metric, which)
            .unwrap_or_default()
    }

    fn call0<P: wasmtime::WasmParams>(&mut self, name: &str, parameters: P) -> Result<()> {
        let function = self.instance.export::<P, ()>(name)?;
        self.instance.call(&function, parameters)
    }

    fn status<P: wasmtime::WasmParams>(&mut self, name: &str, parameters: P) -> Result<i32> {
        let function = self.instance.export::<P, i32>(name)?;
        let status = self.instance.call(&function, parameters)?;
        if status < 0 {
            return Err(self.instance.error(&format!("{name} failed")));
        }
        Ok(status)
    }
}

impl Guest for WasmGuest {
    type Machine = WasmMachine;

    fn boot(
        &self,
        disc: &mut Disc,
        host: Box<dyn Host>,
        request: &BootRequest<'_>,
    ) -> Result<WasmMachine> {
        let mut instance = self.instantiate(host)?;
        instance.store.data_mut().disc_cache = disc.shared_cache();
        let boot = Boot {
            settings: request.settings.clone(),
            hardware: request.hardware.clone(),
            launched: request.launched,
            directory: self.disc.is_dir(),
            channel: disc.channel.is_some(),
            rom: !request.rom.is_empty(),
        };
        if boot.rom {
            instance.store.data_mut().rom = Some(request.rom.to_vec());
        }
        let length = instance.buffer(&serde_json::to_vec(&boot).map_err(text)?)?;
        let boot_export = instance.export::<u32, i32>("alchemii_machine_boot")?;
        if instance.call(&boot_export, length)? < 0 {
            return Err(instance.error("the game module did not boot"));
        }
        let exports = Exports {
            run: instance.export("alchemii_machine_run")?,
            metric: instance.export("alchemii_machine_metric")?,
            storage: instance.export("alchemii_machine_storage")?,
            card: instance.export("alchemii_machine_card")?,
            state: instance.export("alchemii_machine_state").ok(),
        };
        Ok(WasmMachine { instance, exports })
    }

    fn reads_disc_image(&self) -> bool {
        true
    }
}

impl SessionMachine for WasmMachine {
    fn time(&mut self) -> u64 {
        self.metric(abi::METRIC_TIME)
    }

    fn executed(&mut self) -> [u64; 2] {
        [
            self.metric(abi::METRIC_TRANSLATED),
            self.metric(abi::METRIC_FALLBACK),
        ]
    }

    fn idle_signature(&mut self) -> u64 {
        self.metric(abi::METRIC_IDLE)
    }

    fn run(&mut self, budget: u64) -> Stop {
        let status = match self.instance.call(&self.exports.run, budget) {
            Ok(status) => status,
            Err(error) => return Stop::Fatal(error),
        };
        match status {
            abi::RUN_BUDGET => Stop::Budget,
            abi::RUN_HALTED => Stop::Halted(self.metric(abi::METRIC_STOP_ARGUMENT) as u32),
            abi::RUN_STM => Stop::Stm(
                abi::stm_action(self.metric(abi::METRIC_STOP_ACTION) as u32),
                self.metric(abi::METRIC_STOP_ARGUMENT) as u32,
            ),
            abi::RUN_LAUNCH => Stop::Launch(self.metric(abi::METRIC_LAUNCH)),
            _ => Stop::Fatal(self.instance.error("the game module stopped")),
        }
    }

    fn complete_wii_reads(&mut self, disc: &mut Disc) -> Result<()> {
        // The module reads its disc itself during `run`: its next slice's reads get this time.
        disc.set_guest_time(self.time());
        Ok(())
    }

    fn complete(&mut self, _disc: &mut Disc, _request: ReadRequest) -> Result<()> {
        Ok(())
    }

    fn wii_storage_changes(&mut self, flush: bool) -> Vec<Change> {
        match self.instance.call(&self.exports.storage, u32::from(flush)) {
            Ok(1) => self
                .instance
                .take_message(abi::SEND_STORAGE)
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn card_changed(&mut self, slot: usize) -> Option<bool> {
        let status = self
            .instance
            .call(&self.exports.card, (slot as u32, abi::CARD_CHANGED))
            .ok()?;
        (status >= 0).then_some(status == 1)
    }

    fn card_image(&mut self, slot: usize) -> Option<Vec<u8>> {
        let status = self
            .instance
            .call(&self.exports.card, (slot as u32, abi::CARD_SEND))
            .ok()?;
        if status < 0 {
            return None;
        }
        let bytes = self.instance.take_message(abi::SEND_CARD)?;
        (bytes.first() == Some(&(slot as u8))).then(|| bytes[1..].to_vec())
    }

    fn card_saved(&mut self, slot: usize) {
        let _ = self
            .instance
            .call(&self.exports.card, (slot as u32, abi::CARD_SAVED));
    }

    fn insert_memory_card(&mut self, slot: alchemii_card::Slot, image: Vec<u8>) -> Result<()> {
        let length = self.instance.buffer(&image)?;
        let index = u32::from(slot != alchemii_card::Slot::A);
        self.status("alchemii_machine_insert_card", (index, length))
            .map(|_| ())
    }

    fn plug_remote_extension(
        &mut self,
        index: usize,
        kind: alchemii_wii::remote::ExtensionKind,
        motion_plus: bool,
    ) {
        let _ = self.call0(
            "alchemii_machine_plug",
            (
                index as u32,
                abi::extension_code(kind),
                u32::from(motion_plus),
            ),
        );
    }

    fn set_display_aspect_detection(&mut self, enabled: bool) {
        let _ = self.call0("alchemii_machine_aspect", u32::from(enabled));
    }

    fn force_fallback(&mut self, force: bool) {
        let _ = self.call0("alchemii_machine_fallback", u32::from(force));
    }

    fn attach_fast_dsp(&mut self, _quantum_ms: f64) -> Result<()> {
        // The module schedules its DSP itself; there is no native DSP thread to attach.
        Ok(())
    }

    fn enable_report(&mut self, samples: bool) {
        let _ = self.call0("alchemii_machine_enable_report", u32::from(samples));
    }

    fn attach_gpu(&mut self, gpu: &GpuWorker) -> Result<()> {
        self.instance.store.data_mut().graphics = Some(gpu.stream_sink()?);
        self.status("alchemii_machine_graphics", (1u32, 0u32))
            .map(|_| ())
    }

    fn take_diagnostics(&mut self) -> Vec<String> {
        if self.call0("alchemii_machine_diagnostics", ()).is_err() {
            return Vec::new();
        }
        let mut lines = Vec::new();
        while let Some(bytes) = self.instance.take_message(abi::SEND_DIAGNOSTIC) {
            lines.push(String::from_utf8_lossy(&bytes).into_owned());
        }
        lines
    }

    fn resolve_report_stack(&mut self) {}

    fn report(
        &mut self,
        transport: &VecDeque<String>,
        fields: u64,
        error: Option<&str>,
        fast: FastMode,
        audio_underruns: u64,
    ) -> Result<serde_json::Value> {
        let request = ReportRequest {
            transport: transport.clone(),
            fields,
            error: error.map(str::to_owned),
            fast: Some(fast),
            audio_underruns,
        };
        let length = self
            .instance
            .buffer(&serde_json::to_vec(&request).map_err(text)?)?;
        self.status("alchemii_machine_report", length)?;
        let bytes = self
            .instance
            .take_message(abi::SEND_REPORT)
            .ok_or("the game module sent no report")?;
        serde_json::from_slice(&bytes).map_err(text)
    }

    fn print_stats(&self) {}

    fn has_save_states(&mut self) -> bool {
        self.exports.state.is_some()
    }

    fn save_state(&mut self) -> Result<Vec<u8>> {
        let state = self
            .exports
            .state
            .clone()
            .ok_or("save states need a newer game module")?;
        if self.instance.call(&state, (abi::STATE_SAVE, 0))? < 0 {
            return Err(self
                .instance
                .error("the game module could not save its state"));
        }
        self.instance
            .take_message(abi::SEND_STATE)
            .ok_or_else(|| "the game module sent no state".into())
    }

    fn restore_state(&mut self, bytes: &[u8], resume: bool) -> Result<()> {
        const OLDER: &str = "the game was prepared by an older Alchemii";
        let state = self
            .exports
            .state
            .clone()
            .ok_or("save states need a newer game module")?;
        // An older module puts all files of the storage area back, those of other games too. It
        // does not know the operation for a resume, and says nothing about it.
        let length = self.instance.buffer(&[])?;
        if self.instance.call(&state, (abi::STATE_RESUME, length))? >= 0
            || self.instance.error(OLDER) == OLDER
        {
            return Err(OLDER.into());
        }
        let operation = if resume {
            abi::STATE_RESUME
        } else {
            abi::STATE_LOAD
        };
        let length = self.instance.buffer(bytes)?;
        if self.instance.call(&state, (operation, length))? < 0 {
            return Err(self
                .instance
                .error("the game module could not load the state"));
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        Ok(())
    }
}
