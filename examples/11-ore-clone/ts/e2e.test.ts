import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { describe, it } from 'node:test';
import { address, generateKeyPairSigner } from '@solana/kit';
import {
  createSvmHarness,
  customErrorRegex,
  findAta,
  resolveSbfSo,
} from '../../../scripts/ts-test-support.mjs';
import {
  AccountsRegistry,
  ALL_SQUARES_MASK,
  AutomationStrategyCode,
  buryInstruction,
  checkpointInstruction,
  claimOreInstruction,
  ClaimOreMode,
  claimSolInstruction,
  closeMinerInstruction,
  configureAutomationInstruction,
  createMinerAccountKit,
  createMinerInstruction,
  createProtocolKit,
  createRoundArchiveKit,
  DEFAULT_SOLO_MASK,
  deployAutomatedInstruction,
  deployManualInstruction,
  findArchivePda,
  findMinerPda,
  findProtocolPda,
  findSolVaultPda,
  FLAG_FALLBACK_ENTROPY,
  FLAG_MOTHERLODE,
  FLAG_SOLO,
  initializeInstruction,
  manageStakeInstruction,
  MinerAccount,
  ONE_ORE,
  OreErrorCode,
  packBetKey,
  Protocol,
  resetInstruction,
  RoundArchive,
  StakeAction,
  TOKEN_DECIMALS,
  unpackBetKey,
} from './client.ts';

const PROGRAM_ID = address('oreC1one11111111111111111111111111111111111');
const protocolKit = createProtocolKit(PROGRAM_ID);
const archiveKit = createRoundArchiveKit(PROGRAM_ID);
const minerKit = createMinerAccountKit(PROGRAM_ID);

function sha256(bytes: Uint8Array): Uint8Array {
  return new Uint8Array(createHash('sha256').update(bytes).digest());
}

function deriveRoundDigest(
  seed: Uint8Array,
  roundId: bigint,
  slot: bigint,
  roundTotalSol: bigint,
): Uint8Array {
  const msg = new Uint8Array(56);
  const dv = new DataView(msg.buffer);
  msg.set(seed, 0);
  dv.setBigUint64(32, roundId, true);
  dv.setBigUint64(40, slot, true);
  dv.setBigUint64(48, roundTotalSol, true);
  return sha256(msg);
}

/** Deterministically find a 32-byte seed that hits desired square & optional motherlode. */
function mineSeed(
  roundId: bigint,
  slot: bigint,
  roundTotalSol: bigint,
  wantSquare: number,
  wantMotherlode: boolean,
): Uint8Array {
  const seed = new Uint8Array(32);
  const dv = new DataView(seed.buffer);
  for (let i = 1; i < 2_000_000; i++) {
    dv.setUint32(0, i, true);
    const d = deriveRoundDigest(seed, roundId, slot, roundTotalSol);
    const ddv = new DataView(d.buffer);
    const sq = Number(ddv.getBigUint64(0, true) % 25n);
    const ml = ddv.getBigUint64(8, true) % 625n === 0n;
    if (sq === wantSquare && ml === wantMotherlode) {
      return seed;
    }
  }
  throw new Error('failed to mine deterministic test seed');
}

