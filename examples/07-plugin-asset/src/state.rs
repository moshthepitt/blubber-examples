//! Account and nested schemas for `07-plugin-asset`.
//!
//! `xtask` exports compiled `EXPORT` metadata via `blubber::export_schema_json`
//! and passes that JSON to `blubber-codegen` to generate `ts/schema.ts` and
//! `ts/codama-accounts.ts`.

use blubber::{Address, Fixed, FixedOption, List, Map, Set, Str};

/// Domain-separated plugin slot identifier (`#[blubber::newtype]`).
///
/// Slot binding is bijective:
/// - `1` (`FREEZE_DELEGATE`) -> `AssetPlugin::FreezeDelegate`
/// - `2` (`ROYALTIES`) -> `AssetPlugin::Royalties`
/// - `>= 100` (`APP_DATA_MIN..`) -> `AssetPlugin::AppData`
#[blubber::newtype]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PluginId(pub u16);

impl PluginId {
    /// Reserved slot for the `FreezeDelegate` plugin.
    pub const FREEZE_DELEGATE: Self = Self(1);
    /// Reserved slot for the `Royalties` plugin.
    pub const ROYALTIES: Self = Self(2);
    /// First valid slot for third-party `AppData` plugins.
    pub const APP_DATA_MIN: u16 = 100;
}

/// Royalty recipient and share percentage (`33 B` fixed).
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Creator {
    /// Recipient wallet address.
    pub address: Address,
    /// Percentage share (`1..=100`, all creators sum to `100`).
    pub share: u8,
}

/// Stackable RPG inventory item (`12 B` fixed).
///
/// Two stacks may merge only when `(item_id, durability, level)` all match
/// identically, preventing damaged-item repair exploits.
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemStack {
    /// Game-defined item identifier.
    pub item_id: u32,
    /// Quantity held in this stack (strictly positive on chain).
    pub qty: u32,
    /// Current durability points.
    pub durability: u16,
    /// Upgrade or enchantment level.
    pub level: u16,
}

/// Typed attribute value stored inside `Asset.attributes`.
#[blubber::record]
#[repr(u8)]
pub enum AttrValue {
    /// Signed 64-bit integer stat (for example `karma` or `temperature`).
    Int(i64) = 0,
    /// Unsigned 64-bit integer stat (for example `xp` or `gold`).
    Uint(u64) = 1,
    /// Boolean flag (for example `quest_completed`).
    Bool(bool) = 2,
    /// UTF-8 text attribute or unique relic string (owner-tradable via `TransferItem`
    /// within the same `(update_authority, collection)` domain).
    Text(Str) = 3,
    /// Solana address reference (for example `guild` or `equipped_skin`).
    Address(Address) = 4,
    /// Stackable RPG item stored directly inside the asset's inventory map.
    Item(ItemStack) = 5,
}

/// Extensible plugin stored inside `Asset.plugins`.
#[blubber::record]
#[repr(u8)]
pub enum AssetPlugin {
    /// Transfer/burn freeze authority with optional permanent lock.
    FreezeDelegate {
        /// Delegate authorized to toggle `frozen` via `EditPlugin::SetFrozen`.
        delegate: Address,
        /// Whether transfers, item moves, and close are currently blocked.
        frozen: bool,
        /// When `true`, the owner can never remove or overwrite this plugin.
        permanent: bool,
    } = 0,
    /// Secondary-sale royalty schedule (`basis_points <= 10_000`, `1..=8` creators).
    Royalties {
        /// Royalty rate in basis points (`0..=10_000`).
        basis_points: u16,
        /// Unique royalty recipients whose `share` values sum to `100`.
        creators: List<Creator>,
    } = 1,
    /// Delegated third-party application payload slot (`PluginId >= 100`).
    AppData {
        /// Authority permitted to rewrite `payload` without owner/update_authority signing.
        authority: Address,
        /// Application-defined schema discriminator.
        schema_id: u16,
        /// Arbitrary application payload bytes.
        payload: List<u8>,
    } = 2,
}

/// Extensible plugin asset and on-chain RPG character PDA
/// (`seeds = [b"asset", update_authority, asset_id.to_le_bytes()]`).
///
/// Layout:
/// - `16 B` Blubber envelope header (includes wrapping `edit_gen` OCC counter)
/// - `109 B` fixed prefix (`125 B` total RPC `dataSlice(0, 125)` for `memcmp` filtering)
/// - `16 B` variable-field directory + `12 B` minimum tail = `153 B` `MIN_ACCOUNT_LEN`
#[blubber::account]
pub struct Asset {
    /// Current asset owner (controls `FreezeDelegate`, item moves, transfers, and close).
    pub owner: Address,
    /// Immutable creator/collection authority (part of PDA seeds; controls metadata, attributes, royalties, and app-data installation).
    pub update_authority: Address,
    /// Optional parent collection address (fixed 33-byte slot for RPC `memcmp` filters).
    pub collection: FixedOption<Address>,
    /// Per-authority unique asset identifier.
    pub asset_id: u64,
    /// Canonical PDA bump stored on creation for cheap subsequent verification.
    pub bump: u8,
    /// Atomic mirror of `plugins[FREEZE_DELEGATE].frozen` (`false` when absent).
    pub frozen: bool,
    /// Atomic mirror of `plugins[ROYALTIES].basis_points` (`0` when absent).
    pub royalty_bps: u16,
    /// Human-readable asset name.
    pub name: Str,
    /// Off-chain metadata URI.
    pub uri: Str,
    /// Sorted unique set of UTF-8 tags.
    pub tags: Set<Str>,
    /// Sorted key-value map of typed stats, text, addresses, and `ItemStack` inventory entries.
    pub attributes: Map<Str, AttrValue>,
    /// Sorted map of installed plugins keyed by bijective `PluginId`.
    pub plugins: Map<PluginId, AssetPlugin>,
}

const _: () = {
    assert!(PluginId::SIZE == 2);
    assert!(Creator::SIZE == 33);
    assert!(ItemStack::SIZE == 12);
    assert!(Asset::FIXED_PREFIX_LEN == 109);
    assert!(Asset::MIN_ACCOUNT_LEN == 153);
};
