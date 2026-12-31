//! Typed Wire Format v2 instruction payloads for `07-plugin-asset`.

use blubber::{Address, FixedOption, List, Str};

use crate::state::{AssetPlugin, AttrValue, Creator, PluginId};

/// Tag mutation operation for [`AssetIx::UpdateMetadata`].
#[blubber::record]
#[repr(u8)]
pub enum TagOp {
    None = 0,
    Add(Str) = 1,
    Remove(Str) = 2,
}

/// Parameters for [`AssetIx::CreateAsset`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct CreateAssetParams {
    pub asset_id: u64,
    pub owner: Address,
    pub collection: FixedOption<Address>,
    pub spare_bytes: u32,
    pub name: Str,
    pub uri: Str,
}

/// Parameters for [`AssetIx::UpdateMetadata`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct UpdateMetadataParams {
    pub name: Option<Str>,
    pub uri: Option<Str>,
    pub tag_op: TagOp,
}

/// Parameters for [`AssetIx::SetAttribute`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct SetAttributeParams {
    pub expected_edit_gen: FixedOption<u16>,
    pub key: Str,
    pub value: Option<AttrValue>,
}

/// Parameters for [`AssetIx::SetPlugin`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct SetPluginParams {
    pub plugin_id: PluginId,
    pub plugin: Option<AssetPlugin>,
}

/// In-place edit operation for [`AssetIx::EditPlugin`].
#[blubber::record]
#[repr(u8)]
pub enum EditPluginOp {
    SetFrozen {
        frozen: bool,
    } = 0,
    EditRoyalties {
        basis_points: u16,
        creators: List<Creator>,
    } = 1,
    WriteAppData {
        plugin_id: PluginId,
        payload: List<u8>,
    } = 2,
}

/// Typed instruction enum for `07-plugin-asset` (`0..=7`).
#[blubber::record]
#[repr(u8)]
pub enum AssetIx {
    CreateAsset(CreateAssetParams) = 0,
    UpdateMetadata(UpdateMetadataParams) = 1,
    SetAttribute(SetAttributeParams) = 2,
    SetPlugin(SetPluginParams) = 3,
    EditPlugin(EditPluginOp) = 4,
    TransferItem {
        key: Str,
        qty: u32,
        expected_src_gen: FixedOption<u16>,
        expected_dst_gen: FixedOption<u16>,
    } = 5,
    TransferOwner {
        new_owner: Address,
    } = 6,
    CloseAsset = 7,
}