describe('11-ore-clone off-chain codec & contract', () => {
  it('encodes, decodes, and lazily views Protocol, RoundArchive, and MinerAccount', () => {
    const auth = address('11111111111111111111111111111111');
    const squares = Array.from({ length: 25 }, () => ({ sol: 0n, mass: 0n, miners: 0 }));
    squares[0] = { sol: 99_000n, mass: 198_000n, miners: 1 };

    const protoBytes = Protocol.encode({
      admin: auth,
      fee_recipient: auth,
      entropy_authority: auth,
      ore_mint: auth,
      ore_vault: auth,
      bump: 255,
      sol_vault_bump: 254,
      round_id: 1n,
      round_start_slot: 100n,
      round_end_slot: 250n,
      round_duration_slots: 150n,
      entropy_grace_slots: 50n,
      archive_retention: 720,
      solo_mask: DEFAULT_SOLO_MASK,
      entropy_commit: Array.from({ length: 32 }, () => 7),
      round_total_sol: 99_000n,
      motherlode_ore: 0n,
      total_minted_ore: 0n,
      total_burned_ore: 0n,
      total_unclaimed_ore: 0n,
      total_refined_ore: 0n,
      refined_ore_factor: 0n,
      total_staked_ore: 0n,
      total_stake_yield_ore: 0n,
      stake_yield_factor: 0n,
      vaulted_sol: 0n,
      total_claimable_sol: 0n,
      total_automation_sol: 0n,
      admin_fees_sol: 1_000n,
      squares,
    });
    assert.equal(protoBytes.length, 890);
    const decodedProto = Protocol.decode(protoBytes);
    assert.equal(decodedProto.squares.length, 25);
    assert.equal(decodedProto.squares[0]?.sol, 99_000n);
    const reg = AccountsRegistry.decode(protoBytes);
    assert.equal(reg.namespace, 'Protocol');

    const archiveBytes = RoundArchive.encode({
      protocol: auth,
      bump: 253,
      rounds: [
        [
          1n,
          {
            winning_square: 3,
            flags: FLAG_SOLO | FLAG_MOTHERLODE,
            winning_mass: 198_000n,
            ore_reward: ONE_ORE,
            motherlode_reward: ONE_ORE / 5n,
            top_miner_sample: 42n,
          },
        ],
      ],
    });
    assert.equal(archiveBytes.length, 53 + 42);
    assert.equal(RoundArchive.viewVerified(archiveBytes).get('rounds').get(1n)?.get('winning_square'), 3);

    const idleMiner = MinerAccount.encode({
      authority: auth,
      bump: 250,
      last_deployed_round: 0n,
      last_deployed_mask: 0,
      rewards_sol: 0n,
      rewards_ore: 0n,
      refined_ore: 0n,
      ore_rewards_factor: 0n,
      staked_ore: 0n,
      stake_yield_ore: 0n,
      stake_yield_factor: 0n,
      automation: null,
      pending_bets: [],
    });
    assert.equal(idleMiner.length, 142);

    const activeMiner = MinerAccount.encode({
      authority: auth,
      bump: 250,
      last_deployed_round: 1n,
      last_deployed_mask: 1,
      rewards_sol: 500n,
      rewards_ore: ONE_ORE,
      refined_ore: 0n,
      ore_rewards_factor: 0n,
      staked_ore: 0n,
      stake_yield_ore: 0n,
      stake_yield_factor: 0n,
      automation: {
        executor: auth,
        balance: 50_000n,
        amount_per_square: 10_000n,
        fee_per_deploy: 500n,
        mask: 0b11,
        strategy: { __kind: 'Preferred' },
        reload: true,
      },
      pending_bets: [
        [packBetKey(1n, 0), { deployed_sol: 9_900n, mass: 19_800n, cumulative_mass: 0n }],
      ],
    });
    assert.equal(activeMiner.length, 142 + 62 + 32);
    assert.equal(MinerAccount.decode(activeMiner).automation?.strategy.__kind, 'Preferred');

    assert.throws(() => packBetKey(-1n, 0), RangeError);
    assert.throws(() => packBetKey(1n << 56n, 0), RangeError);
    assert.throws(() => packBetKey(1n, 25), RangeError);
    assert.throws(() => packBetKey(1n, -1), RangeError);
    const packed = packBetKey(42n, 24);
    assert.deepEqual(unpackBetKey(packed), { roundId: 42n, square: 24 });
    assert.throws(() => unpackBetKey((1n << 8n) | 25n), RangeError);
  });
});

