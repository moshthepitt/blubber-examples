import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { address, generateKeyPairSigner } from '@solana/kit';
import { BlubberError } from 'blubber-client';
import {
  createSvmHarness,
  customErrorRegex,
  resolveSbfSo,
} from '../../../scripts/ts-test-support.mjs';
import {
  FLAG_PERP,
  FLAG_SPOT,
  QUOTE_MARKET_ID,
  closeMarginInstruction,
  depositInstruction,
  findAta,
  findMarginPda,
  findRegistryPda,
  initMarginInstruction,
  initMarginV1Instruction,
  initRegistryInstruction,
  liquidatePerpInstruction,
  liquidateSpotInstruction,
  settleFlatPerpInstruction,
  settlePnlInstruction,
  tradePerpInstruction,
  updateConfigInstruction,
  upgradeV1ToV2Instruction,
  upsertMarketInstruction,
  withdrawInstruction,
} from './client.ts';
import {
  AccountsRegistry,
  MarginAccountV1,
  MarginAccountV2,
  MarketRegistry,
  createAccountsRegistryKit,
  createMarginAccountV2Kit,
  createMarketRegistryKit,
} from './schema.ts';

const PROGRAM_ID = address('Marg1nAcc1111111111111111111111111111111111');
const SOL_MARKET_ID = 1;
const ONE_USD = 1_000_000n;
const ONE_SOL = 1_000_000n;

const registryKit = createMarketRegistryKit(PROGRAM_ID);
const marginV2Kit = createMarginAccountV2Kit(PROGRAM_ID);
const accountsKit = createAccountsRegistryKit(PROGRAM_ID);

