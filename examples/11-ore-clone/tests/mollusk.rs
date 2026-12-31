//! Mollusk SBF lifecycle, exploit matrix, and CU benchmark suite for `11-ore-clone`.
//!
//! Run with:
//! `SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-ore-clone --features sbf-tests -- --nocapture`

#![forbid(unsafe_code)]

use blubber::{Account as BlubberAccount, ErrorKind, Schema};

fn open_verified<A: BlubberAccount>(bytes: &[u8]) -> blubber::Result<A::Ref<'_>> {
    A::verify(bytes)?;
    A::open(bytes)
}
use blubber_example_ore_clone::entropy;
use blubber_example_ore_clone::logic::{
    DEFAULT_SOLO_MASK, MAX_ARCHIVE_RETENTION, ONE_ORE, TOKEN_DECIMALS,
};
use blubber_example_ore_clone::{
    AutomationParamsInit, AutomationStrategy, BetKey, ClaimOreMode, DeployModeInit,
    InitializeParamsInit, MinerAccount, OreError, OreIx, OreIxInit, Protocol, ResetParamsInit,
    RoundArchive, RoundId, StakeAction, ARCHIVE_SEED, FLAG_FALLBACK_ENTROPY, FLAG_MOTHERLODE,
    FLAG_SOLO, MINER_SEED, PROTOCOL_SEED, SOL_VAULT_SEED,
};
use mollusk_svm::result::Check;
use mollusk_svm::Mollusk;
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;
use test_support::bench::CuTable;
use test_support::spl::{
    ata_program_id, derive_ata_address, mollusk_with_spl, spl_mint_account, spl_token_account,
    token_balance, token_program_id,
};
use test_support::{
    assert_rejected_atomically, assert_rejected_custom, rent_exempt_minimum, set_clock,
    system_account, to_blubber_addr,
};

const PROGRAM_ID: Pubkey = Pubkey::new_from_array([0x11; 32]);
const PROGRAM_NAME: &str = "blubber_example_ore_clone";

fn pda(seeds: &[&[u8]]) -> Pubkey {
    Pubkey::find_program_address(seeds, &PROGRAM_ID).0
}

fn mine_seed(
    round_id: u64,
    slot: u64,
    round_total_sol: u64,
    want_square: u8,
    want_motherlode: bool,
) -> [u8; 32] {
    let mut seed = [0u8; 32];
    for i in 1u32..2_000_000 {
        seed[0..4].copy_from_slice(&i.to_le_bytes());
        let d = entropy::derive_round_entropy(&seed, round_id, slot, round_total_sol);
        let (sq, ml, _) = entropy::sample_round_outcomes(&d, 0, 625);
        if sq == want_square && ml == want_motherlode {
            return seed;
        }
    }
    panic!("failed to mine deterministic seed");
}

#[allow(clippy::too_many_arguments)]
fn ix_init(
    protocol: Pubkey,
    archive: Pubkey,
    sol_vault: Pubkey,
    ore_vault: Pubkey,
    ore_mint: Pubkey,
    admin: Pubkey,
    fee_recipient: Pubkey,
    entropy_auth: Pubkey,
    round_duration_slots: u64,
    entropy_grace_slots: u64,
    archive_retention: u32,
    solo_mask: u32,
    commit: [u8; 32],
) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::Initialize(InitializeParamsInit {
        fee_recipient: to_blubber_addr(fee_recipient),
        entropy_authority: to_blubber_addr(entropy_auth),
        round_duration_slots,
        entropy_grace_slots,
        archive_retention,
        solo_mask,
        entropy_commit: commit,
    }))
    .unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(protocol, false),
            AccountMeta::new(archive, false),
            AccountMeta::new(sol_vault, false),
            AccountMeta::new(ore_vault, false),
            AccountMeta::new_readonly(ore_mint, false),
            AccountMeta::new_readonly(admin, true),
            AccountMeta::new(admin, true),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
            AccountMeta::new_readonly(ata_program_id(), false),
        ],
    )
}

fn ix_create_miner(miner: Pubkey, authority: Pubkey) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::CreateMiner).unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(miner, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
    )
}

fn ix_deploy_manual(
    protocol: Pubkey,
    sol_vault: Pubkey,
    miner: Pubkey,
    authority: Pubkey,
    amount_per_square: u64,
    square_mask: u32,
) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::Deploy(DeployModeInit::Manual {
        amount_per_square,
        square_mask,
    }))
    .unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(protocol, false),
            AccountMeta::new(sol_vault, false),
            AccountMeta::new(miner, false),
            AccountMeta::new(authority, true),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
    )
}

fn ix_deploy_automated(
    protocol: Pubkey,
    sol_vault: Pubkey,
    miner: Pubkey,
    executor: Pubkey,
) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::Deploy(DeployModeInit::Automated)).unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(protocol, false),
            AccountMeta::new(sol_vault, false),
            AccountMeta::new(miner, false),
            AccountMeta::new(executor, true),
            AccountMeta::new(executor, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
    )
}

#[allow(clippy::too_many_arguments)]
fn ix_configure_automation(
    protocol: Pubkey,
    sol_vault: Pubkey,
    miner: Pubkey,
    authority: Pubkey,
    enabled: bool,
    executor: Pubkey,
    amount_per_square: u64,
    fee_per_deploy: u64,
    mask: u32,
    strategy: AutomationStrategy,
    reload: bool,
    deposit_sol: u64,
    withdraw_sol: u64,
) -> Instruction {
    let config = enabled.then(|| AutomationParamsInit {
        executor: to_blubber_addr(executor),
        amount_per_square,
        fee_per_deploy,
        mask,
        strategy,
        reload,
        deposit_sol,
        withdraw_sol,
    });
    let data = OreIx::encode_vec(&OreIxInit::ConfigureAutomation { config }).unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(protocol, false),
            AccountMeta::new(sol_vault, false),
            AccountMeta::new(miner, false),
            AccountMeta::new(authority, true),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
    )
}

#[allow(clippy::too_many_arguments)]
fn ix_reset(
    protocol: Pubkey,
    archive: Pubkey,
    ore_vault: Pubkey,
    ore_mint: Pubkey,
    caller: Pubkey,
    use_fallback: bool,
    reveal_seed: [u8; 32],
    next_commit: [u8; 32],
) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::Reset(ResetParamsInit {
        use_fallback,
        reveal_seed,
        next_commit,
    }))
    .unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(protocol, false),
            AccountMeta::new(archive, false),
            AccountMeta::new(ore_vault, false),
            AccountMeta::new(ore_mint, false),
            AccountMeta::new_readonly(caller, true),
            AccountMeta::new(caller, true),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
    )
}

fn ix_checkpoint(
    protocol: Pubkey,
    archive: Pubkey,
    miner: Pubkey,
    authority: Pubkey,
    max_bets: u8,
) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::Checkpoint { max_bets }).unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(protocol, false),
            AccountMeta::new_readonly(archive, false),
            AccountMeta::new(miner, false),
            AccountMeta::new(authority, false),
        ],
    )
}

fn ix_claim_sol(
    protocol: Pubkey,
    sol_vault: Pubkey,
    miner: Pubkey,
    authority: Pubkey,
    amount: u64,
) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::ClaimSol { amount }).unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(protocol, false),
            AccountMeta::new(sol_vault, false),
            AccountMeta::new(miner, false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
    )
}

