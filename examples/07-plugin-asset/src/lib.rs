//! Extensible plugin asset and on-chain RPG character built with Pinocchio and Blubber.

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{
    Asset, AssetInit, AssetMut, AssetPlugin, AssetPluginAppDataMut, AssetPluginFreezeDelegateMut,
    AssetPluginInit, AssetPluginMut, AssetPluginRef, AssetPluginRoyaltiesMut, AssetRef, AttrValue,
    AttrValueInit, AttrValueMut, AttrValueRef, Creator, ItemStack, PluginId,
};

use blubber::guard::{
    require_authority, require_canonical_pda, require_distinct, require_pda_address_with_bump,
    require_signer, IxCursor,
};
use blubber::handles::RawAccountRef;
use blubber::pinocchio::{self, Grow, Payer, RefundPolicy, StateAuth};
use blubber::pinocchio_sdk::{
    address::address_eq, error::ProgramError, AccountView, Address, ProgramResult,
};
use blubber::{ErrorKind, Fixed, FixedOption, List, Map, Schema, Set, Str};

use logic::{
    CreatorEntry, FreezeState, ItemStackLogic, LogicError, CHUNK_WIDEN_OVERHEAD,
    MAX_APP_DATA_BYTES, MAX_ATTR_KEY_BYTES, MAX_ATTR_TEXT_BYTES, MAX_CREATORS, MAX_NAME_BYTES,
    MAX_TAG_BYTES, MAX_URI_BYTES, PLUGIN_TAG_APP_DATA, PLUGIN_TAG_FREEZE_DELEGATE,
    PLUGIN_TAG_ROYALTIES,
};

/// PDA seed prefix for every `Asset` account (`[ASSET_SEED, update_authority, asset_id_le]`).
pub const ASSET_SEED: &[u8] = b"asset";

const _: () = {
    assert!(PluginId::FREEZE_DELEGATE.0 == logic::PLUGIN_ID_FREEZE_DELEGATE);
    assert!(PluginId::ROYALTIES.0 == logic::PLUGIN_ID_ROYALTIES);
    assert!(PluginId::APP_DATA_MIN == logic::PLUGIN_ID_APP_DATA_MIN);
};

blubber::entrypoint!(process_instruction, 6);

/// Program custom error codes (`0x7001..`, disjoint from Blubber's `0xB101..=0xB126`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginAssetError {
    SpareBytesTooLarge = 0x7001,
    InvalidPluginSlot = 0x7002,
    PluginSlotMismatch = 0x7003,
    FreezePluginLocked = 0x7004,
    PluginNotFound = 0x7005,
    InvalidRoyaltyBps = 0x7006,
    InvalidCreatorCount = 0x7007,
    ZeroCreatorShare = 0x7008,
    DuplicateCreator = 0x7009,
    InvalidCreatorShareSum = 0x700A,
    AssetFrozen = 0x700B,
    ItemNotFound = 0x700C,
    NotAnItem = 0x700D,
    ZeroTransferQty = 0x700E,
    ItemMismatch = 0x700F,
    InsufficientItemQty = 0x7010,
    ItemQtyOverflow = 0x7011,
    StaleEditGen = 0x7012,
    HeadroomOverflow = 0x7013,
    TransferDomainMismatch = 0x7014,
}

impl From<PluginAssetError> for ProgramError {
    fn from(err: PluginAssetError) -> Self {
        ProgramError::Custom(err as u32)
    }
}

fn map_logic_err(err: LogicError) -> ProgramError {
    match err {
        LogicError::SpareBytesTooLarge => PluginAssetError::SpareBytesTooLarge.into(),
        LogicError::InvalidPluginSlot => PluginAssetError::InvalidPluginSlot.into(),
        LogicError::PluginSlotMismatch => PluginAssetError::PluginSlotMismatch.into(),
        LogicError::FreezePluginLocked => PluginAssetError::FreezePluginLocked.into(),
        LogicError::InvalidRoyaltyBps => PluginAssetError::InvalidRoyaltyBps.into(),
        LogicError::InvalidCreatorCount => PluginAssetError::InvalidCreatorCount.into(),
        LogicError::ZeroCreatorShare => PluginAssetError::ZeroCreatorShare.into(),
        LogicError::DuplicateCreator => PluginAssetError::DuplicateCreator.into(),
        LogicError::InvalidCreatorShareSum => PluginAssetError::InvalidCreatorShareSum.into(),
        LogicError::AssetFrozen => PluginAssetError::AssetFrozen.into(),
        LogicError::ZeroTransferQty => PluginAssetError::ZeroTransferQty.into(),
        LogicError::ItemMismatch => PluginAssetError::ItemMismatch.into(),
        LogicError::InsufficientItemQty => PluginAssetError::InsufficientItemQty.into(),
        LogicError::ItemQtyOverflow => PluginAssetError::ItemQtyOverflow.into(),
        LogicError::StaleEditGen => PluginAssetError::StaleEditGen.into(),
        LogicError::HeadroomOverflow => PluginAssetError::HeadroomOverflow.into(),
        LogicError::TransferDomainMismatch => PluginAssetError::TransferDomainMismatch.into(),
    }
}

