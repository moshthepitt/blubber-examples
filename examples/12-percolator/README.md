# 12-percolator

A perpetual clearinghouse modeled on Percolator's risk engine, built on Blubber `0.8.1` with zero `unsafe`, zero heap, and **256 Verus proofs** verified straight on `&mut [u8]` account bytes (zero mirror structs). Every risk mechanic lives in this example, keeping `blubber` and `blubber-core` completely DeFi- and token-agnostic (`09-margin-account` stays a Drift-mirror).

## How it compares to `percolator-lean`

| Dimension | `12-percolator` (Blubber `0.8.1`) | `percolator-lean` (`lean-svm`) |
| --- | --- | --- |
| Empty trader account | **136 B** (`0.00184 SOL`, **86.1% smaller**) | `976 B` fixed slab (`MAX_LEGS = 8`) |
| Open positions per trader | **Unbounded** (`Map<MarketId, PositionLeg>`) | Capped at 8 |
| Upstream `percolator-lean` Bug C-1 (stale close/upgrade bytes at offset `80..88`) | **Closed by construction** (`[0xFF; 8]` tombstone + exhaustive `Init` + zero-filled `Handle::migrate`) | Historical mainnet incident (4-byte close left stale `owner` bytes as `~2^63` forged shares) |
| Token custody | Classic SPL (`pinocchio-token`) + Token-2022 (`pinocchio-token-2022`, strict TLV (type-length-value extension) allowlist, exact post-CPI (cross-program call) delta for upstream `percolator-lean` `#183`) | Classic SPL assumption voided frame theorems (upstream `percolator-lean` `#183`) |
| Toolchain & clients | Standard Rust + LLVM SBF `v0`/`v3` (`1,600 B` peak stack), `@solana/kit` & Codama codegen | Custom Lean -> sBPF compiler, no SDK/TS ecosystem |
| Formal proofs | **256 Verus proofs** (`256` verified, `0` errors) straight on `&mut [u8]` (`#[blubber::account(verus)]`, `--no-cheating`, `0` mirror structs) | Lean 4 theorems on custom compiler |

## What's built in

- **Capital-senior waterfall + monotonic haircut:** Senior `capital_e6` stays protected with flat-exit liveness even when `paused == true`. Positive PnL (profit and loss, including upstream `percolator-lean` `#22` liquidator rewards) enters `warming_pnl_e6`, matures linearly over slots, and withdraws under `h_d = min(1, Residual_d / PnlPosTot_d)` with proved monotonicity (`h_d' >= h_d`).
- **Isolated collateral domains & dual SPL / Token-2022 vaults:** Each `DomainId` owns its own PDA (program-owned address) vault validated through Anza's `pinocchio-token` and `pinocchio-token-2022`, crediting exact post-CPI `vault_after - vault_before` (upstream `percolator-lean` `#183`) and rejecting `TransferHook`, `PermanentDelegate`, `CpiGuard`, `Pausable`, and mutable fee configs fail-closed.
- **Hardened LP (liquidity provider) insurance & `O(1)` opposing ADL (auto-deleveraging):** Dead-share initialization, epoch invalidation on wipeout, `$1.00` ratio sweep cap, and Verus-proved Sybil non-extraction (upstream `percolator-lean` `#24`). Uncovered bad debt scales the opposing side in `O(1)`, archiving 100% side wipes in `Clearinghouse::wiped_epochs` for lossless settlement (upstream `percolator-lean` `#276`, `#449`).
- **Live same-PDA `V1 -> V2` migration:** `TraderAccount::ins_shares: u64` sits at exact byte offset `80..88`, upgraded live from `TraderAccountV1` (`124 B -> 136 B`) via `Handle::migrate` with proved zero-filling and preserved legs.
- **22-vector `.so` adversarial audit + 1,000,000-step soak:** Full `Harness::audit` lifecycle, 5 upstream `percolator-lean` exploit regressions (`Bug C-1`, `#183` real `token_2022.so` 5% `TransferFee`, `#82/#36/#78` oracle bounds, `#22` warmup + ADL wipe, `#24` Sybil + `.so` chaos soak), and a 1M-step stateful wire-byte soak.

## Run it

```bash
# Build SBF v3 and verify stack frame budget (<= 3,840 B)
bash scripts/sbf-stack-check.sh v3 blubber-example-percolator

# Run contract tests (incl. 1M-step soak) + compiled-.so Mollusk regressions & audit
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-percolator --features sbf-tests

# Run TypeScript codec, Codama & live LiteSVM E2E tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/percolator

# Run Verus proofs straight on &mut [u8] kernels (--no-cheating)
cargo verus verify -p blubber-example-percolator -- --no-cheating --rlimit 60
```
