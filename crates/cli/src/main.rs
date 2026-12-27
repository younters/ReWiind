#![cfg_attr(test, allow(clippy::unwrap_used))]
#![deny(unsafe_code)]

mod branch_hints;
mod clang;
mod code_size;
#[cfg(feature = "gui")]
mod covers;
#[cfg(feature = "gui")]
mod drive;
mod emit;
#[cfg(feature = "gui")]
mod hand_over;
#[cfg(feature = "gui")]
mod home;
mod jobs;
mod launcher;
mod library;
mod lift;
mod pipeline;
#[cfg(feature = "gui")]
mod rune_home;
mod tiers;
#[cfg(feature = "gui")]
mod trouble;
mod wasm_host;
mod web;
mod web_server;

use alchemii_disc::Disc;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

fn main() {
    if let Err(error) = run() {
        eprintln!("alchemii: {error}");
        // For the home screen that started a game; a cause already given stays.
        alchemii_runtime::desktop::ending::trouble(
            alchemii_runtime::desktop::ending::Cause::of(&error.to_string()),
            &error,
        );
        std::process::exit(1);
    }
    // Closed because the system asked for it.
    if let Some(status) = alchemii_runtime::desktop::ending::status() {
        std::process::exit(status.into());
    }
}

/// Shows what is in a console backup and what becomes of it. With `yes`, also imports it.
#[cfg(feature = "gui")]
fn import_backup(
    image: &Path,
    keys: Option<&Path>,
    root: &Path,
    replace: &[String],
    yes: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let backup = alchemii_runtime::desktop::console_backup::Backup::open(image, keys)?;
    let mut items = std::collections::BTreeSet::new();
    for code in replace {
        let named = backup.named(code);
        if named.is_empty() {
            return Err(format!("The backup has nothing of yours called {code}.").into());
        }
        items.extend(named);
    }
    let report = if yes {
        backup.import(root, &items)?
    } else {
        backup.preview(root, &items)?
    };
    for line in &report.lines {
        println!("{line}");
    }
    for note in &report.notes {
        println!("{note}");
    }
    if yes {
        println!("Imported.");
    } else {
        println!(
            "Nothing is written yet. Add --yes to import, and --replace with a code in brackets to take the backup's in place of yours."
        );
    }
    Ok(())
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let usage = "usage: alchemii inspect <disc> [--json] | alchemii build <disc|wad> [--target triple|web] [--out dir | --site dir] [--storage dir] [--config file] [--pal | --ntsc] [--cycles n] [--desktop [--wasm]] [--register] [--gpu] [--no-cache] [--no-translate] [--fast-float] [--play [--split] [--compiler alchemii|llvm] [--play-tiers full|profile|compact]] [--play-profile file]... | alchemii run <disc|wad> [--out dir] [--config file] [--pal | --ntsc] [--cycles n] [--desktop] [--gpu] [--no-cache] [--no-translate] [--fast-float] [--play | --fast | --fast=names] [--play-tiers full|profile|compact] [--play-profile file]... [--display-widescreen off|aspect|auto] [--widescreen-hud center|stretch] [--anisotropy level] [--msaa samples] [--display-fit fill|whole] [--display-filter nearest|bilinear|sharp-bilinear|spatial] [--sharpness 0..1] [--texture-pack name|off] [--texture-dump on|off] [--vsync default|on|off] [--frame-pacing default|guest|immediate] | alchemii home [--storage dir] [--config file] [--real-remotes] [--folder dir]... | alchemii library [remove <code>] [--storage dir] | alchemii import-backup <image> [--keys file] [--replace code]... [--storage dir] [--yes] | alchemii remotes [--seconds n] [--trace] | alchemii serve <dir> [--port port] [--storage dir] [--disc path]... [--phone] [--phone-port port] [--phone-address ip] | alchemii replay-render <stream> [--scale 1..4] [--from-cycle cycle] [--measure-anisotropy level] [--measure-msaa samples] | alchemii graphics-worker <dir> [--target-dir dir]";
    let mut args = std::env::args_os().skip(1);
    let command = args.next().ok_or(usage)?;
    if command == "home" {
        let mut root = None;
        let mut config = None;
        let mut handover = None;
        let mut real_remotes = false;
        let mut folders = Vec::new();
        while let Some(arg) = args.next() {
            let mut path = || args.next().map(PathBuf::from).ok_or(usage);
            match arg.to_str() {
                Some("--storage") => root = Some(path()?),
                Some("--folder") => folders.push(path()?),
                Some("--config") => config = Some(path()?),
                Some("--handover") => handover = Some(path()?),
                Some("--real-remotes") => real_remotes = true,
                _ => return Err(usage.into()),
            }
        }
        let root = root.map_or_else(alchemii_runtime::desktop::default_storage_path, Ok)?;
        #[cfg(feature = "gui")]
        for folder in &folders {
            rune_home::add_folder(&root, folder)?;
        }
        #[cfg(not(feature = "gui"))]
        if let Some(folder) = folders.first() {
            return Err(format!("--folder {} needs the GUI build", folder.display()).into());
        }
        let message = handover
            .as_deref()
            .map(launcher::read_handover)
            .transpose()?
            .filter(|title| *title != alchemii_runtime::desktop::HOME_TITLE)
            .map(|title| {
                format!(
                    "Launch requested for {:08x}-{:08x}.",
                    title >> 32,
                    title as u32
                )
            });
        return home(&root, config.as_deref(), message.as_deref(), real_remotes);
    }
    if command == "library" {
        let mut root = None;
        let mut remove = None;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--storage") if root.is_none() => {
                    root = Some(PathBuf::from(args.next().ok_or(usage)?))
                }
                Some("remove") if remove.is_none() => remove = Some(args.next().ok_or(usage)?),
                _ => return Err(usage.into()),
            }
        }
        let root = root.map_or_else(alchemii_runtime::desktop::default_storage_path, Ok)?;
        return match remove {
            Some(code) => library::remove(&root, code.to_str().ok_or(usage)?),
            None => library::list(&root),
        };
    }
    #[cfg(feature = "gui")]
    if command == "import-backup" {
        let mut image = None;
        let mut keys = None;
        let mut root = None;
        let mut replace = Vec::new();
        let mut yes = false;
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or(usage);
            match arg.to_str() {
                Some("--keys") => keys = Some(PathBuf::from(value()?)),
                Some("--storage") => root = Some(PathBuf::from(value()?)),
                Some("--replace") => {
                    replace.push(value()?.into_string().map_err(|_| usage)?);
                }
                Some("--yes") => yes = true,
                Some(option) if option.starts_with("--") => return Err(usage.into()),
                _ if image.is_none() => image = Some(PathBuf::from(arg)),
                _ => return Err(usage.into()),
            }
        }
        let root = root.map_or_else(alchemii_runtime::desktop::default_storage_path, Ok)?;
        return import_backup(&image.ok_or(usage)?, keys.as_deref(), &root, &replace, yes);
    }
    #[cfg(feature = "window-shell")]
    if command == "remotes" {
        let mut seconds = None;
        let mut trace = false;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--seconds") => {
                    let value = args.next().ok_or(usage)?;
                    seconds = Some(value.to_str().ok_or(usage)?.parse()?);
                }
                Some("--trace") => trace = true,
                _ => return Err(usage.into()),
            }
        }
        return Ok(alchemii_runtime::desktop::watch_remotes(seconds, trace)?);
    }
    let input = PathBuf::from(args.next().ok_or(usage)?);
    // Not in the usage line: the home menu plays its game libraries this way (spec 01b).
    #[cfg(unix)]
    if command == "play" {
        let disc = PathBuf::from(args.next().ok_or("usage: alchemii play <library> <disc>")?);
        let options: Vec<_> = args.collect();
        if let Some(warning) = DEBUG_WARNING {
            eprintln!("alchemii: {warning}");
        }
        let window = cfg!(feature = "window") && !options.iter().any(|arg| arg == "--headless");
        #[cfg(feature = "gui")]
        alchemii_gui_rune::install();
        alchemii_runtime::desktop::ending::report_panics();
        let status = alchemii_runtime::game_library::play(&input, &disc, options, window)?;
        std::process::exit(status.into());
    }
    if command == "serve" {
        let mut port = 8000;
        let mut storage = None;
        let mut discs = Vec::new();
        let mut phone: Option<web_server::PhoneOptions> = None;
        while let Some(option) = args.next() {
            if option == "--phone" {
                phone.get_or_insert_default();
                continue;
            }
            let value = args.next().ok_or(usage)?;
            match option.to_str() {
                Some("--port") => port = value.to_str().ok_or(usage)?.parse()?,
                Some("--storage") => storage = Some(PathBuf::from(value)),
                Some("--disc") => discs.push(PathBuf::from(value)),
                Some("--phone-port") => {
                    phone.get_or_insert_default().port = Some(value.to_str().ok_or(usage)?.parse()?)
                }
                Some("--phone-address") => {
                    phone.get_or_insert_default().address =
                        Some(value.to_str().ok_or(usage)?.parse()?)
                }
                _ => return Err(usage.into()),
            }
        }
        return web_server::serve(&input, port, storage.as_deref(), &discs, phone);
    }
    if command == "graphics-worker" {
        let mut target = PathBuf::from("target");
        while let Some(option) = args.next() {
            match option.to_str() {
                Some("--target-dir") => target = PathBuf::from(args.next().ok_or(usage)?),
                _ => return Err(usage.into()),
            }
        }
        std::fs::create_dir_all(&input)?;
        return web::build_graphics(&target, &input);
    }
    let mut json = false;
    let mut out = PathBuf::from("out");
    let mut explicit_out = false;
    let mut site = None;
    let mut no_cache = false;
    let mut target = None;
    let mut translate = true;
    let mut fast_float = false;
    let mut play_codegen = false;
    let mut tier_options = tiers::TierOptions::default();
    let mut options = pipeline::Options::default();
    let mut pal = None;
    let mut cycles = None;
    let mut window = false;
    let mut register = false;
    let mut wasm = false;
    let mut split = false;
    let mut compiler = None;
    let mut gpu = false;
    let mut shell_args = Vec::new();
    let mut config_path = None;
    let mut storage = None;
    if command == "replay-render" {
        let mut scale = 1;
        let mut from_cycle = 0;
        let mut anisotropy = 1;
        let mut msaa = 1;
        while let Some(option) = args.next() {
            let value = args.next().ok_or(usage)?;
            let value = value.to_str().ok_or(usage)?;
            match option.to_str() {
                Some("--scale") => scale = value.parse()?,
                Some("--from-cycle") => from_cycle = value.parse()?,
                Some("--measure-anisotropy") => anisotropy = value.parse()?,
                Some("--measure-msaa") => msaa = value.parse()?,
                _ => return Err(usage.into()),
            }
        }
        alchemii_runtime::desktop::replay_with_presentation(
            &input, scale, from_cycle, anisotropy, msaa,
        )?;
        return Ok(());
    }
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--json") if command == "inspect" => json = true,
            Some("--out") if command != "inspect" => {
                explicit_out = true;
                out = PathBuf::from(args.next().ok_or("--out needs a directory")?)
            }
            Some("--site") if command == "build" => {
                site = Some(PathBuf::from(
                    args.next().ok_or("--site needs a directory")?,
                ));
            }
            Some("--target") if command == "build" => {
                target = Some(
                    args.next()
                        .ok_or("--target needs a triple")?
                        .into_string()
                        .map_err(|_| "target is not UTF-8")?,
                )
            }
            Some("--storage") if command == "build" => {
                storage = Some(PathBuf::from(
                    args.next().ok_or("--storage needs a directory")?,
                ));
            }
            Some("--desktop") if command != "inspect" => window = true,
            Some("--register") if command == "build" => register = true,
            Some("--wasm") if command == "build" => wasm = true,
            Some("--split") if command == "build" => split = true,
            Some("--compiler") if command == "build" => {
                let value = args.next().ok_or("--compiler needs a name")?;
                compiler = Some(emit::native::Compiler::parse(&value.to_string_lossy())?);
            }
            Some("--gpu") if command != "inspect" => gpu = true,
            Some("--") if command == "run" => {
                shell_args.extend(args);
                break;
            }
            Some(flag)
                if command == "run"
                    && (matches!(flag, "--play" | "--fast") || flag.starts_with("--fast=")) =>
            {
                shell_args.push(arg);
            }
            Some(
                flag @ ("--texture-pack"
                | "--texture-dump"
                | "--display-widescreen"
                | "--widescreen-hud"
                | "--display-fit"
                | "--display-filter"
                | "--sharpness"
                | "--anisotropy"
                | "--msaa"
                | "--vsync"
                | "--frame-pacing"),
            ) if command == "run" => {
                let value = args
                    .next()
                    .ok_or_else(|| format!("{flag} requires a value"))?;
                shell_args.extend([arg, value]);
            }
            Some("--fast-float") if command != "inspect" => fast_float = true,
            Some("--play" | "--fast=play") if command == "build" => play_codegen = true,
            Some("--play-tiers") if command != "inspect" => {
                let value = args.next().ok_or("--play-tiers needs a policy")?;
                tier_options.policy = Some(tiers::Policy::parse(
                    value.to_str().ok_or("--play-tiers needs a policy")?,
                )?);
            }
            Some("--play-profile") if command != "inspect" => {
                tier_options.profiles.push(PathBuf::from(
                    args.next().ok_or("--play-profile needs a file")?,
                ));
            }
            Some("--no-translate") if command != "inspect" => translate = false,
            Some("--no-cache") if command != "inspect" => no_cache = true,
            Some("--config") if command != "inspect" => {
                let path = PathBuf::from(args.next().ok_or("--config needs a file")?);
                options = pipeline::Options::load(&path)?;
                config_path = Some(path);
            }
            Some("--pal") if command != "inspect" => pal = Some(true),
            Some("--ntsc") if command != "inspect" => pal = Some(false),
            Some("--cycles") if command != "inspect" => {
                cycles = Some(
                    args.next()
                        .ok_or("--cycles needs a value")?
                        .to_str()
                        .ok_or("invalid cycle count")?
                        .parse()?,
                );
            }
            _ => return Err(format!("unknown option {arg:?}. {usage}").into()),
        }
    }
    if command == "run" {
        let config_args = config_path
            .iter()
            .flat_map(|path| [OsString::from("--config"), path.as_os_str().to_owned()]);
        play_codegen = alchemii_runtime::desktop::play_requested(
            config_args.chain(shell_args.iter().cloned()),
        )?;
    }
    if site.is_some() && fast_float && !play_codegen {
        return Err("use --play to include the Play variant in a site".into());
    }
    fast_float |= play_codegen;
    if tier_options.policy.is_some() && !play_codegen {
        return Err("--play-tiers needs --play".into());
    }
    options.fast_float = fast_float;
    options.play_codegen = play_codegen;
    options.window |= window;
    let explicit_renderer = shell_args
        .windows(2)
        .rev()
        .find(|pair| pair[0] == "--renderer");
    options.gpu |=
        options.uses_gpu() || gpu || explicit_renderer.is_some_and(|pair| pair[1] == "gpu");
    if command == "run" && (gpu || (!options.window && options.gpu)) && explicit_renderer.is_none()
    {
        shell_args.extend(["--renderer".into(), "gpu".into()]);
    }
    options.pal = pal.or(options.pal);
    options.cycles_per_instruction = cycles.or(options.cycles_per_instruction);
    match command.to_str() {
        Some("inspect") => inspect(&input, json),
        Some("build" | "run") => {
            if split && (wasm || !window || site.is_some()) {
                return Err("--split builds a desktop game: use it with build --desktop".into());
            }
            let host = if split {
                launcher::host
            } else {
                pipeline::host_target
            };
            let target = target.map_or_else(host, Ok)?;
            if compiler.is_some() && (!play_codegen || wasm || target == "web") {
                return Err("--compiler chooses what compiles native --play builds".into());
            }
            let compiler = match compiler {
                Some(compiler) => compiler,
                None => emit::native::Compiler::default(&target, split)?,
            };
            let policy = pipeline::BuildPolicy {
                no_cache,
                translate,
                split,
                compiler,
            };
            if wasm {
                if !window || site.is_some() || command != "build" {
                    return Err("--wasm builds a desktop game: use it with build --desktop".into());
                }
                let root =
                    storage.map_or_else(alchemii_runtime::desktop::default_storage_path, Ok)?;
                let module = wasm_host::build(&input, &out, &options, &tier_options, policy)?;
                let host = wasm_host::binary(&root)?;
                wasm_host::precompile(&host, &module)?;
                let listed = register || !explicit_out || {
                    let games = root.join("games");
                    out.canonicalize().is_ok_and(|out| {
                        games
                            .canonicalize()
                            .is_ok_and(|games| out.starts_with(games))
                    })
                };
                launcher::remember(&root, listed)?;
                if listed {
                    library::register(
                        &root,
                        &input,
                        &module,
                        &launcher::host()?,
                        &options,
                        Some(&host),
                        None,
                    )?;
                }
                println!("{}", module.display());
                return Ok(());
            }
            let executable = if let Some(site) = &site {
                if target != "web" || explicit_out {
                    return Err(
                        "--site requires --target web and supplies the output directory".into(),
                    );
                }
                web::build_site(site, &input, &options, &tier_options, policy)?
            } else {
                pipeline::build(&input, &out, &target, &options, &tier_options, policy, None)?
            };
            if command == "run" {
                let mut launch = std::process::Command::new(executable.canonicalize()?);
                launch.arg(input);
                if let Some(path) = &config_path {
                    launch.arg("--config").arg(path);
                }
                let root = launcher::storage_argument(&shell_args)
                    .map_or_else(alchemii_runtime::desktop::default_storage_path, Ok)?;
                launcher::run(&root, config_path.as_deref(), launch, &shell_args)?;
            } else {
                let root =
                    storage.map_or_else(alchemii_runtime::desktop::default_storage_path, Ok)?;
                let artifact = if target == "web" {
                    executable.with_file_name(if fast_float && site.is_some() {
                        web::PLAY_MODULE
                    } else {
                        "alchemii-game.wasm"
                    })
                } else {
                    executable.clone()
                };
                // Only builds meant for the home menu join the library: `--desktop` without
                // `--out`, or an explicit `--register` (the home menu passes it).
                // Builds into the library's own `games` folder count as registered too, and
                // so do `--site` builds: `serve` finds their disc images through the library.
                let managed = out.canonicalize().is_ok_and(|out| {
                    root.canonicalize()
                        .is_ok_and(|root| out.starts_with(root.join("games")))
                });
                let listed = register || (window && !explicit_out) || managed || site.is_some();
                launcher::remember(&root, listed)?;
                if listed {
                    let interface = split.then_some(alchemii_runtime::PLAY_INTERFACE_VERSION);
                    library::register(
                        &root, &input, &artifact, &target, &options, None, interface,
                    )?;
                }
                println!("{}", executable.display());
            }
            Ok(())
        }
        _ => Err(OsString::from(usage).to_string_lossy().into_owned().into()),
    }
}

