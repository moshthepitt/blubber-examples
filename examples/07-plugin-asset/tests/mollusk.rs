//! Mollusk SBF integration, exploit matrix, scale tests, and CU benchmarks for `07-plugin-asset`.

#![forbid(unsafe_code)]

use blubber::pinocchio_sdk::error::ProgramError;
use blubber::{Error, ErrorKind};
use blubber_example_plugin_asset::{
    Asset, AssetPluginRef, AttrValueRef, ItemStack, PluginAssetError, PluginId, ASSET_SEED,
};
use mollusk_svm::result::Check;
use mollusk_svm::Mollusk;
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;
use test_support::bench::CuTable;
use test_support::{
    assert_rejected_atomically, assert_rejected_custom, find_non_canonical_pda, mollusk_for,
    push_u16_bytes, push_u16_str, rent_exempt_minimum, system_account, to_blubber_addr,
};

const PROGRAM: Pubkey = Pubkey::new_from_array([0x71; 32]);
const AUTHORITY: Pubkey = Pubkey::new_from_array([0x72; 32]);
const ALICE: Pubkey = Pubkey::new_from_array([0x73; 32]);
const BOB: Pubkey = Pubkey::new_from_array([0x74; 32]);
const PAYER: Pubkey = Pubkey::new_from_array([0x75; 32]);
const DELEGATE: Pubkey = Pubkey::new_from_array([0x76; 32]);
const APP_AUTH: Pubkey = Pubkey::new_from_array([0x77; 32]);
const ATTACKER: Pubkey = Pubkey::new_from_array([0x78; 32]);
const COLLECTION: Pubkey = Pubkey::new_from_array([0x79; 32]);
const CREATOR_A: Pubkey = Pubkey::new_from_array([0x7A; 32]);
const CREATOR_B: Pubkey = Pubkey::new_from_array([0x7B; 32]);

fn asset_pda(update_authority: &Pubkey, asset_id: u64) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[
            ASSET_SEED,
            update_authority.as_ref(),
            &asset_id.to_le_bytes(),
        ],
        &PROGRAM,
    )
}