fn ix_claim_ore(
    protocol: Pubkey,
    ore_vault: Pubkey,
    miner: Pubkey,
    authority: Pubkey,
    miner_ore_ata: Pubkey,
    mode: ClaimOreMode,
) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::ClaimOre { mode }).unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(protocol, false),
            AccountMeta::new(ore_vault, false),
            AccountMeta::new(miner, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(miner_ore_ata, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
    )
}

fn ix_manage_stake(
    protocol: Pubkey,
    ore_vault: Pubkey,
    miner: Pubkey,
    authority: Pubkey,
    miner_ore_ata: Pubkey,
    action: StakeAction,
    amount: u64,
) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::ManageStake { action, amount }).unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(protocol, false),
            AccountMeta::new(ore_vault, false),
            AccountMeta::new(miner, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(miner_ore_ata, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
    )
}

#[allow(clippy::too_many_arguments)]
fn ix_bury(
    protocol: Pubkey,
    sol_vault: Pubkey,
    ore_vault: Pubkey,
    ore_mint: Pubkey,
    admin: Pubkey,
    admin_ore_ata: Pubkey,
    fee_recipient: Pubkey,
    sol_spent: u64,
    ore_bought: u64,
    sweep_admin_fees: bool,
) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::Bury {
        sol_spent,
        ore_bought,
        sweep_admin_fees,
    })
    .unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(protocol, false),
            AccountMeta::new(sol_vault, false),
            AccountMeta::new(ore_vault, false),
            AccountMeta::new(ore_mint, false),
            AccountMeta::new(admin, true),
            AccountMeta::new(admin_ore_ata, false),
            AccountMeta::new(fee_recipient, false),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
    )
}

