//! C ABI over Wasmtime for the Blood version, whose `alchemii` loads this library when it plays or
//! compiles a game's module. It knows nothing of games: each import of the module but the clocks goes to
//! one function of the program, with its number in the program's list of names.
//!
//! Numbers cross as 64 bits: an `i32` with zeros above it, floats as their bits. Handles are pointers from
//! here, and each one is used by one thread at a time.

use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    ffi::{CStr, c_char, c_void},
    path::{Path, PathBuf},
};
use wasmtime::{
    Caller, Config, Engine, Extern, Instance, Linker, Memory, Module, OptLevel, Store, Val, ValType,
};

type Result<T, E = String> = std::result::Result<T, E>;

/// Answers an import: the program's word, the import's number, its arguments and how many there are, the
/// module's memory and its length, and room for the result. Anything but 0 stops the module.
pub type Answer = unsafe extern "C" fn(u64, u32, *const u64, u32, *mut u8, u64, *mut u64) -> i32;

pub struct Compiled {
    engine: Engine,
    module: Module,
}

struct State {
    memory: Option<Memory>,
}

pub struct Running {
    store: Store<State>,
    instance: Instance,
}

thread_local! {
    static ERROR: RefCell<String> = const { RefCell::new(String::new()) };
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// Gives what `made` is, or keeps the error for `alchemii_wasm_error`.
fn keep<T>(made: Result<T>) -> Option<T> {
    made.map_err(|error| ERROR.set(error)).ok()
}

fn boxed<T>(made: Result<T>) -> *mut T {
    keep(made).map_or(std::ptr::null_mut(), |value| Box::into_raw(Box::new(value)))
}

fn engine() -> Result<Engine> {
    let mut config = Config::new();
    config
        .cranelift_opt_level(OptLevel::Speed)
        .parallel_compilation(true);
    Engine::new(&config).map_err(text)
}

/// Where the compiled code of `bytes` is kept: beside the module, named by its hash and by the version,
/// settings and processor of the engine. The same name as in crates/wasm-host.
fn cached_path(engine: &Engine, path: &Path, bytes: &[u8]) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let mut compatibility = std::hash::DefaultHasher::new();
    std::hash::Hash::hash(&engine.precompile_compatibility_hash(), &mut compatibility);
    hasher.update(std::hash::Hasher::finish(&compatibility).to_le_bytes());
    let digest: String = hasher.finalize()[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    path.with_extension(format!("{digest}.cwasm"))
}

fn save(module: &Module, path: &Path, cached: &Path) {
    let Ok(compiled) = module.serialize() else {
        return;
    };
    // The code of earlier modules goes. A failed write only costs the next start.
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
        let _ = std::fs::rename(&partial, cached);
    }
}

fn compile(path: &Path) -> Result<Compiled> {
    let engine = engine()?;
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let cached = cached_path(&engine, path, &bytes);
    if cached.is_file() {
        // SAFETY: The file is this engine's own compilation of these exact bytes, written by `save`;
        // Wasmtime checks the engine again.
        match unsafe { Module::deserialize_file(&engine, &cached) } {
            Ok(module) => return Ok(Compiled { engine, module }),
            Err(error) => eprintln!("wasm host: recompiling ({error})"),
        }
    }
    let started = std::time::Instant::now();
    let module = Module::new(&engine, &bytes).map_err(text)?;
    eprintln!(
        "wasm host: compiled {} in {:.1} s",
        path.display(),
        started.elapsed().as_secs_f64()
    );
    save(&module, path, &cached);
    Ok(Compiled { engine, module })
}

fn as_bits(value: &Val) -> u64 {
    match value {
        Val::I32(value) => u64::from(*value as u32),
        Val::I64(value) => *value as u64,
        Val::F32(bits) => u64::from(*bits),
        Val::F64(bits) => *bits,
        _ => 0,
    }
}

fn of_bits(kind: &ValType, bits: u64) -> Val {
    match kind {
        ValType::I64 => Val::I64(bits as i64),
        ValType::F32 => Val::F32(bits as u32),
        ValType::F64 => Val::F64(bits),
        _ => Val::I32(bits as i32),
    }
}

