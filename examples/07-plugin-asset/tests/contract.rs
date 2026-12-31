//! Host-only contract, roundtrip, proptest, and incumbent comparison tests for `07-plugin-asset`.

#![forbid(unsafe_code)]

use blubber::{Address, FixedOption, Map, Schema, Str};
use blubber_example_plugin_asset::{
    logic::{
        self, CreatorEntry, FreezeState, ItemStackLogic, LogicError, MAX_CREATORS, MAX_ROYALTY_BPS,
    },
    Asset, AssetInit, AssetIx, AssetIxInit, AssetPlugin, AssetPluginInit, AssetPluginRef,
    AttrValue, AttrValueInit, AttrValueRef, Creator, ItemStack, PluginId, SetAttributeParamsInit,
};
use borsh::{BorshDeserialize, BorshSerialize};
use proptest::prelude::*;
use test_support::bench::{mainnet_rent_lamports, RentTable};
use test_support::{
    assert_codama_contract_matches_with_types, assert_ts_contract_matches_with_types,
};

#[test]
fn generated_ts_matches_rustc_contract() {
    assert_ts_contract_matches_with_types(
        include_str!("../ts/schema.ts"),
        &[Asset::EXPORT],
        &[<AssetIx as Schema>::WIRE_DESCRIPTOR],
    );
}

#[test]
fn generated_codama_matches_rustc_contract() {
    assert_codama_contract_matches_with_types(
        include_str!("../ts/codama-accounts.ts"),
        &[Asset::EXPORT],
        &[<AssetIx as Schema>::WIRE_DESCRIPTOR],
        "./schema.ts",
    );
}

#[test]
fn host_slice_store_lifecycle_and_enum_mutators() {
    let owner = Address::new_from_array([1; 32]);
    let authority = Address::new_from_array([2; 32]);
    let delegate = Address::new_from_array([3; 32]);
    let app_auth = Address::new_from_array([4; 32]);
    let c1 = Creator {
        address: Address::new_from_array([5; 32]),
        share: 60,
    };
    let c2 = Creator {
        address: Address::new_from_array([6; 32]),
        share: 40,
    };

    let mut backing = vec![0u8; 4_096];
    let initial_used = Asset::init(
        &mut backing,
        AssetInit {
            owner,
            update_authority: authority,
            collection: FixedOption::none(),
            asset_id: 7,
            bump: 254,
            frozen: false,
            royalty_bps: 0,
            name: "",
            uri: "",
            tags: &[],
            attributes: &[],
            plugins: &[],
        },
    )
    .unwrap();
    assert_eq!(initial_used, Asset::MIN_ACCOUNT_LEN);
    assert_eq!(Asset::MIN_ACCOUNT_LEN, 153);
    assert_eq!(Asset::FIXED_PREFIX_LEN, 109);

    let sword = ItemStack {
        item_id: 42,
        qty: 3,
        durability: 100,
        level: 2,
    };
    let gen_before = Asset::edit(&mut backing, |mut a| {
        let g = a.edit_gen();
        a.name().set("Paladin")?;
        a.uri().set("https://example.invalid/7.json")?;
        a.tags().insert("genesis")?;
        a.attributes().upsert("xp", AttrValueInit::Uint(500))?;
        a.attributes().upsert("karma", AttrValueInit::Int(-10))?;
        a.attributes().upsert("vip", AttrValueInit::Bool(true))?;
        a.attributes()
            .upsert("class", AttrValueInit::Text("Knight"))?;
        a.attributes()
            .upsert("guild", AttrValueInit::Address(owner))?;
        a.attributes()
            .upsert("inv:sword", AttrValueInit::Item(sword))?;
        a.plugins().upsert(
            &PluginId::FREEZE_DELEGATE,
            AssetPluginInit::FreezeDelegate {
                delegate,
                frozen: false,
                permanent: true,
            },
        )?;
        a.plugins().upsert(
            &PluginId::ROYALTIES,
            AssetPluginInit::Royalties {
                basis_points: 500,
                creators: &[c1, c2],
            },
        )?;
        a.set_royalty_bps(500);
        a.plugins().upsert(
            &PluginId(100),
            AssetPluginInit::AppData {
                authority: app_auth,
                schema_id: 1,
                payload: b"hello",
            },
        )?;
        Ok(g)
    })
    .unwrap();

    // Mutate all three AssetPlugin variants in place via as_<variant>_mut().
    let gen_after = Asset::edit(&mut backing, |mut a| {
        let g = a.edit_gen();
        a.plugins()
            .at_mut(&PluginId::FREEZE_DELEGATE)?
            .as_freeze_delegate_mut()?
            .unwrap()
            .set_frozen(true);
        a.set_frozen(true);
        {
            let mut roy = a
                .plugins()
                .at_mut(&PluginId::ROYALTIES)?
                .as_royalties_mut()?
                .unwrap();
            roy.set_basis_points(250);
            let mut list = roy.creators()?;
            list.clear()?;
            list.extend(&[Creator {
                address: c1.address,
                share: 100,
            }])?;
        }
        a.set_royalty_bps(250);
        {
            let app = a
                .plugins()
                .at_mut(&PluginId(100))?
                .as_app_data_mut()?
                .unwrap();
            let mut payload = app.payload()?;
            payload.clear()?;
            payload.extend(b"updated-payload")?;
        }
        Ok(g)
    })
    .unwrap();
    assert_eq!(gen_after, gen_before.wrapping_add(1));

    Asset::verify(&backing).unwrap();
    let view = Asset::open(&backing).unwrap();
    assert!(view.frozen().unwrap());
    assert_eq!(view.royalty_bps(), 250);
    assert_eq!(view.name().unwrap(), "Paladin");
    assert!(view.tags().unwrap().contains("genesis").unwrap());
    assert!(matches!(
        view.attributes().unwrap().get("inv:sword").unwrap(),
        Some(AttrValueRef::Item(it)) if it == sword
    ));
    assert!(matches!(
        view.plugins()
            .unwrap()
            .get(&PluginId::FREEZE_DELEGATE)
            .unwrap(),
        Some(AssetPluginRef::FreezeDelegate {
            frozen: true,
            permanent: true,
            ..
        })
    ));
    assert!(matches!(
        view.plugins().unwrap().get(&PluginId(100)).unwrap(),
        Some(AssetPluginRef::AppData { payload, .. }) if payload.len().unwrap() == 15
    ));
}

