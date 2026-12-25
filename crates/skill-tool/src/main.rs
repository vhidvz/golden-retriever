//! `skill-tool`: `pack` and `check` for executable marketplace skills.

use serde_json::{Value, json};
use skill_tool::{PackOptions, ToolError, check, pack};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
skill-tool - executable marketplace skill packer and checker

USAGE:
    skill-tool check --manifest <manifest.json> --component <component.wasm>
    skill-tool pack --manifest <manifest.json> --component <component.wasm> --out <package.grsk2>
                    [--public-manifest <manifest.public.json>] [--force]
    skill-tool --help | --version

Both commands print a JSON summary. `check` reports imports/exports as unavailable in this phase
rather than guessing; it validates the manifest, component size/hash, permissions, limits and the
GRSK2 container round-trip. `pack` writes a deterministic GRSK2 container and, with
--public-manifest, the compact sorted-key public manifest JSON. No key material is used or read.
";

enum Command {
    Help,
    Version,
    Check { manifest: PathBuf, component: PathBuf },
    Pack(PackOptions),
}

fn take_value(args: &mut impl Iterator<Item = String>, name: &str) -> Result<String, ToolError> {
    args.next().ok_or_else(|| ToolError::Usage(format!("{name} needs a value")))
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Command, ToolError> {
    let Some(command) = args.next() else {
        return Err(ToolError::Usage("missing command; use --help".into()));
    };
    match command.as_str() {
        "--help" | "-h" | "help" => return Ok(Command::Help),
        "--version" | "-V" => return Ok(Command::Version),
        "check" | "pack" => {}
        other => return Err(ToolError::Usage(format!("unknown command: {other}; use --help"))),
    }

    let mut manifest = None;
    let mut component = None;
    let mut out = None;
    let mut public_manifest = None;
    let mut force = false;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--manifest" => manifest = Some(PathBuf::from(take_value(&mut args, "--manifest")?)),
            "--component" => component = Some(PathBuf::from(take_value(&mut args, "--component")?)),
            "--out" if command == "pack" => out = Some(PathBuf::from(take_value(&mut args, "--out")?)),
            "--public-manifest" if command == "pack" => public_manifest = Some(PathBuf::from(take_value(&mut args, "--public-manifest")?)),
            "--force" if command == "pack" => force = true,
            other => return Err(ToolError::Usage(format!("unknown argument for {command}: {other}"))),
        }
    }
    let manifest = manifest.ok_or_else(|| ToolError::Usage("--manifest is required".into()))?;
    let component = component.ok_or_else(|| ToolError::Usage("--component is required".into()))?;
    if command == "check" {
        return Ok(Command::Check { manifest, component });
    }
    let out = out.ok_or_else(|| ToolError::Usage("--out is required".into()))?;
    Ok(Command::Pack(PackOptions { manifest, component, out, public_manifest, force }))
}

fn run() -> Result<Option<Value>, ToolError> {
    match parse_args(std::env::args().skip(1))? {
        Command::Help => {
            print!("{USAGE}");
            Ok(None)
        }
        Command::Version => Ok(Some(json!({"ok": true, "version": env!("CARGO_PKG_VERSION")}))),
        Command::Check { manifest, component } => check(&manifest, &component).map(Some),
        Command::Pack(options) => pack(&options).map(Some),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(Some(summary)) => match serde_json::to_string_pretty(&summary) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(_) => ExitCode::FAILURE,
        },
        Ok(None) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", json!({"ok": false, "code": error.code(), "message": error.message()}));
            ExitCode::FAILURE
        }
    }
}
