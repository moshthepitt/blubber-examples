//! Codegen helper (`cargo run -p xtask -- codegen [--check]`).
//!
//! Exports compiler-resolved `AccountMeta` schemas directly from the compiled
//! Rust example crates via `blubber::meta::export_schema_json` and renders
//! TypeScript (`blubber-client` + `@solana/kit`) modules via `blubber-codegen`.

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use blubber::meta::{export_schema_json, AccountMeta};
use blubber_codegen::{emit_typescript, load_schema_json, TsEmitOptions};

fn examples() -> Vec<(&'static str, Vec<AccountMeta>)> {
    vec![
        (
            "examples/01-todo-notes/ts/schema.ts",
            vec![blubber_example_todo_notes::Board::META],
        ),
        (
            "examples/02-allowlist-vault/ts/schema.ts",
            vec![blubber_example_allowlist_vault::VaultConfig::META],
        ),
        (
            "examples/03-launchpad/ts/schema.ts",
            vec![
                blubber_example_launchpad::GlobalConfig::META,
                blubber_example_launchpad::Curve::META,
            ],
        ),
        (
            "examples/04-clob/ts/schema.ts",
            vec![
                blubber_example_clob::MarketHeader::META,
                blubber_example_clob::BidsBook::META,
                blubber_example_clob::AsksBook::META,
                blubber_example_clob::Seats::META,
            ],
        ),
        (
            "examples/05-agent-wallet/ts/schema.ts",
            vec![blubber_example_agent_wallet::AgentWallet::META],
        ),
    ]
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives at workspace root")
        .to_path_buf()
}

fn run_codegen(check: bool) -> Result<(), String> {
    let root = repo_root();
    let mut generated = 0usize;
    for (dst_rel, accounts) in examples() {
        let json = export_schema_json(&accounts)
            .map_err(|e| format!("schema export failed for `{dst_rel}`: {e}"))?;
        let doc = load_schema_json(&json)
            .map_err(|e| format!("codegen load failed for `{dst_rel}`: {e}"))?;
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