/// Exact Metaplex Core HEAD `4e67f52` `Attributes` plugin wire layout
/// (`programs/mpl-core/src/plugins/internal/authority_managed/attributes.rs`).
#[derive(BorshSerialize, BorshDeserialize, Clone, Debug, PartialEq, Eq)]
struct MplCoreAttribute {
    key: String,
    value: String,
}

#[derive(BorshSerialize, BorshDeserialize, Clone, Debug, PartialEq, Eq)]
struct MplCoreAttributesPlugin {
    attribute_list: Vec<MplCoreAttribute>,
}

/// Compare Metaplex Core's full-vector `UpdatePluginV1(Attributes)` payload
/// against Blubber's single-key `SetAttribute` delta under Solana's 1,232 B tx MTU.
#[test]
fn bench_metaplex_core_tx_mtu_cliff_vs_blubber_delta() {
    // Legacy Solana tx MTU is 1,232 B. After 1 signature (64 B), message header,
    // blockhash (32 B), 5-6 account keys (~192 B), and ix header/discriminant,
    // roughly ~900 B remain for instruction data in a real single-signer tx.
    const USABLE_IX_DATA_BUDGET: usize = 900;

    let mut cliff_n = None;
    let mut attrs = Vec::new();
    for i in 0..100usize {
        attrs.push(MplCoreAttribute {
            key: format!("stat_{i:02}"),
            value: format!("val_{i:08}"),
        });
        let encoded = borsh::to_vec(&MplCoreAttributesPlugin {
            attribute_list: attrs.clone(),
        })
        .unwrap();
        if cliff_n.is_none() && encoded.len() > USABLE_IX_DATA_BUDGET {
            cliff_n = Some((i + 1, encoded.len()));
        }
    }
    let (cliff_count, cliff_bytes) = cliff_n.expect("mpl-core must exceed tx MTU before 100 attrs");
    let mpl_at_100 = borsh::to_vec(&MplCoreAttributesPlugin {
        attribute_list: attrs,
    })
    .unwrap()
    .len();

    // Blubber typed `AssetIx::SetAttribute` Wire v2 payload for updating 1 attribute out of 100+:
    let blubber_delta_bytes =
        AssetIx::encode_vec(&AssetIxInit::SetAttribute(SetAttributeParamsInit {
            expected_edit_gen: FixedOption::none(),
            key: "stat_00",
            value: Some(AttrValueInit::Text("val_00000000")),
        }))
        .unwrap()
        .len();
    assert!(
        (30..=45).contains(&cliff_count),
        "expected mpl-core tx-MTU cliff around 35-40 attrs, measured {cliff_count} ({cliff_bytes} B)"
    );
    assert!(
        mpl_at_100 > 1_232,
        "100 attrs ({mpl_at_100} B) cannot fit in one Solana tx"
    );
    assert_eq!(blubber_delta_bytes, 29);
    println!(
        "\n### Metaplex Core (`4e67f52`) Attributes Tx-MTU Cliff vs Blubber Delta\n\
         - Metaplex Core crosses {USABLE_IX_DATA_BUDGET} B tx budget at **{cliff_count} attrs** ({cliff_bytes} B); 100 attrs = **{mpl_at_100} B** (> 1,232 B Solana MTU)\n\
         - Blubber `SetAttribute` single-key delta at 100+ attrs = **{blubber_delta_bytes} B** constant"
    );
}