/// Without the `gui` feature there is no home menu: the library is listed instead.
#[cfg(not(feature = "gui"))]
fn home(
    root: &Path,
    _config: Option<&Path>,
    message: Option<&str>,
    _real_remotes: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(message) = message {
        eprintln!("{message}");
    }
    library::list(root)
}

#[cfg(feature = "gui")]
use home::run as home;

/// The app's own runtime plays the game libraries (spec 01b), so how it was built decides
/// their speed.
const DEBUG_WARNING: Option<&str> = if cfg!(debug_assertions) {
    Some("This is a debug build of Alchemii, so games will be very slow. Build it with --release.")
} else {
    None
};

#[derive(serde::Serialize)]
struct SdkStamp<'a> {
    library: &'a str,
    address: u32,
    version: &'a str,
    pointer_addresses: Vec<u32>,
}

/// Read version records and their data pointers from the DOL.
fn sdk_stamps(disc: &Disc) -> Vec<SdkStamp<'_>> {
    let data: Vec<_> = disc
        .dol
        .data_sections()
        .filter_map(|section| Some((section.address?, section.bytes(&disc.dol_bytes).ok()?)))
        .collect();
    let mut stamps = Vec::new();
    for &(base, bytes) in &data {
        for (offset, window) in bytes.windows(3).enumerate() {
            if window != b"<< " {
                continue;
            }
            let tail = &bytes[offset..];
            let Some(end) = tail.iter().take(192).position(|&byte| byte == 0) else {
                continue;
            };
            let Ok(stamp) = std::str::from_utf8(&tail[..end]) else {
                continue;
            };
            let Some(tag) = stamp
                .strip_prefix("<< Dolphin SDK - ")
                .or_else(|| stamp.strip_prefix("<< RVL_SDK - "))
                .and_then(|text| text.strip_suffix(" >>"))
            else {
                continue;
            };
            let Some((library, version)) = tag.split_once('\t') else {
                continue;
            };
            let library = library.trim_end();
            if matches!(library, "GX" | "OS" | "AX")
                && version.starts_with("release build: ")
                && version.bytes().all(|byte| (b' '..=b'~').contains(&byte))
            {
                stamps.push(SdkStamp {
                    library,
                    address: base + offset as u32,
                    version: stamp,
                    pointer_addresses: Vec::new(),
                });
            }
        }
    }
    for stamp in &mut stamps {
        let pointer = stamp.address.to_be_bytes();
        stamp
            .pointer_addresses
            .extend(data.iter().flat_map(|&(base, bytes)| {
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .filter_map(move |(offset, &word)| {
                        (word == pointer).then_some(base + offset as u32 * 4)
                    })
            }));
    }
    stamps
}