/// Entrypoint handling eight instructions:
/// - `0`: `CreateAsset { asset_id, owner, collection, name, uri, spare_bytes }`
/// - `1`: `UpdateMetadata { name, uri, tag_op }`
/// - `2`: `SetAttribute { key, value, expected_edit_gen }`
/// - `3`: `SetPlugin { plugin_id, action }`
/// - `4`: `EditPlugin { sub_op: 0=SetFrozen | 1=EditRoyalties | 2=WriteAppData, ... }`
/// - `5`: `TransferItem { key, qty, expected_src_gen, expected_dst_gen }`
/// - `6`: `TransferOwner { new_owner }`
/// - `7`: `CloseAsset`
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let mut cursor = IxCursor::new(data);
    match cursor.take_u8()? {
        0 => create_asset(program_id, accounts, cursor),
        1 => update_metadata(program_id, accounts, cursor),
        2 => set_attribute(program_id, accounts, cursor),
        3 => set_plugin(program_id, accounts, cursor),
        4 => edit_plugin(program_id, accounts, cursor),
        5 => transfer_item(program_id, accounts, cursor),
        6 => transfer_owner(program_id, accounts, cursor),
        7 => close_asset(program_id, accounts, cursor),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

type FundedAccounts<'a> = (
    &'a mut AccountView,
    &'a mut AccountView,
    &'a AccountView,
    Address,
    Address,
);

#[inline(always)]
fn funded_accounts(accounts: &mut [AccountView]) -> Result<FundedAccounts<'_>, ProgramError> {
    let [asset, authority, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let auth_addr = *require_signer(authority)?;
    let asset_addr = *asset.address();
    require_distinct(asset, authority)?;
    require_distinct(asset, payer)?;
    Ok((asset, payer, system_program, auth_addr, asset_addr))
}

#[inline(always)]
fn take_str_bounds<'a>(
    cursor: &mut IxCursor<'a>,
    min_bytes: usize,
    max_bytes: usize,
) -> Result<&'a str, ProgramError> {
    let s = cursor.take_str_u16()?;
    if s.len() < min_bytes || s.len() > max_bytes {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(s)
}

#[inline(always)]
fn take_opt_u16(cursor: &mut IxCursor<'_>) -> Result<Option<u16>, ProgramError> {
    Ok(if cursor.take_bool()? {
        Some(cursor.take_u16()?)
    } else {
        None
    })
}

#[inline(always)]
fn peek_edit_gen(account: &AccountView, expected: Option<u16>) -> Option<u16> {
    expected?;
    let data = account.try_borrow().ok()?;
    RawAccountRef::open::<Asset>(&data)
        .ok()
        .map(|r| r.edit_gen())
}

#[inline(always)]
fn check_peeked_occ(raw_gen: Option<u16>, expected: Option<u16>) -> ProgramResult {
    if expected.is_none() {
        return Ok(());
    }
    let actual = raw_gen.ok_or_else(|| blubber::Error::from(ErrorKind::Truncated))?;
    logic::check_expected_edit_gen(actual, expected).map_err(map_logic_err)
}

#[inline(always)]
fn verify_pda(a: AssetRef<'_>, asset_addr: &Address, program_id: &Address) -> ProgramResult {
    let id_bytes = a.asset_id().to_le_bytes();
    require_pda_address_with_bump(
        asset_addr,
        program_id,
        &[ASSET_SEED, a.update_authority().as_ref(), &id_bytes],
        a.bump(),
    )
}

#[inline(always)]
fn verify_owner_unfrozen(
    a: AssetRef<'_>,
    asset_addr: &Address,
    owner_addr: &Address,
    program_id: &Address,
) -> ProgramResult {
    require_authority(a.owner(), owner_addr)?;
    verify_pda(a, asset_addr, program_id)?;
    logic::require_unfrozen(a.frozen()?).map_err(map_logic_err)
}

#[inline(always)]
fn check_freeze_unlocked(a: AssetRef<'_>) -> ProgramResult {
    let existing = match a.plugins()?.get(&PluginId::FREEZE_DELEGATE)? {
        Some(AssetPluginRef::FreezeDelegate {
            frozen, permanent, ..
        }) => Some(FreezeState { frozen, permanent }),
        Some(_) => return Err(PluginAssetError::PluginSlotMismatch.into()),
        None => None,
    };
    logic::can_replace_or_remove_freeze(existing).map_err(map_logic_err)
}

#[inline(always)]
fn has_app_data(a: AssetRef<'_>) -> Result<bool, blubber::Error> {
    Ok(a.plugins()?
        .last_key_value()?
        .is_some_and(|(k, _)| k.0 >= PluginId::APP_DATA_MIN))
}

#[inline(always)]
fn guarded_refund<'a>(
    payer: &'a mut AccountView,
    allowed: bool,
    app_data_present: bool,
) -> RefundPolicy<'a> {
    if allowed && !app_data_present {
        RefundPolicy::IfRentExempt(payer)
    } else {
        RefundPolicy::Keep
    }
}

#[inline(always)]
fn grow_or_none<'a>(
    bytes: u32,
    payer: &'a AccountView,
    system_program: &'a AccountView,
) -> Grow<'a> {
    if bytes == 0 {
        Grow::None
    } else {
        Grow::Spare {
            bytes,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        }
    }
}

#[inline(always)]
fn trim_if_needed(
    asset: &mut AccountView,
    program_id: &Address,
    refund: RefundPolicy<'_>,
    should_trim: bool,
) -> ProgramResult {
    if should_trim {
        pinocchio::account::<Asset>(asset, program_id)
            .skip_auth()
            .trim(refund)?;
    }
    Ok(())
}

