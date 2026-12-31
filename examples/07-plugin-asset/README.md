# 07-plugin-asset

Metaplex Core makes you re-send the entire attribute list just to change one stat, so your transaction slams into Solana's `1,232 B` size limit around attribute #34. Burn a Core asset and it leaves a 1-byte tombstone behind that leaks `897,840` lamports (`0.00090 SOL`) forever. Burn 100,000 game items and you just torched `90 SOL`. Fixed `[Slot; 64]` ECS (entity-component-system) arrays burn `86.6%` of their rent on empty slots, and Borsh explodes on Solana's 32 KiB heap the moment an inventory hits `25 KiB`.

This single-PDA (program-owned address) plugin asset and RPG character fixes all four. Updating one key in `Map<Str, AttrValue>` sends a constant **`29 B`** payload whether the asset has 1 attribute or 100, `CloseAsset` drains **`100%`** of rent to `0 lamports`, `25.6 KiB` live edits run with **`0 B` heap**, and the whole crate ships **`0` `unsafe`** plus **`45` Verus proofs** straight on `src/logic.rs`.

## How it compares to Metaplex Core, fixed ECS arrays, 1-PDA-per-item, and Borsh

Measured in [`tests/contract.rs`](tests/contract.rs) against Metaplex Core (`4e67f52`) wire layout and Solana's rent formula `((bytes + 128) * 6,960) / 1e9` SOL:

| Dimension | `07-plugin-asset` (Blubber `0.8.1`) | Metaplex Core (`4e67f52`) | Fixed `[Slot; 64]` ECS / 1-PDA/item | Borsh |
| --- | --- | --- | --- | --- |
| Update 1 attribute at 100 attrs | **29 B** constant delta (`8,516 CU`) | **2,704 B** (hits `1,232 B` tx cliff at **34 attrs / 922 B**) | Fixed slot only / extra account per item | Full rewrite |
| Fresh character spawn rent | **181 B (`0.00215 SOL`)** | ~100 B bare (no slots) | `2,173 B` (`0.01601 SOL`, **86.6% saved**) | Dynamic |
| 10-item character rent | **455 B (`0.00406 SOL`, 1 PDA)** | Attribute list in 1 PDA | `981 B` across 11 PDAs (`0.01663 SOL`, **75.6% saved**) | 1 PDA |
| Residual rent after burn / close | **0 B (`0.00000 SOL`)** | **1 B (`897,840` lamports leaked forever)** | 0 B (after 11 closes) | 0 B |
| Live edit at `25.6 KiB` (`25,985 B`) | **0 B heap** (`#![no_std]`) | Heap allocation | Fixed cap | **OOM** (`51,456 B` > `32,768 B` heap) |
| RPC prefix filter (`dataSlice`) | **125 B** fixed prefix (`frozen`, `royalty_bps` mirrored) | Must parse plugin registry | Fixed offset | Full decode |
| `unsafe` in `src/` / formal proofs | **0 `unsafe`**, **45 Verus** (`src/logic.rs`) | **15 `unsafe`**, Audits | Varies | 6 `unsafe`, None |

- **Where `07-plugin-asset` wins:** Single-key delta updates never hit Solana's `1,232 B` transaction wall; burning an asset gives back 100% of your SOL instead of leaking `0.00090 SOL` per burn; nested `Handle::edit` trades `ItemStack`s between two characters atomically in zero CPIs (cross-program calls) without repairing damaged durability; third-party `AppData` delegates can write payloads without anyone siphoning anyone else's rent; and you get generated `@solana/kit`, Codama (`ts/codama-accounts.ts`), and lossless `blubber-client/json` clients straight from Rust.
- **Where Metaplex Core still wins:** A completely bare 0-attribute, 0-plugin asset is ~50 B smaller than our `153 B` minimum header; Metaplex Core ships a larger built-in plugin catalog (edition masters, royalties enforcement hooks, marketplace plugins) and existing DAS/wallet ecosystem support. Also, shifting trailing bytes inside a huge asset still scales linearly with the shifted tail, so very large multi-kilobyte resizes can need a `SetComputeUnitLimit` instruction above Solana's default `200,000 CU`.

## Measured SBF v3 CU (compute units)

| Instruction | Measured CU |
| --- | ---: |
| `CreateAsset` (`256 B` spare) | `9,966 CU` |
| `UpdateMetadata` (name + tag) | `6,642 CU` |
| `SetAttribute` (1st attr, grows) | `7,242 CU` |
| `SetAttribute` (100th attr, grows) | `8,516 CU` |
| `SetAttribute` (on `25.6 KiB` asset) | `7,695 CU` |
| `EditPlugin::SetFrozen` (in place) | `4,294 CU` |
| `TransferItem` (P2P new key) | `10,577 CU` |
| `TransferItem` (P2P merge, 0 CPI) | `10,406 CU` |
| `TransferOwner` (fixed prefix) | `2,128 CU` |
| `CloseAsset` (tombstone + 100% drain) | `2,834 CU` |

Peak SBF stack frame (`v0` / `v3`): `1,600 B` / `1,664 B` (`<= 3,840 B` gate). Verus (`--no-cheating` on [`src/logic.rs`](src/logic.rs)): `45` verified, `0` errors.

## Account layout

One `Asset` PDA (`seeds = ["asset", update_authority, asset_id_le]`) packs a `125 B` fixed prefix (`16 B` Blubber header + `109 B` fixed fields) ahead of five variable-length fields (`153 B` minimum size):

