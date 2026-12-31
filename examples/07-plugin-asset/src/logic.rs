//! Pure `#![no_std]` validation and state-transition rules for `07-plugin-asset`.
//!
//! These exact Rust functions compile into the SBF `.so` binary and are verified
//! directly by Verus (`verus --crate-type=lib --no-cheating`), with no separate
//! proof model.

use vstd::prelude::*;

verus! {

pub const PLUGIN_ID_FREEZE_DELEGATE: u16 = 1;
pub const PLUGIN_ID_ROYALTIES: u16 = 2;
pub const PLUGIN_ID_APP_DATA_MIN: u16 = 100;

pub const PLUGIN_TAG_FREEZE_DELEGATE: u8 = 0;
pub const PLUGIN_TAG_ROYALTIES: u8 = 1;
pub const PLUGIN_TAG_APP_DATA: u8 = 2;

pub const MAX_SPARE_BYTES: u32 = 4_096;
pub const MAX_GROW_SPARE: u32 = 10_240;
/// Worst-case byte increase when a chunked `Map` widens its offset table from
/// `u16` to `u32` upon crossing `32,767 B` of chunk payload (`31 * 2 = 62 B`).
pub const CHUNK_WIDEN_OVERHEAD: u32 = 62;

pub const MAX_NAME_BYTES: usize = 64;
pub const MAX_URI_BYTES: usize = 256;
pub const MAX_TAG_BYTES: usize = 32;
pub const MAX_ATTR_KEY_BYTES: usize = 64;
pub const MAX_ATTR_TEXT_BYTES: usize = 512;
pub const MAX_APP_DATA_BYTES: usize = 8_192;

pub const MAX_ROYALTY_BPS: u16 = 10_000;
pub const MAX_CREATORS: usize = 8;
pub const ROYALTY_SHARE_SUM: u16 = 100;

/// Errors returned by the pure asset rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicError {
    SpareBytesTooLarge,
    InvalidPluginSlot,
    PluginSlotMismatch,
    FreezePluginLocked,
    InvalidRoyaltyBps,
    InvalidCreatorCount,
    ZeroCreatorShare,
    DuplicateCreator,
    InvalidCreatorShareSum,
    AssetFrozen,
    ZeroTransferQty,
    ItemMismatch,
    InsufficientItemQty,
    ItemQtyOverflow,
    StaleEditGen,
    HeadroomOverflow,
    TransferDomainMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreezeState {
    pub frozen: bool,
    pub permanent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CreatorEntry {
    pub addr: [u8; 32],
    pub share: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemStackLogic {
    pub item_id: u32,
    pub qty: u32,
    pub durability: u16,
    pub level: u16,
}

pub open spec fn expected_plugin_tag_spec(plugin_id: u16) -> Option<u8> {
    if plugin_id == PLUGIN_ID_FREEZE_DELEGATE {
        Some(PLUGIN_TAG_FREEZE_DELEGATE)
    } else if plugin_id == PLUGIN_ID_ROYALTIES {
        Some(PLUGIN_TAG_ROYALTIES)
    } else if plugin_id >= PLUGIN_ID_APP_DATA_MIN {
        Some(PLUGIN_TAG_APP_DATA)
    } else {
        None
    }
}

pub open spec fn spec_share_sum(creators: Seq<CreatorEntry>) -> int
    decreases creators.len(),
{
    if creators.len() == 0 {
        0
    } else {
        spec_share_sum(creators.drop_last()) + (creators.last().share as int)
    }
}

pub open spec fn spec_creators_unique(creators: Seq<CreatorEntry>) -> bool {
    forall|i: int, j: int|
        #![trigger creators[i], creators[j]]
        0 <= i < j < creators.len() ==> creators[i].addr@ != creators[j].addr@
}

pub open spec fn spec_creators_positive(creators: Seq<CreatorEntry>) -> bool {
    forall|i: int| #![trigger creators[i]] 0 <= i < creators.len() ==> creators[i].share > 0
}

pub open spec fn opt_item_qty(item: Option<ItemStackLogic>) -> int {
    match item {
        Some(v) => v.qty as int,
        None => 0,
    }
}

pub open spec fn items_match_metadata(a: ItemStackLogic, b: ItemStackLogic) -> bool {
    a.item_id == b.item_id && a.durability == b.durability && a.level == b.level
}

pub open spec fn opt_addr_eq(a: Option<&[u8; 32]>, b: Option<&[u8; 32]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x@ == y@,
        _ => false,
    }
}

/// Compare two 32-byte addresses for exact byte-by-byte equality.
pub fn addr_eq(a: &[u8; 32], b: &[u8; 32]) -> (eq: bool)
    ensures
        eq <==> (a@ == b@),
{
    let mut i: usize = 0;
    while i < 32
        invariant
            0 <= i <= 32,
            forall|k: int| 0 <= k < i ==> a[k] == b[k],
        decreases 32 - i,
    {
        if a[i] != b[i] {
            assert(a@[i as int] != b@[i as int]);
            return false;
        }
        i += 1;
    }
    assert(a@ =~= b@);
    true
}

/// Enforce that `TransferItem` only moves items or relics between assets sharing
/// the exact same `(update_authority, collection)` trust domain.
pub fn check_transfer_domain(
    src_auth: &[u8; 32],
    dst_auth: &[u8; 32],
    src_collection: Option<&[u8; 32]>,
    dst_collection: Option<&[u8; 32]>,
) -> (res: Result<(), LogicError>)
    ensures
        match res {
            Ok(()) => src_auth@ == dst_auth@ && opt_addr_eq(src_collection, dst_collection),
            Err(LogicError::TransferDomainMismatch) => {
                !(src_auth@ == dst_auth@ && opt_addr_eq(src_collection, dst_collection))
            },
            Err(_) => false,
        },
{
    if !addr_eq(src_auth, dst_auth) {
        return Err(LogicError::TransferDomainMismatch);
    }
    match (src_collection, dst_collection) {
        (None, None) => Ok(()),
        (Some(sc), Some(dc)) if addr_eq(sc, dc) => Ok(()),
        _ => Err(LogicError::TransferDomainMismatch),
    }
}

/// Validate that an `ItemStack` created on chain has strictly positive quantity.
pub fn check_nonzero_item_qty(qty: u32) -> (res: Result<u32, LogicError>)
    ensures
        match res {
            Ok(q) => q == qty && q > 0,
            Err(LogicError::ZeroTransferQty) => qty == 0,
            Err(_) => false,
        },
{
    if qty == 0 {
        Err(LogicError::ZeroTransferQty)
    } else {
        Ok(qty)
    }
}

/// Validate transfer quantity for a unique non-stackable `Text` relic (`qty == 1`).
pub fn check_text_transfer_qty(qty: u32) -> (res: Result<(), LogicError>)
    ensures
        match res {
            Ok(()) => qty == 1,
            Err(LogicError::ZeroTransferQty) => qty == 0,
            Err(LogicError::InsufficientItemQty) => qty > 1,
            Err(_) => false,
        },
{
    if qty == 0 {
        Err(LogicError::ZeroTransferQty)
    } else if qty != 1 {
        Err(LogicError::InsufficientItemQty)
    } else {
        Ok(())
    }
}

/// Validate `CreateAsset` pre-allocated spare headroom (`<= MAX_SPARE_BYTES`).
pub fn check_initial_spare_bytes(spare_bytes: u32) -> (res: Result<u32, LogicError>)
    ensures
        match res {
            Ok(s) => s == spare_bytes && s <= MAX_SPARE_BYTES,
            Err(LogicError::SpareBytesTooLarge) => spare_bytes > MAX_SPARE_BYTES,
            Err(_) => false,
        },
{
    if spare_bytes > MAX_SPARE_BYTES {
        Err(LogicError::SpareBytesTooLarge)
    } else {
        Ok(spare_bytes)
    }
}

/// Compute checked growth headroom bounded by Solana's `MAX_GROW_SPARE` (`10,240 B`).
pub fn bounded_grow_headroom(
    payload_bytes: u32,
    overhead_bytes: u32,
) -> (res: Result<u32, LogicError>)
    ensures
        match res {
            Ok(h) => {
                &&& h as int == (payload_bytes as int) + (overhead_bytes as int)
                &&& h <= MAX_GROW_SPARE
            },
            Err(LogicError::HeadroomOverflow) => {
                (payload_bytes as int) + (overhead_bytes as int) > MAX_GROW_SPARE as int
            },
            Err(_) => false,
        },
{
    let total = payload_bytes
        .checked_add(overhead_bytes)
        .ok_or(LogicError::HeadroomOverflow)?;
    if total > MAX_GROW_SPARE {
        return Err(LogicError::HeadroomOverflow);
    }
    Ok(total)
}

/// Plan net `name` + `uri` string growth and edit order for `UpdateMetadata`.
///
/// Proves that editing `uri` before `name` when `uri_shrinks_first` (and `name`
/// before `uri` otherwise) keeps intermediate and final byte usage `<= old_total + delta`.
pub fn plan_metadata_str_delta(
    old_name: u32,
    new_name: u32,
    old_uri: u32,
    new_uri: u32,
) -> (res: Result<(u32, bool), LogicError>)
    ensures
        match res {
            Ok((delta, uri_first)) => {
                let old_tot = (old_name as int) + (old_uri as int);
                let new_tot = (new_name as int) + (new_uri as int);
                let mid_tot = if uri_first {
                    (old_name as int) + (new_uri as int)
                } else {
                    (new_name as int) + (old_uri as int)
                };
                &&& delta <= MAX_GROW_SPARE
                &&& delta as int == if new_tot > old_tot { new_tot - old_tot } else { 0 }
                &&& mid_tot <= old_tot + (delta as int)
                &&& new_tot <= old_tot + (delta as int)
            },
            Err(LogicError::HeadroomOverflow) => {
                ((new_name as int) + (new_uri as int)) - ((old_name as int) + (old_uri as int))
                    > MAX_GROW_SPARE as int
            },
            Err(_) => false,
        },
{
    let old_tot: u64 = (old_name as u64) + (old_uri as u64);
    let new_tot: u64 = (new_name as u64) + (new_uri as u64);
    let delta: u32 = if new_tot > old_tot {
        let diff = new_tot - old_tot;
        if diff > MAX_GROW_SPARE as u64 {
            return Err(LogicError::HeadroomOverflow);
        }
        diff as u32
    } else {
        0
    };
    let uri_shrinks_first = new_uri < old_uri && new_name > old_name;
    Ok((delta, uri_shrinks_first))
}

/// Resolve the unique required `AssetPlugin` variant tag for `plugin_id`.
pub fn expected_plugin_tag(plugin_id: u16) -> (res: Result<u8, LogicError>)
    ensures
        match res {
            Ok(tag) => expected_plugin_tag_spec(plugin_id) == Some(tag),
            Err(LogicError::InvalidPluginSlot) => expected_plugin_tag_spec(plugin_id).is_none(),
            Err(_) => false,
        },
{
    if plugin_id == PLUGIN_ID_FREEZE_DELEGATE {
        Ok(PLUGIN_TAG_FREEZE_DELEGATE)
    } else if plugin_id == PLUGIN_ID_ROYALTIES {
        Ok(PLUGIN_TAG_ROYALTIES)
    } else if plugin_id >= PLUGIN_ID_APP_DATA_MIN {
        Ok(PLUGIN_TAG_APP_DATA)
    } else {
        Err(LogicError::InvalidPluginSlot)
    }
}

/// Enforce bijective slot binding between `plugin_id` and `AssetPlugin` discriminant `variant_tag`.
pub fn validate_plugin_slot_binding(
    plugin_id: u16,
    variant_tag: u8,
) -> (res: Result<(), LogicError>)
    ensures
        match res {
            Ok(()) => expected_plugin_tag_spec(plugin_id) == Some(variant_tag),
            Err(LogicError::InvalidPluginSlot) => expected_plugin_tag_spec(plugin_id).is_none(),
            Err(LogicError::PluginSlotMismatch) => {
                expected_plugin_tag_spec(plugin_id).is_some()
                    && expected_plugin_tag_spec(plugin_id) != Some(variant_tag)
            },
            Err(_) => false,
        },
{
    let expected = expected_plugin_tag(plugin_id)?;
    if variant_tag != expected {
        return Err(LogicError::PluginSlotMismatch);
    }
    Ok(())
}

/// Proof lemma: `FreezeDelegate` and `Royalties` each occupy a single unique slot,
/// disjoint from every `AppData` slot (`>= 100`) and from reserved gaps (`0`, `3..100`).
#[cfg(verus_only)]
pub proof fn lemma_plugin_slot_bijection(id1: u16, id2: u16)
    ensures
        (expected_plugin_tag_spec(id1) == Some(PLUGIN_TAG_FREEZE_DELEGATE)
            && expected_plugin_tag_spec(id2) == Some(PLUGIN_TAG_FREEZE_DELEGATE))
            ==> id1 == id2 && id1 == PLUGIN_ID_FREEZE_DELEGATE,
        (expected_plugin_tag_spec(id1) == Some(PLUGIN_TAG_ROYALTIES)
            && expected_plugin_tag_spec(id2) == Some(PLUGIN_TAG_ROYALTIES))
            ==> id1 == id2 && id1 == PLUGIN_ID_ROYALTIES,
        expected_plugin_tag_spec(id1) == Some(PLUGIN_TAG_APP_DATA)
            ==> (id1 >= PLUGIN_ID_APP_DATA_MIN
                && id1 != PLUGIN_ID_FREEZE_DELEGATE
                && id1 != PLUGIN_ID_ROYALTIES),
        (id1 == 0 || (id1 > PLUGIN_ID_ROYALTIES && id1 < PLUGIN_ID_APP_DATA_MIN))
            ==> expected_plugin_tag_spec(id1).is_none(),
{
}

/// Block owner overwrite, removal, or close of `FreezeDelegate` whenever `permanent || frozen`.
pub fn can_replace_or_remove_freeze(existing: Option<FreezeState>) -> (res: Result<(), LogicError>)
    ensures
        match res {
            Ok(()) => match existing {
                None => true,
                Some(s) => !s.frozen && !s.permanent,
            },
            Err(LogicError::FreezePluginLocked) => match existing {
                None => false,
                Some(s) => s.frozen || s.permanent,
            },
            Err(_) => false,
        },
{
    match existing {
        None => Ok(()),
        Some(s) if s.frozen || s.permanent => Err(LogicError::FreezePluginLocked),
        Some(_) => Ok(()),
    }
}

/// Compute the next `FreezeState` for `EditPlugin::SetFrozen`, preserving `permanent`.
pub fn plan_set_frozen(state: FreezeState, new_frozen: bool) -> (next: FreezeState)
    ensures
        next.frozen == new_frozen,
        next.permanent == state.permanent,
{
    FreezeState {
        frozen: new_frozen,
        permanent: state.permanent,
    }
}

/// Compute the fixed-prefix `Asset.frozen` mirror value from `plugins[FREEZE_DELEGATE]`.
pub fn mirrored_frozen(freeze_plugin: Option<FreezeState>) -> (mirrored: bool)
    ensures
        mirrored == match freeze_plugin {
            Some(f) => f.frozen,
            None => false,
        },
{
    match freeze_plugin {
        Some(f) => f.frozen,
        None => false,
    }
}

/// Gate transfers, item moves, and close on `!Asset.frozen`.
pub fn require_unfrozen(frozen: bool) -> (res: Result<(), LogicError>)
    ensures
        match res {
            Ok(()) => !frozen,
            Err(LogicError::AssetFrozen) => frozen,
            Err(_) => false,
        },
{
    if frozen {
        Err(LogicError::AssetFrozen)
    } else {
        Ok(())
    }
}

/// Validate royalty parameters (`bps <= 10_000`, `1..=8` unique creators,
/// each `share > 0`, exact share sum `== 100`) and return validated `basis_points`
/// for atomic `Asset.royalty_bps` mirror sync.
pub fn validate_royalties(
    basis_points: u16,
    creators: &[CreatorEntry],
) -> (res: Result<u16, LogicError>)
    ensures
        match res {
            Ok(bps) => {
                &&& bps == basis_points
                &&& bps <= MAX_ROYALTY_BPS
                &&& 1 <= creators.len() <= MAX_CREATORS
                &&& spec_creators_positive(creators@)
                &&& spec_share_sum(creators@) == ROYALTY_SHARE_SUM as int
                &&& spec_creators_unique(creators@)
            },
            Err(LogicError::InvalidRoyaltyBps) => basis_points > MAX_ROYALTY_BPS,
            Err(LogicError::InvalidCreatorCount) => {
                basis_points <= MAX_ROYALTY_BPS
                    && (creators.len() == 0 || creators.len() > MAX_CREATORS)
            },
            Err(LogicError::ZeroCreatorShare) => {
                basis_points <= MAX_ROYALTY_BPS
                    && 1 <= creators.len() <= MAX_CREATORS
                    && !spec_creators_positive(creators@)
            },
            Err(LogicError::InvalidCreatorShareSum) => {
                basis_points <= MAX_ROYALTY_BPS
                    && 1 <= creators.len() <= MAX_CREATORS
                    && spec_creators_positive(creators@)
                    && spec_share_sum(creators@) != ROYALTY_SHARE_SUM as int
            },
            Err(LogicError::DuplicateCreator) => {
                basis_points <= MAX_ROYALTY_BPS
                    && 1 <= creators.len() <= MAX_CREATORS
                    && spec_creators_positive(creators@)
                    && spec_share_sum(creators@) == ROYALTY_SHARE_SUM as int
                    && !spec_creators_unique(creators@)
            },
            Err(_) => false,
        },
{
    if basis_points > MAX_ROYALTY_BPS {
        return Err(LogicError::InvalidRoyaltyBps);
    }
    let len = creators.len();
    if len == 0 || len > MAX_CREATORS {
        return Err(LogicError::InvalidCreatorCount);
    }
    let mut sum: u16 = 0;
    let mut i: usize = 0;
    while i < len
        invariant
            basis_points <= MAX_ROYALTY_BPS,
            0 <= i <= len,
            len == creators.len(),
            1 <= len <= MAX_CREATORS,
            sum as int == spec_share_sum(creators@.subrange(0, i as int)),
            sum <= (i as u16) * 255u16,
            forall|k: int| #![trigger creators[k]] 0 <= k < i ==> creators[k].share > 0,
        decreases len - i,
    {
        let share = creators[i].share;
        if share == 0 {
            assert(!spec_creators_positive(creators@)) by {
                if spec_creators_positive(creators@) {
                    assert(creators@[i as int].share > 0);
                }
            };
            return Err(LogicError::ZeroCreatorShare);
        }
        assert(creators@.subrange(0, (i + 1) as int).drop_last()
            =~= creators@.subrange(0, i as int));
        sum += share as u16;
        i += 1;
    }
    assert(creators@.subrange(0, len as int) =~= creators@);
    if sum != ROYALTY_SHARE_SUM {
        return Err(LogicError::InvalidCreatorShareSum);
    }

    let mut a: usize = 0;
    while a < len
        invariant
            basis_points <= MAX_ROYALTY_BPS,
            0 <= a <= len,
            len == creators.len(),
            1 <= len <= MAX_CREATORS,
            spec_creators_positive(creators@),
            spec_share_sum(creators@) == ROYALTY_SHARE_SUM as int,
            forall|p: int, q: int|
                #![trigger creators[p], creators[q]]
                0 <= p < a && p < q < len ==> creators[p].addr@ != creators[q].addr@,
        decreases len - a,
    {
        let mut b: usize = a + 1;
        while b < len
            invariant
                basis_points <= MAX_ROYALTY_BPS,
                0 <= a < len,
                a + 1 <= b <= len,
                len == creators.len(),
                1 <= len <= MAX_CREATORS,
                spec_creators_positive(creators@),
                spec_share_sum(creators@) == ROYALTY_SHARE_SUM as int,
                forall|p: int, q: int|
                    #![trigger creators[p], creators[q]]
                    0 <= p < a && p < q < len ==> creators[p].addr@ != creators[q].addr@,
                forall|q: int|
                    #![trigger creators[q]]
                    a < q < b ==> creators[a as int].addr@ != creators[q].addr@,
            decreases len - b,
        {
            if addr_eq(&creators[a].addr, &creators[b].addr) {
                assert(!spec_creators_unique(creators@)) by {
                    if spec_creators_unique(creators@) {
                        assert(creators@[a as int].addr@ != creators@[b as int].addr@);
                    }
                };
                return Err(LogicError::DuplicateCreator);
            }
            b += 1;
        }
        a += 1;
    }
    Ok(basis_points)
}

/// Unconditionally total `ItemStack` transfer planner proving exact
/// `(item_id, durability, level)` matching, strict non-zero stack hygiene,
/// and exact quantity conservation for all inputs.
pub fn plan_item_transfer(
    src: ItemStackLogic,
    dst: Option<ItemStackLogic>,
    qty: u32,
) -> (res: Result<(Option<ItemStackLogic>, ItemStackLogic), LogicError>)
    ensures
        match res {
            Ok((next_src, next_dst)) => {
                &&& qty > 0
                &&& qty <= src.qty
                &&& next_dst.qty > 0
                &&& items_match_metadata(next_dst, src)
                &&& match next_src {
                    Some(rem) => {
                        &&& rem.qty > 0
                        &&& rem.qty == src.qty - qty
                        &&& items_match_metadata(rem, src)
                    },
                    None => qty == src.qty,
                }
                &&& match dst {
                    Some(d) => {
                        &&& items_match_metadata(d, src)
                        &&& next_dst.qty == d.qty + qty
                    },
                    None => next_dst.qty == qty,
                }
                &&& opt_item_qty(next_src) + (next_dst.qty as int)
                    == (src.qty as int) + opt_item_qty(dst)
            },
            Err(LogicError::ZeroTransferQty) => qty == 0,
            Err(LogicError::InsufficientItemQty) => qty > 0 && qty > src.qty,
            Err(LogicError::ItemMismatch) => match dst {
                Some(d) => qty > 0 && qty <= src.qty && !items_match_metadata(d, src),
                None => false,
            },
            Err(LogicError::ItemQtyOverflow) => match dst {
                Some(d) => {
                    qty > 0
                        && qty <= src.qty
                        && items_match_metadata(d, src)
                        && (d.qty as int) + (qty as int) > u32::MAX as int
                },
                None => false,
            },
            Err(_) => false,
        },
{
    if qty == 0 {
        return Err(LogicError::ZeroTransferQty);
    }
    if qty > src.qty {
        return Err(LogicError::InsufficientItemQty);
    }
    let next_dst = match dst {
        Some(d) => {
            if d.item_id != src.item_id || d.durability != src.durability || d.level != src.level {
                return Err(LogicError::ItemMismatch);
            }
            let merged_qty = d.qty.checked_add(qty).ok_or(LogicError::ItemQtyOverflow)?;
            ItemStackLogic { qty: merged_qty, ..d }
        }
        None => ItemStackLogic { qty, ..src },
    };
    let next_src = if src.qty == qty {
        None
    } else {
        Some(ItemStackLogic { qty: src.qty - qty, ..src })
    };
    Ok((next_src, next_dst))
}

/// Optimistic concurrency control check against Blubber's envelope `edit_gen`.
pub fn check_expected_edit_gen(
    actual: u16,
    expected: Option<u16>,
) -> (res: Result<(), LogicError>)
    ensures
        match res {
            Ok(()) => match expected {
                None => true,
                Some(e) => actual == e,
            },
            Err(LogicError::StaleEditGen) => match expected {
                None => false,
                Some(e) => actual != e,
            },
            Err(_) => false,
        },
{
    match expected {
        None => Ok(()),
        Some(e) if actual == e => Ok(()),
        Some(_) => Err(LogicError::StaleEditGen),
    }
}

/// End-to-end Verus verification exercising domain isolation, metadata swap
/// headroom, freeze-lock, mirror sync, item transfer conservation, and `edit_gen` OCC.
#[cfg(verus_only)]
pub fn verify_asset_lifecycle(src_qty: u32, dst_qty: u32, move_qty: u32, gen: u16)
    requires
        src_qty > 0,
        dst_qty > 0,
        move_qty > 0,
        move_qty <= src_qty,
        (dst_qty as int) + (move_qty as int) <= u32::MAX as int,
{
    // 1. Transfer domain isolation.
    let auth_a = [1u8; 32];
    let col_a = [2u8; 32];
    let col_b = [3u8; 32];
    let dom_ok = check_transfer_domain(&auth_a, &auth_a, Some(&col_a), Some(&col_a));
    assert(dom_ok.is_ok());
    assert(col_a@[0] != col_b@[0]);
    let dom_bad = check_transfer_domain(&auth_a, &auth_a, Some(&col_a), Some(&col_b));
    assert(dom_bad.is_err());

    // 2. Metadata name/uri swap requires 0 extra growth when uri shrinks first.
    match plan_metadata_str_delta(0, 64, 64, 0) {
        Ok((delta, uri_first)) => {
            assert(delta == 0);
            assert(uri_first);
        },
        Err(_) => assert(false),
    }

    // 3. Freeze lock + mirror sync.
    let f0 = FreezeState { frozen: false, permanent: true };
    let lock_before_freeze = can_replace_or_remove_freeze(Some(f0));
    assert(lock_before_freeze.is_err());
    let f1 = plan_set_frozen(f0, true);
    assert(f1.permanent);
    let m1 = mirrored_frozen(Some(f1));
    assert(m1);
    let gate1 = require_unfrozen(m1);
    assert(gate1.is_err());
    let f2 = plan_set_frozen(f1, false);
    assert(f2.permanent);
    let m2 = mirrored_frozen(Some(f2));
    assert(!m2);
    let lock_after_unfreeze = can_replace_or_remove_freeze(Some(f2));
    assert(lock_after_unfreeze.is_err());
    let gate2 = require_unfrozen(m2);
    assert(gate2.is_ok());

    // 4. Item transfer exact conservation + metadata match.
    let src = ItemStackLogic { item_id: 7, qty: src_qty, durability: 80, level: 3 };
    let dst = ItemStackLogic { item_id: 7, qty: dst_qty, durability: 80, level: 3 };
    match plan_item_transfer(src, Some(dst), move_qty) {
        Ok((rem, merged)) => {
            assert(opt_item_qty(rem) + (merged.qty as int) == (src_qty as int) + (dst_qty as int));
            assert(merged.durability == 80 && merged.level == 3);
        },
        Err(_) => assert(false),
    }

    // 5. OCC check accepts current gen and rejects stale gen.
    let occ_ok = check_expected_edit_gen(gen, Some(gen));
    assert(occ_ok.is_ok());
    let occ_stale = check_expected_edit_gen(gen, Some(gen.wrapping_add(1)));
    assert(occ_stale.is_err());
}

} // verus!