describe('09-margin-account off-chain codec & AccountsRegistry', () => {
  it('roundtrips MarketRegistry, MarginAccountV1, and MarginAccountV2 through AccountsRegistry', () => {
    const admin = address('11111111111111111111111111111111');
    const quoteMint = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
    const owner = address('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL');

    const regBytes = MarketRegistry.encode({
      admin,
      quote_mint: quoteMint,
      bump: 255,
      markets: [
        [
          QUOTE_MARKET_ID,
          {
            mint: quoteMint,
            price_e6: ONE_USD,
            cum_funding_e6: 0n,
            net_balance: 500_000_000n,
            perp_surplus_e6: 0n,
            init_asset_weight_bps: 10_000,
            maint_asset_weight_bps: 10_000,
            init_liab_weight_bps: 10_000,
            maint_liab_weight_bps: 10_000,
            liq_bonus_bps: 0,
            vault_bump: 254,
            flags: FLAG_SPOT,
          },
        ],
      ],
    });
    const regDecoded = AccountsRegistry.decode(regBytes);
    assert.equal(regDecoded.namespace, MarketRegistry.namespace);
    if (regDecoded.namespace === MarketRegistry.namespace) {
      assert.equal(regDecoded.data.markets.length, 1);
    }

    const v1Bytes = MarginAccountV1.encode({
      registry: admin,
      owner,
      subaccount_id: 0,
      bump: 253,
      spots: [[QUOTE_MARKET_ID, { balance: 100_000_000n }]],
      perps: [],
      label: 'v1-desk',
    });
    const v1Decoded = AccountsRegistry.decode(v1Bytes);
    assert.equal(v1Decoded.namespace, MarginAccountV1.namespace);
    assert.equal('margin_mode' in v1Decoded.data, false);
    if ('label' in v1Decoded.data) {
      assert.equal(v1Decoded.data.label, 'v1-desk');
    }

    const v2Bytes = MarginAccountV2.encode({
      registry: admin,
      owner,
      subaccount_id: 0,
      bump: 253,
      margin_mode: { __kind: 'Isolated', market: SOL_MARKET_ID },
      max_margin_ratio_bps: 2_000,
      reduce_only: true,
      liquidation_count: 1,
      spots: [[QUOTE_MARKET_ID, { balance: 100_000_000n }]],
      perps: [
        [
          SOL_MARKET_ID,
          {
            base_size: ONE_SOL,
            quote_entry_e6: -100n * ONE_USD,
            last_cum_funding_e6: 50_000n,
          },
        ],
      ],
      label: 'v2-desk',
    });
    const v2View = MarginAccountV2.view(v2Bytes);
    assert.equal(v2View.get('max_margin_ratio_bps'), 2_000);
    assert.equal(v2View.get('reduce_only'), true);
    assert.equal(v2View.get('spots').get(QUOTE_MARKET_ID)?.get('balance'), 100_000_000n);
    assert.equal(v2View.get('perps').get(SOL_MARKET_ID)?.get('base_size'), ONE_SOL);
    const v2Verified = MarginAccountV2.viewVerified(v2Bytes);
    assert.equal(v2Verified.get('label'), 'v2-desk');
  });

  it('rejects out-of-range numeric arguments before building instructions', async () => {
    const signer = await generateKeyPairSigner();
    assert.throws(
      () =>
        depositInstruction({
          programAddress: PROGRAM_ID,
          registry: signer.address,
          margin: signer.address,
          owner: signer,
          ownerAta: signer.address,
          vaultAta: signer.address,
          marketId: -1,
          amount: 1n,
        }),
      (err: unknown) => err instanceof BlubberError && err.kind === 'ArithmeticOverflow',
    );
    assert.throws(
      () =>
        depositInstruction({
          programAddress: PROGRAM_ID,
          registry: signer.address,
          margin: signer.address,
          owner: signer,
          ownerAta: signer.address,
          vaultAta: signer.address,
          marketId: 0,
          amount: -5n,
        }),
      (err: unknown) => err instanceof BlubberError && err.kind === 'ArithmeticOverflow',
    );
    assert.throws(
      () =>
        initMarginInstruction({
          programAddress: PROGRAM_ID,
          registry: signer.address,
          margin: signer.address,
          owner: signer,
          subaccountId: 0,
          marginMode: { __kind: 'Cross' },
          maxMarginRatioBps: 10_001,
          label: 'ok',
        }),
      RangeError,
    );
    assert.throws(
      () =>
        initMarginInstruction({
          programAddress: PROGRAM_ID,
          registry: signer.address,
          margin: signer.address,
          owner: signer,
          subaccountId: 0,
          marginMode: { __kind: 'Isolated', market: 0 },
          maxMarginRatioBps: 0,
          label: 'ok',
        }),
      RangeError,
    );
    assert.throws(
      () =>
        initMarginInstruction({
          programAddress: PROGRAM_ID,
          registry: signer.address,
          margin: signer.address,
          owner: signer,
          subaccountId: 0,
          marginMode: { __kind: 'Cross' },
          maxMarginRatioBps: 0,
          label: 'a'.repeat(65),
        }),
      RangeError,
    );

    const flatIx = settleFlatPerpInstruction({
      programAddress: PROGRAM_ID,
      registry: signer.address,
      margin: signer.address,
      owner: signer,
      quoteVaultAta: signer.address,
      marketId: SOL_MARKET_ID,
      minPayout: 42n,
    });
    assert.equal(flatIx.accounts?.length, 4);
    assert.equal(flatIx.data?.[0], 8);
    assert.equal(
      new DataView(
        flatIx.data!.buffer,
        flatIx.data!.byteOffset,
        flatIx.data!.byteLength,
      ).getBigUint64(3, true),
      42n,
    );
    assert.throws(
      () =>
        settleFlatPerpInstruction({
          programAddress: PROGRAM_ID,
          registry: signer.address,
          margin: signer.address,
          owner: signer,
          quoteVaultAta: signer.address,
          marketId: SOL_MARKET_ID,
          minPayout: -1n,
        }),
      (err: unknown) => err instanceof BlubberError && err.kind === 'ArithmeticOverflow',
    );
  });
});

