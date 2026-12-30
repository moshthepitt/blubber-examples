//! Codegen helper (`cargo run -p xtask -- codegen [--check]`).
//!
//! Exports compiled `AccountExport` definitions directly from the Rust
//! example crates via `blubber::export_schema_json` and renders
//! TypeScript (`blubber-client` + `@solana/kit`) modules via `blubber-codegen`.

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use blubber::{export_schema_json, AccountExport};
use blubber_codegen::{emit_codama_adapter, emit_typescript, load_schema_json, TsEmitOptions};

struct ExampleCodegen {
    ts_rel: &'static str,
    codama_rel: Option<(&'static str, &'static str)>,
    accounts: Vec<AccountExport>,
}

fn examples() -> Vec<ExampleCodegen> {
    vec![
        ExampleCodegen {
            ts_rel: "examples/01-todo-notes/ts/schema.ts",
            codama_rel: None,
            accounts: vec![blubber_example_todo_notes::Board::EXPORT],
        },
        ExampleCodegen {
            ts_rel: "examples/02-allowlist-vault/ts/schema.ts",
            codama_rel: None,
            accounts: vec![blubber_example_allowlist_vault::VaultConfig::EXPORT],
        },
        ExampleCodegen {
            ts_rel: "examples/03-launchpad/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_launchpad::GlobalConfig::EXPORT,
                blubber_example_launchpad::Curve::EXPORT,
            ],
        },
        ExampleCodegen {
            ts_rel: "examples/04-clob/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_clob::MarketHeader::EXPORT,
                blubber_example_clob::BidsBook::EXPORT,
                blubber_example_clob::AsksBook::EXPORT,
                blubber_example_clob::Seats::EXPORT,
            ],
        },
        ExampleCodegen {
            ts_rel: "examples/05-agent-wallet/ts/schema.ts",
            codama_rel: None,
            accounts: vec![blubber_example_agent_wallet::AgentWallet::EXPORT],
        },
        ExampleCodegen {
            ts_rel: "examples/06-anchor-dropin/ts/schema.ts",
            codama_rel: Some((
                "examples/06-anchor-dropin/ts/codama-accounts.ts",
                "./schema.ts",
            )),
            accounts: vec![
                blubber_example_anchor_dropin::TreasuryLedger::EXPORT,
                blubber_example_anchor_dropin::BalanceLedger::EXPORT,
            ],
        },
        ExampleCodegen {
            ts_rel: "examples/07-plugin-asset/ts/schema.ts",
            codama_rel: Some((
                "examples/07-plugin-asset/ts/codama-accounts.ts",
                "./schema.ts",
            )),
            accounts: vec![blubber_example_plugin_asset::Asset::EXPORT],
        },
        ExampleCodegen {
            ts_rel: "examples/08-prediction-market/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_prediction_market::Market::EXPORT,
                blubber_example_prediction_market::UserPortfolio::EXPORT,
            ],
        },
        ExampleCodegen {
            ts_rel: "examples/09-margin-account/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_margin_account::MarketRegistry::EXPORT,
                blubber_example_margin_account::MarginAccountV1::EXPORT,
                blubber_example_margin_account::MarginAccountV2::EXPORT,
            ],
        },
        ExampleCodegen {
            ts_rel: "examples/10-sparse-clmm/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_sparse_clmm::Pool::EXPORT,
                blubber_example_sparse_clmm::Position::EXPORT,
            ],
        },
        ExampleCodegen {
            ts_rel: "examples/11-ore-clone/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_ore_clone::Protocol::EXPORT,
                blubber_example_ore_clone::RoundArchive::EXPORT,
                blubber_example_ore_clone::MinerAccount::EXPORT,
            ],
        },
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
    for ex in examples() {
        let json = export_schema_json(&ex.accounts)
            .map_err(|e| format!("schema export failed for `{}`: {e}", ex.ts_rel))?;
        let doc = load_schema_json(&json)
            .map_err(|e| format!("codegen load failed for `{}`: {e}", ex.ts_rel))?;
        let ts = emit_typescript(
            &doc,
            &TsEmitOptions {
                emit_kit_helpers: true,
                program_id: None,
            },
        );
        let dst = root.join(ex.ts_rel);
        write_or_check(&dst, &ts, check)?;
        if let Some((codama_rel, import_path)) = ex.codama_rel {
            let codama = emit_codama_adapter(&doc, import_path);
            write_or_check(&root.join(codama_rel), &codama, check)?;
        }
        generated += 1;
    }
    if check {
        println!("codegen --check: PASS ({generated} examples up to date)");
    } else {
        println!("codegen: wrote TypeScript clients for {generated} examples");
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