describe('11-ore-clone live LiteSVM E2E', () => {
  const { soPath, skipReason } = resolveSbfSo('blubber_example_ore_clone.so', import.meta.dirname);

  it(
    'runs full ORE v4 lifecycle: multi-round Split+Solo+Motherlode, permissionless Checkpoint, Automation reload, ClaimSol, ClaimOre refining tax, ManageStake, Bury 90/10, fallback Reset, and CloseMiner',
    { skip: skipReason },
    async () => {
      const h = createSvmHarness(PROGRAM_ID, soPath);
      const admin = await generateKeyPairSigner();
      const feeRecipient = await generateKeyPairSigner();
      const entropyAuth = await generateKeyPairSigner();
      const alice = await generateKeyPairSigner();
      const bob = await generateKeyPairSigner();
      const executor = await generateKeyPairSigner();
      const crank = await generateKeyPairSigner();
      const oreMint = await generateKeyPairSigner();

      for (const s of [admin, feeRecipient, entropyAuth, alice, bob, executor, crank]) {
        h.airdrop(s.address, 20_000_000_000n);
      }

      const [protocolPda] = await findProtocolPda(PROGRAM_ID);
      const [archivePda] = await findArchivePda(PROGRAM_ID);
      const [solVaultPda] = await findSolVaultPda(PROGRAM_ID);
      const oreVaultAta = await findAta(protocolPda, oreMint.address);
      const [aliceMiner] = await findMinerPda(alice.address, PROGRAM_ID);
      const [bobMiner] = await findMinerPda(bob.address, PROGRAM_ID);
      const aliceOreAta = await findAta(alice.address, oreMint.address);
      const bobOreAta = await findAta(bob.address, oreMint.address);
      const adminOreAta = await findAta(admin.address, oreMint.address);

      // Seed ORE SPL Mint (11 decimals, mint authority = protocolPda) & user ATAs.
      h.seedSplMint(oreMint.address, protocolPda, 0n, TOKEN_DECIMALS);
      h.seedSplTokenAccount(aliceOreAta, oreMint.address, alice.address, 0n);
      h.seedSplTokenAccount(bobOreAta, oreMint.address, bob.address, 0n);
      // Pre-seed adminOreAta with 10 ORE simulating DEX buyback liquidity for Bury.
      h.seedSplTokenAccount(adminOreAta, oreMint.address, admin.address, 10n * ONE_ORE);

      const startSlot = 100n;
      const roundDuration = 10n;
      const graceSlots = 5n;
      h.setClock(1_700_000_000n, startSlot);

      // Pre-mine deterministic seeds for:
      // - Round 1 (at slot 110): Split tile 0, no motherlode (both Alice & Bob deploy on 0 & 1)
      // - Round 2 (at slot 120): Solo tile 1 + Motherlode hit!
      // Round 1 gross: Alice 2 sq * 100_000 = 200_000 (net 198_000), Bob 2 sq * 100_000 (net 198_000) => 396_000 net.
      const seed1 = mineSeed(1n, 110n, 396_000n, 0, false);
      // Round 2 gross: Alice 2 sq * 100_000 (net 198_000) + Bob 1 sq * 100_000 (net 99_000) => 297_000 net.
      const seed2 = mineSeed(2n, 120n, 297_000n, 1, true);
      const seed3 = new Uint8Array(32).fill(3);

      // 1. Initialize
      await h.send(
        admin,
        initializeInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          archive: archivePda,
          solVault: solVaultPda,
          oreVault: oreVaultAta,
          oreMint: oreMint.address,
          admin,
          payer: admin,
          feeRecipient: feeRecipient.address,
          entropyAuthority: entropyAuth.address,
          roundDurationSlots: roundDuration,
          entropyGraceSlots: graceSlots,
          archiveRetention: 4,
          soloMask: DEFAULT_SOLO_MASK,
          entropyCommit: sha256(seed1),
        }),
      );
      assert.equal(h.getAccountData(protocolPda).length, 890);

      // 2. CreateMiner for Alice & Bob (142 B idle each)
      await h.send(
        alice,
        createMinerInstruction({
          programAddress: PROGRAM_ID,
          miner: aliceMiner,
          authority: alice,
          payer: alice,
        }),
      );
      await h.send(
        bob,
        createMinerInstruction({
          programAddress: PROGRAM_ID,
          miner: bobMiner,
          authority: bob,
          payer: bob,
        }),
      );
      assert.equal(h.getAccountData(aliceMiner).length, 142);
      assert.equal(h.getAccountData(bobMiner).length, 142);

      // 3. Round 1 (Split win on square 0): Alice deploys early (slot 100 => 2.0x mass),
      //    Bob deploys mid-round (slot 105 => 1.5x mass).
      await h.send(
        alice,
        deployManualInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          solVault: solVaultPda,
          miner: aliceMiner,
          authority: alice,
          payer: alice,
          amountPerSquare: 100_000n,
          squareMask: (1 << 0) | (1 << 1),
        }),
      );
      h.setClock(1_700_000_002n, 105n);
      await h.send(
        bob,
        deployManualInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          solVault: solVaultPda,
          miner: bobMiner,
          authority: bob,
          payer: bob,
          amountPerSquare: 100_000n,
          squareMask: (1 << 0) | (1 << 2),
        }),
      );

      // Settle Round 1 at slot 110 -> Split tile 0 wins!
      h.setClock(1_700_000_005n, 110n);
      await h.send(
        entropyAuth,
        resetInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          archive: archivePda,
          oreVault: oreVaultAta,
          oreMint: oreMint.address,
          caller: entropyAuth,
          payer: entropyAuth,
          useFallback: false,
          revealSeed: seed1,
          nextCommit: sha256(seed2),
        }),
      );

      // 4. Round 2 WITHOUT checkpointing Round 1! (Multi-round unblocked UX)
      //    Alice deploys on squares 1 & 3, Bob deploys on square 1.
      await h.send(
        alice,
        deployManualInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          solVault: solVaultPda,
          miner: aliceMiner,
          authority: alice,
          payer: alice,
          amountPerSquare: 100_000n,
          squareMask: (1 << 1) | (1 << 3),
        }),
      );
      await h.send(
        bob,
        deployManualInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          solVault: solVaultPda,
          miner: bobMiner,
          authority: bob,
          payer: bob,
          amountPerSquare: 100_000n,
          squareMask: 1 << 1,
        }),
      );

      // Settle Round 2 at slot 120 -> Solo tile 1 + Motherlode hit!
      h.setClock(1_700_000_010n, 120n);
      await h.send(
        entropyAuth,
        resetInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          archive: archivePda,
          oreVault: oreVaultAta,
          oreMint: oreMint.address,
          caller: entropyAuth,
          payer: entropyAuth,
          useFallback: false,
          revealSeed: seed2,
          nextCommit: sha256(seed3),
        }),
      );

      const archiveAfterR2 = await archiveKit.fetch(h.client, archivePda);
      assert.equal(archiveAfterR2.data.rounds.length, 2);
      const r2Res = archiveAfterR2.data.rounds.find(([id]) => id === 2n)?.[1];
      assert.ok(r2Res !== undefined);
      assert.equal(r2Res.winning_square, 1);
      assert.equal((r2Res.flags & FLAG_SOLO) !== 0, true);
      assert.equal((r2Res.flags & FLAG_MOTHERLODE) !== 0, true);
      assert.equal(r2Res.motherlode_reward, (2n * ONE_ORE) / 5n); // 0.4 ORE across 2 rounds

      // 5. Permissionless Checkpoint by `crank` for BOTH Alice & Bob!
      const aliceLenBeforeCk = h.getAccountData(aliceMiner).length;
      await h.send(
        crank,
        checkpointInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          archive: archivePda,
          miner: aliceMiner,
          authority: alice.address,
          maxBets: 32,
        }),
      );
      await h.send(
        crank,
        checkpointInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          archive: archivePda,
          miner: bobMiner,
          authority: bob.address,
          maxBets: 32,
        }),
      );

      assert.ok(h.getAccountData(aliceMiner).length < aliceLenBeforeCk);
      assert.equal(h.getAccountData(aliceMiner).length, 142);
      assert.equal(h.getAccountData(bobMiner).length, 142);

      const aliceState = await minerKit.fetch(h.client, aliceMiner);
      const bobState = await minerKit.fetch(h.client, bobMiner);
      assert.equal(aliceState.data.pending_bets.length, 0);
      assert.equal(bobState.data.pending_bets.length, 0);
      // Independent Return: Alice won 2 squares (2 * 99_000) + lost 2 squares (2 * 89_100) = 376_200
      assert.equal(aliceState.data.rewards_sol, 2n * 99_000n + 2n * 89_100n);
      // Bob won 2 squares (2 * 99_000) + lost 1 square (89_100) = 287_100
      assert.equal(bobState.data.rewards_sol, 2n * 99_000n + 89_100n);
      assert.ok(aliceState.data.rewards_ore > 0n);
      assert.ok(bobState.data.rewards_ore > 0n);

      // 6. Automation + auto-reload + Deploy(Automated) in Round 3!
      //    Deposit 300_000 lamports (insufficient alone for 200_000 gross + 2_000 tip + ~445_440 rent)
      //    so it MUST auto-reload rewards_sol (376_200) and fund MinerAccount growth via Payer::Pda!
      await h.send(
        alice,
        configureAutomationInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          solVault: solVaultPda,
          miner: aliceMiner,
          authority: alice,
          payer: alice,
          config: {
            executor: executor.address,
            amountPerSquare: 100_000n,
            feePerDeploy: 2_000n,
            mask: (1 << 4) | (1 << 5),
            strategy: AutomationStrategyCode.Preferred,
            reload: true,
            depositSol: 300_000n,
            withdrawSol: 0n,
          },
        }),
      );
      assert.equal(h.getAccountData(aliceMiner).length, 142 + 62);
      const aliceMinerLamportsBeforeAuto = BigInt(h.svm.getAccount(aliceMiner).lamports);

      await h.send(
        executor,
        deployAutomatedInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          solVault: solVaultPda,
          miner: aliceMiner,
          executor,
          payer: executor,
        }),
      );

      const rentDeficit = BigInt(h.svm.getAccount(aliceMiner).lamports) - aliceMinerLamportsBeforeAuto;
      assert.ok(rentDeficit > 0n);
      const aliceAfterAuto = await minerKit.fetch(h.client, aliceMiner);
      assert.equal(aliceAfterAuto.data.rewards_sol, 0n); // auto-reloaded!
      assert.equal(
        aliceAfterAuto.data.automation?.balance,
        300_000n + 376_200n - 202_000n - rentDeficit,
      );
      assert.equal(aliceAfterAuto.data.pending_bets.length, 2);

      // Disable automation -> trims 62 B & withdraws remaining automation balance!
      await h.send(
        alice,
        configureAutomationInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          solVault: solVaultPda,
          miner: aliceMiner,
          authority: alice,
          payer: alice,
          config: null,
        }),
      );
      assert.equal(h.getAccountData(aliceMiner).length, 142 + 64); // 2 pending bets, automation = None

      // 7. ClaimSol(0n) full claim for Bob
      await h.send(
        bob,
        claimSolInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          solVault: solVaultPda,
          miner: bobMiner,
          authority: bob,
          amount: 0n,
        }),
      );
      assert.equal((await minerKit.fetch(h.client, bobMiner)).data.rewards_sol, 0n);

      // 8. ClaimOre: Alice claims unrefined -> pays 10% refining tax -> Bob earns refined_ore!
      const aliceExpectedTax = aliceState.data.rewards_ore / 10n;
      const aliceExpectedNet = aliceState.data.rewards_ore - aliceExpectedTax;
      await h.send(
        alice,
        claimOreInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          oreVault: oreVaultAta,
          miner: aliceMiner,
          authority: alice,
          minerOreAta: aliceOreAta,
          mode: ClaimOreMode.All,
        }),
      );
      assert.equal(h.readTokenBalance(aliceOreAta), aliceExpectedNet);

      // Bob claims RefinedOnly (0% tax) -> receives ~100% of Alice's 10% refining tax!
      await h.send(
        bob,
        claimOreInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          oreVault: oreVaultAta,
          miner: bobMiner,
          authority: bob,
          minerOreAta: bobOreAta,
          mode: ClaimOreMode.RefinedOnly,
        }),
      );
      const bobRefinedClaimed = h.readTokenBalance(bobOreAta);
      assert.ok(
        bobRefinedClaimed >= aliceExpectedTax - 1n && bobRefinedClaimed <= aliceExpectedTax,
        `expected Bob refined ${bobRefinedClaimed} ~= Alice tax ${aliceExpectedTax}`,
      );

      // Bob now claims his unrefined ORE as the last claimer -> 10% tax routes to motherlode_ore!
      const bobTax = bobState.data.rewards_ore / 10n;
      await h.send(
        bob,
        claimOreInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          oreVault: oreVaultAta,
          miner: bobMiner,
          authority: bob,
          minerOreAta: bobOreAta,
          mode: ClaimOreMode.UnrefinedOnly,
        }),
      );
      const protoAfterLastClaim = await protocolKit.fetch(h.client, protocolPda);
      assert.equal(protoAfterLastClaim.data.total_unclaimed_ore, 0n);
      assert.equal(protoAfterLastClaim.data.motherlode_ore, bobTax);

      // 9. ManageStake (Deposit) -> Bury (90% burn, 10% staker yield, sweep admin_fees_sol) -> ClaimYield -> Withdraw
      const stakeAmt = 50_000_000_000n; // 0.5 ORE
      await h.send(
        alice,
        manageStakeInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          oreVault: oreVaultAta,
          miner: aliceMiner,
          authority: alice,
          minerOreAta: aliceOreAta,
          action: StakeAction.Deposit,
          amount: stakeAmt,
        }),
      );

      const protoBeforeBury = await protocolKit.fetch(h.client, protocolPda);
      assert.ok(protoBeforeBury.data.vaulted_sol > 0n);
      assert.ok(protoBeforeBury.data.admin_fees_sol > 0n);

      const buryOreBought = 1_000_000_000n; // 0.01 ORE
      await h.send(
        admin,
        buryInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          solVault: solVaultPda,
          oreVault: oreVaultAta,
          oreMint: oreMint.address,
          admin,
          adminOreAta,
          feeRecipient: feeRecipient.address,
          solSpent: protoBeforeBury.data.vaulted_sol,
          oreBought: buryOreBought,
          sweepAdminFees: true,
        }),
      );
      const protoAfterBury = await protocolKit.fetch(h.client, protocolPda);
      assert.equal(protoAfterBury.data.vaulted_sol, 0n);
      assert.equal(protoAfterBury.data.admin_fees_sol, 0n);
      assert.equal(protoAfterBury.data.total_burned_ore, (buryOreBought * 9n) / 10n);
      assert.equal(protoAfterBury.data.total_stake_yield_ore, buryOreBought / 10n);

      const aliceBalBeforeYield = h.readTokenBalance(aliceOreAta);
      await h.send(
        alice,
        manageStakeInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          oreVault: oreVaultAta,
          miner: aliceMiner,
          authority: alice,
          minerOreAta: aliceOreAta,
          action: StakeAction.ClaimYield,
          amount: 0n,
        }),
      );
      const yieldReceived = h.readTokenBalance(aliceOreAta) - aliceBalBeforeYield;
      const expectedYield = buryOreBought / 10n;
      assert.ok(
        yieldReceived <= expectedYield && yieldReceived >= expectedYield - 1n,
        `expected Q80.48 floor yield in [${expectedYield - 1n}, ${expectedYield}], got ${yieldReceived}`,
      );

      await h.send(
        alice,
        manageStakeInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          oreVault: oreVaultAta,
          miner: aliceMiner,
          authority: alice,
          minerOreAta: aliceOreAta,
          action: StakeAction.Withdraw,
          amount: stakeAmt,
        }),
      );

      // 10. Permissionless grace-timeout fallback Reset on Round 3 (at slot 120 + 10 + 5 = 135)
      h.setClock(1_700_000_020n, 134n);
      await h.expectError(
        crank,
        resetInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          archive: archivePda,
          oreVault: oreVaultAta,
          oreMint: oreMint.address,
          caller: crank,
          payer: crank,
          useFallback: true,
        }),
        customErrorRegex(OreErrorCode.GracePeriodNotElapsed),
      );
      h.setClock(1_700_000_021n, 135n);
      h.svm.expireBlockhash();
      const protoBeforeR3Fallback = await protocolKit.fetch(h.client, protocolPda);
      await h.send(
        crank,
        resetInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          archive: archivePda,
          oreVault: oreVaultAta,
          oreMint: oreMint.address,
          caller: crank,
          payer: crank,
          useFallback: true,
        }),
      );
      const protoAfterR3Fallback = await protocolKit.fetch(h.client, protocolPda);
      assert.equal(protoAfterR3Fallback.data.total_minted_ore, protoBeforeR3Fallback.data.total_minted_ore);
      assert.equal(protoAfterR3Fallback.data.vaulted_sol, protoBeforeR3Fallback.data.vaulted_sol);
      const archiveAfterR3 = await archiveKit.fetch(h.client, archivePda);
      const r3Res = archiveAfterR3.data.rounds.find(([id]) => id === 3n)?.[1];
      assert.ok(r3Res !== undefined);
      assert.equal(r3Res.flags, FLAG_FALLBACK_ENTROPY);
      assert.equal(r3Res.ore_reward, 0n);
      assert.equal(r3Res.motherlode_reward, 0n);

      // Alice checkpoints her Round 3 bets (2 * 99_000 net SOL) -> 100% net SOL refund & 0 ORE!
      await h.send(
        crank,
        checkpointInstruction({
          programAddress: PROGRAM_ID,
          protocol: protocolPda,
          archive: archivePda,
          miner: aliceMiner,
          authority: alice.address,
          maxBets: 32,
        }),
      );
      const aliceAfterFallbackCk = await minerKit.fetch(h.client, aliceMiner);
      assert.equal(aliceAfterFallbackCk.data.rewards_sol, 2n * 99_000n);
      assert.equal(aliceAfterFallbackCk.data.rewards_ore, 0n);

      // 11. CloseMiner on Bob (all balances 0, no pending bets, no automation)
      await h.send(
        bob,
        closeMinerInstruction({
          programAddress: PROGRAM_ID,
          miner: bobMiner,
          authority: bob,
          destination: bob.address,
        }),
      );
      assert.equal(h.svm.getAccount(bobMiner).exists, false);
    },
  );
});
