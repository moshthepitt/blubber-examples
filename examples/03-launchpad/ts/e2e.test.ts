import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, it } from 'node:test';
import {
  address,
  appendTransactionMessageInstruction,
  createClient,
  createTransactionMessage,
  generateKeyPairSigner,
  lamports,
  pipe,
  setTransactionMessageFeePayerSigner,
  signTransactionMessageWithSigners,
  type Instruction,
  type TransactionSigner,
} from '@solana/kit';
import { litesvmConnection } from '@solana/kit-plugin-litesvm';
import { BlubberError } from 'blubber-client';
import {
  buyInstruction,
  findCurvePda,
  findGlobalPda,
  findSolVaultPda,
  graduateInstruction,
  initGlobalInstruction,
  launchCurveInstruction,
  setPresaleCapInstruction,
  updateMetadataInstruction,
} from './client.ts';
import {
  AccountsRegistry,
  Curve,
  GlobalConfig,
  createAccountsRegistryKit,
  createCurveKit,
} from './schema.ts';

const PROGRAM_ID = address('LaunchPad1111111111111111111111111111111111');
const curveKit = createCurveKit(PROGRAM_ID);
const registryKit = createAccountsRegistryKit(PROGRAM_ID);
const SBF_DIR = process.env.SBF_OUT_DIR ?? resolve(import.meta.dirname, '../../../target/sbf-out');
const SO_PATH = resolve(SBF_DIR, 'blubber_example_launchpad.so');

describe('03-launchpad off-chain codec, variable enum & AccountsRegistry', () => {
  it('encodes/decodes Curve with variable GraduationTarget enum and dispatches via AccountsRegistry', () => {
    const addr = address('11111111111111111111111111111111');
    const curveBytes = Curve.encode({
      mint: addr,
      creator: addr,
      bump: 254,
      sol_vault_bump: 253,
      complete: true,
      virtual_sol_reserves: 115_000_000_000n,
      virtual_token_reserves: 200_000_000_000n,
      real_sol_reserves: 85_000_000_000n,
      real_token_reserves: 200_000_000_000n,
      total_fee_bps: 100,
      graduation_ts: 1_800_000_000n,
      name: 'Blubber Coin',
      symbol: 'BLUB',
      uri: 'https://example.com/blub.json',
      tags: ['defi'],
      fee_splits: [{ recipient: addr, share_bps: 5_000 }],
      presale_allowlist: [],
      graduation_target: { __kind: 'CustomDex', label: 'meteora-dlmm', pool: addr },
    });

    const dispatched = AccountsRegistry.decode(curveBytes);
    assert.equal(dispatched.namespace, Curve.namespace);
    if (dispatched.namespace === Curve.namespace) {
      assert.deepEqual(dispatched.data.graduation_target, {
        __kind: 'CustomDex',
        label: 'meteora-dlmm',
        pool: addr,
      });
    }
    assert.equal(AccountsRegistry.accounts.length, 2);
  });
});

