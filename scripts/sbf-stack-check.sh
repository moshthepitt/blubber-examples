#!/usr/bin/env bash
# Fresh SBF build + LLVM stack diagnostic + 3,840-byte .stack_sizes gate for all example programs.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
ARCH="${1:-v3}"
if [[ $# -gt 0 ]]; then
  shift
fi
FILTERS=("$@")
OUT="${SBF_OUT_DIR:-$ROOT/target/sbf-out}"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
LOG_DIR="$ROOT/.tmp/sbf-logs"
MAX_FRAME_BYTES="${MAX_STACK_FRAME_BYTES:-3840}"
TARGET="sbpfv3-solana-solana"
if [[ "$ARCH" == "v0" ]]; then
  TARGET="sbpf-solana-solana"
elif [[ "$ARCH" != "v3" ]]; then
  echo "Usage: scripts/sbf-stack-check.sh [v3|v0] [pkg_or_manifest ...]" >&2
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

RUSTC_SBF_DIR=$(cd -- "$(dirname -- "$RUSTC_SBF")" && pwd -P)
LLVM_OBJDUMP="${LLVM_OBJDUMP:-$(cd -- "$RUSTC_SBF_DIR/../.." && pwd -P)/llvm/bin/llvm-objdump}"
if [[ ! -x "$LLVM_OBJDUMP" ]]; then
  LLVM_OBJDUMP="$HOME/.cache/solana/${TOOLS_VER}/platform-tools/llvm/bin/llvm-objdump"
fi
if [[ ! -x "$LLVM_OBJDUMP" ]]; then
  echo "FAIL: llvm-objdump not found relative to $RUSTC_SBF or under ~/.cache/solana/${TOOLS_VER}/platform-tools/llvm/bin" >&2
  exit 1
fi

STACK_RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-Zemit-stack-sizes"

PROGRAMS=(
  "examples/01-todo-notes/Cargo.toml:blubber-example-todo-notes"
  "examples/02-allowlist-vault/Cargo.toml:blubber-example-allowlist-vault"
  "examples/03-launchpad/Cargo.toml:blubber-example-launchpad"
  "examples/04-clob/Cargo.toml:blubber-example-clob"
  "examples/05-agent-wallet/Cargo.toml:blubber-example-agent-wallet"
  "examples/06-anchor-dropin/Cargo.toml:blubber-example-anchor-dropin"
  "examples/07-plugin-asset/Cargo.toml:blubber-example-plugin-asset"
  "examples/08-prediction-market/Cargo.toml:blubber-example-prediction-market"
  "examples/09-margin-account/Cargo.toml:blubber-example-margin-account"
  "examples/10-sparse-clmm/Cargo.toml:blubber-example-sparse-clmm"
  "examples/11-ore-clone/Cargo.toml:blubber-example-ore-clone"
  "examples/12-percolator/Cargo.toml:blubber-example-percolator"
)

SELECTED=()
if [[ ${#FILTERS[@]} -eq 0 ]]; then
  SELECTED=("${PROGRAMS[@]}")
else
  for filter in "${FILTERS[@]}"; do
    matched=0
    for entry in "${PROGRAMS[@]}"; do
      manifest="${entry%%:*}"
      pkg="${entry##*:}"
      if [[ "$filter" == "$pkg" || "$filter" == "$manifest" || "$filter" == "$entry" ]]; then
        SELECTED+=("$entry")
        matched=1
        break
      fi
    done
    if [[ $matched -eq 0 && -f "$ROOT/$filter" ]]; then
      pkg=$(sed -n 's/^name = "\([^"]*\)"$/\1/p' "$ROOT/$filter" | head -n 1)
      if [[ -z "$pkg" ]]; then
        echo "FAIL: could not infer package name from $filter" >&2
        exit 2
      fi
      SELECTED+=("${filter}:${pkg}")
      matched=1
    fi
    if [[ $matched -eq 0 ]]; then
      echo "FAIL: unknown package or manifest filter '$filter'" >&2
      exit 2
    fi
  done
fi

for entry in "${SELECTED[@]}"; do
  manifest="${entry%%:*}"
  pkg="${entry##*:}"
  log="$LOG_DIR/${pkg}-${ARCH}.log"
  elf_path="$TARGET_DIR/$TARGET/release/${pkg//-/_}.so"
  : > "$log"
  echo "Building $pkg ($ARCH)..."
  env RUSTC="$RUSTC_SBF" PATH="$RUSTC_SBF_DIR:$PATH" \
    cargo clean --manifest-path "$ROOT/$manifest" --release --target "$TARGET" \
      --package "$pkg" --locked >> "$log" 2>&1 || true
  if ! env RUSTC="$RUSTC_SBF" PATH="$RUSTC_SBF_DIR:$PATH" \
    RUSTC_BOOTSTRAP=1 RUSTFLAGS="$STACK_RUSTFLAGS" \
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
  if [[ ! -f "$elf_path" ]]; then
    echo "FAIL: unstripped SBF ELF not found at $elf_path" >&2
    exit 1
  fi
  python3 - "$elf_path" "$LLVM_OBJDUMP" "$MAX_FRAME_BYTES" "$pkg" "$ARCH" <<'PY'
from __future__ import annotations

from pathlib import Path
import re
import struct
import subprocess
import sys

SYM_RE = re.compile(
    r"^([0-9a-fA-F]{16})\s+([lgw!uCWIidDfFoO ]+)\.text\s+[0-9a-fA-F]+\s+(.+)$",
    re.MULTILINE,
)
HASH_SUFFIX_RE = re.compile(r"::h[0-9a-f]{16}$")


def elf_section(data: bytes, name: str) -> bytes | None:
    if len(data) < 64 or data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        raise ValueError("Expected 64-bit little-endian ELF")
    shoff = struct.unpack_from("<Q", data, 40)[0]
    shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 58)
    headers = [
        struct.unpack_from("<IIQQQQIIQQ", data, shoff + i * shentsize)
        for i in range(shnum)
    ]
    _, _, _, _, str_off, str_sz, *_ = headers[shstrndx]
    strtab = data[str_off : str_off + str_sz]
    for sh_name, _, _, _, offset, size, *_ in headers:
        sec_name = strtab[sh_name:].split(b"\0", 1)[0].decode("utf-8", "replace")
        if sec_name == name:
            return data[offset : offset + size]
    return None


def parse_elf_frames(elf_path: Path, objdump: Path) -> dict[str, int]:
    data = elf_path.read_bytes()
    sec = elf_section(data, ".stack_sizes")
    if not sec:
        raise ValueError(f"Missing or empty .stack_sizes in unstripped ELF {elf_path}")
    raw: list[tuple[int, int]] = []
    pos = 0
    while pos < len(sec):
        (addr,) = struct.unpack_from("<Q", sec, pos)
        pos += 8
        size = shift = 0
        while True:
            b = sec[pos]
            pos += 1
            size |= (b & 0x7F) << shift
            if b < 0x80:
                break
            shift += 7
        raw.append((addr, size))
    sym_out = subprocess.check_output(
        [str(objdump), "-t", "--demangle", str(elf_path)],
        text=True,
    )
    fn_syms: dict[int, list[str]] = {}
    all_syms: dict[int, list[str]] = {}
    for addr_hex, flags, name in SYM_RE.findall(sym_out):
        addr_val = int(addr_hex, 16)
        clean_name = name.strip()
        all_syms.setdefault(addr_val, []).append(clean_name)
        if "F" in flags:
            fn_syms.setdefault(addr_val, []).append(clean_name)
    low = sum(1 for addr, _ in raw if addr in all_syms)
    high = sum(1 for addr, _ in raw if (addr >> 32) in all_syms)
    shift = 0 if low >= high else 32
    frames: dict[str, int] = {}
    unmatched = 0
    for addr, size in raw:
        key = addr >> shift
        names = fn_syms.get(key) or all_syms.get(key)
        if not names:
            unmatched += 1
            continue
        for name in names:
            canon = HASH_SUFFIX_RE.sub("", name)
            if size > frames.get(canon, -1):
                frames[canon] = size
    if unmatched:
        raise ValueError(f"{elf_path}: {unmatched}/{len(raw)} unmatched .stack_sizes records")
    if not frames:
        raise ValueError(f"{elf_path}: no matched functions in .stack_sizes")
    return frames


elf_path = Path(sys.argv[1])
objdump = Path(sys.argv[2])
max_frame = int(sys.argv[3])
pkg = sys.argv[4]
arch = sys.argv[5]

frames = parse_elf_frames(elf_path, objdump)
worst_sym, worst_sz = max(frames.items(), key=lambda kv: kv[1])
if worst_sz > max_frame:
    print(
        f"FAIL: {pkg} ({arch}) max stack frame {worst_sz} B exceeds {max_frame} B ({worst_sym})",
        file=sys.stderr,
    )
    sys.exit(1)
print(
    f"PASS: {pkg} ({arch}) (0 stack-frame warnings, max_frame={worst_sz} B <= {max_frame} B, {worst_sym})"
)
PY
done