fn inspect(input: &Path, json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let mut disc = Disc::open(input)?;
    disc.add_loadable_code()?;
    let regions = lift::regions(&disc);
    let discovered = lift::discover(&disc, &regions, &[]);
    let program = lift::lower_regions(&regions, &discovered.marks);
    let stats = program.stats;
    if json {
        let modules: Vec<_> = disc
            .modules
            .iter()
            .map(|(path, module, _)| serde_json::json!({"path": path, "module": module}))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "identity": disc.identity,
                "dol": disc.dol,
                "sdk_stamps": sdk_stamps(&disc),
                "files": disc.files,
                "directories": disc.directories,
                "modules": modules,
                "executables": disc
                    .executables
                    .iter()
                    .map(|(path, dol, _)| serde_json::json!({"path": path, "dol": dol}))
                    .collect::<Vec<_>>(),
                "uncovered_executable_bytes": stats.uncovered_executable_bytes,
                "discovery": stats,
                "discovery_report": discovered.report,
            }))?
        );
    } else {
        println!(
            "{:?} {} disc {} revision {}",
            disc.identity.console,
            disc.identity.identifier,
            disc.identity.disc_number,
            disc.identity.revision
        );
        println!("DOL entry {:#010x}", disc.dol.entry);
        for section in &disc.dol.sections {
            println!(
                "  {} {} offset {:#x} address {:#010x} size {:#x}",
                if section.executable { "text" } else { "data" },
                section.index,
                section.file_offset,
                section.address.unwrap_or_default(),
                section.size
            );
        }
        println!(
            "BSS address {:#010x} size {:#x}",
            disc.dol.bss_address, disc.dol.bss_size
        );
        for (path, module, _) in &disc.modules {
            println!("REL {} version {} {path}", module.id, module.version);
        }
        for (path, dol, _) in &disc.executables {
            println!("executable entry {:#010x} {path}", dol.entry);
        }
        for note in &disc.notes {
            println!("{note}");
        }
        for directory in &disc.directories {
            println!("  {directory}/");
        }
        for file in &disc.files {
            println!(
                "  {} offset {:#x} size {:#x}",
                file.path, file.offset, file.size
            );
        }
        println!(
            "discovered {} instruction sites ({} supported, {} invalid, {} unsupported), {} / {} executable bytes uncovered",
            stats.discovered_instructions,
            stats.decoded_instructions,
            stats.invalid_encodings,
            stats.unsupported_instructions,
            stats.uncovered_executable_bytes,
            stats.executable_bytes
        );
        println!(
            "evidence: {} entry, {} branch, {} relocation, {} data pointer, {} jump table, {} constructed, {} swept",
            stats.entry,
            stats.branch,
            stats.relocation,
            stats.data_pointer,
            stats.jump_table,
            stats.constructed,
            stats.swept
        );
        let report = &discovered.report;
        println!(
            "discovery: {} functions; {} confirmed and {} candidate instructions ({} candidates accepted, {} rejected with {} words); gap sweep added {} functions, {} instructions; {} words of inline data",
            report.functions,
            report.confirmed_instructions,
            report.candidate_instructions,
            report.accepted_candidates,
            report.rejected_candidates,
            report.rejected_words,
            report.swept_functions,
            report.swept_instructions,
            report.inline_data_words
        );
        for (mnemonic, count) in stats.unsupported_mnemonics {
            println!("  {mnemonic}: {count} unsupported sites");
        }
        for row in stats.invalid {
            println!(
                "invalid encoding {:#010x} at {:#010x} (module {}, section {})",
                row.word, row.address, row.module, row.section
            );
        }
        for row in stats.unsupported {
            println!(
                "unsupported {} at {:#010x} (module {}, section {})",
                row.instruction.unwrap_or_default(),
                row.address,
                row.module,
                row.section
            );
        }
    }
    Ok(())
}
