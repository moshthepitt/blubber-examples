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
import {
  buyInstruction,
  findCurvePda,
  findGlobalPda,
  findSolVaultPda,
  initGlobalInstruction,
  launchCurveInstruction,
} from './client.ts';
import {
  AccountsRegistry,
  Curve,
  GlobalConfig,
  fetchCurve,
  fetchProgramAccountsRegistry,
  fetchProgramCurveFixedPrefixes,
} from './schema.ts';

const PROGRAM_ID = address('LaunchPad1111111111111111111111111111111111');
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
  const requireSbf = process.env.REQUIRE_SBF === '1';
  const skipReason =
    !requireSbf && !existsSync(SO_PATH)
      ? `compiled SBF binary not found at ${SO_PATH} (run scripts/sbf-stack-check.sh)`
      : false;

  it('launches curve, executes 0-heap buy, streams fixed-prefix reserves, and fetches via AccountsRegistry', { skip: skipReason }, async () => {
    assert.ok(existsSync(SO_PATH), `REQUIRE_SBF=1 but missing ${SO_PATH}`);
    const client = createClient().use(litesvmConnection());
    client.svm.addProgramFromFile(PROGRAM_ID, SO_PATH);

    const admin = await generateKeyPairSigner();
    const creator = await generateKeyPairSigner();
    const buyer = await generateKeyPairSigner();
    const feeVault = await generateKeyPairSigner();
    const mint = await generateKeyPairSigner();
    client.svm.airdrop(admin.address, lamports(10_000_000_000n));
    client.svm.airdrop(creator.address, lamports(10_000_000_000n));
    client.svm.airdrop(buyer.address, lamports(10_000_000_000n));
    client.svm.airdrop(feeVault.address, lamports(1_000_000n));

    const globalPda = await findGlobalPda(PROGRAM_ID);
    const curvePda = await findCurvePda(mint.address, PROGRAM_ID);
    const solVaultPda = await findSolVaultPda(mint.address, PROGRAM_ID);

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
        graduationSolThreshold: 85_000_000_000n,
        protocolName: 'BlubberPump',
      }),
    );

    await send(
      creator,
      launchCurveInstruction({
        programAddress: PROGRAM_ID,
        global: globalPda,
        curve: curvePda,
        mint,
        creator,
        name: 'Blubber Cat',
        symbol: 'BCAT',
        uri: 'https://example.com/bcat.json',
      }),
    );

    const curveBeforeBuy = client.svm.getAccount(curvePda);
    assert.equal(curveBeforeBuy.exists, true);

    await send(
      buyer,
      buyInstruction({
        programAddress: PROGRAM_ID,
        global: globalPda,
        curve: curvePda,
        solVault: solVaultPda,
        buyer,
        feeVault: feeVault.address,
        solIn: 1_000_000_000n,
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
    assert.equal(solVaultAfterBuy.lamports, 990_000_000n);

    // 1. Stream fixed-prefix reserves only (no metadata tail transferred).
    const prefixes = await fetchProgramCurveFixedPrefixes(client, PROGRAM_ID, {
      where: { complete: false },
    });
    assert.equal(prefixes.length, 1);
    assert.equal(prefixes[0]?.data.real_sol_reserves, 990_000_000n);
    assert.equal(prefixes[0]?.data.virtual_sol_reserves, 30_990_000_000n);
    const completedPrefixes = await fetchProgramCurveFixedPrefixes(client, PROGRAM_ID, {
      where: { complete: true },
    });
    assert.equal(completedPrefixes.length, 0);

    // 2. Full account fetch + multi-account AccountsRegistry scan.
    const full = await fetchCurve(client, curvePda, { programAddress: PROGRAM_ID });
    assert.equal(full.data.symbol, 'BCAT');

    const allAccounts = await fetchProgramAccountsRegistry(client, PROGRAM_ID);
    const namespaces = allAccounts.map((a) => a.namespace).sort();
    assert.deepEqual(namespaces, [Curve.namespace, GlobalConfig.namespace].sort());
  });
});