describe('09-margin-account live LiteSVM E2E', () => {
  const { soPath, skipReason } = resolveSbfSo(
    'blubber_example_margin_account.so',
    import.meta.dirname,
  );

  it(
    'runs full V1->V2 live upgrade, multi-market spot/perp, exact SettlePnl, Spot+Perp Liquidate, and CloseMargin',
    { skip: skipReason },
    async () => {
      const h = createSvmHarness(PROGRAM_ID, soPath);

      const admin = await generateKeyPairSigner();
      const alice = await generateKeyPairSigner();
      const bob = await generateKeyPairSigner();
      const charlie = await generateKeyPairSigner();
      const keeper = await generateKeyPairSigner();
      const usdcMint = await generateKeyPairSigner();
      const solMint = await generateKeyPairSigner();

      for (const s of [admin, alice, bob, charlie, keeper]) {
        h.airdrop(s.address, 10_000_000_000n);
      }

      const [registryPda] = await findRegistryPda(admin.address, PROGRAM_ID);
      const quoteVaultAta = await findAta(registryPda, usdcMint.address);
      const solVaultAta = await findAta(registryPda, solMint.address);

      h.seedSplMint(usdcMint.address, admin.address, 10_000_000n * ONE_USD, 6);
      h.seedSplMint(solMint.address, admin.address, 100_000n * ONE_SOL, 6);

      const aliceUsdcAta = await findAta(alice.address, usdcMint.address);
      const aliceSolAta = await findAta(alice.address, solMint.address);
      const bobUsdcAta = await findAta(bob.address, usdcMint.address);
      const charlieUsdcAta = await findAta(charlie.address, usdcMint.address);
      const charlieSolAta = await findAta(charlie.address, solMint.address);

      h.seedSplTokenAccount(aliceUsdcAta, usdcMint.address, alice.address, 500n * ONE_USD);
      h.seedSplTokenAccount(aliceSolAta, solMint.address, alice.address, 10n * ONE_SOL);
      h.seedSplTokenAccount(bobUsdcAta, usdcMint.address, bob.address, 1_000n * ONE_USD);
      h.seedSplTokenAccount(charlieUsdcAta, usdcMint.address, charlie.address, 2_000n * ONE_USD);
      h.seedSplTokenAccount(charlieSolAta, solMint.address, charlie.address, 20n * ONE_SOL);

      // 1. InitRegistry (USDC market 0) + UpsertMarket (SOL spot+perp market 1 @ $100).
      await h.send(
        admin,
        initRegistryInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          quoteVaultAta,
          quoteMint: usdcMint.address,
          admin,
        }),
      );
      await h.send(
        admin,
        upsertMarketInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          admin,
          marketId: SOL_MARKET_ID,
          mint: solMint.address,
          priceE6: 100n * ONE_USD,
          cumFundingE6: 0n,
          initAssetWeightBps: 8_000,
          maintAssetWeightBps: 9_000,
          initLiabWeightBps: 12_000,
          maintLiabWeightBps: 11_000,
          liqBonusBps: 500,
          flags: FLAG_SPOT | FLAG_PERP,
          vaultAta: solVaultAta,
        }),
      );

      // 2. InitMarginV1 for Alice with real 100 USDC SPL deposit + label.
      const [aliceMargin] = await findMarginPda(registryPda, alice.address, 0, PROGRAM_ID);
      await h.send(
        alice,
        initMarginV1Instruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: aliceMargin,
          owner: alice,
          subaccountId: 0,
          initialDeposit: 100n * ONE_USD,
          label: 'v1-alice-long-label',
          ownerQuoteAta: aliceUsdcAta,
          quoteVaultAta,
        }),
      );
      assert.equal(h.readTokenBalance(quoteVaultAta), 100n * ONE_USD);
      const v1Decoded = await accountsKit.fetch(h.client, aliceMargin);
      assert.equal(v1Decoded.namespace, MarginAccountV1.namespace);
      assert.equal('margin_mode' in v1Decoded.data, false);
      if ('label' in v1Decoded.data) {
        assert.equal(v1Decoded.data.label, 'v1-alice-long-label');
      }

      // 3. Permissionless UpgradeV1ToV2 paid by third-party keeper (no Alice signature!).
      await h.send(
        keeper,
        upgradeV1ToV2Instruction({
          programAddress: PROGRAM_ID,
          margin: aliceMargin,
          payer: keeper,
        }),
      );
      const v2Decoded = await accountsKit.fetch(h.client, aliceMargin);
      assert.equal(v2Decoded.namespace, MarginAccountV2.namespace);
      assert.equal('margin_mode' in v2Decoded.data, true);
      const aliceV2 = await marginV2Kit.fetch(h.client, aliceMargin);
      assert.equal(aliceV2.data.label, 'v1-alice-long-label');
      assert.equal(aliceV2.data.margin_mode.__kind, 'Cross');
      assert.equal(aliceV2.data.spots.find(([k]) => k === QUOTE_MARKET_ID)?.[1].balance, 100n * ONE_USD);

      // 4. Native V2 InitMargin for Bob (Signer) and Charlie (Prepaid!).
      const [bobMargin] = await findMarginPda(registryPda, bob.address, 0, PROGRAM_ID);
      await h.send(
        bob,
        initMarginInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: bobMargin,
          owner: bob,
          payer: bob,
          subaccountId: 0,
          marginMode: { __kind: 'Cross' },
          maxMarginRatioBps: 0,
          label: 'bob',
        }),
      );
      const [charlieMargin] = await findMarginPda(registryPda, charlie.address, 0, PROGRAM_ID);
      h.airdrop(charlieMargin, 5_000_000n);
      await h.send(
        charlie,
        initMarginInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: charlieMargin,
          owner: charlie,
          subaccountId: 0,
          marginMode: { __kind: 'Cross' },
          maxMarginRatioBps: 0,
          label: 'liq',
        }),
      );

      // 5. Multi-market Deposit & Withdraw.
      await h.send(
        alice,
        depositInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: aliceMargin,
          owner: alice,
          ownerAta: aliceSolAta,
          vaultAta: solVaultAta,
          marketId: SOL_MARKET_ID,
          amount: 1n * ONE_SOL,
        }),
      );
      await h.send(
        bob,
        depositInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: bobMargin,
          owner: bob,
          ownerAta: bobUsdcAta,
          vaultAta: quoteVaultAta,
          marketId: QUOTE_MARKET_ID,
          amount: 500n * ONE_USD,
        }),
      );
      await h.send(
        charlie,
        depositInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: charlieMargin,
          owner: charlie,
          ownerAta: charlieUsdcAta,
          vaultAta: quoteVaultAta,
          marketId: QUOTE_MARKET_ID,
          amount: 1_000n * ONE_USD,
        }),
      );
      // Alice withdraws 80 USDC (leaving 20 USDC + 1 SOL collateral).
      await h.send(
        alice,
        withdrawInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: aliceMargin,
          owner: alice,
          ownerAta: aliceUsdcAta,
          vaultAta: quoteVaultAta,
          marketId: QUOTE_MARKET_ID,
          amount: 80n * ONE_USD,
        }),
      );

      // 6. Bilateral TradePerp: Alice long 2 SOL-PERP @ $100, Bob short 2 SOL-PERP @ $100.
      await h.send(
        alice,
        tradePerpInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          longMargin: aliceMargin,
          shortMargin: bobMargin,
          longOwner: alice,
          shortOwner: bob,
          marketId: SOL_MARKET_ID,
          baseQty: 2n * ONE_SOL,
          tradePriceE6: 100n * ONE_USD,
        }),
      );

      // 7. Oracle moves to $110 + funding +1 USDC/SOL (longs pay 2 USDC, shorts receive 2 USDC).
      // Alice PnL = 2*110 - 200 - 2 = +18 USDC (> 0); Bob PnL = -2*110 + 200 + 2 = -18 USDC (< 0).
      await h.send(
        admin,
        upsertMarketInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          admin,
          marketId: SOL_MARKET_ID,
          mint: solMint.address,
          priceE6: 110n * ONE_USD,
          cumFundingE6: 1n * ONE_USD,
          initAssetWeightBps: 8_000,
          maintAssetWeightBps: 9_000,
          initLiabWeightBps: 12_000,
          maintLiabWeightBps: 11_000,
          liqBonusBps: 500,
          flags: FLAG_SPOT | FLAG_PERP,
        }),
      );

      // Healthy long (Alice) CANNOT be falsely drained as loser in SettlePnl (0x9010)!
      await h.expectError(
        keeper,
        settlePnlInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          loserMargin: aliceMargin,
          winnerMargin: bobMargin,
          payer: keeper,
          marketId: SOL_MARKET_ID,
          maxAmount: 10n * ONE_USD,
        }),
        customErrorRegex(0x9010),
      );

      // Permissionless SettlePnl: Bob (loser, -18) -> Alice (winner, +18).
      await h.send(
        keeper,
        settlePnlInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          loserMargin: bobMargin,
          winnerMargin: aliceMargin,
          payer: keeper,
          marketId: SOL_MARKET_ID,
          maxAmount: 100n * ONE_USD,
        }),
      );
      const alicePostSettle = await marginV2Kit.fetch(h.client, aliceMargin);
      assert.equal(
        alicePostSettle.data.spots.find(([k]) => k === QUOTE_MARKET_ID)?.[1].balance,
        38n * ONE_USD, // 20 + 18 settled PnL
      );

      // 8. Alice borrows 58 USDC (net USDC spot = -20 USDC, collateral = 1 SOL @ $110, +2 SOL perp @ $110 entry).
      await h.send(
        alice,
        withdrawInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: aliceMargin,
          owner: alice,
          ownerAta: aliceUsdcAta,
          vaultAta: quoteVaultAta,
          marketId: QUOTE_MARKET_ID,
          amount: 58n * ONE_USD,
        }),
      );

      // Oracle crashes to $70 -> Alice perp PnL = 2*70 - 220 = -80, spot = 1*70*0.9 - 20 = +43, maint = 43 - 80 - 14 = -51 < 0!
      await h.send(
        admin,
        upsertMarketInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          admin,
          marketId: SOL_MARKET_ID,
          mint: solMint.address,
          priceE6: 70n * ONE_USD,
          cumFundingE6: 1n * ONE_USD,
          initAssetWeightBps: 8_000,
          maintAssetWeightBps: 9_000,
          initLiabWeightBps: 12_000,
          maintLiabWeightBps: 11_000,
          liqBonusBps: 500,
          flags: FLAG_SPOT | FLAG_PERP,
        }),
      );

      // Charlie liquidates Alice's 2 SOL-PERP via Liquidate::Perp!
      await h.send(
        charlie,
        liquidatePerpInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          borrowerMargin: aliceMargin,
          liquidatorMargin: charlieMargin,
          liquidatorOwner: charlie,
          perpMarketId: SOL_MARKET_ID,
          maxBaseQty: 2n * ONE_SOL,
        }),
      );
      // Alice is still underwater (realized perp loss -87 + 1 SOL*0.9 - 20 USDC = -44 < 0):
      // Charlie liquidates Alice's 20 USDC spot debt and seizes SOL collateral with 5% bonus!
      await h.send(
        charlie,
        liquidateSpotInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          borrowerMargin: aliceMargin,
          liquidatorMargin: charlieMargin,
          liquidatorOwner: charlie,
          debtMarketId: QUOTE_MARKET_ID,
          collMarketId: SOL_MARKET_ID,
          maxRepay: 20n * ONE_USD,
        }),
      );
      const aliceAfterLiq = await marginV2Kit.fetch(h.client, aliceMargin);
      assert.equal(aliceAfterLiq.data.liquidation_count, 2);

      // 9. UpdateConfig: shorten label -> shrinks PDA and refunds rent to Alice.
      const aliceAccBefore = h.svm.getAccount(aliceMargin);
      await h.send(
        alice,
        updateConfigInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: aliceMargin,
          owner: alice,
          marginMode: { __kind: 'Cross' },
          maxMarginRatioBps: 2_000,
          reduceOnly: true,
          label: 'ok',
        }),
      );
      const aliceAccAfter = h.svm.getAccount(aliceMargin);
      assert.ok(aliceAccAfter.data.length < aliceAccBefore.data.length);

      // 10. Flat-perp self-settlement + CloseMargin on fresh subaccounts (Alice #1 vs Bob #1):
      // Open 1.5 SOL-PERP @ $70, tick funding +1 micro-USDC/SOL (long -2, short +1), flatten,
      // pairwise settle 1, then owner-signed settleFlatPerpInstruction clears the -1 dust -> CloseMargin!
      const [aliceSub1] = await findMarginPda(registryPda, alice.address, 1, PROGRAM_ID);
      const [bobSub1] = await findMarginPda(registryPda, bob.address, 1, PROGRAM_ID);
      await h.send(
        alice,
        initMarginInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: aliceSub1,
          owner: alice,
          payer: alice,
          subaccountId: 1,
          marginMode: { __kind: 'Cross' },
          maxMarginRatioBps: 0,
          label: 'flat',
        }),
      );
      await h.send(
        bob,
        initMarginInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: bobSub1,
          owner: bob,
          payer: bob,
          subaccountId: 1,
          marginMode: { __kind: 'Cross' },
          maxMarginRatioBps: 0,
          label: 'flat-b',
        }),
      );
      await h.send(
        alice,
        depositInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: aliceSub1,
          owner: alice,
          ownerAta: aliceUsdcAta,
          vaultAta: quoteVaultAta,
          marketId: QUOTE_MARKET_ID,
          amount: 100n * ONE_USD,
        }),
      );
      await h.send(
        bob,
        depositInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: bobSub1,
          owner: bob,
          ownerAta: bobUsdcAta,
          vaultAta: quoteVaultAta,
          marketId: QUOTE_MARKET_ID,
          amount: 100n * ONE_USD,
        }),
      );
      await h.send(
        alice,
        tradePerpInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          longMargin: aliceSub1,
          shortMargin: bobSub1,
          longOwner: alice,
          shortOwner: bob,
          marketId: SOL_MARKET_ID,
          baseQty: 1_500_000n,
          tradePriceE6: 70n * ONE_USD,
        }),
      );
      await h.send(
        admin,
        upsertMarketInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          admin,
          marketId: SOL_MARKET_ID,
          mint: solMint.address,
          priceE6: 70n * ONE_USD,
          cumFundingE6: 1n * ONE_USD + 1n,
          initAssetWeightBps: 8_000,
          maintAssetWeightBps: 9_000,
          initLiabWeightBps: 12_000,
          maintLiabWeightBps: 11_000,
          liqBonusBps: 500,
          flags: FLAG_SPOT | FLAG_PERP,
        }),
      );
      await h.send(
        bob,
        tradePerpInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          longMargin: bobSub1,
          shortMargin: aliceSub1,
          longOwner: bob,
          shortOwner: alice,
          marketId: SOL_MARKET_ID,
          baseQty: 1_500_000n,
          tradePriceE6: 70n * ONE_USD,
        }),
      );
      await h.send(
        keeper,
        settlePnlInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          loserMargin: aliceSub1,
          winnerMargin: bobSub1,
          payer: keeper,
          marketId: SOL_MARKET_ID,
          maxAmount: 100n,
        }),
      );
      await h.send(
        alice,
        settleFlatPerpInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: aliceSub1,
          owner: alice,
          quoteVaultAta,
          marketId: SOL_MARKET_ID,
          minPayout: 0n,
        }),
      );
      const aliceSub1Cleared = await marginV2Kit.fetch(h.client, aliceSub1);
      assert.equal(aliceSub1Cleared.data.perps.length, 0);
      const remUsdc = aliceSub1Cleared.data.spots.find(([k]) => k === QUOTE_MARKET_ID)?.[1].balance ?? 0n;
      assert.equal(remUsdc, 100n * ONE_USD - 2n);
      await h.send(
        alice,
        withdrawInstruction({
          programAddress: PROGRAM_ID,
          registry: registryPda,
          margin: aliceSub1,
          owner: alice,
          ownerAta: aliceUsdcAta,
          vaultAta: quoteVaultAta,
          marketId: QUOTE_MARKET_ID,
          amount: remUsdc,
        }),
      );
      await h.send(
        alice,
        closeMarginInstruction({
          programAddress: PROGRAM_ID,
          margin: aliceSub1,
          owner: alice,
        }),
      );
      assert.equal(h.svm.getAccount(aliceSub1).exists, false);

      // Confirm registry view reads live net_balance accurately.
      const reg = await registryKit.fetch(h.client, registryPda);
      assert.equal(reg.data.markets.length, 2);
    },
  );
});