fn answer_import(
    caller: &mut Caller<'_, State>,
    answer: Answer,
    word: u64,
    number: u32,
    parameters: &[Val],
    results: &mut [Val],
    kinds: &[ValType],
) -> wasmtime::Result<()> {
    let mut words = [0; 16];
    for (word, value) in words.iter_mut().zip(parameters) {
        *word = as_bits(value);
    }
    let memory = caller.data().memory;
    let (data, length) = memory.map_or((std::ptr::null_mut(), 0), |memory| {
        (memory.data_ptr(&*caller), memory.data_size(&*caller) as u64)
    });
    let mut result = 0;
    let count = parameters.len().min(words.len()) as u32;
    // SAFETY: `answer` is the program's function for as long as the instance lives. All pointers are good
    // for the call, during which the module cannot run or grow its memory.
    let status = unsafe {
        answer(
            word,
            number,
            words.as_ptr(),
            count,
            data,
            length,
            &mut result,
        )
    };
    if status != 0 {
        return Err(wasmtime::Error::msg(format!(
            "import {number} of the game module failed"
        )));
    }
    if let (Some(place), Some(kind)) = (results.first_mut(), kinds.first()) {
        *place = of_bits(kind, result);
    }
    Ok(())
}

fn start(compiled: &Compiled, names: &str, answer: Answer, word: u64) -> Result<Running> {
    let mut linker = Linker::<State>::new(&compiled.engine);
    let names: Vec<&str> = names.split(' ').collect();
    for import in compiled.module.imports() {
        let Some(number) = names.iter().position(|name| *name == import.name()) else {
            continue;
        };
        let Some(kind) = import.ty().func().cloned() else {
            continue;
        };
        let kinds: Vec<ValType> = kind.results().collect();
        linker
            .func_new(
                import.module(),
                import.name(),
                kind,
                move |mut caller, parameters, results| {
                    answer_import(
                        &mut caller,
                        answer,
                        word,
                        number as u32,
                        parameters,
                        results,
                        &kinds,
                    )
                },
            )
            .map_err(text)?;
    }
    let started = std::time::Instant::now();
    linker
        .func_wrap("alchemii", "wall_seconds", move || {
            started.elapsed().as_secs_f64()
        })
        .map_err(text)?
        .func_wrap("alchemii", "clock_ms", move || {
            started.elapsed().as_secs_f64() * 1000.0
        })
        .map_err(text)?;
    linker
        .define_unknown_imports_as_traps(&compiled.module)
        .map_err(text)?;
    let mut store = Store::new(&compiled.engine, State { memory: None });
    let instance = linker
        .instantiate(&mut store, &compiled.module)
        .map_err(text)?;
    let memory = instance
        .get_memory(&mut store, "memory")
        .ok_or("the module exports no memory")?;
    store.data_mut().memory = Some(memory);
    Ok(Running { store, instance })
}

fn call(running: &mut Running, name: &str, arguments: &[u64]) -> Result<u64> {
    let Some(Extern::Func(function)) = running.instance.get_export(&mut running.store, name) else {
        return Err(format!("module export {name}: not found"));
    };
    let kind = function.ty(&running.store);
    if kind.params().len() != arguments.len() || kind.results().len() > 1 {
        return Err(format!("module export {name}: other arguments"));
    }
    let parameters: Vec<Val> = kind
        .params()
        .zip(arguments)
        .map(|(kind, bits)| of_bits(&kind, *bits))
        .collect();
    let mut results = vec![Val::I32(0); kind.results().len()];
    function
        .call(&mut running.store, &parameters, &mut results)
        .map_err(|error| format!("game module stopped: {error:?}"))?;
    Ok(results.first().map_or(0, as_bits))
}