/// Measure Borsh deserialize + re-serialize peak heap against Solana's 32 KiB
/// bump-allocator heap on a 24+ KiB asset vs Blubber's `0 B` heap in-place edit.
#[test]
fn bench_borsh_32kib_heap_oom_vs_blubber_zero_heap() {
    #[derive(BorshSerialize, BorshDeserialize)]
    struct BorshHeavyAsset {
        owner: [u8; 32],
        update_authority: [u8; 32],
        name: String,
        uri: String,
        app_chunks: Vec<Vec<u8>>,
    }

    // 4 x 6,400 B payloads = 25,600 B (> 24 KiB), matching our live Mollusk test.
    let sample = BorshHeavyAsset {
        owner: [1; 32],
        update_authority: [2; 32],
        name: "Heavy".into(),
        uri: "https://example.invalid/heavy".into(),
        app_chunks: vec![vec![0x42u8; 6_400]; 4],
    };
    let wire = borsh::to_vec(&sample).unwrap();
    assert!(wire.len() > 24_576);

    // On Solana SBF's 32 KiB non-freeing bump allocator, deserializing `wire`
    // into owned `Vec`s (~25.7 KiB) AND re-serializing via `borsh::to_vec` (~25.7 KiB
    // with Vec doubling up to 32+ KiB) exceeds 32,768 B and OOMs.
    let deserialized = BorshHeavyAsset::try_from_slice(&wire).unwrap();
    let owned_heap_bytes: usize = deserialized.name.capacity()
        + deserialized.uri.capacity()
        + deserialized.app_chunks.capacity() * std::mem::size_of::<Vec<u8>>()
        + deserialized
            .app_chunks
            .iter()
            .map(Vec::capacity)
            .sum::<usize>();
    let reserialized = borsh::to_vec(&deserialized).unwrap();
    let bump_allocator_peak = owned_heap_bytes + reserialized.len();
    assert!(
        bump_allocator_peak > 32_768,
        "expected Borsh bump-allocator peak > 32 KiB, got {bump_allocator_peak} B"
    );

    // Blubber edits the same 25.6+ KiB payload directly in the account slice with 0 B heap.
    let mut backing = vec![0u8; 32_768];
    Asset::init(
        &mut backing,
        AssetInit {
            owner: Address::new_from_array([1; 32]),
            update_authority: Address::new_from_array([2; 32]),
            collection: FixedOption::none(),
            asset_id: 1,
            bump: 255,
            frozen: false,
            royalty_bps: 0,
            name: "Heavy",
            uri: "https://example.invalid/heavy",
            tags: &[],
            attributes: &[],
            plugins: &[],
        },
    )
    .unwrap();
    let chunk = vec![0x42u8; 6_400];
    for slot in 100..104u16 {
        Asset::edit(&mut backing, |mut a| {
            a.plugins().upsert(
                &PluginId(slot),
                AssetPluginInit::AppData {
                    authority: Address::new_from_array([9; 32]),
                    schema_id: slot,
                    payload: &chunk,
                },
            )?;
            Ok(())
        })
        .unwrap();
    }
    let blubber_used = Asset::edit(&mut backing, |mut a| {
        a.attributes()
            .upsert("boss_defeated", AttrValueInit::Bool(true))?;
        Ok(a.used_len() as usize)
    })
    .unwrap();
    assert!(blubber_used > 25_600);
    println!(
        "\n### 25.6 KiB Account Edit: Borsh Heap vs Blubber\n\
         - Borsh deserialize + serialize bump-allocator peak: **{bump_allocator_peak} B** (> 32,768 B SBF heap -> OOM)\n\
         - Blubber in-place edit on **{blubber_used} B** account: **0 B** heap (`#![no_std]`, `no_allocator!()`)"
    );
}