describe('03-launchpad live LiteSVM E2E', () => {
  const requireSbf = process.env.REQUIRE_SBF === '1' || process.env.SBF_OUT_DIR !== undefined;
  const skipReason =
    !requireSbf && !existsSync(SO_PATH)
      ? `compiled SBF binary not found at ${SO_PATH} (run scripts/sbf-stack-check.sh)`
      : false;

  it('runs full 6-instruction launchpad lifecycle: global, curve + feeSplits, presale add/remove, buy, metadata, Raydium & CustomDex graduation, and AccountsRegistry', { skip: skipReason }, async () => {
    assert.ok(existsSync(SO_PATH), `SBF binary required but missing at ${SO_PATH}`);
    const client = createClient().use(litesvmConnection());
    client.svm.addProgramFromFile(PROGRAM_ID, SO_PATH);

    const admin = await generateKeyPairSigner();
    const creator = await generateKeyPairSigner();
    const buyer = await generateKeyPairSigner();
    const attacker = await generateKeyPairSigner();
    const feeVault = await generateKeyPairSigner();
    const pool = await generateKeyPairSigner();
    const mint = await generateKeyPairSigner();
    const raydiumMint = await generateKeyPairSigner();
    client.svm.airdrop(admin.address, lamports(10_000_000_000n));
    client.svm.airdrop(creator.address, lamports(10_000_000_000n));
    client.svm.airdrop(buyer.address, lamports(10_000_000_000n));
    client.svm.airdrop(attacker.address, lamports(5_000_000_000n));
    client.svm.airdrop(feeVault.address, lamports(1_000_000n));

    const globalPda = await findGlobalPda(PROGRAM_ID);
    const curvePda = await findCurvePda(mint.address, PROGRAM_ID);
    const solVaultPda = await findSolVaultPda(mint.address, PROGRAM_ID);
    const raydiumCurvePda = await findCurvePda(raydiumMint.address, PROGRAM_ID);
    const raydiumSolVaultPda = await findSolVaultPda(raydiumMint.address, PROGRAM_ID);

    const clock = client.svm.getClock();
    clock.unixTimestamp = 1_800_000_000n;
    client.svm.setClock(clock);

    const send = async (signer: TransactionSigner, ix: Instruction): Promise<void> => {
      const tx = await pipe(
        createTransactionMessage({ version: 0 }),
        (m) => setTransactionMessageFeePayerSigner(signer, m),
        (m) => client.svm.setTransactionMessageLifetimeUsingLatestBlockhash(m),
        (m) => appendTransactionMessageInstruction(ix, m),
        (m) => signTransactionMessageWithSigners(m),
      );
      const res = client.svm.sendTransaction(tx);
      if ('err' in res && typeof res.err === 'function') {
        throw new Error(`tx failed: ${res.toString()}`);
      }
    };

    await send(
      admin,
      initGlobalInstruction({
        programAddress: PROGRAM_ID,
        global: globalPda,
        admin,
        feeVault: feeVault.address,
        defaultFeeBps: 100,
        initialVirtualSol: 30_000_000_000n,
        initialVirtualTokens: 1_000_000_000_000n,
        graduationSolThreshold: 1_000_000_000n,
        protocolName: 'BlubberPump',
      }),
    );

    // Reject out-of-range integers before serialization.
    assert.throws(
      () =>
        setPresaleCapInstruction({
          programAddress: PROGRAM_ID,
          curve: curvePda,
          creator,
          buyer: buyer.address,
          maxSol: -1n,
        }),
      (err: unknown) => err instanceof BlubberError && err.kind === 'ArithmeticOverflow',
    );
    assert.throws(
      () =>
        setPresaleCapInstruction({
          programAddress: PROGRAM_ID,
          curve: curvePda,
          creator,
          buyer: buyer.address,
          maxSol: 1n << 64n,
        }),
      (err: unknown) => err instanceof BlubberError && err.kind === 'ArithmeticOverflow',
    );
    assert.throws(
      () =>
        initGlobalInstruction({
          programAddress: PROGRAM_ID,
          global: globalPda,
          admin,
          feeVault: feeVault.address,
          defaultFeeBps: 65_536,
          initialVirtualSol: 1n,
          initialVirtualTokens: 1n,
          graduationSolThreshold: 1n,
          protocolName: 'Bad',
        }),
      (err: unknown) => err instanceof BlubberError && err.kind === 'ArithmeticOverflow',
    );

    await send(
      creator,
      launchCurveInstruction({
        programAddress: PROGRAM_ID,
        global: globalPda,
        curve: curvePda,
        solVault: solVaultPda,
        mint,
        creator,
        name: 'Blubber Cat',
        symbol: 'BCAT',
        uri: 'https://example.com/bcat.json',
        feeSplits: [
          { recipient: creator.address, shareBps: 7_500 },
          { recipient: feeVault.address, shareBps: 2_500 },
        ],
      }),
    );

    const solVaultAfterLaunch = client.svm.getAccount(solVaultPda);
    assert.equal(solVaultAfterLaunch.exists, true);
    const solVaultRentFloor = solVaultAfterLaunch.lamports;
    assert.ok(solVaultRentFloor > 0n, 'launchCurve must prefund solVault to rent-exempt floor');

    // Exercise SetPresaleCap: add buyer -> attacker rejected -> remove with maxSol=0 -> re-add.
    await send(
      creator,
      setPresaleCapInstruction({
        programAddress: PROGRAM_ID,
        curve: curvePda,
        creator,
        buyer: buyer.address,
        maxSol: 2_000_000_000n,
      }),
    );
    await assert.rejects(
      send(
        attacker,
        buyInstruction({
          programAddress: PROGRAM_ID,
          global: globalPda,
          curve: curvePda,
          solVault: solVaultPda,
          buyer: attacker,
          feeVault: feeVault.address,
          solIn: 100_000_000n,
          minTokensOut: 1n,
        }),
      ),
      /custom program error: 0x3008/,
    );
    const curveWithPresale = client.svm.getAccount(curvePda);
    assert.equal(curveWithPresale.exists, true);
    await send(
      creator,
      setPresaleCapInstruction({
        programAddress: PROGRAM_ID,
        curve: curvePda,
        creator,
        buyer: buyer.address,
        maxSol: 0n,
      }),
    );
    const curveAfterRemove = client.svm.getAccount(curvePda);
    assert.equal(curveAfterRemove.exists, true);
    assert.ok(curveAfterRemove.data.length < curveWithPresale.data.length);
    client.svm.expireBlockhash();
    await send(
      creator,
      setPresaleCapInstruction({
        programAddress: PROGRAM_ID,
        curve: curvePda,
        creator,
        buyer: buyer.address,
        maxSol: 2_000_000_000n,
      }),
    );

    const curveBeforeBuy = client.svm.getAccount(curvePda);
    assert.equal(curveBeforeBuy.exists, true);
    const feeBeforeBuy = client.svm.getAccount(feeVault.address);
    assert.equal(feeBeforeBuy.exists, true);

    // First small buy (< 890,880 lamports) proves `solVault` started rent-exempt.
    await send(
      buyer,
      buyInstruction({
        programAddress: PROGRAM_ID,
        global: globalPda,
        curve: curvePda,
        solVault: solVaultPda,
        buyer,
        feeVault: feeVault.address,
        solIn: 500_000n,
        minTokensOut: 1n,
      }),
    );

    // Buy 1.05 SOL (total net > 1 SOL graduation threshold -> sets complete = true).
    await send(
      buyer,
      buyInstruction({
        programAddress: PROGRAM_ID,
        global: globalPda,
        curve: curvePda,
        solVault: solVaultPda,
        buyer,
        feeVault: feeVault.address,
        solIn: 1_050_000_000n,
        minTokensOut: 1n,
      }),
    );

    const curveAfterBuy = client.svm.getAccount(curvePda);
    assert.equal(curveAfterBuy.exists, true);
    assert.equal(
      curveAfterBuy.lamports,
      curveBeforeBuy.lamports,
      'buy SOL must go to solVaultPda, not curvePda rent balance',
    );
    const solVaultAfterBuy = client.svm.getAccount(solVaultPda);
    assert.equal(solVaultAfterBuy.exists, true);
    assert.equal(solVaultAfterBuy.lamports, solVaultRentFloor + 495_000n + 1_039_500_000n);
    const feeAfterBuy = client.svm.getAccount(feeVault.address);
    assert.equal(feeAfterBuy.exists, true);
    assert.equal(feeAfterBuy.lamports, feeBeforeBuy.lamports + 5_000n + 10_500_000n);

    // 1. Stream fixed-prefix reserves only (no metadata tail transferred).
    const completedPrefixes = await curveKit.fetchProgramFixedPrefixes(client, {
      where: { complete: true },
    });
    assert.equal(completedPrefixes.length, 1);
    assert.equal(completedPrefixes[0]?.data.real_sol_reserves, 1_039_995_000n);
    assert.equal(completedPrefixes[0]?.data.virtual_sol_reserves, 31_039_995_000n);
    const activePrefixes = await curveKit.fetchProgramFixedPrefixes(client, {
      where: { complete: false },
    });
    assert.equal(activePrefixes.length, 0);

    // 2. Update metadata URI (first with tag: null, then pushing 'graduated'), then graduate to CustomDex.
    await send(
      creator,
      updateMetadataInstruction({
        programAddress: PROGRAM_ID,
        curve: curvePda,
        creator,
        uri: 'https://arweave.net/bcat-v1.json',
        tag: null,
      }),
    );
    await send(
      creator,
      updateMetadataInstruction({
        programAddress: PROGRAM_ID,
        curve: curvePda,
        creator,
        uri: 'https://arweave.net/bcat-v2.json',
        tag: 'graduated',
      }),
    );
    await send(
      creator,
      graduateInstruction({
        programAddress: PROGRAM_ID,
        curve: curvePda,
        creator,
        target: { kind: 'customDex', label: 'meteora-dlmm', pool: pool.address },
      }),
    );
    await assert.rejects(
      send(
        creator,
        graduateInstruction({
          programAddress: PROGRAM_ID,
          curve: curvePda,
          creator,
          target: { kind: 'raydium', pool: pool.address },
        }),
      ),
      /custom program error: 0x3009/,
    );
    await assert.rejects(
      send(
        creator,
        updateMetadataInstruction({
          programAddress: PROGRAM_ID,
          curve: curvePda,
          creator,
          uri: 'https://evil.example/hijack.json',
          tag: null,
        }),
      ),
      /custom program error: 0x3009/,
    );

    const full = await curveKit.fetch(client, curvePda);
    assert.equal(full.data.symbol, 'BCAT');
    assert.equal(full.data.uri, 'https://arweave.net/bcat-v2.json');
    assert.deepEqual(full.data.tags, ['graduated']);
    assert.deepEqual(full.data.fee_splits, [
      { recipient: creator.address, share_bps: 7_500 },
      { recipient: feeVault.address, share_bps: 2_500 },
    ]);
    assert.equal(full.data.presale_allowlist.length, 0);
    assert.equal(full.data.graduation_ts, 1_800_000_000n);
    assert.deepEqual(full.data.graduation_target, {
      __kind: 'CustomDex',
      label: 'meteora-dlmm',
      pool: pool.address,
    });

    // 3. Launch a second curve, buy to threshold, and graduate to Raydium.
    await send(
      creator,
      launchCurveInstruction({
        programAddress: PROGRAM_ID,
        global: globalPda,
        curve: raydiumCurvePda,
        solVault: raydiumSolVaultPda,
        mint: raydiumMint,
        creator,
        name: 'Blubber Dog',
        symbol: 'BDOG',
        uri: 'https://example.com/bdog.json',
      }),
    );
    await send(
      buyer,
      buyInstruction({
        programAddress: PROGRAM_ID,
        global: globalPda,
        curve: raydiumCurvePda,
        solVault: raydiumSolVaultPda,
        buyer,
        feeVault: feeVault.address,
        solIn: 1_050_000_000n,
        minTokensOut: 1n,
      }),
    );
    await send(
      creator,
      graduateInstruction({
        programAddress: PROGRAM_ID,
        curve: raydiumCurvePda,
        creator,
        target: { kind: 'raydium', pool: pool.address },
      }),
    );
    const raydiumCurve = await curveKit.fetch(client, raydiumCurvePda);
    assert.deepEqual(raydiumCurve.data.graduation_target, {
      __kind: 'Raydium',
      pool: pool.address,
    });

    // 4. Batch fixed-prefix fetch & raw-wire view across both Curves.
    const batchPrefixes = await curveKit.fetchFixedPrefix(client, [curvePda, raydiumCurvePda]);
    assert.equal(batchPrefixes.length, 2);
    assert.equal(batchPrefixes[0]?.exists, true);
    assert.equal(batchPrefixes[1]?.exists, true);
    assert.equal(batchPrefixes[1]?.data.complete, true);

    const rawRaydiumCurve = client.svm.getAccount(raydiumCurvePda);
    assert.equal(rawRaydiumCurve.exists, true);
    const viewedRaydiumCurve = curveKit.view(rawRaydiumCurve);
    assert.equal(viewedRaydiumCurve.data.get('complete'), true);
    assert.equal(viewedRaydiumCurve.data.get('symbol'), 'BDOG');
    assert.equal(curveKit.viewVerified(rawRaydiumCurve).data.get('symbol'), 'BDOG');

    // 5. Multi-account AccountsRegistry scan returns GlobalConfig + both Curves.
    const allAccounts = await registryKit.fetchProgram(client);
    const namespaces = allAccounts.map((a) => a.namespace).sort();
    assert.deepEqual(
      namespaces,
      [Curve.namespace, Curve.namespace, GlobalConfig.namespace].sort(),
    );
  });
});