/// # Safety
/// `text` is a C string.
unsafe fn string(text: *const c_char) -> String {
    // SAFETY: By the contract of this function.
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

/// # Safety
/// `items` has `count` items for as long as the slice is used, or there are none.
unsafe fn slice<'a, T>(items: *const T, count: u64) -> &'a [T] {
    if count == 0 {
        return &[];
    }
    // SAFETY: By the contract of this function.
    unsafe { std::slice::from_raw_parts(items, count as usize) }
}

/// Copies the last error of this thread as far as it fits, and gives its whole length.
///
/// # Safety
/// `out` has room for `length` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alchemii_wasm_error(out: *mut u8, length: u64) -> u64 {
    ERROR.with_borrow(|error| {
        let count = error.len().min(length as usize);
        // SAFETY: By the contract of this function.
        unsafe { out.copy_from_nonoverlapping(error.as_ptr(), count) };
        error.len() as u64
    })
}

/// Compiles the module at `path`, or loads the code that was kept beside it. Null after an error.
///
/// # Safety
/// `path` is a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alchemii_wasm_compile(path: *const c_char) -> *mut Compiled {
    // SAFETY: By the contract of this function.
    boxed(compile(Path::new(&unsafe { string(path) })))
}

/// # Safety
/// `compiled` is from `alchemii_wasm_compile`, and not used again. What was started from it may go on.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alchemii_wasm_free(compiled: *mut Compiled) {
    // SAFETY: By the contract of this function.
    drop(unsafe { Box::from_raw(compiled) });
}

/// Starts the module. `names` are the imports that `answer` knows, with spaces between them; each call gets
/// `word`. Null after an error.
///
/// # Safety
/// `compiled` is from `alchemii_wasm_compile`, `names` a C string and `answer` a function of that type that
/// lives as long as the program.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alchemii_wasm_start(
    compiled: *const Compiled,
    names: *const c_char,
    answer: *const c_void,
    word: u64,
) -> *mut Running {
    // SAFETY: By the contract of this function.
    let (compiled, names, answer) = unsafe {
        (
            &*compiled,
            string(names),
            std::mem::transmute::<*const c_void, Answer>(answer),
        )
    };
    boxed(start(compiled, &names, answer, word))
}

/// Ends what `alchemii_wasm_start` gave.
///
/// # Safety
/// `running` is from there, and not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alchemii_wasm_end(running: *mut Running) {
    // SAFETY: By the contract of this function.
    drop(unsafe { Box::from_raw(running) });
}

/// Whether the module has the export: 1 or 0.
///
/// # Safety
/// `running` is from `alchemii_wasm_start`, and `name` a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alchemii_wasm_has(running: *mut Running, name: *const c_char) -> i32 {
    // SAFETY: By the contract of this function.
    let (running, name) = unsafe { (&mut *running, string(name)) };
    i32::from(
        running
            .instance
            .get_func(&mut running.store, &name)
            .is_some(),
    )
}

/// Calls an export. 0, with its result in `result`, or 1 after an error.
///
/// # Safety
/// `running` is from `alchemii_wasm_start`, `name` a C string, `arguments` has `count` numbers and `result`
/// room for one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alchemii_wasm_call(
    running: *mut Running,
    name: *const c_char,
    arguments: *const u64,
    count: u64,
    result: *mut u64,
) -> i32 {
    // SAFETY: By the contract of this function.
    let (running, name, arguments) =
        unsafe { (&mut *running, string(name), slice(arguments, count)) };
    match keep(call(running, &name, arguments)) {
        Some(value) => {
            // SAFETY: By the contract of this function.
            unsafe { result.write(value) };
            0
        }
        None => 1,
    }
}

/// Copies bytes into the module's memory: 0, or 1 when they do not fit there.
///
/// # Safety
/// `running` is from `alchemii_wasm_start`, and `bytes` has `length` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alchemii_wasm_write(
    running: *mut Running,
    at: u64,
    bytes: *const u8,
    length: u64,
) -> i32 {
    // SAFETY: By the contract of this function.
    let (running, bytes) = unsafe { (&mut *running, slice(bytes, length)) };
    let Some(memory) = running.store.data().memory else {
        return 1;
    };
    i32::from(
        memory
            .write(&mut running.store, at as usize, bytes)
            .is_err(),
    )
}