fn push_opt_u16(buf: &mut Vec<u8>, opt: Option<u16>) {
    match opt {
        Some(v) => {
            buf.push(1);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        None => buf.push(0),
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_create_asset(
    asset: Pubkey,
    update_authority: Pubkey,
    payer: Pubkey,
    asset_id: u64,
    owner: Pubkey,
    collection: Option<Pubkey>,
    name: &str,
    uri: &str,
    spare_bytes: u32,
) -> Instruction {
    let mut data = vec![0];
    data.extend_from_slice(&asset_id.to_le_bytes());
    data.extend_from_slice(owner.as_ref());
    match collection {
        Some(c) => {
            data.push(1);
            data.extend_from_slice(c.as_ref());
        }
        None => data.push(0),
    }
    push_u16_str(&mut data, name);
    push_u16_str(&mut data, uri);
    data.extend_from_slice(&spare_bytes.to_le_bytes());
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(asset, false),
            AccountMeta::new_readonly(update_authority, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

enum TagArg<'a> {
    None,
    Add(&'a str),
    Remove(&'a str),
}

fn ix_update_metadata(
    asset: Pubkey,
    update_authority: Pubkey,
    payer: Pubkey,
    name: Option<&str>,
    uri: Option<&str>,
    tag: TagArg<'_>,
) -> Instruction {
    let mut data = vec![1];
    match name {
        Some(n) => {
            data.push(1);
            push_u16_str(&mut data, n);
        }
        None => data.push(0),
    }
    match uri {
        Some(u) => {
            data.push(1);
            push_u16_str(&mut data, u);
        }
        None => data.push(0),
    }
    match tag {
        TagArg::None => data.push(0),
        TagArg::Add(t) => {
            data.push(1);
            push_u16_str(&mut data, t);
        }
        TagArg::Remove(t) => {
            data.push(2);
            push_u16_str(&mut data, t);
        }
    }
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(asset, false),
            AccountMeta::new_readonly(update_authority, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

enum AttrArg<'a> {
    Int(i64),
    Uint(u64),
    Bool(bool),
    Text(&'a str),
    Address(Pubkey),
    Item(ItemStack),
}

fn ix_set_attribute(
    asset: Pubkey,
    update_authority: Pubkey,
    payer: Pubkey,
    key: &str,
    value: Option<AttrArg<'_>>,
    expected_edit_gen: Option<u16>,
) -> Instruction {
    let mut data = vec![2];
    push_u16_str(&mut data, key);
    match value {
        None => data.push(0),
        Some(v) => {
            data.push(1);
            match v {
                AttrArg::Int(n) => {
                    data.push(0);
                    data.extend_from_slice(&n.to_le_bytes());
                }
                AttrArg::Uint(n) => {
                    data.push(1);
                    data.extend_from_slice(&n.to_le_bytes());
                }
                AttrArg::Bool(b) => {
                    data.push(2);
                    data.push(u8::from(b));
                }
                AttrArg::Text(s) => {
                    data.push(3);
                    push_u16_str(&mut data, s);
                }
                AttrArg::Address(a) => {
                    data.push(4);
                    data.extend_from_slice(a.as_ref());
                }
                AttrArg::Item(it) => {
                    data.push(5);
                    data.extend_from_slice(&it.item_id.to_le_bytes());
                    data.extend_from_slice(&it.qty.to_le_bytes());
                    data.extend_from_slice(&it.durability.to_le_bytes());
                    data.extend_from_slice(&it.level.to_le_bytes());
                }
            }
        }
    }
    push_opt_u16(&mut data, expected_edit_gen);
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(asset, false),
            AccountMeta::new_readonly(update_authority, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

enum PluginArg<'a> {
    Remove,
    FreezeDelegate {
        delegate: Pubkey,
        frozen: bool,
        permanent: bool,
    },
    Royalties {
        basis_points: u16,
        creators: &'a [(Pubkey, u8)],
    },
    AppData {
        authority: Pubkey,
        schema_id: u16,
        payload: &'a [u8],
    },
}

fn ix_set_plugin(
    asset: Pubkey,
    authority: Pubkey,
    payer: Pubkey,
    plugin_id: u16,
    action: PluginArg<'_>,
) -> Instruction {
    let mut data = vec![3];
    data.extend_from_slice(&plugin_id.to_le_bytes());
    match action {
        PluginArg::Remove => data.push(0),
        PluginArg::FreezeDelegate {
            delegate,
            frozen,
            permanent,
        } => {
            data.push(1);
            data.push(0);
            data.extend_from_slice(delegate.as_ref());
            data.push(u8::from(frozen));
            data.push(u8::from(permanent));
        }
        PluginArg::Royalties {
            basis_points,
            creators,
        } => {
            data.push(1);
            data.push(1);
            data.extend_from_slice(&basis_points.to_le_bytes());
            data.push(u8::try_from(creators.len()).unwrap());
            for (addr, share) in creators {
                data.extend_from_slice(addr.as_ref());
                data.push(*share);
            }
        }
        PluginArg::AppData {
            authority: app_auth,
            schema_id,
            payload,
        } => {
            data.push(1);
            data.push(2);
            data.extend_from_slice(app_auth.as_ref());
            data.extend_from_slice(&schema_id.to_le_bytes());
            push_u16_bytes(&mut data, payload);
        }
    }
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(asset, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

fn ix_edit_set_frozen(asset: Pubkey, delegate: Pubkey, frozen: bool) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(asset, false),
            AccountMeta::new_readonly(delegate, true),
        ],
        data: vec![4, 0, u8::from(frozen)],
    }
}

fn ix_edit_royalties(
    asset: Pubkey,
    update_authority: Pubkey,
    payer: Pubkey,
    basis_points: u16,
    creators: &[(Pubkey, u8)],
) -> Instruction {
    let mut data = vec![4, 1];
    data.extend_from_slice(&basis_points.to_le_bytes());
    data.push(u8::try_from(creators.len()).unwrap());
    for (addr, share) in creators {
        data.extend_from_slice(addr.as_ref());
        data.push(*share);
    }
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(asset, false),
            AccountMeta::new_readonly(update_authority, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

fn ix_edit_write_app_data(
    asset: Pubkey,
    app_authority: Pubkey,
    payer: Pubkey,
    plugin_id: u16,
    payload: &[u8],
) -> Instruction {
    let mut data = vec![4, 2];
    data.extend_from_slice(&plugin_id.to_le_bytes());
    push_u16_bytes(&mut data, payload);
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(asset, false),
            AccountMeta::new_readonly(app_authority, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_transfer_item(
    src: Pubkey,
    dst: Pubkey,
    src_owner: Pubkey,
    dst_owner: Pubkey,
    payer: Pubkey,
    key: &str,
    qty: u32,
    expected_src_gen: Option<u16>,
    expected_dst_gen: Option<u16>,
) -> Instruction {
    let mut data = vec![5];
    push_u16_str(&mut data, key);
    data.extend_from_slice(&qty.to_le_bytes());
    push_opt_u16(&mut data, expected_src_gen);
    push_opt_u16(&mut data, expected_dst_gen);
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(src, false),
            AccountMeta::new(dst, false),
            AccountMeta::new_readonly(src_owner, true),
            AccountMeta::new_readonly(dst_owner, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

fn ix_transfer_owner(asset: Pubkey, owner: Pubkey, new_owner: Pubkey) -> Instruction {
    let mut data = vec![6];
    data.extend_from_slice(new_owner.as_ref());
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(asset, false),
            AccountMeta::new_readonly(owner, true),
        ],
        data,
    }
}

fn ix_close_asset(asset: Pubkey, owner: Pubkey, destination: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(asset, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(destination, false),
        ],
        data: vec![7],
    }
}

fn read_edit_gen(acc: &Account) -> u16 {
    u16::from_le_bytes([acc.data[14], acc.data[15]])
}

fn create_basic_asset(
    mollusk: &Mollusk,
    asset_id: u64,
    owner: Pubkey,
    spare_bytes: u32,
) -> (Pubkey, Account, Account) {
    let (pda, _) = asset_pda(&AUTHORITY, asset_id);
    let ix = ix_create_asset(
        pda,
        AUTHORITY,
        PAYER,
        asset_id,
        owner,
        Some(COLLECTION),
        "Hero",
        "https://arweave.net/hero",
        spare_bytes,
    );
    let accounts = vec![
        (pda, Account::default()),
        (AUTHORITY, system_account(1_000_000)),
        (PAYER, system_account(50_000_000)),
        mollusk_svm::program::keyed_account_for_system_program(),
    ];
    let res = mollusk.process_and_validate_instruction(&ix, &accounts, &[Check::success()]);
    (
        pda,
        res.resulting_accounts[0].1.clone(),
        res.resulting_accounts[2].1.clone(),
    )
}

#[test]
fn full_lifecycle_metadata_attrs_plugins_p2p_trade_and_close() {
    let mollusk = mollusk_for(&PROGRAM, "blubber_example_plugin_asset");
    let sys = mollusk_svm::program::keyed_account_for_system_program();
    let (hero_pda, mut hero, mut payer) = create_basic_asset(&mollusk, 1, ALICE, 256);
    let (partner_pda, mut partner, _) = create_basic_asset(&mollusk, 2, BOB, 0);

    // 1. UpdateMetadata: grow name/uri + add tag, no-op tag update, then shrink & refund rent.
    let res = mollusk.process_and_validate_instruction(
        &ix_update_metadata(
            hero_pda,
            AUTHORITY,
            PAYER,
            Some("Archmage Aria of the Northern Reach"),
            Some("https://arweave.net/hero-v2-extended-metadata"),
            TagArg::Add("season-1"),
        ),
        &[
            (hero_pda, hero),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    let res = mollusk.process_and_validate_instruction(
        &ix_update_metadata(
            hero_pda,
            AUTHORITY,
            PAYER,
            Some("Archmage Aria"),
            None,
            TagArg::None,
        ),
        &[
            (hero_pda, hero),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    let len_before_shrink = hero.data.len();
    let lamports_before_shrink = hero.lamports;
    let res = mollusk.process_and_validate_instruction(
        &ix_update_metadata(
            hero_pda,
            AUTHORITY,
            AUTHORITY,
            Some("Aria"),
            Some("https://a.io/1"),
            TagArg::Remove("season-1"),
        ),
        &[
            (hero_pda, hero),
            (AUTHORITY, system_account(1_000_000)),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    assert!(hero.data.len() < len_before_shrink);
    assert!(hero.lamports < lamports_before_shrink);

    // 2. SetAttribute across all 6 AttrValue variants + OCC edit_gen check.
    let sword = ItemStack {
        item_id: 101,
        qty: 5,
        durability: 95,
        level: 4,
    };
    let attr_ops = [
        ("karma", AttrArg::Int(-42)),
        ("xp", AttrArg::Uint(9_999)),
        ("pvp", AttrArg::Bool(true)),
        ("relic", AttrArg::Text("Blade of Dawn")),
        ("guild", AttrArg::Address(COLLECTION)),
        ("inv:sword", AttrArg::Item(sword)),
    ];
    for (k, v) in attr_ops {
        let gen = read_edit_gen(&hero);
        let res = mollusk.process_and_validate_instruction(
            &ix_set_attribute(hero_pda, AUTHORITY, PAYER, k, Some(v), Some(gen)),
            &[
                (hero_pda, hero),
                (AUTHORITY, system_account(1_000_000)),
                (PAYER, payer),
                sys.clone(),
            ],
            &[Check::success()],
        );
        hero = res.resulting_accounts[0].1.clone();
        payer = res.resulting_accounts[2].1.clone();
    }

    Asset::verify(&hero.data).unwrap();
    let view = Asset::open(&hero.data).unwrap();
    let attrs = view.attributes().unwrap();
    assert_eq!(attrs.len().unwrap(), 6);
    assert!(matches!(
        attrs.get("karma").unwrap(),
        Some(AttrValueRef::Int(-42))
    ));
    assert!(matches!(
        attrs.get("xp").unwrap(),
        Some(AttrValueRef::Uint(9_999))
    ));
    assert!(matches!(
        attrs.get("pvp").unwrap(),
        Some(AttrValueRef::Bool(true))
    ));
    assert!(matches!(
        attrs.get("relic").unwrap(),
        Some(AttrValueRef::Text("Blade of Dawn"))
    ));
    assert!(matches!(
        attrs.get("inv:sword").unwrap(),
        Some(AttrValueRef::Item(s)) if s == sword
    ));

    // 3. Install Royalties + EditRoyalties + AppData + delegated WriteAppData + FreezeDelegate.
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            hero_pda,
            AUTHORITY,
            PAYER,
            PluginId::ROYALTIES.0,
            PluginArg::Royalties {
                basis_points: 500,
                creators: &[(CREATOR_A, 70), (CREATOR_B, 30)],
            },
        ),
        &[
            (hero_pda, hero),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    assert_eq!(Asset::open(&hero.data).unwrap().royalty_bps(), 500);

    let len_two_creators = hero.data.len();
    let res = mollusk.process_and_validate_instruction(
        &ix_edit_royalties(hero_pda, AUTHORITY, PAYER, 250, &[(CREATOR_A, 100)]),
        &[
            (hero_pda, hero),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    assert_eq!(Asset::open(&hero.data).unwrap().royalty_bps(), 250);
    assert!(
        hero.data.len() < len_two_creators,
        "shrinking creators must trim"
    );

    // Install AppData(100) then let APP_AUTH rewrite it independently.
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            hero_pda,
            AUTHORITY,
            PAYER,
            100,
            PluginArg::AppData {
                authority: APP_AUTH,
                schema_id: 7,
                payload: b"v1",
            },
        ),
        &[
            (hero_pda, hero),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    let big_payload = vec![0xABu8; 256];
    let res = mollusk.process_and_validate_instruction(
        &ix_edit_write_app_data(hero_pda, APP_AUTH, PAYER, 100, &big_payload),
        &[
            (hero_pda, hero),
            (APP_AUTH, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    Asset::verify(&hero.data).unwrap();
    let app_view = Asset::open(&hero.data)
        .unwrap()
        .plugins()
        .unwrap()
        .get(&PluginId(100))
        .unwrap();
    match app_view {
        Some(AssetPluginRef::AppData {
            schema_id, payload, ..
        }) => {
            assert_eq!(schema_id, 7);
            assert_eq!(payload.len().unwrap(), 256);
        }
        _ => panic!("expected AppData plugin"),
    }

    // Install FreezeDelegate (owner signs), toggle frozen via delegate, unfreeze, remove.
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            hero_pda,
            ALICE,
            PAYER,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::FreezeDelegate {
                delegate: DELEGATE,
                frozen: false,
                permanent: false,
            },
        ),
        &[
            (hero_pda, hero),
            (ALICE, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    assert!(!Asset::open(&hero.data).unwrap().frozen().unwrap());

    let res = mollusk.process_and_validate_instruction(
        &ix_edit_set_frozen(hero_pda, DELEGATE, true),
        &[(hero_pda, hero), (DELEGATE, system_account(1_000_000))],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    hero = res.resulting_accounts[0].1.clone();
    assert!(Asset::open(&hero.data).unwrap().frozen().unwrap());

    let res = mollusk.process_and_validate_instruction(
        &ix_edit_set_frozen(hero_pda, DELEGATE, false),
        &[(hero_pda, hero), (DELEGATE, system_account(1_000_000))],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    hero = res.resulting_accounts[0].1.clone();
    assert!(!Asset::open(&hero.data).unwrap().frozen().unwrap());

    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            hero_pda,
            ALICE,
            PAYER,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::Remove,
        ),
        &[
            (hero_pda, hero),
            (ALICE, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    assert!(Asset::open(&hero.data)
        .unwrap()
        .plugins()
        .unwrap()
        .get(&PluginId::FREEZE_DELEGATE)
        .unwrap()
        .is_none());

    // 4. P2P TransferItem: partial move (new key grows dst) -> merge (Grow::None, 0 CPIs) -> final move (trims src).
    let res = mollusk.process_and_validate_instruction(
        &ix_transfer_item(
            hero_pda,
            partner_pda,
            ALICE,
            BOB,
            PAYER,
            "inv:sword",
            2,
            Some(read_edit_gen(&hero)),
            Some(read_edit_gen(&partner)),
        ),
        &[
            (hero_pda, hero),
            (partner_pda, partner),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    partner = res.resulting_accounts[1].1.clone();
    payer = res.resulting_accounts[4].1.clone();

    // Merge 1 more into existing key on `partner` -> 0 inner instructions (Grow::None).
    let res = mollusk.process_and_validate_instruction(
        &ix_transfer_item(
            hero_pda,
            partner_pda,
            ALICE,
            BOB,
            PAYER,
            "inv:sword",
            1,
            Some(read_edit_gen(&hero)),
            Some(read_edit_gen(&partner)),
        ),
        &[
            (hero_pda, hero),
            (partner_pda, partner),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    hero = res.resulting_accounts[0].1.clone();
    partner = res.resulting_accounts[1].1.clone();
    payer = res.resulting_accounts[4].1.clone();

    // Move remaining 2 -> removes key from `hero`, trims `hero`, and refunds rent to `PAYER`.
    let hero_len_before_empty = hero.data.len();
    let res = mollusk.process_and_validate_instruction(
        &ix_transfer_item(
            hero_pda,
            partner_pda,
            ALICE,
            BOB,
            PAYER,
            "inv:sword",
            2,
            None,
            None,
        ),
        &[
            (hero_pda, hero),
            (partner_pda, partner),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    hero = res.resulting_accounts[0].1.clone();
    partner = res.resulting_accounts[1].1.clone();
    payer = res.resulting_accounts[4].1.clone();
    assert!(hero.data.len() < hero_len_before_empty);
    assert!(Asset::open(&hero.data)
        .unwrap()
        .attributes()
        .unwrap()
        .get("inv:sword")
        .unwrap()
        .is_none());
    assert!(matches!(
        Asset::open(&partner.data)
            .unwrap()
            .attributes()
            .unwrap()
            .get("inv:sword")
            .unwrap(),
        Some(AttrValueRef::Item(s)) if s.qty == 5 && s.durability == 95 && s.level == 4
    ));

    // Zero-copy `&str` relic move via TransferItem (`qty == 1`).
    let res = mollusk.process_and_validate_instruction(
        &ix_transfer_item(
            hero_pda,
            partner_pda,
            ALICE,
            BOB,
            PAYER,
            "relic",
            1,
            None,
            None,
        ),
        &[
            (hero_pda, hero),
            (partner_pda, partner),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    hero = res.resulting_accounts[0].1.clone();
    partner = res.resulting_accounts[1].1.clone();
    assert!(matches!(
        Asset::open(&partner.data)
            .unwrap()
            .attributes()
            .unwrap()
            .get("relic")
            .unwrap(),
        Some(AttrValueRef::Text("Blade of Dawn"))
    ));

    // 5. TransferOwner + CloseAsset (100% rent drain, 0 lamports leaked).
    let res = mollusk.process_and_validate_instruction(
        &ix_transfer_owner(hero_pda, ALICE, BOB),
        &[(hero_pda, hero), (ALICE, system_account(1_000_000))],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    hero = res.resulting_accounts[0].1.clone();
    assert_eq!(
        Asset::open(&hero.data).unwrap().owner(),
        to_blubber_addr(BOB)
    );

    let hero_lamports = hero.lamports;
    let dest_start = 1_000_000u64;
    let res = mollusk.process_and_validate_instruction(
        &ix_close_asset(hero_pda, BOB, PAYER),
        &[
            (hero_pda, hero),
            (BOB, system_account(1_000_000)),
            (PAYER, system_account(dest_start)),
        ],
        &[Check::success()],
    );
    let closed_hero = &res.resulting_accounts[0].1;
    let refunded_dest = &res.resulting_accounts[2].1;
    assert_eq!(
        closed_hero.lamports, 0,
        "100% rent must drain (0 lamport leak)"
    );
    assert_eq!(refunded_dest.lamports, dest_start + hero_lamports);

    // After close, account is reassigned to System Program and cannot be mutated even if re-funded.
    assert_eq!(closed_hero.owner, SYSTEM);
    let mut refunded_closed = closed_hero.clone();
    refunded_closed.lamports = 10_000_000;
    assert_rejected_atomically(
        &mollusk,
        &ix_transfer_owner(hero_pda, BOB, ALICE),
        &[
            (hero_pda, refunded_closed),
            (BOB, system_account(1_000_000)),
        ],
        ProgramError::InvalidAccountOwner,
        0,
    );

    // Same-tx revived `[0xFF; 8]` tombstone still owned by PROGRAM is rejected as Closed.
    let mut tombstone_data = vec![0u8; Asset::MIN_ACCOUNT_LEN as usize];
    tombstone_data[..8].fill(0xFF);
    let zombie = Account::new_with_data(10_000_000, tombstone_data, &PROGRAM);
    assert_rejected_atomically(
        &mollusk,
        &ix_transfer_owner(hero_pda, BOB, ALICE),
        &[(hero_pda, zombie), (BOB, system_account(1_000_000))],
        Error::from(ErrorKind::Closed).into(),
        0,
    );
}

#[test]
fn exploit_matrix_freeze_escrow_permanent_and_transfers() {
    let mollusk = mollusk_for(&PROGRAM, "blubber_example_plugin_asset");
    let sys = mollusk_svm::program::keyed_account_for_system_program();
    let (alice_pda, mut alice_asset, mut payer) = create_basic_asset(&mollusk, 10, ALICE, 128);
    let (bob_pda, bob_asset, _) = create_basic_asset(&mollusk, 11, BOB, 128);

    // Give alice_asset a sword so we can test frozen item transfer blocking.
    let sword = ItemStack {
        item_id: 1,
        qty: 3,
        durability: 50,
        level: 1,
    };
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            alice_pda,
            AUTHORITY,
            PAYER,
            "sword",
            Some(AttrArg::Item(sword)),
            None,
        ),
        &[
            (alice_pda, alice_asset),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    alice_asset = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    // Install active escrow freeze (`frozen = true, permanent = false`).
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            alice_pda,
            ALICE,
            PAYER,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::FreezeDelegate {
                delegate: DELEGATE,
                frozen: true,
                permanent: false,
            },
        ),
        &[
            (alice_pda, alice_asset),
            (ALICE, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    alice_asset = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    // Exploit 1: Owner tries to remove or overwrite active escrow FreezeDelegate -> blocked!
    assert_rejected_custom(
        &mollusk,
        &ix_set_plugin(
            alice_pda,
            ALICE,
            PAYER,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::Remove,
        ),
        &[
            (alice_pda, alice_asset.clone()),
            (ALICE, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::FreezePluginLocked as u32,
        0,
    );
    assert_rejected_custom(
        &mollusk,
        &ix_set_plugin(
            alice_pda,
            ALICE,
            PAYER,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::FreezeDelegate {
                delegate: ALICE,
                frozen: false,
                permanent: false,
            },
        ),
        &[
            (alice_pda, alice_asset.clone()),
            (ALICE, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::FreezePluginLocked as u32,
        0,
    );

    // Exploit 2: Frozen TransferOwner, TransferItem, and CloseAsset all blocked!
    assert_rejected_custom(
        &mollusk,
        &ix_transfer_owner(alice_pda, ALICE, BOB),
        &[
            (alice_pda, alice_asset.clone()),
            (ALICE, system_account(1_000_000)),
        ],
        PluginAssetError::AssetFrozen as u32,
        0,
    );
    assert_rejected_custom(
        &mollusk,
        &ix_transfer_item(
            alice_pda, bob_pda, ALICE, BOB, PAYER, "sword", 1, None, None,
        ),
        &[
            (alice_pda, alice_asset.clone()),
            (bob_pda, bob_asset.clone()),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::AssetFrozen as u32,
        0,
    );
    assert_rejected_custom(
        &mollusk,
        &ix_close_asset(alice_pda, ALICE, PAYER),
        &[
            (alice_pda, alice_asset.clone()),
            (ALICE, system_account(1_000_000)),
            (PAYER, payer.clone()),
        ],
        PluginAssetError::AssetFrozen as u32,
        0,
    );

    // Exploit 3: Wrong delegate cannot unfreeze.
    assert_rejected_atomically(
        &mollusk,
        &ix_edit_set_frozen(alice_pda, ATTACKER, false),
        &[
            (alice_pda, alice_asset.clone()),
            (ATTACKER, system_account(1_000_000)),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    // Exploit 4: Permanent freeze (`permanent = true, frozen = false`) cannot be removed/overwritten.
    let (perm_freeze_pda, perm_freeze_asset, perm_freeze_payer) =
        create_basic_asset(&mollusk, 12, ALICE, 128);
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            perm_freeze_pda,
            ALICE,
            PAYER,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::FreezeDelegate {
                delegate: DELEGATE,
                frozen: false,
                permanent: true,
            },
        ),
        &[
            (perm_freeze_pda, perm_freeze_asset),
            (ALICE, system_account(1_000_000)),
            (PAYER, perm_freeze_payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let perm_freeze_asset = res.resulting_accounts[0].1.clone();
    let perm_freeze_payer = res.resulting_accounts[2].1.clone();

    assert_rejected_custom(
        &mollusk,
        &ix_set_plugin(
            perm_freeze_pda,
            ALICE,
            PAYER,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::Remove,
        ),
        &[
            (perm_freeze_pda, perm_freeze_asset.clone()),
            (ALICE, system_account(1_000_000)),
            (PAYER, perm_freeze_payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::FreezePluginLocked as u32,
        0,
    );
}

#[test]
fn exploit_matrix_items_occ_royalties_slots_and_guards() {
    let mollusk = mollusk_for(&PROGRAM, "blubber_example_plugin_asset");
    let sys = mollusk_svm::program::keyed_account_for_system_program();

    // Non-canonical PDA rejected on CreateAsset.
    let id_bytes = 99u64.to_le_bytes();
    let (bad_pda, _) =
        find_non_canonical_pda(&[ASSET_SEED, AUTHORITY.as_ref(), &id_bytes], &PROGRAM);
    assert_rejected_atomically(
        &mollusk,
        &ix_create_asset(bad_pda, AUTHORITY, PAYER, 99, ALICE, None, "Bad", "", 0),
        &[
            (bad_pda, Account::default()),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, system_account(10_000_000)),
            sys.clone(),
        ],
        ProgramError::InvalidSeeds,
        0,
    );

    // spare_bytes > 4096 rejected.
    let (pda_over, _) = asset_pda(&AUTHORITY, 100);
    assert_rejected_custom(
        &mollusk,
        &ix_create_asset(
            pda_over, AUTHORITY, PAYER, 100, ALICE, None, "Over", "", 4_097,
        ),
        &[
            (pda_over, Account::default()),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, system_account(10_000_000)),
            sys.clone(),
        ],
        PluginAssetError::SpareBytesTooLarge as u32,
        0,
    );

    let (alice_pda, mut alice_asset, mut payer) = create_basic_asset(&mollusk, 20, ALICE, 256);
    let (bob_pda, mut bob_asset, _) = create_basic_asset(&mollusk, 21, BOB, 256);

    // Damaged-item repair-merge exploit: alice_asset has durability 20, bob_asset has durability 100.
    let damaged = ItemStack {
        item_id: 77,
        qty: 2,
        durability: 20,
        level: 3,
    };
    let pristine = ItemStack {
        item_id: 77,
        qty: 1,
        durability: 100,
        level: 3,
    };
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            alice_pda,
            AUTHORITY,
            PAYER,
            "blade",
            Some(AttrArg::Item(damaged)),
            None,
        ),
        &[
            (alice_pda, alice_asset),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    alice_asset = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            bob_pda,
            AUTHORITY,
            PAYER,
            "blade",
            Some(AttrArg::Item(pristine)),
            None,
        ),
        &[
            (bob_pda, bob_asset),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    bob_asset = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    assert_rejected_custom(
        &mollusk,
        &ix_transfer_item(
            alice_pda, bob_pda, ALICE, BOB, PAYER, "blade", 1, None, None,
        ),
        &[
            (alice_pda, alice_asset.clone()),
            (bob_pda, bob_asset.clone()),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::ItemMismatch as u32,
        0,
    );

    // Duplicate src == dst rejected.
    assert_rejected_atomically(
        &mollusk,
        &ix_transfer_item(
            alice_pda, alice_pda, ALICE, ALICE, PAYER, "blade", 1, None, None,
        ),
        &[
            (alice_pda, alice_asset.clone()),
            (ALICE, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        Error::from(ErrorKind::DuplicateAccount).into(),
        0,
    );

    // Stale edit_gen OCC rejected on both SetAttribute and TransferItem.
    let stale = read_edit_gen(&alice_asset).wrapping_add(1);
    assert_rejected_custom(
        &mollusk,
        &ix_set_attribute(
            alice_pda,
            AUTHORITY,
            PAYER,
            "hp",
            Some(AttrArg::Uint(100)),
            Some(stale),
        ),
        &[
            (alice_pda, alice_asset.clone()),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::StaleEditGen as u32,
        0,
    );
    assert_rejected_custom(
        &mollusk,
        &ix_transfer_item(
            alice_pda,
            bob_pda,
            ALICE,
            BOB,
            PAYER,
            "blade",
            1,
            Some(stale),
            None,
        ),
        &[
            (alice_pda, alice_asset.clone()),
            (bob_pda, bob_asset.clone()),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::StaleEditGen as u32,
        0,
    );

    // Bad royalty schedules (bps > 10_000, sum != 100, duplicate creator, zero share).
    let bad_royalties = [
        (
            10_001,
            vec![(CREATOR_A, 100)],
            PluginAssetError::InvalidRoyaltyBps,
        ),
        (
            500,
            vec![(CREATOR_A, 60), (CREATOR_B, 30)],
            PluginAssetError::InvalidCreatorShareSum,
        ),
        (
            500,
            vec![(CREATOR_A, 50), (CREATOR_A, 50)],
            PluginAssetError::DuplicateCreator,
        ),
        (
            500,
            vec![(CREATOR_A, 100), (CREATOR_B, 0)],
            PluginAssetError::ZeroCreatorShare,
        ),
    ];
    for (bps, creators, expected) in bad_royalties {
        assert_rejected_custom(
            &mollusk,
            &ix_set_plugin(
                alice_pda,
                AUTHORITY,
                PAYER,
                PluginId::ROYALTIES.0,
                PluginArg::Royalties {
                    basis_points: bps,
                    creators: &creators,
                },
            ),
            &[
                (alice_pda, alice_asset.clone()),
                (AUTHORITY, system_account(1_000_000)),
                (PAYER, payer.clone()),
                sys.clone(),
            ],
            expected as u32,
            0,
        );
    }

    // Bijective slot enforcement: wrong variant into FreezeDelegate slot & reserved slot 50.
    assert_rejected_custom(
        &mollusk,
        &ix_set_plugin(
            alice_pda,
            AUTHORITY,
            PAYER,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::Royalties {
                basis_points: 100,
                creators: &[(CREATOR_A, 100)],
            },
        ),
        &[
            (alice_pda, alice_asset.clone()),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::PluginSlotMismatch as u32,
        0,
    );
    assert_rejected_custom(
        &mollusk,
        &ix_set_plugin(
            alice_pda,
            AUTHORITY,
            PAYER,
            50,
            PluginArg::AppData {
                authority: APP_AUTH,
                schema_id: 1,
                payload: b"x",
            },
        ),
        &[
            (alice_pda, alice_asset.clone()),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::InvalidPluginSlot as u32,
        0,
    );

    // Trailing garbage byte rejected.
    let mut bad_ix = ix_transfer_owner(alice_pda, ALICE, BOB);
    bad_ix.data.push(0xFF);
    assert_rejected_atomically(
        &mollusk,
        &bad_ix,
        &[
            (alice_pda, alice_asset.clone()),
            (ALICE, system_account(1_000_000)),
        ],
        ProgramError::InvalidInstructionData,
        0,
    );

    // Shrink refund rent-exemption guard: underfunded 0-byte payer receives no dust below rent-exempt.
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            alice_pda,
            AUTHORITY,
            PAYER,
            "note",
            Some(AttrArg::Text("hello")),
            None,
        ),
        &[
            (alice_pda, alice_asset),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    alice_asset = res.resulting_accounts[0].1.clone();
    let min_zero = rent_exempt_minimum(&mollusk, 0);
    let dust_auth = system_account(1);
    let lamports_before = alice_asset.lamports;
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(alice_pda, AUTHORITY, AUTHORITY, "note", None, None),
        &[
            (alice_pda, alice_asset),
            (AUTHORITY, dust_auth),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let shrunk_alice_asset = &res.resulting_accounts[0].1;
    let post_auth = &res.resulting_accounts[1].1;
    assert!(
        post_auth.lamports == 1 || post_auth.lamports >= min_zero,
        "IfRentExempt must never leave recipient between 1 and rent-exempt minimum"
    );
    if post_auth.lamports == 1 {
        assert_eq!(shrunk_alice_asset.lamports, lamports_before);
    }
}

#[test]
fn scale_100_plus_attrs_and_24_kib_zero_heap_live_edits() {
    let mollusk = mollusk_for(&PROGRAM, "blubber_example_plugin_asset");
    let sys = mollusk_svm::program::keyed_account_for_system_program();

    // 1. Live 105 attributes via single-key deltas (well past Metaplex Core's ~35-40 attr tx-MTU cliff).
    let (pda, mut asset, mut payer) = create_basic_asset(&mollusk, 500, ALICE, 0);
    let mut cu_attr_1 = 0u64;
    let mut cu_attr_100 = 0u64;
    for i in 0..105u32 {
        let key = format!("stat_{i:03}");
        let val = format!("val_{i:08}");
        let ix = ix_set_attribute(pda, AUTHORITY, PAYER, &key, Some(AttrArg::Text(&val)), None);
        assert!(
            ix.data.len() < 40,
            "single-key delta stays tiny: {} B",
            ix.data.len()
        );
        let res = mollusk.process_and_validate_instruction(
            &ix,
            &[
                (pda, asset),
                (AUTHORITY, system_account(1_000_000)),
                (PAYER, payer),
                sys.clone(),
            ],
            &[Check::success()],
        );
        if i == 0 {
            cu_attr_1 = res.compute_units_consumed;
        } else if i == 99 {
            cu_attr_100 = res.compute_units_consumed;
        }
        asset = res.resulting_accounts[0].1.clone();
        payer = res.resulting_accounts[2].1.clone();
    }
    Asset::verify(&asset.data).unwrap();
    let view = Asset::open(&asset.data).unwrap();
    assert_eq!(view.attributes().unwrap().len().unwrap(), 105);

    // 2. Grow a single Asset past 24 KiB (4 x 6,400 B AppData slots = 25.6+ KiB) and edit live with 0 B heap.
    let (big_pda, mut big, mut big_payer) = create_basic_asset(&mollusk, 501, ALICE, 0);
    let chunk = vec![0x42u8; 6_400];
    for slot in 100..104u16 {
        let res = mollusk.process_and_validate_instruction(
            &ix_set_plugin(
                big_pda,
                AUTHORITY,
                PAYER,
                slot,
                PluginArg::AppData {
                    authority: APP_AUTH,
                    schema_id: slot,
                    payload: &chunk,
                },
            ),
            &[
                (big_pda, big),
                (AUTHORITY, system_account(1_000_000)),
                (PAYER, big_payer),
                sys.clone(),
            ],
            &[Check::success()],
        );
        big = res.resulting_accounts[0].1.clone();
        big_payer = res.resulting_accounts[2].1.clone();
    }
    assert!(
        big.data.len() >= 25_600,
        "expected > 24 KiB account, got {} B",
        big.data.len()
    );

    // Live edit on 25.6+ KiB account succeeds with 0 B heap!
    let res_big_attr = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            big_pda,
            AUTHORITY,
            PAYER,
            "boss_defeated",
            Some(AttrArg::Bool(true)),
            None,
        ),
        &[
            (big_pda, big),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, big_payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let cu_big_edit = res_big_attr.compute_units_consumed;
    let big_after = &res_big_attr.resulting_accounts[0].1;
    Asset::verify(&big_after.data).unwrap();
    assert!(matches!(
        Asset::open(&big_after.data)
            .unwrap()
            .attributes()
            .unwrap()
            .get("boss_defeated")
            .unwrap(),
        Some(AttrValueRef::Bool(true))
    ));

    // Benchmark table across core SBF operations.
    let (bench_pda, mut b_acc, mut b_payer) = create_basic_asset(&mollusk, 700, ALICE, 512);
    let (dst_bench_pda, mut dst_bench_acc, _) = create_basic_asset(&mollusk, 701, BOB, 512);
    let create_res = mollusk.process_and_validate_instruction(
        &ix_create_asset(
            asset_pda(&AUTHORITY, 702).0,
            AUTHORITY,
            PAYER,
            702,
            ALICE,
            None,
            "Bench",
            "https://b.io",
            256,
        ),
        &[
            (asset_pda(&AUTHORITY, 702).0, Account::default()),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, system_account(10_000_000)),
            sys.clone(),
        ],
        &[Check::success()],
    );

    let r_meta = mollusk.process_and_validate_instruction(
        &ix_update_metadata(
            bench_pda,
            AUTHORITY,
            PAYER,
            Some("Knight"),
            None,
            TagArg::Add("rare"),
        ),
        &[
            (bench_pda, b_acc),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, b_payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    b_acc = r_meta.resulting_accounts[0].1.clone();
    b_payer = r_meta.resulting_accounts[2].1.clone();

    let item = ItemStack {
        item_id: 9,
        qty: 10,
        durability: 100,
        level: 2,
    };
    let r_attr_ins = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            bench_pda,
            AUTHORITY,
            PAYER,
            "potion",
            Some(AttrArg::Item(item)),
            None,
        ),
        &[
            (bench_pda, b_acc),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, b_payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    b_acc = r_attr_ins.resulting_accounts[0].1.clone();
    b_payer = r_attr_ins.resulting_accounts[2].1.clone();

    let r_trade_new = mollusk.process_and_validate_instruction(
        &ix_transfer_item(
            bench_pda,
            dst_bench_pda,
            ALICE,
            BOB,
            PAYER,
            "potion",
            3,
            None,
            None,
        ),
        &[
            (bench_pda, b_acc),
            (dst_bench_pda, dst_bench_acc),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, b_payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    b_acc = r_trade_new.resulting_accounts[0].1.clone();
    dst_bench_acc = r_trade_new.resulting_accounts[1].1.clone();
    b_payer = r_trade_new.resulting_accounts[4].1.clone();

    let r_trade_merge = mollusk.process_and_validate_instruction(
        &ix_transfer_item(
            bench_pda,
            dst_bench_pda,
            ALICE,
            BOB,
            PAYER,
            "potion",
            2,
            None,
            None,
        ),
        &[
            (bench_pda, b_acc),
            (dst_bench_pda, dst_bench_acc),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, b_payer),
            sys.clone(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    b_acc = r_trade_merge.resulting_accounts[0].1.clone();
    dst_bench_acc = r_trade_merge.resulting_accounts[1].1.clone();
    b_payer = r_trade_merge.resulting_accounts[4].1.clone();

    let r_freeze_ins = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            bench_pda,
            ALICE,
            PAYER,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::FreezeDelegate {
                delegate: DELEGATE,
                frozen: false,
                permanent: false,
            },
        ),
        &[
            (bench_pda, b_acc),
            (ALICE, system_account(1_000_000)),
            (PAYER, b_payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    b_acc = r_freeze_ins.resulting_accounts[0].1.clone();

    let r_set_frozen = mollusk.process_and_validate_instruction(
        &ix_edit_set_frozen(bench_pda, DELEGATE, true),
        &[
            (bench_pda, b_acc.clone()),
            (DELEGATE, system_account(1_000_000)),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );

    let r_xfer_owner = mollusk.process_and_validate_instruction(
        &ix_transfer_owner(dst_bench_pda, BOB, ALICE),
        &[
            (dst_bench_pda, dst_bench_acc),
            (BOB, system_account(1_000_000)),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    let dst_bench_acc = r_xfer_owner.resulting_accounts[0].1.clone();

    let r_close = mollusk.process_and_validate_instruction(
        &ix_close_asset(dst_bench_pda, ALICE, PAYER),
        &[
            (dst_bench_pda, dst_bench_acc),
            (ALICE, system_account(1_000_000)),
            (PAYER, system_account(1_000_000)),
        ],
        &[Check::success()],
    );

    let mut table = CuTable::new("07-plugin-asset SBF Compute Units", &["Measured"]);
    table.row(
        "CreateAsset (256 B spare)",
        &[create_res.compute_units_consumed],
    );
    table.row(
        "UpdateMetadata (name + tag)",
        &[r_meta.compute_units_consumed],
    );
    table.row("SetAttribute (1st attr, grows)", &[cu_attr_1]);
    table.row("SetAttribute (100th attr, grows)", &[cu_attr_100]);
    table.row("SetAttribute (on 25.6 KiB asset)", &[cu_big_edit]);
    table.row(
        "EditPlugin::SetFrozen (in place)",
        &[r_set_frozen.compute_units_consumed],
    );
    table.row(
        "TransferItem (P2P new key)",
        &[r_trade_new.compute_units_consumed],
    );
    table.row(
        "TransferItem (P2P merge, 0 CPI)",
        &[r_trade_merge.compute_units_consumed],
    );
    table.row(
        "TransferOwner (fixed prefix)",
        &[r_xfer_owner.compute_units_consumed],
    );
    table.row(
        "CloseAsset (tombstone + 100% drain)",
        &[r_close.compute_units_consumed],
    );
    println!("{}", table.render_markdown());
}

fn read_used_len(acc: &Account) -> u32 {
    u32::from_le_bytes([acc.data[8], acc.data[9], acc.data[10], acc.data[11]])
}

#[test]
fn security_invariants_domain_siphoning_chunk_widen_and_zero_cpi_overwrites() {
    let mollusk = mollusk_for(&PROGRAM, "blubber_example_plugin_asset");
    let sys = mollusk_svm::program::keyed_account_for_system_program();

    // 1. Cross-authority & cross-collection counterfeit injection blocked (`0x7014`).
    let (victim_pda, victim_acc, mut payer) = create_basic_asset(&mollusk, 800, BOB, 128);

    // 1a. Different `update_authority` (`ATTACKER`), same `COLLECTION`.
    let (fake_auth_pda, _) = asset_pda(&ATTACKER, 1);
    let res = mollusk.process_and_validate_instruction(
        &ix_create_asset(
            fake_auth_pda,
            ATTACKER,
            PAYER,
            1,
            ALICE,
            Some(COLLECTION),
            "Fake",
            "",
            128,
        ),
        &[
            (fake_auth_pda, Account::default()),
            (ATTACKER, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let mut fake_auth_acc = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    let counterfeit = ItemStack {
        item_id: 999,
        qty: 100,
        durability: 100,
        level: 99,
    };
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            fake_auth_pda,
            ATTACKER,
            PAYER,
            "inv:god_sword",
            Some(AttrArg::Item(counterfeit)),
            None,
        ),
        &[
            (fake_auth_pda, fake_auth_acc),
            (ATTACKER, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    fake_auth_acc = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    assert_rejected_custom(
        &mollusk,
        &ix_transfer_item(
            fake_auth_pda,
            victim_pda,
            ALICE,
            BOB,
            PAYER,
            "inv:god_sword",
            1,
            None,
            None,
        ),
        &[
            (fake_auth_pda, fake_auth_acc),
            (victim_pda, victim_acc.clone()),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::TransferDomainMismatch as u32,
        0,
    );

    // 1b. Same `update_authority` (`AUTHORITY`), DIFFERENT `collection` (`None` vs `Some(COLLECTION)`).
    let (other_col_pda, _) = asset_pda(&AUTHORITY, 801);
    let res = mollusk.process_and_validate_instruction(
        &ix_create_asset(
            other_col_pda,
            AUTHORITY,
            PAYER,
            801,
            ALICE,
            None,
            "OtherGame",
            "",
            128,
        ),
        &[
            (other_col_pda, Account::default()),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let mut other_col_acc = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            other_col_pda,
            AUTHORITY,
            PAYER,
            "relic:crown",
            Some(AttrArg::Text("Crown of Game B")),
            None,
        ),
        &[
            (other_col_pda, other_col_acc),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    other_col_acc = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    assert_rejected_custom(
        &mollusk,
        &ix_transfer_item(
            other_col_pda,
            victim_pda,
            ALICE,
            BOB,
            PAYER,
            "relic:crown",
            1,
            None,
            None,
        ),
        &[
            (other_col_pda, other_col_acc),
            (victim_pda, victim_acc.clone()),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(1_000_000)),
            (PAYER, payer.clone()),
            sys.clone(),
        ],
        PluginAssetError::TransferDomainMismatch as u32,
        0,
    );

    // 2. Self-transfer (`src_owner == dst_owner == payer == ALICE`) refunds `src` rent to `ALICE`.
    let (self_src_pda, mut self_src, _) = create_basic_asset(&mollusk, 810, ALICE, 0);
    let (self_dst_pda, self_dst, _) = create_basic_asset(&mollusk, 811, ALICE, 0);
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            self_src_pda,
            AUTHORITY,
            PAYER,
            "inv:shield",
            Some(AttrArg::Item(ItemStack {
                item_id: 55,
                qty: 1,
                durability: 80,
                level: 2,
            })),
            None,
        ),
        &[
            (self_src_pda, self_src),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    self_src = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    let src_len_before = self_src.data.len();
    let src_lamports_before = self_src.lamports;
    let res = mollusk.process_and_validate_instruction(
        &ix_transfer_item(
            self_src_pda,
            self_dst_pda,
            ALICE,
            ALICE,
            ALICE,
            "inv:shield",
            1,
            None,
            None,
        ),
        &[
            (self_src_pda, self_src),
            (self_dst_pda, self_dst),
            (ALICE, system_account(10_000_000)),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let self_src_after = &res.resulting_accounts[0].1;
    assert!(self_src_after.data.len() < src_len_before);
    assert!(
        self_src_after.lamports < src_lamports_before,
        "self-transfer with payer == src_owner must refund src rent to ALICE"
    );

    // 3. P2P rent-siphoning blocked: `payer == BOB != ALICE` trims `src` with `RefundPolicy::Keep`.
    let (p2p_src_pda, mut p2p_src, _) = create_basic_asset(&mollusk, 812, ALICE, 0);
    let (p2p_dst_pda, p2p_dst, _) = create_basic_asset(&mollusk, 813, BOB, 256);
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            p2p_src_pda,
            AUTHORITY,
            PAYER,
            "inv:gem",
            Some(AttrArg::Item(ItemStack {
                item_id: 88,
                qty: 1,
                durability: 100,
                level: 1,
            })),
            None,
        ),
        &[
            (p2p_src_pda, p2p_src),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    p2p_src = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    let p2p_src_len_before = p2p_src.data.len();
    let p2p_src_lamports_before = p2p_src.lamports;
    let bob_start = 10_000_000u64;
    let res = mollusk.process_and_validate_instruction(
        &ix_transfer_item(
            p2p_src_pda,
            p2p_dst_pda,
            ALICE,
            BOB,
            BOB,
            "inv:gem",
            1,
            None,
            None,
        ),
        &[
            (p2p_src_pda, p2p_src),
            (p2p_dst_pda, p2p_dst),
            (ALICE, system_account(1_000_000)),
            (BOB, system_account(bob_start)),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let p2p_src_after = &res.resulting_accounts[0].1;
    let bob_after = &res.resulting_accounts[3].1;
    assert!(p2p_src_after.data.len() < p2p_src_len_before);
    assert_eq!(
        p2p_src_after.lamports, p2p_src_lamports_before,
        "third-party P2P payer must NOT siphon src surplus lamports"
    );
    assert_eq!(bob_after.lamports, bob_start);

    // 4. Third-party `AppData.authority` shrinking payload to `&[]` keeps surplus lamports on `Asset`.
    let (app_pda, mut app_acc, _) = create_basic_asset(&mollusk, 820, ALICE, 0);
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            app_pda,
            AUTHORITY,
            PAYER,
            100,
            PluginArg::AppData {
                authority: APP_AUTH,
                schema_id: 1,
                payload: &[0x77u8; 512],
            },
        ),
        &[
            (app_pda, app_acc),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    app_acc = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    let app_len_before = app_acc.data.len();
    let app_lamports_before = app_acc.lamports;
    let app_auth_start = 10_000_000u64;
    let res = mollusk.process_and_validate_instruction(
        &ix_edit_write_app_data(app_pda, APP_AUTH, APP_AUTH, 100, &[]),
        &[
            (app_pda, app_acc),
            (APP_AUTH, system_account(app_auth_start)),
            sys.clone(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    let app_acc_after = &res.resulting_accounts[0].1;
    let app_auth_after = &res.resulting_accounts[1].1;
    assert!(app_acc_after.data.len() < app_len_before);
    assert_eq!(
        app_acc_after.lamports, app_lamports_before,
        "AppData shrink must keep surplus lamports on Asset (RefundPolicy::Keep)"
    );
    assert_eq!(app_auth_after.lamports, app_auth_start);

    // 5. Same-size `SetAttribute` & `SetPlugin` overwrites run with 0 inner instructions (`Grow::None`),
    //    and `UpdateMetadata` preserves remaining pre-allocated `spare_bytes`.
    let (tight_pda, mut tight, _) = create_basic_asset(&mollusk, 830, ALICE, 512);
    let res = mollusk.process_and_validate_instruction(
        &ix_update_metadata(
            tight_pda,
            AUTHORITY,
            PAYER,
            Some("Hero2"),
            None,
            TagArg::None,
        ),
        &[
            (tight_pda, tight),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    tight = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    assert!(
        tight.data.len() > read_used_len(&tight) as usize,
        "non-shrinking UpdateMetadata must preserve pre-allocated spare_bytes"
    );

    // Trim `tight` to 0 spare bytes by inserting & removing a temporary attribute.
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            tight_pda,
            AUTHORITY,
            PAYER,
            "xp",
            Some(AttrArg::Uint(100)),
            None,
        ),
        &[
            (tight_pda, tight),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    tight = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            tight_pda,
            AUTHORITY,
            PAYER,
            PluginId::ROYALTIES.0,
            PluginArg::Royalties {
                basis_points: 500,
                creators: &[(CREATOR_A, 100)],
            },
        ),
        &[
            (tight_pda, tight),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    tight = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            tight_pda,
            AUTHORITY,
            PAYER,
            "tmp",
            Some(AttrArg::Bool(true)),
            None,
        ),
        &[
            (tight_pda, tight),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    tight = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(tight_pda, AUTHORITY, PAYER, "tmp", None, None),
        &[
            (tight_pda, tight),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    tight = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    assert_eq!(
        tight.data.len(),
        read_used_len(&tight) as usize,
        "expected 0 spare bytes"
    );

    // Same-size SetAttribute overwrite on 0-spare asset -> 0 inner instructions!
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            tight_pda,
            AUTHORITY,
            PAYER,
            "xp",
            Some(AttrArg::Uint(200)),
            None,
        ),
        &[
            (tight_pda, tight),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    tight = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    // Same-size SetPlugin overwrite on 0-spare asset -> 0 inner instructions!
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            tight_pda,
            AUTHORITY,
            PAYER,
            PluginId::ROYALTIES.0,
            PluginArg::Royalties {
                basis_points: 750,
                creators: &[(CREATOR_B, 100)],
            },
        ),
        &[
            (tight_pda, tight),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    let _ = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();

    // 6. `WriteAppData` crossing the `32,767 B` narrow-to-wide chunk threshold on a `0`-spare asset.
    let (wide_pda, mut wide, _) = create_basic_asset(&mollusk, 840, ALICE, 0);
    // 5 x 6,500 B AppData slots puts the single plugins chunk right under 32,767 B (~32,715 B).
    let base_chunk = vec![0x33u8; 6_500];
    for slot in 100..105u16 {
        let res = mollusk.process_and_validate_instruction(
            &ix_set_plugin(
                wide_pda,
                AUTHORITY,
                PAYER,
                slot,
                PluginArg::AppData {
                    authority: APP_AUTH,
                    schema_id: slot,
                    payload: &base_chunk,
                },
            ),
            &[
                (wide_pda, wide),
                (AUTHORITY, system_account(1_000_000)),
                (PAYER, payer),
                sys.clone(),
            ],
            &[Check::success()],
        );
        wide = res.resulting_accounts[0].1.clone();
        payer = res.resulting_accounts[2].1.clone();
    }
    // Trim `wide` to exact 0 spare bytes by shrinking slot 104 by 1 byte (`6,500 -> 6,499`).
    let res = mollusk.process_and_validate_instruction(
        &ix_edit_write_app_data(wide_pda, APP_AUTH, PAYER, 104, &base_chunk[..6_499]),
        &[
            (wide_pda, wide),
            (APP_AUTH, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    wide = res.resulting_accounts[0].1.clone();
    payer = res.resulting_accounts[2].1.clone();
    assert_eq!(
        wide.data.len(),
        read_used_len(&wide) as usize,
        "wide asset must start with 0 spare bytes before crossing 32,767 B"
    );

    // Grow slot 104 from 6,499 B -> 7,000 B (+501 B), crossing 32,767 B narrow-to-wide chunk boundary!
    let grown_chunk = vec![0x55u8; 7_000];
    let res = mollusk.process_and_validate_instruction(
        &ix_edit_write_app_data(wide_pda, APP_AUTH, PAYER, 104, &grown_chunk),
        &[
            (wide_pda, wide),
            (APP_AUTH, system_account(1_000_000)),
            (PAYER, payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let wide_after = &res.resulting_accounts[0].1;
    assert!(wide_after.data.len() > 33_000);
    assert!(Asset::verify(&wide_after.data).is_ok());

    // 7. Removing a missing attribute on a prepaid asset (`spare_bytes = 512`) preserves `data_len` & `lamports`.
    let (prepaid_pda, prepaid, prepaid_payer) = create_basic_asset(&mollusk, 850, ALICE, 512);
    let prepaid_len = prepaid.data.len();
    let prepaid_lamports = prepaid.lamports;
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(prepaid_pda, AUTHORITY, PAYER, "does_not_exist", None, None),
        &[
            (prepaid_pda, prepaid),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, prepaid_payer),
            sys.clone(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    let prepaid_after = &res.resulting_accounts[0].1;
    assert_eq!(prepaid_after.data.len(), prepaid_len);
    assert_eq!(prepaid_after.lamports, prepaid_lamports);

    // 8. Swapping `name` (0 -> 64 B) and `uri` (64 B -> 0) on a 0-spare asset runs with 0 extra growth.
    let (swap_pda, _) = asset_pda(&AUTHORITY, 851);
    let s64 = "x".repeat(64);
    let res = mollusk.process_and_validate_instruction(
        &ix_create_asset(swap_pda, AUTHORITY, PAYER, 851, ALICE, None, "", &s64, 0),
        &[
            (swap_pda, Account::default()),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, system_account(10_000_000)),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let swap_acc = res.resulting_accounts[0].1.clone();
    let swap_payer = res.resulting_accounts[2].1.clone();
    let swap_len = swap_acc.data.len();
    let swap_lamports = swap_acc.lamports;
    assert_eq!(swap_len, read_used_len(&swap_acc) as usize);

    let res = mollusk.process_and_validate_instruction(
        &ix_update_metadata(
            swap_pda,
            AUTHORITY,
            PAYER,
            Some(&s64),
            Some(""),
            TagArg::None,
        ),
        &[
            (swap_pda, swap_acc),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, swap_payer),
            sys.clone(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    let swap_after = &res.resulting_accounts[0].1;
    assert_eq!(swap_after.data.len(), swap_len);
    assert_eq!(swap_after.lamports, swap_lamports);
    Asset::verify(&swap_after.data).unwrap();
    let swap_view = Asset::open(&swap_after.data).unwrap();
    assert_eq!(swap_view.name().unwrap(), s64);
    assert_eq!(swap_view.uri().unwrap(), "");

    // 9. Owner farming third-party AppData `Keep` rent via FreezeDelegate install+remove is blocked!
    let (farm_pda, mut farm, mut farm_payer) = create_basic_asset(&mollusk, 860, ALICE, 0);
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            farm_pda,
            AUTHORITY,
            PAYER,
            100,
            PluginArg::AppData {
                authority: APP_AUTH,
                schema_id: 1,
                payload: &[0x99u8; 512],
            },
        ),
        &[
            (farm_pda, farm),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, farm_payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    farm = res.resulting_accounts[0].1.clone();
    farm_payer = res.resulting_accounts[2].1.clone();

    // APP_AUTH shrinks payload -> leaves surplus lamports on `farm`.
    let res = mollusk.process_and_validate_instruction(
        &ix_edit_write_app_data(farm_pda, APP_AUTH, APP_AUTH, 100, &[]),
        &[
            (farm_pda, farm),
            (APP_AUTH, system_account(1_000_000)),
            sys.clone(),
        ],
        &[Check::success()],
    );
    farm = res.resulting_accounts[0].1.clone();
    let kept_lamports = farm.lamports;

    // Owner tries [SetPlugin(FREEZE_DELEGATE, install), SetPlugin(FREEZE_DELEGATE, remove)] to sweep rent.
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            farm_pda,
            ALICE,
            ALICE,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::FreezeDelegate {
                delegate: DELEGATE,
                frozen: false,
                permanent: false,
            },
        ),
        &[
            (farm_pda, farm),
            (ALICE, system_account(10_000_000)),
            sys.clone(),
        ],
        &[Check::success()],
    );
    farm = res.resulting_accounts[0].1.clone();
    let alice_after_install = res.resulting_accounts[1].1.clone();
    assert!(farm.lamports >= kept_lamports);

    let lamports_before_remove = farm.lamports;
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            farm_pda,
            ALICE,
            ALICE,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::Remove,
        ),
        &[(farm_pda, farm), (ALICE, alice_after_install), sys.clone()],
        &[Check::success()],
    );
    farm = res.resulting_accounts[0].1.clone();
    assert_eq!(
        farm.lamports, lamports_before_remove,
        "owner must NOT siphon third-party AppData Keep rent while AppData is installed"
    );

    // Once update_authority removes the last AppData plugin, surplus rent IS refunded to AUTHORITY.
    let auth_start = 1_000_000u64;
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(farm_pda, AUTHORITY, AUTHORITY, 100, PluginArg::Remove),
        &[
            (farm_pda, farm),
            (AUTHORITY, system_account(auth_start)),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let farm_after_last_app = &res.resulting_accounts[0].1;
    let auth_after_last_app = &res.resulting_accounts[1].1;
    assert!(farm_after_last_app.lamports < lamports_before_remove);
    assert!(auth_after_last_app.lamports > auth_start);

    // 10. `CloseAsset` on an unfrozen `FreezeDelegate { permanent: true }` asset is rejected!
    let (perm_pda, perm_acc, perm_payer) = create_basic_asset(&mollusk, 861, ALICE, 128);
    let res = mollusk.process_and_validate_instruction(
        &ix_set_plugin(
            perm_pda,
            ALICE,
            PAYER,
            PluginId::FREEZE_DELEGATE.0,
            PluginArg::FreezeDelegate {
                delegate: DELEGATE,
                frozen: false,
                permanent: true,
            },
        ),
        &[
            (perm_pda, perm_acc),
            (ALICE, system_account(1_000_000)),
            (PAYER, perm_payer),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let perm_acc = res.resulting_accounts[0].1.clone();
    assert!(!Asset::open(&perm_acc.data).unwrap().frozen().unwrap());
    assert_rejected_custom(
        &mollusk,
        &ix_close_asset(perm_pda, ALICE, PAYER),
        &[
            (perm_pda, perm_acc),
            (ALICE, system_account(1_000_000)),
            (PAYER, system_account(1_000_000)),
        ],
        PluginAssetError::FreezePluginLocked as u32,
        0,
    );

    // 11. `0`-spare growing `SetAttribute` trims back to exact `used_len`, while
    //     `256`-spare `SetAttribute` preserves spare capacity with `0` CPIs.
    let (zero_pda, zero_acc, _) = create_basic_asset(&mollusk, 862, ALICE, 0);
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            zero_pda,
            AUTHORITY,
            AUTHORITY,
            "class",
            Some(AttrArg::Text("Rogue")),
            None,
        ),
        &[
            (zero_pda, zero_acc),
            (AUTHORITY, system_account(10_000_000)),
            sys.clone(),
        ],
        &[Check::success()],
    );
    let zero_after = &res.resulting_accounts[0].1;
    assert_eq!(
        zero_after.data.len(),
        read_used_len(zero_after) as usize,
        "0-spare growing SetAttribute must trim +74 B headroom slack back to exact used_len"
    );

    let (spare_pda, spare_acc, _) = create_basic_asset(&mollusk, 863, ALICE, 256);
    let spare_len_before = spare_acc.data.len();
    let res = mollusk.process_and_validate_instruction(
        &ix_set_attribute(
            spare_pda,
            AUTHORITY,
            AUTHORITY,
            "class",
            Some(AttrArg::Text("Rogue")),
            None,
        ),
        &[
            (spare_pda, spare_acc),
            (AUTHORITY, system_account(10_000_000)),
            sys,
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    let spare_after = &res.resulting_accounts[0].1;
    assert_eq!(
        spare_after.data.len(),
        spare_len_before,
        "256-spare SetAttribute must preserve remaining spare capacity with 0 CPIs"
    );
    assert!(spare_after.data.len() > read_used_len(spare_after) as usize);
    let _ = farm_payer;
}

/// Verification: `test_support::Harness` passes all probes (including spare-hit
/// fake `system_program` / unsigned payer checks) on `07-plugin-asset`.
#[test]
fn harness_audit_create_and_set_attribute_passes() {
    use test_support::{Harness, Hint, SchemaSpec};

    let mut h = Harness::new(
        PROGRAM,
        "blubber_example_plugin_asset",
        &[SchemaSpec::of::<Asset>()],
    );
    let (asset_key, _) = asset_pda(&AUTHORITY, 77);
    h.fund(AUTHORITY, 10_000_000);
    h.fund(PAYER, 100_000_000);

    h.audit_with(
        &ix_create_asset(
            asset_key,
            AUTHORITY,
            PAYER,
            77,
            ALICE,
            None,
            "Sword",
            "https://a",
            0,
        ),
        &[
            Hint::Pda(0, &[ASSET_SEED, AUTHORITY.as_ref(), &77u64.to_le_bytes()]),
            Hint::AnySigner(2),
            Hint::AllowAlias(1, 2),
        ],
    );

    h.audit_with(
        &ix_update_metadata(
            asset_key,
            AUTHORITY,
            PAYER,
            Some("Excalibur"),
            None,
            TagArg::None,
        ),
        &[Hint::AnySigner(2), Hint::AllowAlias(1, 2)],
    );
}