/// Automated mainnet rent comparison against fixed `[Item; 64]` ECS,
/// 1-PDA-per-item inventories, and Metaplex Core's 1-byte close leak.
#[test]
fn bench_rent_comparison_table() {
    // 1. Fresh RPG character spawn: Blubber (153 B + 28 B name/uri = 181 B)
    //    vs fixed `[Item; 64]` ECS character (125 B header + 64 * 32 B fixed slots = 2,173 B).
    let blubber_spawn_bytes = 153 + 28;
    let fixed_ecs_64_bytes = 125 + 64 * 32;

    // 2. 10-item RPG character: 1 Blubber PDA (~580 B) vs base PDA (181 B) + 10 item PDAs (80 B each).
    let mut backing = vec![0u8; 4_096];
    Asset::init(
        &mut backing,
        AssetInit {
            owner: Address::new_from_array([1; 32]),
            update_authority: Address::new_from_array([2; 32]),
            collection: FixedOption::none(),
            asset_id: 1,
            bump: 255,
            frozen: false,
            royalty_bps: 0,
            name: "Hero",
            uri: "https://arweave.net/hero",
            tags: &[],
            attributes: &[],
            plugins: &[],
        },
    )
    .unwrap();
    let blubber_10_items_bytes = Asset::edit(&mut backing, |mut a| {
        for i in 0..10u32 {
            let key = format!("inv:item_{i:02}");
            a.attributes().upsert(
                &key,
                AttrValueInit::Item(ItemStack {
                    item_id: i,
                    qty: 5,
                    durability: 100,
                    level: 1,
                }),
            )?;
        }
        Ok(a.used_len() as usize)
    })
    .unwrap();

    // 1-PDA-per-item: 1 base account + 10 separate item PDAs (each pays 128 B Solana overhead + 80 B data).
    let per_item_total_bytes = blubber_spawn_bytes + 10 * 80;
    let per_item_total_lamports =
        mainnet_rent_lamports(blubber_spawn_bytes) + 10 * mainnet_rent_lamports(80);

    // 3. Metaplex Core (`4e67f52`) `close_program_account` leaves a 1-byte `Key::Uninitialized`
    //    account behind, permanently locking `(1 + 128) * 6,960 = 897,840` lamports.
    let mpl_core_close_leak = mainnet_rent_lamports(1);
    assert_eq!(mpl_core_close_leak, 897_840);

    let mut table = RentTable::new("07-plugin-asset Mainnet Rent Comparison");
    table.row(
        "Fresh character spawn vs `[Slot; 64]` ECS",
        blubber_spawn_bytes,
        mainnet_rent_lamports(blubber_spawn_bytes),
        fixed_ecs_64_bytes,
        mainnet_rent_lamports(fixed_ecs_64_bytes),
    );
    table.row(
        "10-item character vs 1-PDA-per-item (11 PDAs)",
        blubber_10_items_bytes,
        mainnet_rent_lamports(blubber_10_items_bytes),
        per_item_total_bytes,
        per_item_total_lamports,
    );
    table.row(
        "Closed asset residual rent vs Metaplex Core burn",
        0,
        0,
        1,
        mpl_core_close_leak,
    );
    println!("{}", table.render_markdown());

    // Verify headline savings claims hold mathematically.
    let spawn_savings = test_support::bench::rent_savings_pct(
        mainnet_rent_lamports(fixed_ecs_64_bytes),
        mainnet_rent_lamports(blubber_spawn_bytes),
    );
    let per_item_savings = test_support::bench::rent_savings_pct(
        per_item_total_lamports,
        mainnet_rent_lamports(blubber_10_items_bytes),
    );
    assert!(
        spawn_savings >= 85.0,
        "expected >= 85% spawn savings, got {spawn_savings:.1}%"
    );
    assert!(
        per_item_savings >= 70.0,
        "expected >= 70% 1-PDA savings, got {per_item_savings:.1}%"
    );
}

