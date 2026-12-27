// Test driver for the pinned loader. The unmodified build supplies the oracle.
use porpoise_cafe::{launch, loader, native};
use std::{env, path::PathBuf, process::ExitCode};

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1).peekable();
    let command = args.next().ok_or("expected inspect or run")?;
    let input = PathBuf::from(args.next().ok_or("missing source")?);
    let mut selection = loader::Selection::default();
    let mut verify = false;
    while let Some(flag) = args.peek() {
        let dest = match flag.as_str() {
            "--application" => {
                selection.application = true;
                args.next();
                continue;
            }
            "--verify-archive" if command == "inspect" => {
                verify = true;
                args.next();
                continue;
            }
            "--rpx" => &mut selection.rpx,
            "--title-id" => &mut selection.title_id,
            "--update-version" => &mut selection.update_version,
            _ => break,
        };
        args.next();
        *dest = Some(args.next().ok_or("missing selection value")?);
    }
    let found = loader::open(&input, &selection, verify);
    if command == "inspect" && args.peek().is_none() {
        println!(
            "{}",
            serde_json::json!({"wii_u": {
                "source":found.source, "link":found.link, "diagnostics":found.diagnostics
            }})
        );
        return found.error.map_or(Ok(()), Err);
    }
    if command != "run" {
        return Err("expected inspect or run and valid options".into());
    }
    let options = launch::Options::parse(args.map(Into::into))?;
    let identity = found
        .image
        .as_ref()
        .ok_or_else(|| launch::cannot_launch(&found))?
        .identity
        .clone();
    drop(found);
    launch::run(&input, &selection, &identity, &native::FALLBACK, options)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("{reason}");
            ExitCode::FAILURE
        }
    }
}