#[inline(always)]
fn to_item_logic(item: ItemStack) -> ItemStackLogic {
    ItemStackLogic {
        item_id: item.item_id,
        qty: item.qty,
        durability: item.durability,
        level: item.level,
    }
}

#[inline(always)]
fn from_item_logic(item: ItemStackLogic) -> ItemStack {
    ItemStack {
        item_id: item.item_id,
        qty: item.qty,
        durability: item.durability,
        level: item.level,
    }
}

#[inline(always)]
fn attr_ref_encoded_len(v: AttrValueRef<'_>) -> u32 {
    match v {
        AttrValueRef::Int(_) | AttrValueRef::Uint(_) => 1 + 8,
        AttrValueRef::Bool(_) => 1 + 1,
        AttrValueRef::Text(s) => 1 + s.len() as u32,
        AttrValueRef::Address(_) => 1 + 32,
        AttrValueRef::Item(_) => 1 + ItemStack::SIZE,
    }
}

#[inline(always)]
fn plugin_ref_encoded_len(p: AssetPluginRef<'_>) -> Result<u32, blubber::Error> {
    let ovf = || blubber::Error::from(ErrorKind::ArithmeticOverflow);
    Ok(match p {
        AssetPluginRef::FreezeDelegate { .. } => 1 + 32 + 1 + 1,
        AssetPluginRef::Royalties { creators, .. } => 7u32
            .checked_add(List::<Creator>::push_bytes(creators.len()?)?)
            .ok_or_else(ovf)?,
        AssetPluginRef::AppData { payload, .. } => {
            39u32.checked_add(payload.len()?).ok_or_else(ovf)?
        }
    })
}

#[inline(always)]
fn replace_growth_bytes(new_len: u32, old_len: u32) -> Result<u32, ProgramError> {
    let delta = new_len.saturating_sub(old_len);
    if delta == 0 {
        Ok(0)
    } else {
        logic::bounded_grow_headroom(delta, CHUNK_WIDEN_OVERHEAD).map_err(map_logic_err)
    }
}

#[inline(never)]
fn parse_and_validate_royalties(
    mut cursor: IxCursor<'_>,
    out: &mut [Creator; MAX_CREATORS],
) -> Result<(u16, usize), ProgramError> {
    let basis_points = cursor.take_u16()?;
    let count = usize::from(cursor.take_u8()?);
    let raw = cursor.take_bytes(count * Creator::SIZE as usize)?;
    cursor.finish()?;
    if basis_points > logic::MAX_ROYALTY_BPS {
        return Err(PluginAssetError::InvalidRoyaltyBps.into());
    }
    if count == 0 || count > MAX_CREATORS {
        return Err(PluginAssetError::InvalidCreatorCount.into());
    }
    let mut entries = [CreatorEntry {
        addr: [0; 32],
        share: 0,
    }; MAX_CREATORS];
    let mut raw_cur = IxCursor::new(raw);
    for i in 0..count {
        let address = raw_cur.take_address()?;
        let share = raw_cur.take_u8()?;
        out[i] = Creator { address, share };
        entries[i] = CreatorEntry {
            addr: address.to_bytes(),
            share,
        };
    }
    let bps = logic::validate_royalties(basis_points, &entries[..count]).map_err(map_logic_err)?;
    Ok((bps, count))
}

#[inline(never)]
fn create_asset(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let (asset, payer, system_program, auth_addr, _) = funded_accounts(accounts)?;
    let asset_id = cursor.take_u64()?;
    let owner = cursor.take_address()?;
    let collection = if cursor.take_bool()? {
        FixedOption::some(cursor.take_address()?)
    } else {
        FixedOption::none()
    };
    let name = take_str_bounds(&mut cursor, 0, MAX_NAME_BYTES)?;
    let uri = take_str_bounds(&mut cursor, 0, MAX_URI_BYTES)?;
    let spare_bytes = cursor.take_u32()?;
    cursor.finish()?;

    let spare = logic::check_initial_spare_bytes(spare_bytes).map_err(map_logic_err)?;
    let id_bytes = asset_id.to_le_bytes();
    let bump = require_canonical_pda(
        asset,
        program_id,
        &[ASSET_SEED, auth_addr.as_ref(), &id_bytes],
    )?;
    let bump_slice = [bump];
    let pda_seeds: [&[u8]; 4] = [ASSET_SEED, auth_addr.as_ref(), &id_bytes, &bump_slice];

    pinocchio::create::<Asset>(
        asset,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        spare,
        StateAuth::PdaWithBump {
            seeds_with_bump: &pda_seeds,
        },
        AssetInit {
            owner,
            update_authority: auth_addr,
            collection,
            asset_id,
            bump,
            frozen: false,
            royalty_bps: 0,
            name,
            uri,
            tags: &[],
            attributes: &[],
            plugins: &[],
        },
    )
}