proptest! {
    #[test]
    fn transfer_domain_requires_exact_authority_and_collection_match(
        a1 in any::<u8>(),
        a2 in any::<u8>(),
        c1 in proptest::option::of(any::<u8>()),
        c2 in proptest::option::of(any::<u8>()),
    ) {
        let auth1 = [a1; 32];
        let auth2 = [a2; 32];
        let col1 = c1.map(|b| [b; 32]);
        let col2 = c2.map(|b| [b; 32]);
        let res = logic::check_transfer_domain(&auth1, &auth2, col1.as_ref(), col2.as_ref());
        prop_assert_eq!(res.is_ok(), a1 == a2 && c1 == c2);
    }

    #[test]
    fn plugin_slot_bijection_holds(id in any::<u16>(), tag in 0u8..8) {
        let res = logic::validate_plugin_slot_binding(id, tag);
        let expected_ok = (id == 1 && tag == 0) || (id == 2 && tag == 1) || (id >= 100 && tag == 2);
        prop_assert_eq!(res.is_ok(), expected_ok);
    }

    #[test]
    fn freeze_lock_matches_frozen_or_permanent(frozen in any::<bool>(), permanent in any::<bool>()) {
        let res = logic::can_replace_or_remove_freeze(Some(FreezeState { frozen, permanent }));
        prop_assert_eq!(res.is_ok(), !frozen && !permanent);
        prop_assert_eq!(logic::mirrored_frozen(Some(FreezeState { frozen, permanent })), frozen);
    }

    #[test]
    fn item_transfer_conserves_qty_and_blocks_mismatches(
        item_id_a in any::<u32>(),
        same_id in any::<bool>(),
        item_id_b in any::<u32>(),
        src_qty in 0u32..10_000,
        dst_present in any::<bool>(),
        dst_qty in prop_oneof![0u32..10_000, (u32::MAX - 50)..=u32::MAX],
        move_qty in 0u32..12_000,
        dur_a in any::<u16>(),
        dur_b in any::<u16>(),
        lvl_a in any::<u16>(),
        lvl_b in any::<u16>(),
    ) {
        let id_b = if same_id { item_id_a } else { item_id_b };
        let src = ItemStackLogic { item_id: item_id_a, qty: src_qty, durability: dur_a, level: lvl_a };
        let dst = dst_present.then_some(ItemStackLogic {
            item_id: id_b,
            qty: dst_qty,
            durability: dur_b,
            level: lvl_b,
        });
        match logic::plan_item_transfer(src, dst, move_qty) {
            Ok((rem, next_dst)) => {
                prop_assert!(move_qty > 0 && move_qty <= src_qty);
                prop_assert!(next_dst.qty > 0);
                if let Some(d) = dst {
                    prop_assert_eq!(item_id_a, d.item_id);
                    prop_assert_eq!(dur_a, d.durability);
                    prop_assert_eq!(lvl_a, d.level);
                }
                let rem_qty = rem.map_or(0u64, |r| u64::from(r.qty));
                let init_dst = dst.map_or(0u64, |d| u64::from(d.qty));
                prop_assert_eq!(rem_qty + u64::from(next_dst.qty), u64::from(src_qty) + init_dst);
            }
            Err(LogicError::ZeroTransferQty) => prop_assert_eq!(move_qty, 0),
            Err(LogicError::InsufficientItemQty) => prop_assert!(move_qty > 0 && move_qty > src_qty),
            Err(LogicError::ItemMismatch) => {
                let d = dst.expect("ItemMismatch requires dst Some");
                prop_assert!(item_id_a != d.item_id || dur_a != d.durability || lvl_a != d.level);
            }
            Err(LogicError::ItemQtyOverflow) => {
                let d = dst.expect("ItemQtyOverflow requires dst Some");
                prop_assert!(u64::from(d.qty) + u64::from(move_qty) > u64::from(u32::MAX));
            }
            Err(other) => prop_assert!(false, "unexpected error: {other:?}"),
        }
    }

    #[test]
    fn metadata_str_delta_bounds_peak_and_final_length(
        old_name in 0u32..=64,
        new_name in 0u32..=64,
        old_uri in 0u32..=256,
        new_uri in 0u32..=256,
    ) {
        let (delta, uri_first) =
            logic::plan_metadata_str_delta(old_name, new_name, old_uri, new_uri).unwrap();
        let old_tot = old_name + old_uri;
        let new_tot = new_name + new_uri;
        let mid_tot = if uri_first {
            old_name + new_uri
        } else {
            new_name + old_uri
        };
        prop_assert_eq!(delta, new_tot.saturating_sub(old_tot));
        prop_assert!(mid_tot <= old_tot + delta);
        prop_assert!(new_tot <= old_tot + delta);
    }

    #[test]
    fn royalty_validation_enforces_all_invariants(
        bps in 0u16..=12_000,
        shares in prop::collection::vec(0u8..=100, 0..=10),
        dup in any::<bool>(),
    ) {
        let mut entries: Vec<CreatorEntry> = shares
            .iter()
            .enumerate()
            .map(|(i, &share)| CreatorEntry { addr: [i as u8; 32], share })
            .collect();
        if dup && entries.len() >= 2 {
            entries[1].addr = entries[0].addr;
        }
        let res = logic::validate_royalties(bps, &entries);
        let sum: u32 = entries.iter().map(|c| u32::from(c.share)).sum();
        let all_pos = entries.iter().all(|c| c.share > 0);
        let unique = !(dup && entries.len() >= 2);
        let expected_ok = bps <= MAX_ROYALTY_BPS
            && (1..=MAX_CREATORS).contains(&entries.len())
            && all_pos
            && sum == 100
            && unique;
        prop_assert_eq!(res.is_ok(), expected_ok);
    }

    #[test]
    fn attribute_insert_headroom_covers_real_encoded_growth(
        key in "[a-z0-9_:]{1,48}",
        text in "[a-z0-9 ]{0,200}",
    ) {
        let mut backing = vec![0u8; 4_096];
        let before = Asset::init(
            &mut backing,
            AssetInit {
                owner: Address::new_from_array([1; 32]),
                update_authority: Address::new_from_array([2; 32]),
                collection: FixedOption::none(),
                asset_id: 1,
                bump: 255,
                frozen: false,
                royalty_bps: 0,
                name: "p",
                uri: "u",
                tags: &[],
                attributes: &[],
                plugins: &[],
            },
        )
        .unwrap() as usize;

        let val = AttrValueInit::Text(&text);
        let val_len = <AttrValue as Schema>::measure(&val).unwrap();
        let headroom = Map::<Str, AttrValue>::entry_bytes(key.len() as u32, val_len).unwrap() as usize;

        let after = Asset::edit(&mut backing, |mut a| {
            a.attributes().upsert(&key, val)?;
            Ok(a.used_len() as usize)
        })
        .unwrap();
        let growth = after - before;
        prop_assert!(headroom >= growth, "headroom {headroom} < actual growth {growth}");
    }

    #[test]
    fn plugin_insert_headroom_covers_real_encoded_growth(payload in prop::collection::vec(any::<u8>(), 0..512)) {
        let mut backing = vec![0u8; 4_096];
        let before = Asset::init(
            &mut backing,
            AssetInit {
                owner: Address::new_from_array([1; 32]),
                update_authority: Address::new_from_array([2; 32]),
                collection: FixedOption::none(),
                asset_id: 1,
                bump: 255,
                frozen: false,
                royalty_bps: 0,
                name: "p",
                uri: "u",
                tags: &[],
                attributes: &[],
                plugins: &[],
            },
        )
        .unwrap() as usize;

        let init = AssetPluginInit::AppData {
            authority: Address::new_from_array([7; 32]),
            schema_id: 1,
            payload: &payload,
        };
        let val_len = <AssetPlugin as Schema>::measure(&init).unwrap();
        let headroom = Map::<PluginId, AssetPlugin>::entry_bytes(2, val_len).unwrap() as usize;

        let after = Asset::edit(&mut backing, |mut a| {
            a.plugins().upsert(&PluginId(100), init)?;
            Ok(a.used_len() as usize)
        })
        .unwrap();
        let growth = after - before;
        prop_assert!(headroom >= growth, "headroom {headroom} < actual growth {growth}");
    }
}
