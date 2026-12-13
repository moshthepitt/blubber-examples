//! Codegen helper (`cargo run -p xtask -- codegen [--check]`).
//!
//! Calls the `blubber-codegen` library pinned in `Cargo.lock` so local runs
//! and CI always produce identical TypeScript files.

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use blubber_codegen::{emit_typescript, parse_paths, TsEmitOptions};

const EXAMPLES: &[(&str, &str)] = &[
    (
        "examples/01-todo-notes/src/state.rs",
        "examples/01-todo-notes/ts/schema.ts",
    ),
    (
        "examples/02-allowlist-vault/src/state.rs",
        "examples/02-allowlist-vault/ts/schema.ts",
    ),
    (
        "examples/03-launchpad/src/state.rs",
        "examples/03-launchpad/ts/schema.ts",
    ),
    (
        "examples/04-clob/src/state.rs",
        "examples/04-clob/ts/schema.ts",
    ),
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives at workspace root")
        .to_path_buf()
}

fn run_codegen(check: bool) -> Result<(), String> {
    let root = repo_root();
    let mut generated = 0usize;
    for &(src_rel, dst_rel) in EXAMPLES {
        let src = root.join(src_rel);
        if !src.is_file() {
            return Err(format!("missing schema source `{}`", src.display()));
        }
        let doc = parse_paths(std::slice::from_ref(&src))
            .map_err(|e| format!("codegen parse failed for `{src_rel}`: {e}"))?;
        let ts = emit_typescript(
            &doc,
            &TsEmitOptions {
                emit_kit_helpers: true,
            },
        );
        let dst = root.join(dst_rel);
        write_or_check(&dst, &ts, check)?;
        generated += 1;
    }
    if check {
        println!("codegen --check: PASS ({generated} examples up to date)");
    } else {
        println!("codegen: wrote {generated} TypeScript schema files");
    }
    Ok(())
}

fn write_or_check(path: &Path, content: &str, check: bool) -> Result<(), String> {
    if check {
        let existing = fs::read_to_string(path).map_err(|_| {
            format!(
                "--check failed: `{}` does not exist (run `cargo run -p xtask -- codegen`)",
                path.display()
            )
        })?;
        if existing != content {
            return Err(format!(
                "--check failed: `{}` is out of date (run `cargo run -p xtask -- codegen`)",
                path.display()
            ));
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create `{}`: {e}", parent.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("failed to write `{}`: {e}", path.display()))
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let res = match args.as_slice() {
        [cmd] if cmd == "codegen" => run_codegen(false),
        [cmd, flag] if cmd == "codegen" && flag == "--check" => run_codegen(true),
        _ => Err("usage: cargo run -p xtask -- codegen [--check]".to_string()),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
