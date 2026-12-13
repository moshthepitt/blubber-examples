#!/usr/bin/env bash
# Fresh SBF build + 4,096-byte LLVM stack-frame diagnostic gate for all example programs.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
ARCH="${1:-v3}"
OUT="${SBF_OUT_DIR:-$ROOT/target/sbf-out}"
LOG_DIR="$ROOT/.tmp/sbf-logs"
TARGET="sbpfv3-solana-solana"
if [[ "$ARCH" == "v0" ]]; then
  TARGET="sbpf-solana-solana"
elif [[ "$ARCH" != "v3" ]]; then
  echo "Usage: scripts/sbf-stack-check.sh [v3|v0]" >&2
  exit 2
fi

mkdir -p "$OUT" "$LOG_DIR"

TOOLS_VER="${PLATFORM_TOOLS_VERSION:-v1.53}"
RUSTC_SBF="${BLUBBER_SBF_RUST:+$BLUBBER_SBF_RUST/bin/rustc}"
if [[ -z "${RUSTC_SBF:-}" ]]; then
  if ! RUSTC_SBF=$(rustup which --toolchain "1.89.0-sbpf-solana-${TOOLS_VER}" rustc 2>/dev/null); then
    cargo-build-sbf --tools-version "$TOOLS_VER" --install-only
    RUSTC_SBF="$HOME/.cache/solana/${TOOLS_VER}/platform-tools/rust/bin/rustc"
  fi
fi

PROGRAMS=(
  "examples/01-todo-notes/Cargo.toml:blubber-example-todo-notes"
  "examples/02-allowlist-vault/Cargo.toml:blubber-example-allowlist-vault"
  "examples/03-launchpad/Cargo.toml:blubber-example-launchpad"
  "examples/04-clob/Cargo.toml:blubber-example-clob"
)

for entry in "${PROGRAMS[@]}"; do
  manifest="${entry%%:*}"
  pkg="${entry##*:}"
  log="$LOG_DIR/${pkg}-${ARCH}.log"
  : > "$log"
  echo "Building $pkg ($ARCH)..."
  env RUSTC="$RUSTC_SBF" PATH="$(dirname -- "$RUSTC_SBF"):$PATH" \
    cargo clean --manifest-path "$ROOT/$manifest" --release --target "$TARGET" --package "$pkg" --locked >> "$log" 2>&1 || true
  if ! env RUSTC="$RUSTC_SBF" PATH="$(dirname -- "$RUSTC_SBF"):$PATH" \
    cargo-build-sbf --tools-version "$TOOLS_VER" --skip-tools-install --no-rustup-override \
      --jobs "${CARGO_BUILD_JOBS:-4}" --arch "$ARCH" \
      --manifest-path "$ROOT/$manifest" --sbf-out-dir "$OUT" -- --locked >> "$log" 2>&1; then
    cat "$log" >&2
    exit 1
  fi
  if grep -Eqi 'overflows the maximum|stack offset|stack frame.*exceed|overwrites values in the frame' "$log"; then
    echo "FAIL: SBF stack diagnostic rejected for $pkg ($ARCH) (4,096-byte frame limit)." >&2
    cat "$log" >&2
    exit 1
  fi
  echo "PASS: $pkg ($ARCH) (0 stack-frame warnings)"
done