fn ix_close_miner(miner: Pubkey, authority: Pubkey, destination: Pubkey) -> Instruction {
    let data = OreIx::encode_vec(&OreIxInit::CloseMiner).unwrap();
    Instruction::new_with_bytes(
        PROGRAM_ID,
        &data,
        vec![
            AccountMeta::new(miner, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(destination, false),
        ],
    )
}

struct Env {
    mollusk: Mollusk,
    protocol: Pubkey,
    archive: Pubkey,
    sol_vault: Pubkey,
    ore_mint: Pubkey,
    ore_vault: Pubkey,
    admin: Pubkey,
    fee_recipient: Pubkey,
    entropy_auth: Pubkey,
    alice: Pubkey,
    bob: Pubkey,
    executor: Pubkey,
    alice_miner: Pubkey,
    bob_miner: Pubkey,
    alice_ore_ata: Pubkey,
    bob_ore_ata: Pubkey,
    admin_ore_ata: Pubkey,
    accounts: std::collections::HashMap<Pubkey, Account>,
}

impl Env {
    fn new(archive_retention: u32, commit: [u8; 32]) -> (Self, u64) {
        let mollusk = mollusk_with_spl(&PROGRAM_ID, PROGRAM_NAME, 1_700_000_000, 100);
        let protocol = pda(&[PROTOCOL_SEED]);
        let archive = pda(&[ARCHIVE_SEED]);
        let sol_vault = pda(&[SOL_VAULT_SEED]);
        let ore_mint = Pubkey::new_unique();
        let ore_vault = derive_ata_address(&protocol, &ore_mint);
        let admin = Pubkey::new_unique();
        let fee_recipient = Pubkey::new_unique();
        let entropy_auth = Pubkey::new_unique();
        let alice = Pubkey::new_unique();
        let bob = Pubkey::new_unique();
        let executor = Pubkey::new_unique();
        let alice_miner = pda(&[MINER_SEED, alice.as_ref()]);
        let bob_miner = pda(&[MINER_SEED, bob.as_ref()]);
        let alice_ore_ata = derive_ata_address(&alice, &ore_mint);
        let bob_ore_ata = derive_ata_address(&bob, &ore_mint);
        let admin_ore_ata = derive_ata_address(&admin, &ore_mint);

        let mut accounts = std::collections::HashMap::new();
        accounts.insert(protocol, system_account(0));
        accounts.insert(archive, system_account(0));
        accounts.insert(sol_vault, system_account(0));
        accounts.insert(ore_vault, system_account(0));
        accounts.insert(ore_mint, spl_mint_account(&protocol, 0, TOKEN_DECIMALS));
        accounts.insert(admin, system_account(50_000_000_000));
        accounts.insert(fee_recipient, system_account(10_000_000));
        accounts.insert(entropy_auth, system_account(50_000_000_000));
        accounts.insert(alice, system_account(50_000_000_000));
        accounts.insert(bob, system_account(50_000_000_000));
        accounts.insert(executor, system_account(50_000_000_000));
        accounts.insert(alice_miner, system_account(0));
        accounts.insert(bob_miner, system_account(0));
        accounts.insert(alice_ore_ata, spl_token_account(&ore_mint, &alice, 0));
        accounts.insert(bob_ore_ata, spl_token_account(&ore_mint, &bob, 0));
        accounts.insert(
            admin_ore_ata,
            spl_token_account(&ore_mint, &admin, 10 * ONE_ORE),
        );
        accounts.insert(
            SYSTEM,
            mollusk_svm::program::keyed_account_for_system_program().1,
        );
        accounts.insert(
            token_program_id(),
            mollusk_svm_programs_token::token::keyed_account().1,
        );
        accounts.insert(
            ata_program_id(),
            mollusk_svm_programs_token::associated_token::keyed_account().1,
        );

        let mut env = Self {
            mollusk,
            protocol,
            archive,
            sol_vault,
            ore_mint,
            ore_vault,
            admin,
            fee_recipient,
            entropy_auth,
            alice,
            bob,
            executor,
            alice_miner,
            bob_miner,
            alice_ore_ata,
            bob_ore_ata,
            admin_ore_ata,
            accounts,
        };

        let init_cu = env.run_ok(&ix_init(
            protocol,
            archive,
            sol_vault,
            ore_vault,
            ore_mint,
            admin,
            fee_recipient,
            entropy_auth,
            10,
            5,
            archive_retention,
            DEFAULT_SOLO_MASK,
            commit,
        ));
        (env, init_cu)
    }

    fn slice_for(&self, ix: &Instruction) -> Vec<(Pubkey, Account)> {
        let mut seen = Vec::new();
        let mut out = Vec::new();
        for meta in &ix.accounts {
            if !seen.contains(&meta.pubkey) {
                seen.push(meta.pubkey);
                out.push((
                    meta.pubkey,
                    self.accounts
                        .get(&meta.pubkey)
                        .cloned()
                        .unwrap_or_else(|| system_account(0)),
                ));
            }
        }
        out
    }

    fn run_ok(&mut self, ix: &Instruction) -> u64 {
        let slice = self.slice_for(ix);
        let res = self
            .mollusk
            .process_and_validate_instruction(ix, &slice, &[Check::success()]);
        for (pk, acc) in res.resulting_accounts {
            self.accounts.insert(pk, acc);
        }
        res.compute_units_consumed
    }

    fn assert_custom_err(&self, ix: &Instruction, code: u32) {
        let slice = self.slice_for(ix);
        assert_rejected_custom(&self.mollusk, ix, &slice, code, 0);
    }

    fn assert_blubber_err(&self, ix: &Instruction, kind: ErrorKind) {
        let slice = self.slice_for(ix);
        assert_rejected_atomically(
            &self.mollusk,
            ix,
            &slice,
            blubber::Error::from(kind).into(),
            0,
        );
    }

    fn acc(&self, pk: &Pubkey) -> &Account {
        self.accounts.get(pk).expect("account exists in env")
    }
}

#[test]
fn full_lifecycle_and_sbf_v3_cu_benchmarks() {
    let seed1 = mine_seed(1, 110, 396_000, 0, false); // Split tile 0
    let seed2 = mine_seed(2, 120, 297_000, 1, true); // Solo tile 1 + Motherlode
    let seed3 = [3u8; 32];

    let (mut env, init_cu) = Env::new(4, entropy::sha256_hash(&seed1));
    assert_eq!(env.acc(&env.protocol).data.len(), 890);

    let create_miner_cu = env.run_ok(&ix_create_miner(env.alice_miner, env.alice));
    env.run_ok(&ix_create_miner(env.bob_miner, env.bob));
    assert_eq!(env.acc(&env.alice_miner).data.len(), 142);

    // Round 1: Alice deploys 2 squares, Bob deploys 2 squares.
    let deploy_2sq_cu = env.run_ok(&ix_deploy_manual(
        env.protocol,
        env.sol_vault,
        env.alice_miner,
        env.alice,
        100_000,
        (1 << 0) | (1 << 1),
    ));
    set_clock(&mut env.mollusk, 1_700_000_002, 105);
    env.run_ok(&ix_deploy_manual(
        env.protocol,
        env.sol_vault,
        env.bob_miner,
        env.bob,
        100_000,
        (1 << 0) | (1 << 2),
    ));

    set_clock(&mut env.mollusk, 1_700_000_005, 110);
    let reset_r1_cu = env.run_ok(&ix_reset(
        env.protocol,
        env.archive,
        env.ore_vault,
        env.ore_mint,
        env.entropy_auth,
        false,
        seed1,
        entropy::sha256_hash(&seed2),
    ));

    // Round 2 without checkpointing Round 1!
    env.run_ok(&ix_deploy_manual(
        env.protocol,
        env.sol_vault,
        env.alice_miner,
        env.alice,
        100_000,
        (1 << 1) | (1 << 3),
    ));
    env.run_ok(&ix_deploy_manual(
        env.protocol,
        env.sol_vault,
        env.bob_miner,
        env.bob,
        100_000,
        1 << 1,
    ));

    set_clock(&mut env.mollusk, 1_700_000_010, 120);
    let reset_r2_cu = env.run_ok(&ix_reset(
        env.protocol,
        env.archive,
        env.ore_vault,
        env.ore_mint,
        env.entropy_auth,
        false,
        seed2,
        entropy::sha256_hash(&seed3),
    ));
    {
        let a = open_verified::<RoundArchive>(&env.acc(&env.archive).data).unwrap();
        let r2 = a.rounds().unwrap().get(&RoundId(2)).unwrap().unwrap();
        assert_eq!(r2.winning_square, 1);
        assert_ne!(r2.flags & FLAG_SOLO, 0);
        assert_ne!(r2.flags & FLAG_MOTHERLODE, 0);
        assert_eq!(r2.motherlode_reward, 2 * (ONE_ORE / 5));
    }

    // Permissionless Checkpoint across both rounds + rent refund.
    let alice_lamports_before = env.acc(&env.alice).lamports;
    let checkpoint_cu = env.run_ok(&ix_checkpoint(
        env.protocol,
        env.archive,
        env.alice_miner,
        env.alice,
        32,
    ));
    assert_eq!(env.acc(&env.alice_miner).data.len(), 142);
    assert!(env.acc(&env.alice).lamports > alice_lamports_before);
    env.run_ok(&ix_checkpoint(
        env.protocol,
        env.archive,
        env.bob_miner,
        env.bob,
        32,
    ));

    // Automation enable + auto-reload Deploy(Automated) (zero executor rent drain) + disable & trim.
    let config_auto_cu = env.run_ok(&ix_configure_automation(
        env.protocol,
        env.sol_vault,
        env.alice_miner,
        env.alice,
        true,
        env.executor,
        100_000,
        2_000,
        (1 << 4) | (1 << 5),
        AutomationStrategy::Preferred,
        true,
        500_000,
        0,
    ));
    let exec_before = env.acc(&env.executor).lamports;
    let deploy_auto_cu = env.run_ok(&ix_deploy_automated(
        env.protocol,
        env.sol_vault,
        env.alice_miner,
        env.executor,
    ));
    // Executor pays ZERO rent out of pocket and receives exact +2_000 lamports tip!
    assert_eq!(env.acc(&env.executor).lamports, exec_before + 2_000);
    // SolVault stays solvent to the exact lamport after Payer::Pda MinerAccount growth!
    {
        let p = open_verified::<Protocol>(&env.acc(&env.protocol).data).unwrap();
        let ledger_sum = p.round_total_sol()
            + p.total_claimable_sol()
            + p.vaulted_sol()
            + p.total_automation_sol()
            + p.admin_fees_sol();
        assert_eq!(
            env.acc(&env.sol_vault).lamports,
            rent_exempt_minimum(&env.mollusk, 0) + ledger_sum
        );
    }
    env.run_ok(&ix_configure_automation(
        env.protocol,
        env.sol_vault,
        env.alice_miner,
        env.alice,
        false,
        Pubkey::default(),
        0,
        0,
        0,
        AutomationStrategy::Preferred,
        false,
        0,
        0,
    ));

    // ClaimSol(0) claims full rewards_sol for Bob.
    let claim_sol_cu = env.run_ok(&ix_claim_sol(
        env.protocol,
        env.sol_vault,
        env.bob_miner,
        env.bob,
        0,
    ));
    assert_eq!(
        open_verified::<MinerAccount>(&env.acc(&env.bob_miner).data)
            .unwrap()
            .rewards_sol(),
        0
    );

    // ClaimOre: Alice pays 10% refining tax -> Bob receives refined_ore -> Bob claims as last claimer.
    let alice_ore_before = open_verified::<MinerAccount>(&env.acc(&env.alice_miner).data)
        .unwrap()
        .rewards_ore();
    let bob_ore_before = open_verified::<MinerAccount>(&env.acc(&env.bob_miner).data)
        .unwrap()
        .rewards_ore();
    let claim_ore_cu = env.run_ok(&ix_claim_ore(
        env.protocol,
        env.ore_vault,
        env.alice_miner,
        env.alice,
        env.alice_ore_ata,
        ClaimOreMode::All,
    ));
    assert_eq!(
        token_balance(env.acc(&env.alice_ore_ata)),
        alice_ore_before - alice_ore_before / 10
    );

    env.run_ok(&ix_claim_ore(
        env.protocol,
        env.ore_vault,
        env.bob_miner,
        env.bob,
        env.bob_ore_ata,
        ClaimOreMode::RefinedOnly, // 0% tax
    ));
    let bob_refined = token_balance(env.acc(&env.bob_ore_ata));
    assert!(bob_refined + 1 >= alice_ore_before / 10 && bob_refined <= alice_ore_before / 10);

    // Bob claims unrefined ORE as last claimer -> 10% tax routes to motherlode_ore!
    env.run_ok(&ix_claim_ore(
        env.protocol,
        env.ore_vault,
        env.bob_miner,
        env.bob,
        env.bob_ore_ata,
        ClaimOreMode::UnrefinedOnly,
    ));
    {
        let p = open_verified::<Protocol>(&env.acc(&env.protocol).data).unwrap();
        assert_eq!(p.total_unclaimed_ore(), 0);
        assert_eq!(p.motherlode_ore(), bob_ore_before / 10);
    }

    // Bury with total_staked == 0 burns 100% of ore_bought!
    let vaulted_half = open_verified::<Protocol>(&env.acc(&env.protocol).data)
        .unwrap()
        .vaulted_sol()
        / 2;
    env.run_ok(&ix_bury(
        env.protocol,
        env.sol_vault,
        env.ore_vault,
        env.ore_mint,
        env.admin,
        env.admin_ore_ata,
        env.fee_recipient,
        vaulted_half,
        500_000_000,
        false,
    ));
    {
        let p = open_verified::<Protocol>(&env.acc(&env.protocol).data).unwrap();
        assert_eq!(p.total_burned_ore(), 500_000_000);
        assert_eq!(p.total_stake_yield_ore(), 0);
    }

    // ManageStake (Deposit) -> Bury (90/10 + admin fee sweep) -> ClaimYield -> Withdraw!
    let stake_dep_cu = env.run_ok(&ix_manage_stake(
        env.protocol,
        env.ore_vault,
        env.alice_miner,
        env.alice,
        env.alice_ore_ata,
        StakeAction::Deposit,
        50_000_000_000,
    ));
    let vaulted_rem = open_verified::<Protocol>(&env.acc(&env.protocol).data)
        .unwrap()
        .vaulted_sol();
    let bury_cu = env.run_ok(&ix_bury(
        env.protocol,
        env.sol_vault,
        env.ore_vault,
        env.ore_mint,
        env.admin,
        env.admin_ore_ata,
        env.fee_recipient,
        vaulted_rem,
        1_000_000_000,
        true,
    ));
    let claim_yield_cu = env.run_ok(&ix_manage_stake(
        env.protocol,
        env.ore_vault,
        env.alice_miner,
        env.alice,
        env.alice_ore_ata,
        StakeAction::ClaimYield,
        0,
    ));
    env.run_ok(&ix_manage_stake(
        env.protocol,
        env.ore_vault,
        env.alice_miner,
        env.alice,
        env.alice_ore_ata,
        StakeAction::Withdraw,
        50_000_000_000,
    ));

    // Deploy 25-square full-board benchmark on Bob in Round 3.
    let deploy_25sq_cu = env.run_ok(&ix_deploy_manual(
        env.protocol,
        env.sol_vault,
        env.bob_miner,
        env.bob,
        10_000,
        0x01FF_FFFF,
    ));

    // Fallback grace-timeout Reset on Round 3 by Bob (permissionless).
    set_clock(&mut env.mollusk, 1_700_000_020, 135);
    let reset_fallback_cu = env.run_ok(&ix_reset(
        env.protocol,
        env.archive,
        env.ore_vault,
        env.ore_mint,
        env.bob,
        true,
        [0; 32],
        [0; 32],
    ));
    {
        let a = open_verified::<RoundArchive>(&env.acc(&env.archive).data).unwrap();
        let r3 = a.rounds().unwrap().get(&RoundId(3)).unwrap().unwrap();
        assert_ne!(r3.flags & FLAG_FALLBACK_ENTROPY, 0);
    }

    // Checkpoint Bob's 25 bets & drain all rewards -> CloseMiner.
    let checkpoint_25_cu = env.run_ok(&ix_checkpoint(
        env.protocol,
        env.archive,
        env.bob_miner,
        env.bob,
        32,
    ));
    let bob_view = open_verified::<MinerAccount>(&env.acc(&env.bob_miner).data).unwrap();
    let bob_rewards_sol = bob_view.rewards_sol();
    let bob_rewards_ore = bob_view.rewards_ore();
    if bob_rewards_sol > 0 {
        env.run_ok(&ix_claim_sol(
            env.protocol,
            env.sol_vault,
            env.bob_miner,
            env.bob,
            bob_rewards_sol,
        ));
    }
    if bob_rewards_ore > 0 {
        env.run_ok(&ix_claim_ore(
            env.protocol,
            env.ore_vault,
            env.bob_miner,
            env.bob,
            env.bob_ore_ata,
            ClaimOreMode::All,
        ));
    }
    let close_miner_cu = env.run_ok(&ix_close_miner(env.bob_miner, env.bob, env.bob));
    assert_eq!(env.acc(&env.bob_miner).lamports, 0);
    assert_eq!(env.acc(&env.bob_miner).owner, SYSTEM);
    assert!(env.acc(&env.bob_miner).data.is_empty());

    let mut table = CuTable::new("11-ore-clone SBF v3 Compute Units", &["Measured"]);
    table.row("Initialize", &[init_cu]);
    table.row("CreateMiner (142 B)", &[create_miner_cu]);
    table.row("Deploy (Manual, 2 squares)", &[deploy_2sq_cu]);
    table.row("Deploy (Manual, 25 squares)", &[deploy_25sq_cu]);
    table.row("ConfigureAutomation (enable)", &[config_auto_cu]);
    table.row("Deploy (Automated + reload)", &[deploy_auto_cu]);
    table.row("Reset (Split + MintTo)", &[reset_r1_cu]);
    table.row("Reset (Solo + Motherlode)", &[reset_r2_cu]);
    table.row("Reset (Grace fallback)", &[reset_fallback_cu]);
    table.row("Checkpoint (4 bets, 2 rounds)", &[checkpoint_cu]);
    table.row("Checkpoint (25 bets + trim)", &[checkpoint_25_cu]);
    table.row("ClaimSol", &[claim_sol_cu]);
    table.row("ClaimOre (10% refining tax)", &[claim_ore_cu]);
    table.row("ManageStake (Deposit)", &[stake_dep_cu]);
    table.row("Bury (90/10 + fee sweep)", &[bury_cu]);
    table.row("ManageStake (ClaimYield)", &[claim_yield_cu]);
    table.row("CloseMiner (tombstone)", &[close_miner_cu]);
    println!("{}", table.render_markdown());
}

#[test]
fn exploit_matrix_and_edge_cases() {
    let seed1 = [11u8; 32];
    let seed2 = [22u8; 32];
    let (mut env, _) = Env::new(2, entropy::sha256_hash(&seed1));
    env.run_ok(&ix_create_miner(env.alice_miner, env.alice));
    env.run_ok(&ix_create_miner(env.bob_miner, env.bob));

    // 1. Trailing instruction bytes rejected.
    let mut bad_ix = ix_create_miner(env.alice_miner, env.alice);
    bad_ix.data.push(0xAA);
    assert_rejected_atomically(
        &env.mollusk,
        &bad_ix,
        &env.slice_for(&bad_ix),
        blubber::pinocchio_sdk::error::ProgramError::InvalidInstructionData,
        0,
    );

    // 2. Duplicate square same round rejected atomically.
    env.run_ok(&ix_deploy_manual(
        env.protocol,
        env.sol_vault,
        env.alice_miner,
        env.alice,
        10_000,
        1 << 0,
    ));
    env.assert_custom_err(
        &ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.alice,
            10_000,
            (1 << 0) | (1 << 5),
        ),
        OreError::DuplicateSquare as u32,
    );

    // 3. Premature Reset before round_end_slot rejected.
    env.assert_custom_err(
        &ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            seed1,
            entropy::sha256_hash(&seed2),
        ),
        OreError::RoundNotEnded as u32,
    );

    // 4. Deploy after round_end_slot rejected.
    set_clock(&mut env.mollusk, 1_700_000_005, 110);
    env.assert_custom_err(
        &ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.bob_miner,
            env.bob,
            10_000,
            1 << 1,
        ),
        OreError::RoundEnded as u32,
    );

    // 5. Bad SHA-256 reveal seed rejected; unauthorized caller rejected; premature fallback rejected.
    env.assert_custom_err(
        &ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            [99u8; 32],
            entropy::sha256_hash(&seed2),
        ),
        OreError::InvalidEntropyReveal as u32,
    );
    env.assert_blubber_err(
        &ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.bob,
            false,
            seed1,
            entropy::sha256_hash(&seed2),
        ),
        ErrorKind::Unauthorized,
    );
    env.assert_custom_err(
        &ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.bob,
            true,
            [0; 32],
            [0; 32],
        ),
        OreError::GracePeriodNotElapsed as u32,
    );

    // Settle Round 1 legitimately.
    env.run_ok(&ix_reset(
        env.protocol,
        env.archive,
        env.ore_vault,
        env.ore_mint,
        env.entropy_auth,
        false,
        seed1,
        entropy::sha256_hash(&seed2),
    ));

    // 6. Empty-round archive eviction griefing test!
    //    `archive_retention = 2`. Run 5 empty (0-bet) rounds -> Round 1 MUST remain in RoundArchive!
    let mut cur_seed = seed2;
    for step in 0..5u64 {
        let next_seed = [30u8 + step as u8; 32];
        set_clock(
            &mut env.mollusk,
            1_700_000_010 + (step as i64) * 5,
            120 + step * 10,
        );
        env.run_ok(&ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            cur_seed,
            entropy::sha256_hash(&next_seed),
        ));
        cur_seed = next_seed;
    }
    {
        let a = open_verified::<RoundArchive>(&env.acc(&env.archive).data).unwrap();
        assert_eq!(a.rounds().unwrap().len().unwrap(), 1);
        assert!(a.rounds().unwrap().get(&RoundId(1)).unwrap().is_some());
    }

    // 7. Genuine eviction after 2 more NON-EMPTY rounds (retention = 2) -> Round 1 evicted ->
    //    Alice's Checkpoint cleanly forfeits expired Round 1 bet without bricking MinerAccount!
    for step in 0..2u64 {
        let next_seed = [50u8 + step as u8; 32];
        env.run_ok(&ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.bob_miner,
            env.bob,
            10_000,
            1 << 2,
        ));
        set_clock(
            &mut env.mollusk,
            1_700_000_100 + (step as i64) * 5,
            200 + step * 10,
        );
        env.run_ok(&ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            cur_seed,
            entropy::sha256_hash(&next_seed),
        ));
        cur_seed = next_seed;
    }
    {
        let a = open_verified::<RoundArchive>(&env.acc(&env.archive).data).unwrap();
        assert_eq!(a.rounds().unwrap().len().unwrap(), 2);
        assert!(a.rounds().unwrap().get(&RoundId(1)).unwrap().is_none());
    }

    // Close non-empty miner rejected while expired bet is still in pending_bets.
    env.assert_custom_err(
        &ix_close_miner(env.alice_miner, env.alice, env.alice),
        OreError::MinerNotEmpty as u32,
    );

    // Checkpoint cleanly removes expired Round 1 bet (0/0) -> Alice can now CloseMiner!
    env.run_ok(&ix_checkpoint(
        env.protocol,
        env.archive,
        env.alice_miner,
        env.alice,
        32,
    ));
    {
        let m = open_verified::<MinerAccount>(&env.acc(&env.alice_miner).data).unwrap();
        assert_eq!(m.pending_bets().unwrap().len().unwrap(), 0);
        assert_eq!(m.rewards_sol(), 0);
        assert_eq!(m.rewards_ore(), 0);
    }

    // 8. Unauthorized ConfigureAutomation / ClaimSol / ClaimOre / Bury / CloseMiner rejected.
    env.assert_blubber_err(
        &ix_configure_automation(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.bob,
            true,
            env.executor,
            10_000,
            0,
            1,
            AutomationStrategy::Preferred,
            false,
            10_000,
            0,
        ),
        ErrorKind::Unauthorized,
    );
    env.assert_blubber_err(
        &ix_claim_sol(env.protocol, env.sol_vault, env.alice_miner, env.bob, 1),
        ErrorKind::Unauthorized,
    );
    env.assert_blubber_err(
        &ix_claim_ore(
            env.protocol,
            env.ore_vault,
            env.alice_miner,
            env.bob,
            env.bob_ore_ata,
            ClaimOreMode::All,
        ),
        ErrorKind::Unauthorized,
    );
    env.assert_blubber_err(
        &ix_bury(
            env.protocol,
            env.sol_vault,
            env.ore_vault,
            env.ore_mint,
            env.bob,
            env.bob_ore_ata,
            env.fee_recipient,
            1,
            100,
            false,
        ),
        ErrorKind::Unauthorized,
    );
    env.assert_custom_err(
        &ix_bury(
            env.protocol,
            env.sol_vault,
            env.ore_vault,
            env.ore_mint,
            env.admin,
            env.admin_ore_ata,
            env.fee_recipient,
            u64::MAX,
            100,
            false,
        ),
        OreError::ExceedsVaultedSol as u32,
    );
    env.assert_blubber_err(
        &ix_close_miner(env.alice_miner, env.bob, env.bob),
        ErrorKind::Unauthorized,
    );

    // 9. CloseMiner drains 100% rent and hands account back to System Program;
    //    subsequent access on reclaimed account fails with InvalidAccountOwner,
    //    and a same-tx re-funded [0xFF; 8] tombstone owned by our program fails with Closed!
    env.run_ok(&ix_close_miner(env.alice_miner, env.alice, env.alice));
    assert_eq!(env.acc(&env.alice_miner).lamports, 0);
    assert_eq!(env.acc(&env.alice_miner).owner, SYSTEM);
    assert!(env.acc(&env.alice_miner).data.is_empty());

    // Re-funding the System-reclaimed account fails with InvalidAccountOwner.
    env.accounts.get_mut(&env.alice_miner).unwrap().lamports = 10_000_000;
    let close_ix = ix_close_miner(env.alice_miner, env.alice, env.alice);
    assert_rejected_atomically(
        &env.mollusk,
        &close_ix,
        &env.slice_for(&close_ix),
        blubber::pinocchio_sdk::error::ProgramError::InvalidAccountOwner,
        0,
    );

    // Same-tx tombstone revival attempt (still owned by PROGRAM_ID, [0xFF; 8] + FLAG_CLOSED) fails with Closed.
    let mut tombstone = vec![0u8; MinerAccount::MIN_ACCOUNT_LEN as usize];
    tombstone[0..8].copy_from_slice(&[0xFF; 8]);
    tombstone[12] = 1; // WIRE_VERSION
    tombstone[13] = 1; // FLAG_CLOSED
    let alice_acc = env.accounts.get_mut(&env.alice_miner).unwrap();
    alice_acc.owner = PROGRAM_ID;
    alice_acc.data = tombstone;
    env.assert_blubber_err(&close_ix, ErrorKind::Closed);
}

