use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use nova_delta::{apply_patch, create_patch, sha256_file};

const USAGE: &str = "\
nova-delta — BSDIFF40 binary delta generator and applier for Nova

USAGE:
  nova-delta diff --old <OLD> --new <NEW> --out <PATCH> [--json]
  nova-delta apply --old <OLD> --patch <PATCH> --out <NEW> [--patch-sha256 <HEX>] [--to-sha256 <HEX>] [--to-size <BYTES>] [--json]
  nova-delta sha256 <FILE>
  nova-delta --help | --version
";

fn main() -> ExitCode {
    match run(std::env::args_os().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<OsString>) -> Result<(), String> {
    let Some(cmd_os) = args.first() else {
        print!("{USAGE}");
        return Err("missing subcommand (expected: diff, apply, sha256)".to_string());
    };
    let cmd = cmd_os.to_string_lossy();
    let rest = &args[1..];

    match cmd.as_ref() {
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
            Ok(())
        }
        "-V" | "--version" => {
            println!("nova-delta {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "diff" => run_diff(rest),
        "apply" => run_apply(rest),
        "sha256" => run_sha256(rest),
        other => Err(format!(
            "unknown subcommand '{other}' (expected: diff, apply, sha256)"
        )),
    }
}

fn take_value<'a>(
    flag: &str,
    inline: Option<OsString>,
    args: &'a [OsString],
    idx: &mut usize,
) -> Result<OsString, String> {
    if let Some(val) = inline {
        return Ok(val);
    }
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn split_flag(arg: &OsString) -> (String, Option<OsString>) {
    let lossy = arg.to_string_lossy();
    if let Some((name, val)) = lossy.split_once('=') {
        if name.starts_with("--") {
            return (name.to_string(), Some(OsString::from(val)));
        }
    }
    (lossy.into_owned(), None)
}

fn run_diff(args: &[OsString]) -> Result<(), String> {
    let mut old_path: Option<PathBuf> = None;
    let mut new_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag.as_str() {
            "-h" | "--help" => {
                println!("USAGE: nova-delta diff --old <OLD> --new <NEW> --out <PATCH> [--json]");
                return Ok(());
            }
            "--old" => old_path = Some(PathBuf::from(take_value("--old", inline, args, &mut i)?)),
            "--new" => new_path = Some(PathBuf::from(take_value("--new", inline, args, &mut i)?)),
            "--out" => out_path = Some(PathBuf::from(take_value("--out", inline, args, &mut i)?)),
            "--json" => {
                if inline.is_some() {
                    return Err("--json does not take a value".to_string());
                }
                as_json = true;
            }
            other => return Err(format!("unexpected argument for diff: {other}")),
        }
        i += 1;
    }

    let old_path = old_path.ok_or("missing required flag --old <OLD>")?;
    let new_path = new_path.ok_or("missing required flag --new <NEW>")?;
    let out_path = out_path.ok_or("missing required flag --out <PATCH>")?;

    let summary = create_patch(&old_path, &new_path, &out_path).map_err(|e| e.to_string())?;
    if as_json {
        let line = serde_json::to_string(&summary).map_err(|e| e.to_string())?;
        println!("{line}");
    } else {
        println!(
            "patch={} size={} sha256={} fromSize={} toSize={} algorithm={}",
            out_path.display(),
            summary.patch_size,
            summary.patch_sha256,
            summary.from_size,
            summary.to_size,
            summary.algorithm
        );
    }
    Ok(())
}

fn run_apply(args: &[OsString]) -> Result<(), String> {
    let mut old_path: Option<PathBuf> = None;
    let mut patch_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut patch_sha256: Option<String> = None;
    let mut to_sha256: Option<String> = None;
    let mut to_size: Option<u64> = None;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag.as_str() {
            "-h" | "--help" => {
                println!(
                    "USAGE: nova-delta apply --old <OLD> --patch <PATCH> --out <NEW> [--patch-sha256 <HEX>] [--to-sha256 <HEX>] [--to-size <BYTES>] [--json]"
                );
                return Ok(());
            }
            "--old" => old_path = Some(PathBuf::from(take_value("--old", inline, args, &mut i)?)),
            "--patch" => {
                patch_path = Some(PathBuf::from(take_value("--patch", inline, args, &mut i)?))
            }
            "--out" => out_path = Some(PathBuf::from(take_value("--out", inline, args, &mut i)?)),
            "--patch-sha256" => {
                let v = take_value("--patch-sha256", inline, args, &mut i)?;
                patch_sha256 = Some(v.to_string_lossy().into_owned());
            }
            "--to-sha256" => {
                let v = take_value("--to-sha256", inline, args, &mut i)?;
                to_sha256 = Some(v.to_string_lossy().into_owned());
            }
            "--to-size" => {
                let v = take_value("--to-size", inline, args, &mut i)?;
                let s = v.to_string_lossy();
                let parsed = s
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| format!("invalid integer for --to-size: {s}"))?;
                to_size = Some(parsed);
            }
            "--json" => {
                if inline.is_some() {
                    return Err("--json does not take a value".to_string());
                }
                as_json = true;
            }
            other => return Err(format!("unexpected argument for apply: {other}")),
        }
        i += 1;
    }

    let old_path = old_path.ok_or("missing required flag --old <OLD>")?;
    let patch_path = patch_path.ok_or("missing required flag --patch <PATCH>")?;
    let out_path = out_path.ok_or("missing required flag --out <NEW>")?;

    let summary = apply_patch(
        &old_path,
        &patch_path,
        &out_path,
        patch_sha256.as_deref(),
        to_sha256.as_deref(),
        to_size,
    )
    .map_err(|e| e.to_string())?;

    if as_json {
        let line = serde_json::to_string(&summary).map_err(|e| e.to_string())?;
        println!("{line}");
    } else {
        println!(
            "out={} toSize={} toSha256={} patchSha256={}",
            out_path.display(),
            summary.to_size,
            summary.to_sha256,
            summary.patch_sha256
        );
    }
    Ok(())
}

fn run_sha256(args: &[OsString]) -> Result<(), String> {
    if args.len() == 1 {
        let s = args[0].to_string_lossy();
        if s == "-h" || s == "--help" {
            println!("USAGE: nova-delta sha256 <FILE>");
            return Ok(());
        }
    }
    let path = match args {
        [flag, file] if flag == "--" => PathBuf::from(file),
        [file] if !file.to_string_lossy().starts_with('-') => PathBuf::from(file),
        [] => return Err("missing required <FILE> argument for sha256".to_string()),
        _ => return Err("expected exactly one <FILE> argument for sha256".to_string()),
    };

    let digest = sha256_file(&path).map_err(|e| e.to_string())?;
    println!("{digest}");
    Ok(())
}