enum TagOp<'a> {
    None,
    Add(&'a str),
    Remove(&'a str),
}

#[inline(never)]
fn update_metadata(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let (asset, payer, system_program, auth_addr, asset_addr) = funded_accounts(accounts)?;
    let name = if cursor.take_bool()? {
        Some(take_str_bounds(&mut cursor, 0, MAX_NAME_BYTES)?)
    } else {
        None
    };
    let uri = if cursor.take_bool()? {
        Some(take_str_bounds(&mut cursor, 0, MAX_URI_BYTES)?)
    } else {
        None
    };
    let tag_op = match cursor.take_u8()? {
        0 => TagOp::None,
        1 => TagOp::Add(take_str_bounds(&mut cursor, 1, MAX_TAG_BYTES)?),
        2 => TagOp::Remove(take_str_bounds(&mut cursor, 1, MAX_TAG_BYTES)?),
        _ => return Err(ProgramError::InvalidInstructionData),
    };
    cursor.finish()?;

    let mut str_delta = 0u32;
    let mut tag_extra = 0u32;
    let mut uri_shrinks_first = false;
    let mut app_data_present = false;
    let mut owner_addr = Address::new_from_array([0; 32]);
    let prev_data_len = asset.data_len();

    let op = pinocchio::account::<Asset>(asset, program_id).authorize(|a| {
        require_authority(a.update_authority(), &auth_addr)?;
        verify_pda(a, &asset_addr, program_id)?;
        owner_addr = a.owner();
        app_data_present = has_app_data(a)?;
        let old_name = a.name()?.len() as u32;
        let old_uri = a.uri()?.len() as u32;
        let new_name = name.map_or(old_name, |n| n.len() as u32);
        let new_uri = uri.map_or(old_uri, |u| u.len() as u32);
        let (delta, uri_first) =
            logic::plan_metadata_str_delta(old_name, new_name, old_uri, new_uri)
                .map_err(map_logic_err)?;
        str_delta = delta;
        uri_shrinks_first = uri_first;
        if let TagOp::Add(tag) = tag_op {
            if !a.tags()?.contains(tag)? {
                tag_extra = Set::<Str>::insert_var_bytes(tag.len() as u32)?;
            }
        }
        Ok(())
    })?;

    let extra = logic::bounded_grow_headroom(str_delta, tag_extra).map_err(map_logic_err)?;
    let shrank = op
        .grow(grow_or_none(extra, payer, system_program))?
        .edit(|mut a| {
            let before = a.used_len();
            if uri_shrinks_first {
                if let Some(u) = uri {
                    a.uri().set(u)?;
                }
                if let Some(n) = name {
                    a.name().set(n)?;
                }
            } else {
                if let Some(n) = name {
                    a.name().set(n)?;
                }
                if let Some(u) = uri {
                    a.uri().set(u)?;
                }
            }
            match tag_op {
                TagOp::None => {}
                TagOp::Add(tag) => {
                    let _ = a.tags().insert(tag)?;
                }
                TagOp::Remove(tag) => {
                    let _ = a.tags().remove(tag)?;
                }
            }
            Ok(a.used_len() < before)
        })?;
    let allowed =
        address_eq(payer.address(), &auth_addr) || address_eq(payer.address(), &owner_addr);
    trim_if_needed(
        asset,
        program_id,
        guarded_refund(payer, allowed, app_data_present),
        shrank || asset.data_len() > prev_data_len,
    )
}

fn parse_attr_value<'a>(cursor: &mut IxCursor<'a>) -> Result<AttrValueInit<'a>, ProgramError> {
    match cursor.take_u8()? {
        0 => Ok(AttrValueInit::Int(cursor.take_i64()?)),
        1 => Ok(AttrValueInit::Uint(cursor.take_u64()?)),
        2 => Ok(AttrValueInit::Bool(cursor.take_bool()?)),
        3 => Ok(AttrValueInit::Text(take_str_bounds(
            cursor,
            0,
            MAX_ATTR_TEXT_BYTES,
        )?)),
        4 => Ok(AttrValueInit::Address(cursor.take_address()?)),
        5 => {
            let item = ItemStack {
                item_id: cursor.take_u32()?,
                qty: logic::check_nonzero_item_qty(cursor.take_u32()?).map_err(map_logic_err)?,
                durability: cursor.take_u16()?,
                level: cursor.take_u16()?,
            };
            Ok(AttrValueInit::Item(item))
        }
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn set_attribute(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let (asset, payer, system_program, auth_addr, asset_addr) = funded_accounts(accounts)?;
    let key = take_str_bounds(&mut cursor, 1, MAX_ATTR_KEY_BYTES)?;
    let value = if cursor.take_bool()? {
        Some(parse_attr_value(&mut cursor)?)
    } else {
        None
    };
    let expected_gen = take_opt_u16(&mut cursor)?;
    cursor.finish()?;

    let raw_gen = peek_edit_gen(asset, expected_gen);
    let new_val_len = match &value {
        Some(v) => Some(<AttrValue as Schema>::measure(v)?),
        None => None,
    };

    let mut extra = 0u32;
    let mut app_data_present = false;
    let mut owner_addr = Address::new_from_array([0; 32]);
    let prev_data_len = asset.data_len();

    let op = pinocchio::account::<Asset>(asset, program_id).authorize(|a| {
        require_authority(a.update_authority(), &auth_addr)?;
        verify_pda(a, &asset_addr, program_id)?;
        check_peeked_occ(raw_gen, expected_gen)?;
        owner_addr = a.owner();
        app_data_present = has_app_data(a)?;
        if let Some(new_len) = new_val_len {
            extra = match a.attributes()?.get(key)? {
                Some(existing) => replace_growth_bytes(new_len, attr_ref_encoded_len(existing))?,
                None => {
                    let needed =
                        Map::<Str, AttrValue>::insert_var_bytes(key.len() as u32, new_len)?;
                    logic::bounded_grow_headroom(needed, 0).map_err(map_logic_err)?
                }
            };
        }
        Ok(())
    })?;

    let shrank = op
        .grow(grow_or_none(extra, payer, system_program))?
        .edit(|mut a| {
            let before = a.used_len();
            match value {
                Some(val) => {
                    let _ = a.attributes().upsert(key, val)?;
                }
                None => {
                    let _ = a.attributes().remove(key)?;
                }
            }
            Ok(a.used_len() < before)
        })?;
    let allowed =
        address_eq(payer.address(), &auth_addr) || address_eq(payer.address(), &owner_addr);
    trim_if_needed(
        asset,
        program_id,
        guarded_refund(payer, allowed, app_data_present),
        shrank || asset.data_len() > prev_data_len,
    )
}

#[inline(always)]
fn authorize_plugin_slot(
    a: AssetRef<'_>,
    asset_addr: &Address,
    auth_addr: &Address,
    plugin_id: PluginId,
    program_id: &Address,
) -> ProgramResult {
    verify_pda(a, asset_addr, program_id)?;
    if plugin_id == PluginId::FREEZE_DELEGATE {
        require_authority(a.owner(), auth_addr)?;
        check_freeze_unlocked(a)?;
    } else {
        require_authority(a.update_authority(), auth_addr)?;
    }
    Ok(())
}

enum PluginMirror {
    None,
    Frozen(bool),
    RoyaltyBps(u16),
}

struct PayerCtx<'a> {
    payer: &'a mut AccountView,
    system_program: &'a AccountView,
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn upsert_plugin_and_mirror(
    program_id: &Address,
    asset: &mut AccountView,
    auth_addr: &Address,
    funding: PayerCtx<'_>,
    plugin_id: PluginId,
    init: AssetPluginInit<'_>,
    mirror: PluginMirror,
    require_existing: bool,
) -> ProgramResult {
    let asset_addr = *asset.address();
    let new_val_len = <AssetPlugin as Schema>::measure(&init)?;
    let prev_data_len = asset.data_len();
    let mut extra = 0u32;
    let mut app_data_present = false;
    let mut owner_addr = Address::new_from_array([0; 32]);

    let op = pinocchio::account::<Asset>(asset, program_id).authorize(|a| {
        authorize_plugin_slot(a, &asset_addr, auth_addr, plugin_id, program_id)?;
        owner_addr = a.owner();
        app_data_present = has_app_data(a)?;
        extra = match a.plugins()?.get(&plugin_id)? {
            Some(existing) => replace_growth_bytes(new_val_len, plugin_ref_encoded_len(existing)?)?,
            None if require_existing => return Err(PluginAssetError::PluginNotFound.into()),
            None => {
                let needed = Map::<PluginId, AssetPlugin>::insert_var_bytes(2, new_val_len)?;
                logic::bounded_grow_headroom(needed, 0).map_err(map_logic_err)?
            }
        };
        Ok(())
    })?;

    let shrank = op
        .grow(grow_or_none(extra, funding.payer, funding.system_program))?
        .edit(|mut a| {
            let before = a.used_len();
            let _ = a.plugins().upsert(&plugin_id, init)?;
            match mirror {
                PluginMirror::None => {}
                PluginMirror::Frozen(frozen) => a.set_frozen(frozen),
                PluginMirror::RoyaltyBps(bps) => a.set_royalty_bps(bps),
            }
            Ok(a.used_len() < before)
        })?;

    let installing_app_data = plugin_id.0 >= PluginId::APP_DATA_MIN;
    let allowed = address_eq(funding.payer.address(), auth_addr)
        || address_eq(funding.payer.address(), &owner_addr);
    trim_if_needed(
        asset,
        program_id,
        guarded_refund(
            funding.payer,
            allowed,
            app_data_present || installing_app_data,
        ),
        shrank || asset.data_len() > prev_data_len,
    )
}

#[inline(never)]
fn set_plugin(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let (asset, payer, system_program, auth_addr, asset_addr) = funded_accounts(accounts)?;
    let plugin_id = PluginId(cursor.take_u16()?);
    let action = cursor.take_u8()?;

    match action {
        0 => {
            cursor.finish()?;
            let _ = logic::expected_plugin_tag(plugin_id.0).map_err(map_logic_err)?;
            let mut owner_addr = Address::new_from_array([0; 32]);
            let still_has_app_data = pinocchio::account::<Asset>(asset, program_id)
                .authorize(|a| {
                    authorize_plugin_slot(a, &asset_addr, &auth_addr, plugin_id, program_id)?;
                    owner_addr = a.owner();
                    Ok(())
                })?
                .edit(|mut a| {
                    if !a.plugins().remove(&plugin_id)? {
                        return Err(PluginAssetError::PluginNotFound.into());
                    }
                    if plugin_id == PluginId::FREEZE_DELEGATE {
                        a.set_frozen(logic::mirrored_frozen(None));
                    } else if plugin_id == PluginId::ROYALTIES {
                        a.set_royalty_bps(0);
                    }
                    Ok(a.read_plugins()?
                        .last_key_value()?
                        .is_some_and(|(k, _)| k.0 >= PluginId::APP_DATA_MIN))
                })?;
            let allowed =
                address_eq(payer.address(), &auth_addr) || address_eq(payer.address(), &owner_addr);
            trim_if_needed(
                asset,
                program_id,
                guarded_refund(payer, allowed, still_has_app_data),
                true,
            )
        }
        1 => {
            let variant_tag = cursor.take_u8()?;
            logic::validate_plugin_slot_binding(plugin_id.0, variant_tag).map_err(map_logic_err)?;
            let funding = PayerCtx {
                payer,
                system_program,
            };
            match variant_tag {
                PLUGIN_TAG_FREEZE_DELEGATE => {
                    let delegate = cursor.take_address()?;
                    let frozen = cursor.take_bool()?;
                    let permanent = cursor.take_bool()?;
                    cursor.finish()?;
                    let mir = logic::mirrored_frozen(Some(FreezeState { frozen, permanent }));
                    upsert_plugin_and_mirror(
                        program_id,
                        asset,
                        &auth_addr,
                        funding,
                        plugin_id,
                        AssetPluginInit::FreezeDelegate {
                            delegate,
                            frozen,
                            permanent,
                        },
                        PluginMirror::Frozen(mir),
                        false,
                    )
                }
                PLUGIN_TAG_ROYALTIES => {
                    let mut creators = [Creator {
                        address: Address::new_from_array([0; 32]),
                        share: 0,
                    }; MAX_CREATORS];
                    let (basis_points, count) =
                        parse_and_validate_royalties(cursor, &mut creators)?;
                    upsert_plugin_and_mirror(
                        program_id,
                        asset,
                        &auth_addr,
                        funding,
                        plugin_id,
                        AssetPluginInit::Royalties {
                            basis_points,
                            creators: &creators[..count],
                        },
                        PluginMirror::RoyaltyBps(basis_points),
                        false,
                    )
                }
                PLUGIN_TAG_APP_DATA => {
                    let app_authority = cursor.take_address()?;
                    let schema_id = cursor.take_u16()?;
                    let payload = cursor.take_bytes_u16()?;
                    if payload.len() > MAX_APP_DATA_BYTES {
                        return Err(ProgramError::InvalidInstructionData);
                    }
                    cursor.finish()?;
                    upsert_plugin_and_mirror(
                        program_id,
                        asset,
                        &auth_addr,
                        funding,
                        plugin_id,
                        AssetPluginInit::AppData {
                            authority: app_authority,
                            schema_id,
                            payload,
                        },
                        PluginMirror::None,
                        false,
                    )
                }
                _ => Err(PluginAssetError::PluginSlotMismatch.into()),
            }
        }
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn edit_plugin(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    match cursor.take_u8()? {
        0 => edit_plugin_set_frozen(program_id, accounts, cursor),
        1 => edit_plugin_edit_royalties(program_id, accounts, cursor),
        2 => edit_plugin_write_app_data(program_id, accounts, cursor),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn edit_plugin_set_frozen(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let [asset, delegate] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let new_frozen = cursor.take_bool()?;
    cursor.finish()?;

    let delegate_addr = *require_signer(delegate)?;
    let asset_addr = *asset.address();
    require_distinct(asset, delegate)?;

    pinocchio::account::<Asset>(asset, program_id)
        .authorize(|a| {
            verify_pda(a, &asset_addr, program_id)?;
            match a.plugins()?.get(&PluginId::FREEZE_DELEGATE)? {
                Some(AssetPluginRef::FreezeDelegate { delegate: exp, .. }) => {
                    require_authority(exp, &delegate_addr)
                }
                Some(_) => Err(PluginAssetError::PluginSlotMismatch.into()),
                None => Err(PluginAssetError::PluginNotFound.into()),
            }
        })?
        .edit(|mut a| {
            let next = {
                let mut fd = a
                    .plugins()
                    .at_mut(&PluginId::FREEZE_DELEGATE)?
                    .as_freeze_delegate_mut()?
                    .ok_or(PluginAssetError::PluginSlotMismatch)?;
                let next = logic::plan_set_frozen(
                    FreezeState {
                        frozen: fd.rb().frozen()?,
                        permanent: fd.rb().permanent()?,
                    },
                    new_frozen,
                );
                fd.set_frozen(next.frozen);
                next
            };
            a.set_frozen(logic::mirrored_frozen(Some(next)));
            Ok(())
        })
}

#[inline(never)]
fn edit_plugin_edit_royalties(
    program_id: &Address,
    accounts: &mut [AccountView],
    cursor: IxCursor<'_>,
) -> ProgramResult {
    let (asset, payer, system_program, auth_addr, _) = funded_accounts(accounts)?;
    let mut creators = [Creator {
        address: Address::new_from_array([0; 32]),
        share: 0,
    }; MAX_CREATORS];
    let (basis_points, count) = parse_and_validate_royalties(cursor, &mut creators)?;
    upsert_plugin_and_mirror(
        program_id,
        asset,
        &auth_addr,
        PayerCtx {
            payer,
            system_program,
        },
        PluginId::ROYALTIES,
        AssetPluginInit::Royalties {
            basis_points,
            creators: &creators[..count],
        },
        PluginMirror::RoyaltyBps(basis_points),
        true,
    )
}

#[inline(never)]
fn edit_plugin_write_app_data(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let (asset, payer, system_program, app_auth_addr, asset_addr) = funded_accounts(accounts)?;
    let plugin_id_raw = cursor.take_u16()?;
    let payload = cursor.take_bytes_u16()?;
    if payload.len() > MAX_APP_DATA_BYTES {
        return Err(ProgramError::InvalidInstructionData);
    }
    cursor.finish()?;
    logic::validate_plugin_slot_binding(plugin_id_raw, PLUGIN_TAG_APP_DATA)
        .map_err(map_logic_err)?;
    let plugin_id = PluginId(plugin_id_raw);

    let prev_data_len = asset.data_len();
    let mut old_len = 0u32;
    let op = pinocchio::account::<Asset>(asset, program_id).authorize(|a| {
        verify_pda(a, &asset_addr, program_id)?;
        match a.plugins()?.get(&plugin_id)? {
            Some(AssetPluginRef::AppData {
                authority,
                payload: old_payload,
                ..
            }) => {
                require_authority(authority, &app_auth_addr)?;
                old_len = old_payload.len()?;
                Ok(())
            }
            Some(_) => Err(PluginAssetError::PluginSlotMismatch.into()),
            None => Err(PluginAssetError::PluginNotFound.into()),
        }
    })?;

    let extra = replace_growth_bytes(payload.len() as u32, old_len)?;
    let shrank = op
        .grow(grow_or_none(extra, payer, system_program))?
        .edit(|mut a| {
            let before = a.used_len();
            let mut app = a
                .plugins()
                .at_mut(&plugin_id)?
                .as_app_data_mut()?
                .ok_or(PluginAssetError::PluginSlotMismatch)?;
            app.set_payload(payload)?;
            Ok(a.used_len() < before)
        })?;
    // Keep surplus lamports on the asset so an untrusted third-party AppData authority
    // cannot shrink its payload and siphon the owner's spare or plugin rent.
    trim_if_needed(
        asset,
        program_id,
        RefundPolicy::Keep,
        shrank || asset.data_len() > prev_data_len,
    )
}

enum SrcAssetAttr {
    Item(ItemStackLogic),
    Text(u32),
}

enum ResolvedTransfer {
    Item {
        next_src: Option<ItemStackLogic>,
        next_dst: ItemStackLogic,
        dst_existed: bool,
    },
    Text,
}

#[inline(never)]
fn apply_transfer_pair(
    src: &mut AccountView,
    dst: &mut AccountView,
    program_id: &Address,
    key: &str,
    resolved: ResolvedTransfer,
) -> Result<bool, ProgramError> {
    pinocchio::edit_pair::<Asset, Asset, bool>(src, dst, program_id, |mut s, mut d| {
        let before_src = s.used_len();
        match resolved {
            ResolvedTransfer::Item {
                next_src,
                next_dst,
                dst_existed,
            } => {
                match next_src {
                    Some(rem) => s
                        .attributes()
                        .at_mut(key)?
                        .as_item_mut()?
                        .ok_or(PluginAssetError::NotAnItem)?
                        .set(from_item_logic(rem)),
                    None => {
                        let _ = s.attributes().remove(key)?;
                    }
                }
                if dst_existed {
                    d.attributes()
                        .at_mut(key)?
                        .as_item_mut()?
                        .ok_or(PluginAssetError::NotAnItem)?
                        .set(from_item_logic(next_dst));
                } else {
                    let _ = d
                        .attributes()
                        .upsert(key, AttrValueInit::Item(from_item_logic(next_dst)))?;
                }
            }
            ResolvedTransfer::Text => {
                // Zero-copy `&str` borrow straight from `src` into `dst` with 0 B heap allocation.
                {
                    let attrs = s.read_attributes()?;
                    let Some(AttrValueRef::Text(text)) = attrs.get(key)? else {
                        return Err(PluginAssetError::NotAnItem.into());
                    };
                    let _ = d.attributes().upsert(key, AttrValueInit::Text(text))?;
                }
                let _ = s.attributes().remove(key)?;
            }
        }
        Ok(s.used_len() < before_src)
    })
}

#[inline(never)]
fn transfer_item(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let [src, dst, src_owner, dst_owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let key = take_str_bounds(&mut cursor, 1, MAX_ATTR_KEY_BYTES)?;
    let qty = cursor.take_u32()?;
    let expected_src_gen = take_opt_u16(&mut cursor)?;
    let expected_dst_gen = take_opt_u16(&mut cursor)?;
    cursor.finish()?;

    let src_owner_addr = *require_signer(src_owner)?;
    let dst_owner_addr = *require_signer(dst_owner)?;
    let src_addr = *src.address();
    let dst_addr = *dst.address();
    require_distinct(src, dst)?;
    require_distinct(src, payer)?;
    require_distinct(dst, payer)?;

    let src_gen_raw = peek_edit_gen(src, expected_src_gen);
    let dst_gen_raw = peek_edit_gen(dst, expected_dst_gen);

    // Step 1: Authorize `src` and capture its trust domain + source attribute.
    let mut src_auth = Address::new_from_array([0; 32]);
    let mut src_collection = FixedOption::<Address>::none();
    let mut src_has_app_data = false;
    let mut src_attr: Option<SrcAssetAttr> = None;
    let _ = pinocchio::account::<Asset>(src, program_id).authorize(|s| {
        verify_owner_unfrozen(s, &src_addr, &src_owner_addr, program_id)?;
        check_peeked_occ(src_gen_raw, expected_src_gen)?;
        src_auth = s.update_authority();
        src_collection = s.collection()?;
        src_has_app_data = has_app_data(s)?;
        src_attr = Some(match s.attributes()?.get(key)? {
            Some(AttrValueRef::Item(item)) => SrcAssetAttr::Item(to_item_logic(item)),
            Some(AttrValueRef::Text(text)) => {
                logic::check_text_transfer_qty(qty).map_err(map_logic_err)?;
                SrcAssetAttr::Text(text.len() as u32)
            }
            Some(_) => return Err(PluginAssetError::NotAnItem.into()),
            None => return Err(PluginAssetError::ItemNotFound.into()),
        });
        Ok(())
    })?;

    let src_attr = src_attr.ok_or(PluginAssetError::ItemNotFound)?;
    let src_auth_bytes = src_auth.to_bytes();
    let src_col_bytes = src_collection.into_inner().map(|c| c.to_bytes());

    // Step 2: Authorize `dst`, enforce `(update_authority, collection)` domain match,
    // plan transfer once via `logic::plan_item_transfer`, and pre-grow ONLY if new key.
    let prev_dst_len = dst.data_len();
    let mut dst_grow_bytes = 0u32;
    let mut dst_has_app_data = false;
    let mut resolved: Option<ResolvedTransfer> = None;
    let dst_op = pinocchio::account::<Asset>(dst, program_id).authorize(|d| {
        verify_owner_unfrozen(d, &dst_addr, &dst_owner_addr, program_id)?;
        check_peeked_occ(dst_gen_raw, expected_dst_gen)?;
        dst_has_app_data = has_app_data(d)?;
        let dst_auth_bytes = d.update_authority().to_bytes();
        let dst_col_bytes = d.collection()?.into_inner().map(|c| c.to_bytes());
        logic::check_transfer_domain(
            &src_auth_bytes,
            &dst_auth_bytes,
            src_col_bytes.as_ref(),
            dst_col_bytes.as_ref(),
        )
        .map_err(map_logic_err)?;

        match src_attr {
            SrcAssetAttr::Item(src_item) => {
                let existing = match d.attributes()?.get(key)? {
                    Some(AttrValueRef::Item(di)) => Some(to_item_logic(di)),
                    Some(_) => return Err(PluginAssetError::NotAnItem.into()),
                    None => None,
                };
                let (next_src, next_dst) =
                    logic::plan_item_transfer(src_item, existing, qty).map_err(map_logic_err)?;
                if existing.is_none() {
                    let needed = Map::<Str, AttrValue>::insert_var_bytes(
                        key.len() as u32,
                        1 + ItemStack::SIZE,
                    )?;
                    dst_grow_bytes =
                        logic::bounded_grow_headroom(needed, 0).map_err(map_logic_err)?;
                }
                resolved = Some(ResolvedTransfer::Item {
                    next_src,
                    next_dst,
                    dst_existed: existing.is_some(),
                });
                Ok(())
            }
            SrcAssetAttr::Text(text_len) => {
                if d.attributes()?.contains_key(key)? {
                    return Err(PluginAssetError::ItemMismatch.into());
                }
                let needed =
                    Map::<Str, AttrValue>::insert_var_bytes(key.len() as u32, 1 + text_len)?;
                dst_grow_bytes = logic::bounded_grow_headroom(needed, 0).map_err(map_logic_err)?;
                resolved = Some(ResolvedTransfer::Text);
                Ok(())
            }
        }
    })?;

    if dst_grow_bytes > 0 {
        let _ = dst_op.grow(grow_or_none(dst_grow_bytes, payer, system_program))?;
    }

    // Step 3: Atomic dual-account `edit_pair` (`Grow::None`: in-place merge or zero-copy `&str` move).
    let resolved = resolved.ok_or(PluginAssetError::ItemNotFound)?;
    let src_shrank = apply_transfer_pair(src, dst, program_id, key, resolved)?;

    // Step 4: Trim freed bytes on `src` (refunding ONLY when `payer == src_owner` and no AppData)
    // and trim any unrequested `+74 B` grow slack on `dst`.
    let src_refund = guarded_refund(
        payer,
        address_eq(payer.address(), &src_owner_addr),
        src_has_app_data,
    );
    trim_if_needed(src, program_id, src_refund, src_shrank)?;
    let dst_refund = guarded_refund(
        payer,
        address_eq(payer.address(), &dst_owner_addr),
        dst_has_app_data,
    );
    trim_if_needed(dst, program_id, dst_refund, dst.data_len() > prev_dst_len)
}

#[inline(never)]
fn transfer_owner(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let [asset, owner] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let new_owner = cursor.take_address()?;
    cursor.finish()?;

    let owner_addr = *require_signer(owner)?;
    let asset_addr = *asset.address();
    require_distinct(asset, owner)?;

    pinocchio::account::<Asset>(asset, program_id)
        .authorize(|a| verify_owner_unfrozen(a, &asset_addr, &owner_addr, program_id))?
        .edit(|mut a| {
            a.set_owner(new_owner);
            Ok(())
        })
}

#[inline(never)]
fn close_asset(
    program_id: &Address,
    accounts: &mut [AccountView],
    cursor: IxCursor<'_>,
) -> ProgramResult {
    let [asset, owner, destination] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cursor.finish()?;

    let owner_addr = *require_signer(owner)?;
    let asset_addr = *asset.address();
    require_distinct(asset, owner)?;
    require_distinct(asset, destination)?;

    pinocchio::account::<Asset>(asset, program_id)
        .authorize(|a| {
            verify_owner_unfrozen(a, &asset_addr, &owner_addr, program_id)?;
            check_freeze_unlocked(a)
        })?
        .close(destination)
}