```text
+-----------------------------------------------------------------------+
| Asset PDA   seeds: ["asset", update_authority, asset_id_le]           |
| min size: 153 B                                                       |
+-----------------------------------------------------------------------+
| Fixed prefix (125 B) - filterable via RPC `where:` & dataSlice(0,125) |
|   16 B  Blubber header (wrapping `edit_gen` concurrency counter)        |
|   32 B  owner: Address                                                |
|   32 B  update_authority: Address                                     |
|   33 B  collection: FixedOption<Address>                              |
|    8 B  asset_id: u64                                                 |
|    1 B  bump: u8                                                      |
|    1 B  frozen: bool          (mirror of plugins[FREEZE_DELEGATE])    |
|    2 B  royalty_bps: u16      (mirror of plugins[ROYALTIES])          |
+-----------------------------------------------------------------------+
| Variable tail (16 B directory + 12 B minimum payload)                 |
|   name:       Str                                                     |
|   uri:        Str                                                     |
|   tags:       Set<Str>                                                |
|   attributes: Map<Str, AttrValue>                                     |
|     +-- Int(i64) | Uint(u64) | Bool(bool) | Text(Str) | Address       |
|         | Item(ItemStack { item_id, qty, durability, level })  [12 B] |
|   plugins:    Map<PluginId, AssetPlugin>                              |
|     +-- slot 1 (FREEZE_DELEGATE): FreezeDelegate { delegate, frozen,  |
|                                                    permanent }        |
|     +-- slot 2 (ROYALTIES):       Royalties { basis_points,           |
|                                               creators: List<Creator>}|
|     +-- slot >= 100:              AppData { authority, schema_id,     |
|                                             payload: List<u8> }       |
+-----------------------------------------------------------------------+
```

## Why it's built this way

- **Constant-size single-key edits + OCC (optimistic concurrency check):** `SetAttribute` updates one entry in `Map<Str, AttrValue>` with a `29 B` payload, optionally checks `expected_edit_gen` to reject stale writes, and skips resizes (`Handle::edit`, zero System CPIs) on same-size or smaller overwrites.
- **Bijective plugin slots + mirrored header flags:** Slot `1` is always `FreezeDelegate`, slot `2` is always `Royalties`, and slots `>= 100` are third-party `AppData`. Editing a plugin syncs `frozen` and `royalty_bps` in the `125 B` fixed prefix atomically so RPC `memcmp` filters and `dataSlice(0, 125)` readers never touch the plugin map.
- **Zero-CPI P2P (peer-to-peer) item trades:** `TransferItem` opens two authenticated `Handle<Asset>`s and nests `src_h.edit(|src| dst_h.edit(|dst| ...))` to trade `ItemStack` or `Text` entries between two assets in the same `(update_authority, collection)` domain. Matching `(item_id, durability, level)` stacks merge in place with zero CPIs (preventing free damaged-item repair exploits), and `src` shrink rent refunds only when `payer == src_owner`.
- **Two-way `AppData` rent protection:** `EditPlugin::WriteAppData` lets a delegated `authority` rewrite its `payload` without owner or `update_authority` signing, trimming with `Handle::trim(None)`. While any `AppData` plugin is installed, every shrinking edit on `Asset` also uses `Handle::trim(None)` so neither `owner` nor `update_authority` can farm third-party `AppData` rent either.
- **Permanent freeze actually means permanent:** `SetPlugin` blocks overwriting or removing `FREEZE_DELEGATE` if `permanent || frozen`, and `CloseAsset` rejects closing any asset that is `frozen` or carries a `permanent: true` `FreezeDelegate`.

## Instructions

| Instruction | What it does |
| --- | --- |
| `0` `CreateAsset` | Creates the `Asset` PDA with `owner`, `collection`, `name`, `uri`, and up to `4,096 B` of optional `spare_bytes`. |
| `1` `UpdateMetadata` | Updates `name`, `uri`, and `tags` (`Set<Str>`); keeps spare bytes on grow/no-op and trims on shrink. |
| `2` `SetAttribute` | Upserts or removes one `attributes` entry with optional `expected_edit_gen` OCC; skips resize on same-size or smaller overwrites. |
| `3` `SetPlugin` | Installs, replaces, or removes a plugin in its bijective `PluginId` slot (`owner` controls `FREEZE_DELEGATE` unless `permanent \|\| frozen`; `update_authority` controls `ROYALTIES` and `AppData`) and syncs `frozen` / `royalty_bps`. |
| `4` `EditPlugin` | Edits an installed plugin in place (`SetFrozen`, `EditRoyalties`, or `WriteAppData`); `WriteAppData` trims with `Handle::trim(None)`. |
| `5` `TransferItem` | Moves `ItemStack` quantities or `Text` items between two assets in the same `(update_authority, collection)` domain via nested `Handle::edit`. |
| `6` `TransferOwner` | Updates `owner` in the fixed prefix when `!frozen` (`Handle::edit`, zero CPIs). |
| `7` `CloseAsset` | Requires `!frozen` and no `permanent: true` `FreezeDelegate`, writes the `[0xFF; 8]` tombstone, and drains `100%` of rent to `destination`. |

## Run the checks

```bash
cargo test -p blubber-example-plugin-asset
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-plugin-asset --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/plugin-asset
verus --crate-type=lib --no-cheating examples/07-plugin-asset/src/logic.rs
```