#[test]
fn security_regression_suite() {
    // 1. Initialize rejects pre-minted supply, active freeze authority, non-zero ore_vault,
    //    zero entropy_commit, and archive_retention > MAX_ARCHIVE_RETENTION.
    {
        let mollusk = mollusk_with_spl(&PROGRAM_ID, PROGRAM_NAME, 1_700_000_000, 100);
        let protocol = pda(&[PROTOCOL_SEED]);
        let archive = pda(&[ARCHIVE_SEED]);
        let sol_vault = pda(&[SOL_VAULT_SEED]);
        let ore_mint = Pubkey::new_unique();
        let ore_vault = derive_ata_address(&protocol, &ore_mint);
        let admin = Pubkey::new_unique();
        let fee_recipient = Pubkey::new_unique();
        let entropy_auth = Pubkey::new_unique();
        let valid_commit = entropy::sha256_hash(&[1u8; 32]);

        let base_accounts = |mint_acc: Account, vault_acc: Account| {
            vec![
                (protocol, system_account(0)),
                (archive, system_account(0)),
                (sol_vault, system_account(0)),
                (ore_vault, vault_acc),
                (ore_mint, mint_acc),
                (admin, system_account(50_000_000_000)),
                (
                    SYSTEM,
                    mollusk_svm::program::keyed_account_for_system_program().1,
                ),
                (
                    token_program_id(),
                    mollusk_svm_programs_token::token::keyed_account().1,
                ),
                (
                    ata_program_id(),
                    mollusk_svm_programs_token::associated_token::keyed_account().1,
                ),
            ]
        };

        // 1a. Zero entropy_commit rejected.
        let ix_zero_commit = ix_init(
            protocol,
            archive,
            sol_vault,
            ore_vault,
            ore_mint,
            admin,
            fee_recipient,
            entropy_auth,
            10,
            5,
            16,
            DEFAULT_SOLO_MASK,
            [0u8; 32],
        );
        assert_rejected_custom(
            &mollusk,
            &ix_zero_commit,
            &base_accounts(
                spl_mint_account(&protocol, 0, TOKEN_DECIMALS),
                system_account(0),
            ),
            OreError::InvalidConfig as u32,
            0,
        );

        // 1b. archive_retention > MAX_ARCHIVE_RETENTION rejected.
        let ix_bad_ret = ix_init(
            protocol,
            archive,
            sol_vault,
            ore_vault,
            ore_mint,
            admin,
            fee_recipient,
            entropy_auth,
            10,
            5,
            MAX_ARCHIVE_RETENTION + 1,
            DEFAULT_SOLO_MASK,
            valid_commit,
        );
        assert_rejected_custom(
            &mollusk,
            &ix_bad_ret,
            &base_accounts(
                spl_mint_account(&protocol, 0, TOKEN_DECIMALS),
                system_account(0),
            ),
            OreError::InvalidConfig as u32,
            0,
        );

        // 1c. Pre-minted supply > 0 rejected.
        let ix_valid = ix_init(
            protocol,
            archive,
            sol_vault,
            ore_vault,
            ore_mint,
            admin,
            fee_recipient,
            entropy_auth,
            10,
            5,
            16,
            DEFAULT_SOLO_MASK,
            valid_commit,
        );
        assert_rejected_custom(
            &mollusk,
            &ix_valid,
            &base_accounts(
                spl_mint_account(&protocol, 1, TOKEN_DECIMALS),
                system_account(0),
            ),
            OreError::InvalidMint as u32,
            0,
        );

        // 1d. Active freeze authority rejected.
        let mut frozen_mint = spl_mint_account(&protocol, 0, TOKEN_DECIMALS);
        frozen_mint.data[46..50].copy_from_slice(&1u32.to_le_bytes());
        frozen_mint.data[50..82].copy_from_slice(admin.as_ref());
        assert_rejected_custom(
            &mollusk,
            &ix_valid,
            &base_accounts(frozen_mint, system_account(0)),
            OreError::InvalidMint as u32,
            0,
        );

        // 1e. fee_recipient aliasing sol_vault (or protocol/archive/ore_vault/ore_mint) rejected.
        for bad_fee_recipient in [sol_vault, protocol, archive, ore_vault, ore_mint] {
            let ix_bad_fee = ix_init(
                protocol,
                archive,
                sol_vault,
                ore_vault,
                ore_mint,
                admin,
                bad_fee_recipient,
                entropy_auth,
                10,
                5,
                16,
                DEFAULT_SOLO_MASK,
                valid_commit,
            );
            assert_rejected_custom(
                &mollusk,
                &ix_bad_fee,
                &base_accounts(
                    spl_mint_account(&protocol, 0, TOKEN_DECIMALS),
                    system_account(0),
                ),
                OreError::InvalidConfig as u32,
                0,
            );
        }

        // 1f. round_duration_slots + entropy_grace_slots overflow rejected.
        let ix_grace_overflow = ix_init(
            protocol,
            archive,
            sol_vault,
            ore_vault,
            ore_mint,
            admin,
            fee_recipient,
            entropy_auth,
            u64::MAX - 500,
            1_000,
            16,
            DEFAULT_SOLO_MASK,
            valid_commit,
        );
        assert_rejected_custom(
            &mollusk,
            &ix_grace_overflow,
            &base_accounts(
                spl_mint_account(&protocol, 0, TOKEN_DECIMALS),
                system_account(0),
            ),
            OreError::InvalidConfig as u32,
            0,
        );

        // 1g. Pre-funded non-zero ore_vault rejected.
        let prefunded_vault = spl_token_account(&ore_mint, &protocol, 1);
        let res = mollusk.process_and_validate_instruction(
            &ix_valid,
            &base_accounts(
                spl_mint_account(&protocol, 0, TOKEN_DECIMALS),
                prefunded_vault,
            ),
            &[Check::err(
                blubber::pinocchio_sdk::error::ProgramError::Custom(OreError::InvalidMint as u32),
            )],
        );
        assert!(res.program_result.is_err());
    }

    // 2. Fallback Reset is a clean void/push round (0 ORE minted, 0 vault cut, 100% net SOL
    //    refunded to BOTH winning and non-winning squares on Checkpoint), rejects non-authority
    //    commit rotation, and allows entropy_authority preimage recovery!
    {
        let fallback_commit = mine_seed(1, 110, 19_800, 0, true);
        let (mut env, _) = Env::new(4, fallback_commit);
        env.run_ok(&ix_create_miner(env.alice_miner, env.alice));
        env.run_ok(&ix_create_miner(env.bob_miner, env.bob));
        // Alice bets on tile 0, Bob bets on tile 7 (different squares; both must get 100% net SOL back).
        env.run_ok(&ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.alice,
            10_000,
            1 << 0,
        ));
        env.run_ok(&ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.bob_miner,
            env.bob,
            10_000,
            1 << 7,
        ));

        // Reset with !use_fallback && next_commit == [0; 32] rejected!
        set_clock(&mut env.mollusk, 1_700_000_010, 115);
        env.assert_custom_err(
            &ix_reset(
                env.protocol,
                env.archive,
                env.ore_vault,
                env.ore_mint,
                env.entropy_auth,
                false,
                [1u8; 32],
                [0u8; 32],
            ),
            OreError::InvalidConfig as u32,
        );

        // Non-authority passing non-zero next_commit on fallback rejected!
        let recovered_seed = [77u8; 32];
        let recovered_commit = entropy::sha256_hash(&recovered_seed);
        env.assert_blubber_err(
            &ix_reset(
                env.protocol,
                env.archive,
                env.ore_vault,
                env.ore_mint,
                env.bob,
                true,
                [0u8; 32],
                recovered_commit,
            ),
            ErrorKind::Unauthorized,
        );

        // entropy_authority recovers commit on fallback at slot 120:
        // 0 ORE minted, 0 vault cut, motherlode unchanged, 100% net SOL claimable!
        set_clock(&mut env.mollusk, 1_700_000_015, 120);
        env.run_ok(&ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            true,
            [0u8; 32],
            recovered_commit,
        ));
        {
            let p = open_verified::<Protocol>(&env.acc(&env.protocol).data).unwrap();
            assert_eq!(p.entropy_commit(), recovered_commit);
            assert_eq!(p.total_minted_ore(), 0);
            assert_eq!(p.motherlode_ore(), 0);
            assert_eq!(p.vaulted_sol(), 0);
            assert_eq!(p.total_claimable_sol(), 19_800);
            let a = open_verified::<RoundArchive>(&env.acc(&env.archive).data).unwrap();
            let r1 = a.rounds().unwrap().get(&RoundId(1)).unwrap().unwrap();
            assert_eq!(r1.flags, FLAG_FALLBACK_ENTROPY);
            assert_eq!(r1.ore_reward, 0);
            assert_eq!(r1.motherlode_reward, 0);
        }

        // Checkpoint both Alice (sq 0) and Bob (sq 7): BOTH receive exact 100% net SOL (9_900) and 0 ORE!
        env.run_ok(&ix_checkpoint(
            env.protocol,
            env.archive,
            env.alice_miner,
            env.alice,
            32,
        ));
        env.run_ok(&ix_checkpoint(
            env.protocol,
            env.archive,
            env.bob_miner,
            env.bob,
            32,
        ));
        {
            let a_m = open_verified::<MinerAccount>(&env.acc(&env.alice_miner).data).unwrap();
            let b_m = open_verified::<MinerAccount>(&env.acc(&env.bob_miner).data).unwrap();
            assert_eq!(a_m.rewards_sol(), 9_900);
            assert_eq!(a_m.rewards_ore(), 0);
            assert_eq!(b_m.rewards_sol(), 9_900);
            assert_eq!(b_m.rewards_ore(), 0);
        }

        // Next round settles normally with the recovered preimage!
        set_clock(&mut env.mollusk, 1_700_000_025, 130);
        env.run_ok(&ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            recovered_seed,
            entropy::sha256_hash(&[88u8; 32]),
        ));
    }

    // 3. Solo exact boundary (top_miner_sample == m1), same-round multi-deploy (sq2 < sq1),
    //    0-winner non-empty round with motherlode rollover, Automation AllSquares & Random,
    //    and ClaimSol(0) zero-balance rejection!
    {
        // At slot 109 (slots_rem = 1, duration = 10), gross = 1_000 -> net = 990, mass = 1_089.
        // 3 deploys (Alice sq 10, Alice sq 1, Bob sq 1) -> total_net = 2_970, winning_mass = 2_178.
        let mut boundary_seed = [0u8; 32];
        let mut found = false;
        for i in 1u32..500_000 {
            boundary_seed[0..4].copy_from_slice(&i.to_le_bytes());
            let d = entropy::derive_round_entropy(&boundary_seed, 1, 110, 2_970);
            let (sq, _, sample) = entropy::sample_round_outcomes(&d, 2_178, 625);
            if sq == 1 && sample == 1_089 {
                found = true;
                break;
            }
        }
        assert!(found, "failed to find exact Solo boundary seed");

        let zero_winner_seed = mine_seed(2, 124, 9_900, 2, false);
        let next_commit_r3 = entropy::sha256_hash(&[91u8; 32]);

        let (mut env, _) = Env::new(8, entropy::sha256_hash(&boundary_seed));
        env.run_ok(&ix_create_miner(env.alice_miner, env.alice));
        env.run_ok(&ix_create_miner(env.bob_miner, env.bob));

        // ClaimSol(0) when rewards_sol == 0 rejects with ZeroAmount.
        env.assert_custom_err(
            &ix_claim_sol(env.protocol, env.sol_vault, env.alice_miner, env.alice, 0),
            OreError::ZeroAmount as u32,
        );

        // Same-round multi-deploy in reverse square order: sq 10 then sq 1 (sq2 < sq1) at slot 109!
        set_clock(&mut env.mollusk, 1_700_000_004, 109);
        env.run_ok(&ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.alice,
            1_000,
            1 << 10,
        ));
        env.run_ok(&ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.alice,
            1_000,
            1 << 1,
        ));
        {
            let m = open_verified::<MinerAccount>(&env.acc(&env.alice_miner).data).unwrap();
            assert_eq!(m.last_deployed_mask(), (1 << 10) | (1 << 1));
            assert!(m
                .pending_bets()
                .unwrap()
                .get(&BetKey::new(1, 1))
                .unwrap()
                .is_some());
            assert!(m
                .pending_bets()
                .unwrap()
                .get(&BetKey::new(1, 10))
                .unwrap()
                .is_some());
        }
        env.run_ok(&ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.bob_miner,
            env.bob,
            1_000,
            1 << 1,
        ));

        // Settle Round 1 at slot 114 (4 slots AFTER end_slot=110) - verifies end_slot hashing!
        set_clock(&mut env.mollusk, 1_700_000_008, 114);
        env.run_ok(&ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            boundary_seed,
            entropy::sha256_hash(&zero_winner_seed),
        ));

        // Checkpoint Alice & Bob: sample == 1_089 belongs strictly to Bob [1_089, 2_178)!
        env.run_ok(&ix_checkpoint(
            env.protocol,
            env.archive,
            env.alice_miner,
            env.alice,
            32,
        ));
        env.run_ok(&ix_checkpoint(
            env.protocol,
            env.archive,
            env.bob_miner,
            env.bob,
            32,
        ));
        {
            let a_m = open_verified::<MinerAccount>(&env.acc(&env.alice_miner).data).unwrap();
            let b_m = open_verified::<MinerAccount>(&env.acc(&env.bob_miner).data).unwrap();
            assert_eq!(a_m.rewards_ore(), 0);
            assert_eq!(b_m.rewards_ore(), ONE_ORE);
        }

        // Round 2 (0-winner non-empty round): Alice deploys on sq 0, sq 2 wins with winning_mass == 0.
        env.run_ok(&ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.alice,
            10_000,
            1 << 0,
        ));
        let ml_before_r2 = open_verified::<Protocol>(&env.acc(&env.protocol).data)
            .unwrap()
            .motherlode_ore();
        set_clock(&mut env.mollusk, 1_700_000_015, 124);
        env.run_ok(&ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            zero_winner_seed,
            next_commit_r3,
        ));
        {
            let p = open_verified::<Protocol>(&env.acc(&env.protocol).data).unwrap();
            assert_eq!(p.motherlode_ore(), ml_before_r2 + ONE_ORE / 5);
            let a = open_verified::<RoundArchive>(&env.acc(&env.archive).data).unwrap();
            let r2 = a.rounds().unwrap().get(&RoundId(2)).unwrap().unwrap();
            assert_eq!(r2.winning_square, 2);
            assert_eq!(r2.winning_mass, 0);
            assert_eq!(r2.ore_reward, 0);
            assert_eq!(r2.motherlode_reward, 0);
        }

        // Round 3: Exercise AutomationStrategy::AllSquares (25 squares) on Alice
        //          and AutomationStrategy::Random (5 squares) on Bob live on SBF!
        env.run_ok(&ix_configure_automation(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.alice,
            true,
            env.executor,
            10_000,
            1_000,
            0,
            AutomationStrategy::AllSquares,
            false,
            5_000_000,
            0,
        ));
        env.run_ok(&ix_configure_automation(
            env.protocol,
            env.sol_vault,
            env.bob_miner,
            env.bob,
            true,
            env.executor,
            10_000,
            1_000,
            5,
            AutomationStrategy::Random,
            false,
            5_000_000,
            0,
        ));
        let exec_lamports_before = env.acc(&env.executor).lamports;
        env.run_ok(&ix_deploy_automated(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.executor,
        ));
        env.run_ok(&ix_deploy_automated(
            env.protocol,
            env.sol_vault,
            env.bob_miner,
            env.executor,
        ));
        assert_eq!(
            env.acc(&env.executor).lamports,
            exec_lamports_before + 2_000
        );
        {
            let a_m = open_verified::<MinerAccount>(&env.acc(&env.alice_miner).data).unwrap();
            let b_m = open_verified::<MinerAccount>(&env.acc(&env.bob_miner).data).unwrap();
            assert_eq!(a_m.last_deployed_mask().count_ones(), 25);
            assert_eq!(b_m.last_deployed_mask().count_ones(), 5);
        }
    }

    // 4. Permissionless Checkpoint of a losing bet (`total_ore_return == 0`) MUST NOT advance
    //    `miner.ore_rewards_factor` or truncate fractional Q80.48 refining accrual!
    {
        // Round 1 (Split tile 0): Alice deploys 30_000, Bob deploys 10_000 -> total_net = 39_600.
        // Alice wins 3/4 ORE, Bob wins 1/4 ORE.
        let seed_r1 = mine_seed(1, 110, 39_600, 0, false);
        // Round 2 (Split tile 2): Alice deploys 10_000 on losing tile 3 -> total_net = 9_900,
        // `total_ore_return == 0` for Alice.
        let seed_r2 = mine_seed(2, 120, 9_900, 2, false);
        let commit_r3 = entropy::sha256_hash(&[95u8; 32]);

        let (mut env, _) = Env::new(8, entropy::sha256_hash(&seed_r1));
        env.run_ok(&ix_create_miner(env.alice_miner, env.alice));
        env.run_ok(&ix_create_miner(env.bob_miner, env.bob));

        env.run_ok(&ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.alice,
            30_000,
            1 << 0,
        ));
        env.run_ok(&ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.bob_miner,
            env.bob,
            10_000,
            1 << 0,
        ));
        set_clock(&mut env.mollusk, 1_700_000_005, 110);
        env.run_ok(&ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            seed_r1,
            entropy::sha256_hash(&seed_r2),
        ));
        env.run_ok(&ix_checkpoint(
            env.protocol,
            env.archive,
            env.alice_miner,
            env.alice,
            32,
        ));
        env.run_ok(&ix_checkpoint(
            env.protocol,
            env.archive,
            env.bob_miner,
            env.bob,
            32,
        ));

        // Round 2: Alice deploys a losing bet on square 3; Round 2 settles on square 2.
        env.run_ok(&ix_deploy_manual(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.alice,
            10_000,
            1 << 3,
        ));
        set_clock(&mut env.mollusk, 1_700_000_010, 120);
        env.run_ok(&ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            seed_r2,
            commit_r3,
        ));

        // Bob claims unrefined ORE -> 10% tax (2.5B / 75B = 1/3 fractional Q80.48) ticks `refined_ore_factor`!
        env.run_ok(&ix_claim_ore(
            env.protocol,
            env.ore_vault,
            env.bob_miner,
            env.bob,
            env.bob_ore_ata,
            ClaimOreMode::All,
        ));
        let global_factor = open_verified::<Protocol>(&env.acc(&env.protocol).data)
            .unwrap()
            .refined_ore_factor();
        assert!(global_factor > 0);

        // Permissionless Checkpoint of Alice's losing Round 2 bet (`total_ore_return == 0`)
        // MUST leave Alice's `ore_rewards_factor` (0) and `refined_ore` (0) completely untouched!
        env.run_ok(&ix_checkpoint(
            env.protocol,
            env.archive,
            env.alice_miner,
            env.alice,
            32,
        ));
        {
            let a_m = open_verified::<MinerAccount>(&env.acc(&env.alice_miner).data).unwrap();
            assert_eq!(a_m.ore_rewards_factor(), 0);
            assert_eq!(a_m.refined_ore(), 0);
        }
    }

    // 5. Automated miner Checkpoint retains high-water byte capacity & lamports so subsequent
    //    Deploy(Automated) pays 0 rent out of automation.balance; disabling refunds 100% spare rent!
    {
        let seed_r1 = [101u8; 32];
        let seed_r2 = [102u8; 32];
        let (mut env, _) = Env::new(8, entropy::sha256_hash(&seed_r1));
        env.run_ok(&ix_create_miner(env.alice_miner, env.alice));
        env.run_ok(&ix_configure_automation(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.alice,
            true,
            env.executor,
            10_000,
            1_000,
            (1 << 0) | (1 << 1),
            AutomationStrategy::Preferred,
            false,
            1_000_000,
            0,
        ));
        env.run_ok(&ix_deploy_automated(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.executor,
        ));
        let len_after_r1 = env.acc(&env.alice_miner).data.len();
        let lamports_after_r1 = env.acc(&env.alice_miner).lamports;
        assert_eq!(len_after_r1, 142 + 62 + 64);

        // Settle Round 1, then permissionless Checkpoint while automation is STILL active.
        set_clock(&mut env.mollusk, 1_700_000_005, 110);
        env.run_ok(&ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            seed_r1,
            entropy::sha256_hash(&seed_r2),
        ));
        env.run_ok(&ix_checkpoint(
            env.protocol,
            env.archive,
            env.alice_miner,
            env.alice,
            32,
        ));
        // Capacity & lamports preserved (no trim while automation active)!
        assert_eq!(env.acc(&env.alice_miner).data.len(), len_after_r1);
        assert_eq!(env.acc(&env.alice_miner).lamports, lamports_after_r1);

        // Next Deploy(Automated) in Round 2 pays ZERO rent_deficit out of automation.balance!
        let auto_bal_before_r2 = open_verified::<MinerAccount>(&env.acc(&env.alice_miner).data)
            .unwrap()
            .automation()
            .unwrap()
            .unwrap()
            .balance;
        env.run_ok(&ix_deploy_automated(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.executor,
        ));
        let auto_bal_after_r2 = open_verified::<MinerAccount>(&env.acc(&env.alice_miner).data)
            .unwrap()
            .automation()
            .unwrap()
            .unwrap()
            .balance;
        assert_eq!(auto_bal_after_r2, auto_bal_before_r2 - (20_000 + 1_000));
        assert_eq!(env.acc(&env.alice_miner).lamports, lamports_after_r1);

        // Settle Round 2, checkpoint, then disable automation -> trims back to exact 142 B & refunds rent!
        set_clock(&mut env.mollusk, 1_700_000_010, 120);
        env.run_ok(&ix_reset(
            env.protocol,
            env.archive,
            env.ore_vault,
            env.ore_mint,
            env.entropy_auth,
            false,
            seed_r2,
            entropy::sha256_hash(&[103u8; 32]),
        ));
        env.run_ok(&ix_checkpoint(
            env.protocol,
            env.archive,
            env.alice_miner,
            env.alice,
            32,
        ));
        let alice_sol_before_disable = env.acc(&env.alice).lamports;
        env.run_ok(&ix_configure_automation(
            env.protocol,
            env.sol_vault,
            env.alice_miner,
            env.alice,
            false,
            Pubkey::default(),
            0,
            0,
            0,
            AutomationStrategy::Preferred,
            false,
            0,
            0,
        ));
        assert_eq!(env.acc(&env.alice_miner).data.len(), 142);
        assert_eq!(
            env.acc(&env.alice_miner).lamports,
            rent_exempt_minimum(&env.mollusk, 142)
        );
        let expected_rent_refund = lamports_after_r1 - rent_exempt_minimum(&env.mollusk, 142);
        assert_eq!(
            env.acc(&env.alice).lamports,
            alice_sol_before_disable + auto_bal_after_r2 + expected_rent_refund
        );
    }
}
