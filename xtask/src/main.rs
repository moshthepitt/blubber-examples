//! Codegen and static security/doc audit helper (`cargo run -p xtask -- codegen [--check] | check-handlers | check-docs`).
//!
//! Exports compiled `AccountExport` and standalone `WireDescriptor` definitions
//! directly from the Rust example crates via `blubber::export_schema_json` and
//! `blubber::export_schema_json_with_types`, then renders TypeScript
//! (`blubber-client` + `@solana/kit`) modules via `blubber-codegen`.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use blubber::identity::WireDescriptor;
use blubber::{export_schema_json, export_schema_json_with_types, AccountExport, Schema};
use blubber_codegen::{emit_codama_adapter, emit_typescript, load_schema_json, TsEmitOptions};

struct ExampleCodegen {
    ts_rel: &'static str,
    codama_rel: Option<(&'static str, &'static str)>,
    accounts: Vec<AccountExport>,
    types: Vec<&'static WireDescriptor>,
}

fn examples() -> Vec<ExampleCodegen> {
    vec![
        ExampleCodegen {
            ts_rel: "examples/01-todo-notes/ts/schema.ts",
            codama_rel: None,
            accounts: vec![blubber_example_todo_notes::Board::EXPORT],
            types: vec![<blubber_example_todo_notes::TodoIx as Schema>::WIRE_DESCRIPTOR],
        },
        ExampleCodegen {
            ts_rel: "examples/02-allowlist-vault/ts/schema.ts",
            codama_rel: None,
            accounts: vec![blubber_example_allowlist_vault::VaultConfig::EXPORT],
            types: vec![<blubber_example_allowlist_vault::VaultIx as Schema>::WIRE_DESCRIPTOR],
        },
        ExampleCodegen {
            ts_rel: "examples/03-launchpad/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_launchpad::GlobalConfig::EXPORT,
                blubber_example_launchpad::Curve::EXPORT,
            ],
            types: vec![<blubber_example_launchpad::LaunchpadIx as Schema>::WIRE_DESCRIPTOR],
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
            types: vec![<blubber_example_clob::ClobIx as Schema>::WIRE_DESCRIPTOR],
        },
        ExampleCodegen {
            ts_rel: "examples/05-agent-wallet/ts/schema.ts",
            codama_rel: None,
            accounts: vec![blubber_example_agent_wallet::AgentWallet::EXPORT],
            types: vec![<blubber_example_agent_wallet::WalletIx as Schema>::WIRE_DESCRIPTOR],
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
            types: vec![],
        },
        ExampleCodegen {
            ts_rel: "examples/07-plugin-asset/ts/schema.ts",
            codama_rel: Some((
                "examples/07-plugin-asset/ts/codama-accounts.ts",
                "./schema.ts",
            )),
            accounts: vec![blubber_example_plugin_asset::Asset::EXPORT],
            types: vec![<blubber_example_plugin_asset::AssetIx as Schema>::WIRE_DESCRIPTOR],
        },
        ExampleCodegen {
            ts_rel: "examples/08-prediction-market/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_prediction_market::Market::EXPORT,
                blubber_example_prediction_market::UserPortfolio::EXPORT,
            ],
            types: vec![<blubber_example_prediction_market::MarketIx as Schema>::WIRE_DESCRIPTOR],
        },
        ExampleCodegen {
            ts_rel: "examples/09-margin-account/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_margin_account::MarketRegistry::EXPORT,
                blubber_example_margin_account::MarginAccountV1::EXPORT,
                blubber_example_margin_account::MarginAccountV2::EXPORT,
            ],
            types: vec![<blubber_example_margin_account::MarginIx as Schema>::WIRE_DESCRIPTOR],
        },
        ExampleCodegen {
            ts_rel: "examples/10-sparse-clmm/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_sparse_clmm::Pool::EXPORT,
                blubber_example_sparse_clmm::Position::EXPORT,
            ],
            types: vec![<blubber_example_sparse_clmm::ClmmIx as Schema>::WIRE_DESCRIPTOR],
        },
        ExampleCodegen {
            ts_rel: "examples/11-ore-clone/ts/schema.ts",
            codama_rel: None,
            accounts: vec![
                blubber_example_ore_clone::Protocol::EXPORT,
                blubber_example_ore_clone::RoundArchive::EXPORT,
                blubber_example_ore_clone::MinerAccount::EXPORT,
            ],
            types: vec![<blubber_example_ore_clone::OreIx as Schema>::WIRE_DESCRIPTOR],
        },
        ExampleCodegen {
            ts_rel: "examples/12-percolator/ts/schema.ts",
            codama_rel: Some((
                "examples/12-percolator/ts/codama-accounts.ts",
                "./schema.ts",
            )),
            accounts: vec![
                blubber_example_percolator::Clearinghouse::EXPORT,
                blubber_example_percolator::TraderAccountV1::EXPORT,
                blubber_example_percolator::TraderAccount::EXPORT,
            ],
            types: vec![<blubber_example_percolator::PercolatorIx as Schema>::WIRE_DESCRIPTOR],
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
        let json = if ex.types.is_empty() {
            export_schema_json(&ex.accounts)
        } else {
            export_schema_json_with_types(&ex.accounts, &ex.types)
        }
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

/// Strips `//` line comments, nested `/* ... */` block comments, and string/raw-string/char
/// literal interiors while preserving newlines 1:1 so line numbers and delimiter balance stay exact.
fn scrub_rust_code(src: &str) -> String {
    let b = src.as_bytes();
    let n = b.len();
    let mut out = String::with_capacity(n);
    let mut i = 0usize;
    let mut block_depth = 0usize;
    while i < n {
        if block_depth > 0 {
            if i + 1 < n && b[i] == b'/' && b[i + 1] == b'*' {
                block_depth += 1;
                out.push_str("  ");
                i += 2;
            } else if i + 1 < n && b[i] == b'*' && b[i + 1] == b'/' {
                block_depth -= 1;
                out.push_str("  ");
                i += 2;
            } else {
                out.push(if b[i] == b'\n' { '\n' } else { ' ' });
                i += 1;
            }
            continue;
        }
        if i + 1 < n && b[i] == b'/' && b[i + 1] == b'/' {
            while i < n && b[i] != b'\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if i + 1 < n && b[i] == b'/' && b[i + 1] == b'*' {
            block_depth = 1;
            out.push_str("  ");
            i += 2;
            continue;
        }
        // Raw string / raw byte string / raw C-string literal (`r"..."`, `br#"..."#`, `cr#"..."#`)
        let raw_prefix = if b[i] == b'r' {
            Some(i + 1)
        } else if i + 1 < n && matches!(b[i], b'b' | b'c') && b[i + 1] == b'r' {
            Some(i + 2)
        } else {
            None
        };
        if let Some(mut j) = raw_prefix {
            let prev_ident = i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
            if !prev_ident {
                let mut hashes = 0usize;
                while j < n && b[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < n && b[j] == b'"' {
                    while i <= j {
                        out.push(' ');
                        i += 1;
                    }
                    while i < n {
                        if b[i] == b'"'
                            && i + hashes < n
                            && b[i + 1..=i + hashes].iter().all(|&c| c == b'#')
                        {
                            for _ in 0..=hashes {
                                out.push(' ');
                            }
                            i += hashes + 1;
                            break;
                        }
                        out.push(if b[i] == b'\n' { '\n' } else { ' ' });
                        i += 1;
                    }
                    continue;
                }
            }
        }
        // Normal string literal (`"..."` / `b"..."`)
        if b[i] == b'"' {
            out.push(' ');
            i += 1;
            while i < n {
                if b[i] == b'\\' && i + 1 < n {
                    out.push(' ');
                    out.push(if b[i + 1] == b'\n' { '\n' } else { ' ' });
                    i += 2;
                } else if b[i] == b'"' {
                    out.push(' ');
                    i += 1;
                    break;
                } else {
                    out.push(if b[i] == b'\n' { '\n' } else { ' ' });
                    i += 1;
                }
            }
            continue;
        }
        // Char / byte literal (`'x'`, `'😀'`, `'\''`, `b'\\'`, `'\u{0_10FFFF}'`) vs lifetimes `'a`
        if b[i] == b'\'' && i + 1 < n {
            if b[i + 1] == b'\\' && i + 2 < n {
                let mut j = i + 3;
                if b[i + 2] == b'u' && j < n && b[j] == b'{' {
                    while j < n && b[j] != b'}' && b[j] != b'\n' {
                        j += 1;
                    }
                    if j < n && b[j] == b'}' {
                        j += 1;
                    }
                } else {
                    while j < n && j <= i + 6 && b[j] != b'\'' && b[j] != b'\n' {
                        j += 1;
                    }
                }
                if j < n && b[j] == b'\'' {
                    while i <= j {
                        out.push(' ');
                        i += 1;
                    }
                    continue;
                }
            } else if b[i + 1] != b'\n' && b[i + 1] != b'\'' {
                if let Some(ch) = src[i + 1..].chars().next() {
                    let close = i + 1 + ch.len_utf8();
                    if close < n && b[close] == b'\'' {
                        for _ in 0..=ch.len_utf8() + 1 {
                            out.push(' ');
                        }
                        i = close + 1;
                        continue;
                    }
                }
            }
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Finds byte offsets of the opening `(` for every `cpi_locked(` or `cpi_locked::<...>(...`
/// call across the entire scrubbed file (handling multi-line `rustfmt` turbofish).
fn find_cpi_lock_open_parens(code: &str) -> BTreeSet<usize> {
    let mut positions = BTreeSet::new();
    let bytes = code.as_bytes();
    let mut search = 0usize;
    while let Some(rel) = code[search..].find("cpi_locked") {
        let start = search + rel;
        let prev_ok =
            start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        let mut j = start + "cpi_locked".len();
        search = j;
        if !prev_ok {
            continue;
        }
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j + 2 < bytes.len() && bytes[j] == b':' && bytes[j + 1] == b':' && bytes[j + 2] == b'<' {
            let mut angle = 0i32;
            j += 2;
            while j < bytes.len() {
                if bytes[j] == b'<' {
                    angle += 1;
                } else if bytes[j] == b'>' && (j == 0 || bytes[j - 1] != b'-') {
                    angle -= 1;
                    if angle == 0 {
                        j += 1;
                        break;
                    }
                }
                j += 1;
            }
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
        }
        if j < bytes.len() && bytes[j] == b'(' {
            positions.insert(j);
        }
    }
    positions
}

/// Finds byte offsets of CPI invoke calls (`invoke`, `invoke_signed`, `slice_invoke`,
/// `slice_invoke_signed`, `invoke_with_bounds`, `invoke_signed_with_bounds`) including
/// free-function calls and turbofish forms.
fn find_cpi_invoke_positions(code: &str) -> BTreeSet<usize> {
    const NAMES: &[&str] = &[
        "invoke",
        "invoke_signed",
        "slice_invoke",
        "slice_invoke_signed",
        "invoke_with_bounds",
        "invoke_signed_with_bounds",
    ];
    let mut positions = BTreeSet::new();
    let bytes = code.as_bytes();
    for &name in NAMES {
        let mut search = 0usize;
        while let Some(rel) = code[search..].find(name) {
            let start = search + rel;
            let end = start + name.len();
            search = end;
            let prev_ok = start == 0
                || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
            let next_ok =
                end == bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
            if !prev_ok || !next_ok {
                continue;
            }
            // Skip `fn invoke...` definitions.
            let pre = code[..start].trim_end();
            if pre.ends_with("fn") {
                continue;
            }
            let mut j = end;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j + 2 < bytes.len()
                && bytes[j] == b':'
                && bytes[j + 1] == b':'
                && bytes[j + 2] == b'<'
            {
                let mut angle = 0i32;
                j += 2;
                while j < bytes.len() {
                    if bytes[j] == b'<' {
                        angle += 1;
                    } else if bytes[j] == b'>' {
                        angle -= 1;
                        if angle == 0 {
                            j += 1;
                            break;
                        }
                    }
                    j += 1;
                }
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
            }
            if j < bytes.len() && bytes[j] == b'(' {
                positions.insert(start);
            }
        }
    }
    positions
}

fn find_fn_decl_name(line: &str) -> Option<(usize, String)> {
    let bytes = line.as_bytes();
    let mut search = 0usize;
    while let Some(rel) = line[search..].find("fn ") {
        let start = search + rel;
        search = start + 3;
        let prev_ok =
            start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        if !prev_ok {
            continue;
        }
        let after_fn = start + 3;
        let rest = line[after_fn..].trim_start();
        let ws_skip = line[after_fn..].len() - rest.len();
        let name = rest
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            .unwrap_or("");
        if !name.is_empty() {
            return Some((after_fn + ws_skip + name.len(), format!("fn {name}")));
        }
    }
    None
}

fn collect_ext_files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|e| format!("failed to read `{}`: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry error: {e}"))?;
        let path = entry.path();
        if path.is_dir() {
            collect_ext_files(&path, ext, out)?;
        } else if path.extension().is_some_and(|e| e == ext) {
            out.push(path);
        }
    }
    Ok(())
}

fn run_check_handlers() -> Result<(), String> {
    let root = repo_root();
    let examples_dir = root.join("examples");
    let mut violations: Vec<String> = Vec::new();
    let mut checked_files = 0usize;

    let banned_tokens: &[(&str, &str)] = &[
        (".skip_auth(", "deprecated `.skip_auth()` bypass"),
        ("RefundPolicy", "deprecated `RefundPolicy` enum"),
        ("StateAuth", "deprecated `StateAuth` enum"),
        ("open_verified(", "deprecated `open_verified` twin"),
        ("edit_verified(", "deprecated `edit_verified` twin"),
        (
            "parse_spl_token_account_bytes",
            "deleted SPL parser in `blubber::guard`",
        ),
        (
            "guard::check_spl_token_account",
            "deleted SPL parser in `blubber::guard`",
        ),
        ("transform_in_place", "deleted `transform_in_place`"),
        ("pinocchio::account(", "deprecated `pinocchio::account`"),
        (
            "pinocchio::account_readonly(",
            "deprecated `pinocchio::account_readonly`",
        ),
        (
            ".copy_within(",
            "raw `.copy_within(` outside `blubber-core`",
        ),
    ];

    let mut example_dirs: Vec<PathBuf> = fs::read_dir(&examples_dir)
        .map_err(|e| format!("failed to read `{}`: {e}", examples_dir.display()))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    example_dirs.sort();

    for ex_dir in example_dirs {
        let src_dir = ex_dir.join("src");
        if !src_dir.is_dir() {
            continue;
        }
        let lib_rs = src_dir.join("lib.rs");
        if lib_rs.is_file() {
            let content = fs::read_to_string(&lib_rs)
                .map_err(|e| format!("failed to read `{}`: {e}", lib_rs.display()))?;
            if !content.contains("#![forbid(unsafe_code)]") {
                violations.push(format!(
                    "{}: missing `#![forbid(unsafe_code)]`",
                    lib_rs.strip_prefix(&root).unwrap_or(&lib_rs).display()
                ));
            }
        }

        let mut rs_files = Vec::new();
        collect_ext_files(&src_dir, "rs", &mut rs_files)?;
        rs_files.sort();
        for path in rs_files {
            checked_files += 1;
            let rel = path.strip_prefix(&root).unwrap_or(&path);
            let raw_content = fs::read_to_string(&path)
                .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
            let scrubbed = scrub_rust_code(&raw_content);
            for (idx, code) in scrubbed.lines().enumerate() {
                for &(needle, reason) in banned_tokens {
                    if code.contains(needle) {
                        violations.push(format!(
                            "{}:{}: banned `{needle}` ({reason})",
                            rel.display(),
                            idx + 1
                        ));
                    }
                }
            }

            // Function-level CPI lock audit on comment- and literal-scrubbed code:
            // - Supports inline attributes, `const`/`async`/`pub(in ...)` fn, and multi-line generics.
            // - Tracks `bracket_depth` so `[T; N]` in return types / `where` clauses never terminate `in_fn`.
            // - Tracks `Handle<` in parameter lists as well as `pinocchio::open` / `pinocchio::create`.
            // - Matches multi-line `cpi_locked` turbofish and free/method/turbofish CPI invoke forms.
            let lock_open_positions = find_cpi_lock_open_parens(&scrubbed);
            let invoke_positions = find_cpi_invoke_positions(&scrubbed);
            let mut fn_start = 0usize;
            let mut fn_name = String::new();
            let mut in_fn = false;
            let mut saw_body_brace = false;
            let mut saw_param_open = false;
            let mut in_params = false;
            let mut brace_depth = 0i32;
            let mut paren_depth = 0i32;
            let mut bracket_depth = 0i32;
            let mut angle_depth = 0i32;
            let mut saw_open = false;
            let mut cpi_lock_paren_depths: Vec<i32> = Vec::new();
            let mut unlocked_cpi_lines: Vec<usize> = Vec::new();
            let mut line_base = 0usize;
            for (idx, code) in scrubbed.split('\n').enumerate() {
                let mut decl_scan_start = 0usize;
                if !in_fn {
                    if let Some((after_name, name)) = find_fn_decl_name(code) {
                        in_fn = true;
                        saw_body_brace = false;
                        saw_param_open = false;
                        in_params = false;
                        fn_start = idx + 1;
                        fn_name = name;
                        decl_scan_start = after_name;
                        brace_depth = 0;
                        paren_depth = 0;
                        bracket_depth = 0;
                        angle_depth = 0;
                        saw_open = false;
                        cpi_lock_paren_depths.clear();
                        unlocked_cpi_lines.clear();
                    }
                }
                if in_fn {
                    if code.contains("pinocchio::open") || code.contains("pinocchio::create") {
                        saw_open = true;
                    }
                    let mut flagged_line = false;
                    let mut ended_fn = false;
                    let line_bytes = code.as_bytes();
                    for (rel_pos, ch) in code.char_indices() {
                        if rel_pos < decl_scan_start {
                            continue;
                        }
                        let abs_pos = line_base + rel_pos;
                        if in_params && code[rel_pos..].starts_with("Handle<") {
                            saw_open = true;
                        }
                        if saw_open
                            && saw_body_brace
                            && !flagged_line
                            && cpi_lock_paren_depths.is_empty()
                            && invoke_positions.contains(&abs_pos)
                        {
                            unlocked_cpi_lines.push(idx + 1);
                            flagged_line = true;
                        }
                        match ch {
                            '<' if !saw_body_brace && !saw_param_open => angle_depth += 1,
                            '>' if !saw_body_brace
                                && !saw_param_open
                                && (rel_pos == 0 || line_bytes[rel_pos - 1] != b'-') =>
                            {
                                angle_depth = (angle_depth - 1).max(0);
                            }
                            '(' => {
                                paren_depth += 1;
                                if !saw_body_brace
                                    && !saw_param_open
                                    && angle_depth == 0
                                    && paren_depth == 1
                                {
                                    saw_param_open = true;
                                    in_params = true;
                                }
                                if lock_open_positions.contains(&abs_pos) {
                                    cpi_lock_paren_depths.push(paren_depth);
                                }
                            }
                            ')' => {
                                while cpi_lock_paren_depths.last().copied() == Some(paren_depth) {
                                    cpi_lock_paren_depths.pop();
                                }
                                if in_params && paren_depth == 1 {
                                    in_params = false;
                                }
                                paren_depth -= 1;
                            }
                            '[' => bracket_depth += 1,
                            ']' => bracket_depth -= 1,
                            '{' => {
                                brace_depth += 1;
                                saw_body_brace = true;
                                in_params = false;
                            }
                            '}' => {
                                brace_depth -= 1;
                                if saw_body_brace && brace_depth <= 0 {
                                    ended_fn = true;
                                }
                            }
                            ';' if !saw_body_brace && paren_depth == 0 && bracket_depth == 0 => {
                                ended_fn = true;
                            }
                            _ => {}
                        }
                    }
                    if ended_fn {
                        for cpi_line in &unlocked_cpi_lines {
                            violations.push(format!(
                                "{}:{}: `{fn_name}` (defined at line {fn_start}) invokes a CPI outside `cpi_locked` while holding an open `Handle`",
                                rel.display(),
                                cpi_line
                            ));
                        }
                        in_fn = false;
                    }
                }
                line_base += code.len() + 1;
            }
        }
    }

    if !violations.is_empty() {
        return Err(format!(
            "check-handlers failed with {} violation(s):\n  - {}",
            violations.len(),
            violations.join("\n  - ")
        ));
    }
    println!("check-handlers: PASS ({checked_files} source files audited, 0 violations)");
    Ok(())
}

fn current_blubber_version(root: &Path) -> Result<(u32, u32, u32), String> {
    let lock = fs::read_to_string(root.join("Cargo.lock"))
        .map_err(|e| format!("failed to read Cargo.lock: {e}"))?;
    let mut in_blubber = false;
    for line in lock.lines() {
        let trimmed = line.trim();
        if trimmed == "[[package]]" {
            in_blubber = false;
        } else if trimmed == "name = \"blubber\"" {
            in_blubber = true;
        } else if in_blubber && trimmed.starts_with("version = \"") {
            let ver = trimmed
                .trim_start_matches("version = \"")
                .trim_end_matches('"');
            let mut parts = ver.split('.');
            let major = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(|| format!("invalid blubber version `{ver}` in Cargo.lock"))?;
            let minor = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(|| format!("invalid blubber version `{ver}` in Cargo.lock"))?;
            let patch = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(|| format!("invalid blubber version `{ver}` in Cargo.lock"))?;
            return Ok((major, minor, patch));
        }
    }
    Err("could not find `blubber` package version in Cargo.lock".to_string())
}

fn has_word_bounded_id(line: &str, prefix: &str, digits: usize) -> Option<String> {
    let bytes = line.as_bytes();
    let pbytes = prefix.as_bytes();
    let mut i = 0usize;
    while i + pbytes.len() + digits <= bytes.len() {
        if &bytes[i..i + pbytes.len()] == pbytes {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let d_start = i + pbytes.len();
            let d_end = d_start + digits;
            let digits_ok = bytes[d_start..d_end].iter().all(u8::is_ascii_digit);
            let next_ok = d_end == bytes.len() || !bytes[d_end].is_ascii_alphanumeric();
            if prev_ok && digits_ok && next_ok {
                return Some(line[i..d_end].to_string());
            }
        }
        i += 1;
    }
    None
}

fn is_prior_version(
    maj: u32,
    min: u32,
    patch: Option<u32>,
    cur_maj: u32,
    cur_min: u32,
    cur_patch: u32,
) -> bool {
    if maj == 0 && min == 0 {
        return false;
    }
    match patch {
        Some(p) => (maj, min, p) < (cur_maj, cur_min, cur_patch),
        None => (maj, min) < (cur_maj, cur_min),
    }
}

/// Detects digit-bounded stale Blubber version references (works for both 0.x and >=1.x)
/// without false-matching SOL amounts (`0.726 SOL`), Pinocchio `v0.12`, or `10.1.0`.
fn find_stale_blubber_version(
    line: &str,
    cur_maj: u32,
    cur_min: u32,
    cur_patch: u32,
) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let b = lower.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    while i < n {
        if b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_digit() || b[i - 1] == b'.')) {
            let start = i;
            while i < n && b[i].is_ascii_digit() {
                i += 1;
            }
            let maj_end = i;
            if i < n && b[i] == b'.' {
                i += 1;
                let min_start = i;
                while i < n && b[i].is_ascii_digit() {
                    i += 1;
                }
                let min_end = i;
                if min_end > min_start {
                    let maj = lower[start..maj_end].parse::<u32>().ok();
                    let min = lower[min_start..min_end].parse::<u32>().ok();
                    if let (Some(maj), Some(min)) = (maj, min) {
                        let has_patch = i + 1 < n
                            && b[i] == b'.'
                            && (b[i + 1].is_ascii_digit() || b[i + 1] == b'x');
                        let mut ver_end = min_end;
                        let mut parsed_patch = None;
                        if has_patch {
                            let patch_start = i + 1;
                            ver_end = patch_start;
                            while ver_end < n && (b[ver_end].is_ascii_digit() || b[ver_end] == b'x')
                            {
                                ver_end += 1;
                            }
                            parsed_patch = lower[patch_start..ver_end].parse::<u32>().ok();
                        }
                        let right_ok =
                            ver_end == n || !(b[ver_end].is_ascii_digit() || b[ver_end] == b'.');
                        if right_ok
                            && is_prior_version(maj, min, parsed_patch, cur_maj, cur_min, cur_patch)
                        {
                            let prefix = &lower[..start];
                            let suffix = &lower[ver_end..];
                            let mut lo = prefix.len().saturating_sub(48);
                            while !prefix.is_char_boundary(lo) {
                                lo += 1;
                            }
                            let prefix_tail = &prefix[lo..];
                            let blubber_ctx = prefix_tail.contains("blubber")
                                || suffix
                                    .trim_start_matches(['`', '*', ' ', ')'])
                                    .starts_with("zen api");
                            let v_prefixed = start > 0
                                && b[start - 1] == b'v'
                                && (start == 1 || !b[start - 2].is_ascii_alphanumeric())
                                && !prefix_tail.contains("pinocchio");
                            if blubber_ctx || v_prefixed {
                                return Some(line[start..ver_end].to_string());
                            }
                        }
                        i = ver_end;
                        continue;
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn parse_bytes_num(s: &str) -> Option<u32> {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

/// Extracts all byte counts formatted like `1,600 B` or `896 B` from a line mentioning `stack`.
fn extract_stack_bytes(line: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b',') {
                i += 1;
            }
            if i + 2 <= bytes.len()
                && bytes[i] == b' '
                && bytes[i + 1] == b'B'
                && (i + 2 == bytes.len() || !bytes[i + 2].is_ascii_alphanumeric())
            {
                if let Some(n) = parse_bytes_num(&line[start..i]) {
                    let before = line[..start].trim_end();
                    let after = line[i + 2..].trim_start();
                    let is_gate_ceiling = (n == 3840 || n == 4096)
                        && (before.ends_with("<=") || after.starts_with("gate"));
                    if !is_gate_ceiling {
                        out.push(n);
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

fn run_check_docs() -> Result<(), String> {
    let root = repo_root();
    let (major, minor, patch) = current_blubber_version(&root)?;
    let current_ver = format!("{major}.{minor}.{patch}");
    let mut violations: Vec<String> = Vec::new();
    let mut checked_files = 0usize;

    let banned_apis: &[&str] = &[
        "open_verified",
        "edit_verified",
        "read_verified",
        ".skip_auth(",
        "RefundPolicy",
        "StateAuth",
        "Grow::None",
        "Grow::Spare",
        "pinocchio::account(",
        "pinocchio::account_readonly(",
        "edit_pair",
        "parse_spl_token_account_bytes",
        "check_spl_token_account",
        "transform_in_place",
        "migrate_from_prefix",
        "write_migrated_slice",
        "RawAccountRef",
        "PagedMap",
        "PagedSet",
        "FlatList",
        "FlatMap",
        "FlatSet",
        "ChunkedList",
        "PageCapacity",
        "open_path_checked",
        "read_path_checked",
        "viewAccountUnchecked",
        "viewValueUnchecked",
        "b.flatList",
        "b.chunkedList",
        "b.flatMap",
        "b.pagedMap",
        "b.flatSet",
        "b.pagedSet",
        "#[blubber::schema",
    ];

    let mut doc_files: Vec<PathBuf> = vec![
        root.join("README.md"),
        root.join("SECURITY.md"),
        root.join("llms.txt"),
    ];
    let mut example_dirs: Vec<PathBuf> = fs::read_dir(root.join("examples"))
        .map_err(|e| format!("failed to read examples/: {e}"))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    example_dirs.sort();
    for ex_dir in &example_dirs {
        let readme = ex_dir.join("README.md");
        if readme.is_file() {
            doc_files.push(readme);
        } else {
            violations.push(format!(
                "examples/{}/README.md: missing example README",
                ex_dir.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
    }

    let check_line = |rel: &Path,
                      lineno: usize,
                      line: &str,
                      check_ids: bool,
                      violations: &mut Vec<String>| {
        for &api in banned_apis {
            if line.contains(api) {
                violations.push(format!(
                    "{}:{lineno}: retired previous-version API `{api}`",
                    rel.display()
                ));
            }
        }
        if let Some(stale) = find_stale_blubber_version(line, major, minor, patch) {
            violations.push(format!(
                "{}:{lineno}: stale Blubber version reference `{stale}` (current is `{current_ver}`)",
                rel.display()
            ));
        }
        if check_ids {
            if let Some(id) = has_word_bounded_id(line, "F-", 2)
                .or_else(|| has_word_bounded_id(line, "R-", 1))
                .or_else(|| has_word_bounded_id(line, "CP-", 1))
            {
                violations.push(format!(
                    "{}:{lineno}: leaked internal audit/plan ID `{id}`",
                    rel.display()
                ));
            }
            if line.contains('\u{2014}') || line.contains('\u{2013}') {
                violations.push(format!(
                    "{}:{lineno}: stray em-dash or en-dash in documentation",
                    rel.display()
                ));
            }
        }
    };

    for path in &doc_files {
        checked_files += 1;
        let rel = path.strip_prefix(&root).unwrap_or(path);
        let content = fs::read_to_string(path)
            .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
        for (idx, line) in content.lines().enumerate() {
            check_line(rel, idx + 1, line, true, &mut violations);
        }
    }

    // Check Rust doc comments (`//!` and `///`) across examples/*/src, examples/*/indexer/src,
    // and crates/test-support/src.
    let mut rs_roots: Vec<PathBuf> = vec![root.join("crates/test-support/src")];
    for ex_dir in &example_dirs {
        rs_roots.push(ex_dir.join("src"));
        rs_roots.push(ex_dir.join("indexer/src"));
    }
    for dir in rs_roots {
        if !dir.is_dir() {
            continue;
        }
        let mut rs_files = Vec::new();
        collect_ext_files(&dir, "rs", &mut rs_files)?;
        rs_files.sort();
        for path in rs_files {
            checked_files += 1;
            let rel = path.strip_prefix(&root).unwrap_or(&path);
            let content = fs::read_to_string(&path)
                .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
            for (idx, line) in content.lines().enumerate() {
                let trimmed = line.trim_start();
                if trimmed.starts_with("///") || trimmed.starts_with("//!") {
                    check_line(rel, idx + 1, trimmed, true, &mut violations);
                }
            }
        }
    }

    // Check examples/*/ts/*.ts for retired APIs & stale Blubber versions, and verify
    // examples/*/ts/package.json pins `blubber-client` to `^<current_ver>`.
    let want_npm_dep = format!("\"blubber-client\": \"^{current_ver}\"");
    for ex_dir in &example_dirs {
        let ts_dir = ex_dir.join("ts");
        if !ts_dir.is_dir() {
            continue;
        }
        let pkg_json = ts_dir.join("package.json");
        if pkg_json.is_file() {
            checked_files += 1;
            let content = fs::read_to_string(&pkg_json)
                .map_err(|e| format!("failed to read `{}`: {e}", pkg_json.display()))?;
            if !content.contains(&want_npm_dep) {
                violations.push(format!(
                    "{}: missing `{want_npm_dep}`",
                    pkg_json.strip_prefix(&root).unwrap_or(&pkg_json).display()
                ));
            }
        } else {
            violations.push(format!(
                "{}: missing `package.json`",
                pkg_json.strip_prefix(&root).unwrap_or(&pkg_json).display()
            ));
        }
        let mut ts_files = Vec::new();
        collect_ext_files(&ts_dir, "ts", &mut ts_files)?;
        ts_files.sort();
        for path in ts_files {
            checked_files += 1;
            let rel = path.strip_prefix(&root).unwrap_or(&path);
            let content = fs::read_to_string(&path)
                .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
            for (idx, line) in content.lines().enumerate() {
                check_line(rel, idx + 1, line, false, &mut violations);
            }
        }
    }

    // Cross-check root README.md stack-frame & Verus proof table against examples/*/README.md and SECURITY.md.
    let root_readme = fs::read_to_string(root.join("README.md"))
        .map_err(|e| format!("failed to read README.md: {e}"))?;
    let security_md = fs::read_to_string(root.join("SECURITY.md"))
        .map_err(|e| format!("failed to read SECURITY.md: {e}"))?;
    let expected_examples: BTreeSet<String> = example_dirs
        .iter()
        .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(String::from))
        .collect();

    let mut table_rows: BTreeMap<String, (u32, Option<u32>)> = BTreeMap::new();
    let mut table_max: u32 = 0;
    let mut reported_max: Option<u32> = None;
    let mut verus_sum: u32 = 0;
    let mut reported_verus_total: Option<u32> = None;

    for line in root_readme.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("| `") && trimmed.contains(" B |") {
            let cols: Vec<&str> = trimmed.split('|').map(str::trim).collect();
            if cols.len() >= 4 {
                let ex_name = cols[1].trim_matches('`').to_string();
                let stack_str = cols[2];
                let verus_col = cols[3];
                if let Some(bytes) = parse_bytes_num(stack_str) {
                    table_max = table_max.max(bytes);
                    let verus_cnt = if verus_col == "-" {
                        None
                    } else {
                        let v = parse_bytes_num(verus_col);
                        if let Some(n) = v {
                            verus_sum += n;
                        }
                        v
                    };
                    table_rows.insert(ex_name, (bytes, verus_cnt));
                }
            }
        } else if trimmed.starts_with("| **Total** | **max ") {
            let cols: Vec<&str> = trimmed.split('|').map(str::trim).collect();
            if cols.len() >= 4 {
                reported_max = parse_bytes_num(cols[2]);
                reported_verus_total = parse_bytes_num(cols[3]);
            }
        }
    }

    let seen_examples: BTreeSet<String> = table_rows.keys().cloned().collect();
    if seen_examples != expected_examples {
        violations.push(format!(
            "README.md: stack-frame table examples ({seen_examples:?}) != examples/ dirs ({expected_examples:?})"
        ));
    }
    if reported_max != Some(table_max) {
        violations.push(format!(
            "README.md: stack-frame table total max ({reported_max:?}) != row max ({table_max} B)"
        ));
    }
    if reported_verus_total != Some(verus_sum) {
        violations.push(format!(
            "README.md: Verus table total ({reported_verus_total:?}) != column sum ({verus_sum})"
        ));
    }

    for (ex_name, &(expected_stack, expected_verus)) in &table_rows {
        let ex_readme_path = root.join("examples").join(ex_name).join("README.md");
        if !ex_readme_path.is_file() {
            continue;
        }
        let ex_readme = fs::read_to_string(&ex_readme_path)
            .map_err(|e| format!("failed to read `{}`: {e}", ex_readme_path.display()))?;
        let mut stack_nums: Vec<u32> = Vec::new();
        for line in ex_readme.lines() {
            if line.to_ascii_lowercase().contains("stack") {
                stack_nums.extend(extract_stack_bytes(line));
            }
        }
        if !stack_nums.contains(&expected_stack) {
            violations.push(format!(
                "examples/{ex_name}/README.md: no `stack` line matches root README.md peak ({expected_stack} B); found {stack_nums:?}"
            ));
        }
        if let Some(bad) = stack_nums.iter().copied().find(|&n| n > expected_stack) {
            violations.push(format!(
                "examples/{ex_name}/README.md: `stack` line reports {bad} B > root README.md peak ({expected_stack} B)"
            ));
        }
        if let Some(vc) = expected_verus {
            let needle = format!("`{vc}` verified");
            if !ex_readme.contains(&needle) {
                violations.push(format!(
                    "examples/{ex_name}/README.md: missing Verus proof count `{needle}`"
                ));
            }
            if !security_md.contains(&needle) {
                violations.push(format!(
                    "SECURITY.md: missing `{ex_name}` Verus proof count `{needle}`"
                ));
            }
        }
    }

    if !violations.is_empty() {
        return Err(format!(
            "check-docs failed with {} violation(s):\n  - {}",
            violations.len(),
            violations.join("\n  - ")
        ));
    }
    println!(
        "check-docs: PASS ({checked_files} files + {} stack/Verus rows audited against Blubber {current_ver}, 0 violations)",
        table_rows.len()
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let res = match args.as_slice() {
        [cmd] if cmd == "codegen" => run_codegen(false),
        [cmd, flag] if cmd == "codegen" && flag == "--check" => run_codegen(true),
        [cmd] if cmd == "check-handlers" => run_check_handlers(),
        [cmd] if cmd == "check-docs" => run_check_docs(),
        _ => Err(
            "usage: cargo run -p xtask -- codegen [--check] | check-handlers | check-docs"
                .to_string(),
        ),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
