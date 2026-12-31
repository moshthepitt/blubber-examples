import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { address, generateKeyPairSigner } from '@solana/kit';
import {
  createSvmHarness,
  customErrorRegex,
  findAta,
  resolveSbfSo,
} from '../../../scripts/ts-test-support.mjs';
import {
  MAX_TOTAL_SETS,
  TradeSide,
  addOutcomesInstruction,
  closeMarketInstruction,
  closePortfolioInstruction,
  createMarketInstruction,
  decodeLiveOdds,
  disputeOutcomeInstruction,
  findMarketPda,
  findPortfolioPda,
  initPortfolioInstruction,
  marketLiveOddsSliceLength,
  proposeOutcomeInstruction,
  quoteBuyNo,
  quoteBuyYes,
  quoteSellYes,
  redeemInstruction,
  releaseCollateralInstruction,
  resolveMarketInstruction,
  tradeInstruction,
  updateEvidenceInstruction,
  withdrawLpAndFeesInstruction,
} from './client.ts';
import {
  Market,
  UserPortfolio,
  createMarketKit,
  createUserPortfolioKit,
} from './schema.ts';

const PROGRAM_ID = address('PredMkt888888888888888888888888888888888888');
const marketKit = createMarketKit(PROGRAM_ID);
const portfolioKit = createUserPortfolioKit(PROGRAM_ID);
const { soPath, skipReason } = resolveSbfSo(
  'blubber_example_prediction_market.so',
  import.meta.dirname,
);

describe('08-prediction-market off-chain codec, quoters & < 1 KiB dataSlice', () => {
  it('encodes/decodes Market + UserPortfolio and streams N = 100 live odds in 1,001 B', () => {
    const auth = address('11111111111111111111111111111111');
    const arbiter = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
    const mint = address('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL');
    const reserves = Array.from({ length: 100 }, (_, i) => 100_000n + BigInt(i) * 500n);
    const labels = Array.from({ length: 100 }, (_, i) => `Candidate ${i}`);

    const bytes = Market.encode({
      authority: auth,
      arbiter,
      collateral_mint: mint,
      market_id: 42n,
      close_ts: 20_000n,
      liveness_secs: 3_600,
      fee_bps: 100,
      outcome_count: 100,
      bump: 254,
      lp_withdrawn: false,
      bond_amount: 50_000n,
      total_sets: 150_000n,
      accrued_fees: 250n,
      lp_claimable: 0n,
      outstanding_claims: 0n,
      created_slot: 10n,
      reserves,
      question: 'Who wins the 100-candidate election?',
      outcome_labels: labels,
      resolution: {
        __kind: 'Proposed',
        value: {
          outcome: 7,
          proposer: auth,
          proposed_ts: 20_100n,
          evidence_uri: 'https://ipfs.io/ipfs/QmProof',
        },
      },
    });

    const decoded = Market.decode(bytes);
    assert.equal(decoded.outcome_count, 100);
    assert.equal(decoded.outcome_labels[99], 'Candidate 99');
    assert.equal(decoded.resolution.__kind, 'Proposed');

    // dataSlice(0, 1001) decodes all 100 live reserves + probabilities without touching labels.
    const sliceLen = marketLiveOddsSliceLength(100);
    assert.equal(sliceLen, 1_001);
    const odds = decodeLiveOdds(bytes.subarray(0, sliceLen));
    assert.equal(odds.outcomeCount, 100);
    assert.equal(odds.reserves[0], 100_000n);
    assert.equal(odds.reserves[99], 149_500n);
    const probSum = odds.probabilities.reduce((a, b) => a + b, 0);
    assert.ok(Math.abs(probSum - 1.0) < 1e-9);
    assert.ok(odds.probabilities[0]! > odds.probabilities[99]!);

    // Hardened decodeLiveOdds rejects bad WIRE_VERSION, flags, used_len, and var_dir[0].
    const badVersion = bytes.subarray(0, sliceLen).slice();
    badVersion[12] = 1;
    assert.throws(() => decodeLiveOdds(badVersion), /Unsupported Market header/);

    const badFlags = bytes.subarray(0, sliceLen).slice();
    badFlags[13] = 1;
    assert.throws(() => decodeLiveOdds(badFlags), /Unsupported Market header/);

    const badUsedLen = bytes.subarray(0, sliceLen).slice();
    new DataView(badUsedLen.buffer).setUint32(8, sliceLen - 1, true);
    assert.throws(() => decodeLiveOdds(badUsedLen), /used_len/);

    const badVarDir0 = bytes.subarray(0, sliceLen).slice();
    new DataView(badVarDir0.buffer).setUint32(185, 4 + 8 * 99, true);
    assert.throws(() => decodeLiveOdds(badVarDir0), /directory span mismatch/);

    // UserPortfolio sparse NegRisk roundtrip (incarnation-bound).
    const pfBytes = UserPortfolio.encode({
      owner: auth,
      bump: 253,
      markets: [
        [
          auth,
          {
            created_slot: 10n,
            close_ts: 20_000n,
            base_shares: 10_000n,
            deltas: [[0, -10_000n], [5, 2_500n]],
          },
        ],
      ],
    });
    const pf = UserPortfolio.decode(pfBytes);
    assert.equal(pf.markets[0]?.[1].base_shares, 10_000n);
    assert.equal(pf.markets[0]?.[1].deltas.length, 2);
  });

  it('off-chain quoteBuyYes, quoteSellYes, and quoteBuyNo agree with exact FPMM math', () => {
    assert.equal(quoteBuyYes([100_000n], 0, 1_000n, 100), null);
    assert.equal(quoteSellYes([100_000n], 0, 1_000n, 100), null);
    assert.equal(quoteBuyNo([100_000n], 0, 1_000n, 100), null);
    const reserves = [100_000n, 100_000n, 100_000n];
    // Input validation guards: outcome, feeBps, reserve bounds, max outcomes > 128.
    const tooMany = Array.from({ length: 129 }, () => 100_000n);
    assert.equal(quoteBuyYes(tooMany, 0, 1_000n, 100), null);
    assert.equal(quoteSellYes(reserves, 1.5, 1_000n, 100), null);
    assert.equal(quoteBuyNo(reserves, -1, 1_000n, 100), null);
    assert.equal(quoteBuyYes(reserves, 0, 1_000n, 1_001), null);
    assert.equal(quoteSellYes(reserves, 0, 1_000n, -1), null);
    assert.equal(quoteBuyNo([999n, 100_000n], 0, 1_000n, 100), null);
    assert.equal(quoteBuyYes([100_000n, 1_000_000_000_000_001n], 0, 1_000n, 100), null);
    const buyYes = quoteBuyYes(reserves, 0, 10_102n, 100);
    assert.ok(buyYes !== null);
    assert.ok(buyYes.sharesOut > buyYes.netIn);

    const sellYes = quoteSellYes(reserves, 0, 5_000n, 100);
    assert.ok(sellYes !== null);
    assert.ok(sellYes.sharesIn <= 5_000n && sellYes.netPayout > 0n);

    const buyNo = quoteBuyNo(reserves, 0, 10_000n, 100);
    assert.ok(buyNo !== null);
    assert.ok(buyNo.grossCollateral <= 10_000n);
    assert.equal(buyNo.noSharesOut, buyNo.netCollateral + buyNo.drain);
    assert.ok(buyNo.fee * 10_000n >= buyNo.grossCollateral * 100n);

    // On-chain MAX_TOTAL_SETS (10^15) cap parity in quoteBuyYes and quoteBuyNo.
    assert.equal(MAX_TOTAL_SETS, 1_000_000_000_000_000n);
    assert.equal(quoteBuyYes(reserves, 0, 10_000n, 0, MAX_TOTAL_SETS - 5_000n), null);
    assert.ok(quoteBuyYes(reserves, 0, 5_000n, 0, MAX_TOTAL_SETS - 5_000n) !== null);
    assert.equal(quoteBuyNo(reserves, 0, 10_000n, 0, MAX_TOTAL_SETS), null);
    const cappedNo = quoteBuyNo(reserves, 0, 50_000n, 0, MAX_TOTAL_SETS - 1_000n);
    assert.ok(cappedNo !== null);
    assert.ok(cappedNo.netCollateral <= 1_000n);
  });
});

describe('08-prediction-market live LiteSVM E2E', () => {
  it(
    'runs multi-tx 100-outcome market (<1,232 B txs), BuyYes/BuyNo/SellYes/ReleaseCollateral, UpdateEvidence, Dispute->Resolve, Redeem, Withdraw, Close, and Invalid path',
    { skip: skipReason },
    async () => {
      const h = createSvmHarness(PROGRAM_ID, soPath);
      h.setClock(1_000n, 10n);

      const authority = await generateKeyPairSigner();
      const arbiter = await generateKeyPairSigner();
      const alice = await generateKeyPairSigner();
      const bob = await generateKeyPairSigner();
      const mint = await generateKeyPairSigner();

      for (const s of [authority, arbiter, alice, bob]) {
        h.airdrop(s.address, 10_000_000_000n);
      }
      h.seedSplMint(mint.address, authority.address, 100_000_000n, 6);

      const authAta = await findAta(authority.address, mint.address);
      const aliceAta = await findAta(alice.address, mint.address);
      const bobAta = await findAta(bob.address, mint.address);
      h.seedSplTokenAccount(authAta, mint.address, authority.address, 50_000_000n);
      h.seedSplTokenAccount(aliceAta, mint.address, alice.address, 5_000_000n);
      h.seedSplTokenAccount(bobAta, mint.address, bob.address, 5_000_000n);

      // -----------------------------------------------------------------------
      // Market 1: Multi-tx 100-outcome market inside real 1,232 B Solana txs!
      // -----------------------------------------------------------------------
      const [market100] = await findMarketPda(authority.address, 1n, PROGRAM_ID);
      const vault100 = await findAta(market100, mint.address);
      const [alicePf] = await findPortfolioPda(alice.address, PROGRAM_ID);
      const [bobPf] = await findPortfolioPda(bob.address, PROGRAM_ID);

      const allLabels = Array.from({ length: 100 }, (_, i) => `Option-${i.toString().padStart(2, '0')}`);

      // Batch 0 (25 outcomes, unseeded -> initialLiquidity = 0)
      await h.send(
        authority,
        createMarketInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          vaultAta: vault100,
          collateralMint: mint.address,
          authority,
          authorityAta: authAta,
          marketId: 1n,
          arbiter: arbiter.address,
          closeTs: 5_000n,
          livenessSecs: 600,
          feeBps: 100,
          bondAmount: 50_000n,
          initialLiquidity: 0n,
          question: 'Which of 100 candidates wins?',
          labels: allLabels.slice(0, 25),
        }),
      );
      // Batches 1, 2 (unseeded) + Batch 3 (final 25 outcomes + seed 500,000 USDC!)
      for (const [start, end, seed] of [
        [25, 50, 0n],
        [50, 75, 0n],
        [75, 100, 500_000n],
      ] as const) {
        await h.send(
          authority,
          addOutcomesInstruction({
            programAddress: PROGRAM_ID,
            market: market100,
            vaultAta: vault100,
            authority,
            authorityAta: authAta,
            initialLiquidity: seed,
            labels: allLabels.slice(start, end),
          }),
        );
      }

      // Stream all 100 live odds via < 1 KiB dataSlice directly from live SVM bytes.
      const raw100 = h.getAccountData(market100);
      const odds100 = decodeLiveOdds(raw100.subarray(0, marketLiveOddsSliceLength(100)));
      assert.equal(odds100.outcomeCount, 100);
      assert.equal(odds100.totalSets, 500_000n);
      assert.equal(odds100.reserves[99], 500_000n);

      // Init global portfolios for Alice & Bob.
      await h.send(alice, initPortfolioInstruction({ programAddress: PROGRAM_ID, portfolio: alicePf, owner: alice }));
      await h.send(bob, initPortfolioInstruction({ programAddress: PROGRAM_ID, portfolio: bobPf, owner: bob }));

      // Alice: BuyYes on outcome 0 (20,000 USDC)
      const qBuyYes = quoteBuyYes(odds100.reserves, 0, 20_000n, 100, odds100.totalSets);
      assert.ok(qBuyYes !== null);
      await h.send(
        alice,
        tradeInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          portfolio: alicePf,
          vaultAta: vault100,
          traderAta: aliceAta,
          trader: alice,
          side: TradeSide.BuyYes,
          outcome: 0,
          amount: 20_000n,
          limit: qBuyYes.sharesOut,
        }),
      );

      // Alice: BuyNo on outcome 1 and BuyNo on outcome 2 -> then O(1) ReleaseCollateral NegRisk merge!
      const afterBuyYes = decodeLiveOdds(h.getAccountData(market100).subarray(0, marketLiveOddsSliceLength(100)));
      const quoteNoOutcome1 = quoteBuyNo(afterBuyYes.reserves, 1, 50_000n, 100, afterBuyYes.totalSets);
      assert.ok(quoteNoOutcome1 !== null);
      await h.send(
        alice,
        tradeInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          portfolio: alicePf,
          vaultAta: vault100,
          traderAta: aliceAta,
          trader: alice,
          side: TradeSide.BuyNo,
          outcome: 1,
          amount: quoteNoOutcome1.drain,
          limit: quoteNoOutcome1.grossCollateral,
        }),
      );

      const afterNoOutcome1 = decodeLiveOdds(h.getAccountData(market100).subarray(0, marketLiveOddsSliceLength(100)));
      const quoteNoOutcome2 = quoteBuyNo(afterNoOutcome1.reserves, 2, 50_000n, 100, afterNoOutcome1.totalSets);
      assert.ok(quoteNoOutcome2 !== null);
      await h.send(
        alice,
        tradeInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          portfolio: alicePf,
          vaultAta: vault100,
          traderAta: aliceAta,
          trader: alice,
          side: TradeSide.BuyNo,
          outcome: 2,
          amount: quoteNoOutcome2.drain,
          limit: quoteNoOutcome2.grossCollateral,
        }),
      );

      // Alice now holds complete sets across all 100 outcomes: ReleaseCollateral(0) merges them in O(1)!
      const aliceUsdcBeforeRel = h.readTokenBalance(aliceAta);
      await h.send(
        alice,
        releaseCollateralInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          portfolio: alicePf,
          vaultAta: vault100,
          ownerAta: aliceAta,
          owner: alice,
          amount: 0n,
        }),
      );
      assert.ok(h.readTokenBalance(aliceAta) > aliceUsdcBeforeRel);

      // Alice sells partial YES shares on outcome 0 using quoteSellYes.
      const beforeSell = decodeLiveOdds(h.getAccountData(market100).subarray(0, marketLiveOddsSliceLength(100)));
      const qSell = quoteSellYes(beforeSell.reserves, 0, 10_000n, 100);
      assert.ok(qSell !== null);
      await h.send(
        alice,
        tradeInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          portfolio: alicePf,
          vaultAta: vault100,
          traderAta: aliceAta,
          trader: alice,
          side: TradeSide.SellYes,
          outcome: 0,
          amount: qSell.drain,
          limit: qSell.sharesIn,
        }),
      );

      // Close trading, propose outcome 0, update evidence in place, dispute, arbiter overturns to 1!
      h.setClock(5_000n, 20n);
      await h.send(
        alice,
        proposeOutcomeInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          vaultAta: vault100,
          proposerAta: aliceAta,
          proposer: alice,
          outcome: 0,
          evidenceUri: 'https://example.org/evidence-v1',
        }),
      );
      await h.send(
        alice,
        updateEvidenceInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          proposer: alice,
          evidenceUri: 'https://example.org/v2',
        }),
      );
      const afterEv = await marketKit.fetch(h.client, market100);
      assert.equal(afterEv.data.resolution.__kind, 'Proposed');

      await h.send(
        bob,
        disputeOutcomeInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          vaultAta: vault100,
          disputerAta: bobAta,
          disputer: bob,
          disputeReason: 'Official tally confirmed Option-01 won',
        }),
      );

      // Arbiter overturns to outcome 1 -> Bob (disputer) wins 2 * bondAmount = 100,000 + rent refund!
      const bobBeforeBond = h.readTokenBalance(bobAta);
      await h.send(
        arbiter,
        resolveMarketInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          vaultAta: vault100,
          bondRecipientAta: bobAta,
          bondRecipient: bob.address,
          caller: arbiter,
          outcome: 1,
        }),
      );
      assert.equal(h.readTokenBalance(bobAta) - bobBeforeBond, 100_000n);

      // Alice redeems (removes market100 from portfolio), LP withdraws, market closes!
      await h.send(
        alice,
        redeemInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          portfolio: alicePf,
          vaultAta: vault100,
          ownerAta: aliceAta,
          owner: alice,
        }),
      );
      await h.send(
        authority,
        withdrawLpAndFeesInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          vaultAta: vault100,
          authorityAta: authAta,
          authority,
        }),
      );
      await h.send(
        authority,
        closeMarketInstruction({
          programAddress: PROGRAM_ID,
          market: market100,
          vaultAta: vault100,
          authorityAta: authAta,
          authority,
        }),
      );
      assert.equal(h.svm.getAccount(market100).exists, false);
      assert.equal(h.svm.getAccount(vault100).exists, false);

      // -----------------------------------------------------------------------
      // Market 2: 3-outcome market resolving as `Invalid` (`1 / 3` partition!)
      // -----------------------------------------------------------------------
      const [marketInv] = await findMarketPda(authority.address, 2n, PROGRAM_ID);
      const vaultInv = await findAta(marketInv, mint.address);

      await h.send(
        authority,
        createMarketInstruction({
          programAddress: PROGRAM_ID,
          market: marketInv,
          vaultAta: vaultInv,
          collateralMint: mint.address,
          authority,
          authorityAta: authAta,
          marketId: 2n,
          arbiter: arbiter.address,
          closeTs: 10_000n,
          livenessSecs: 300,
          feeBps: 0,
          bondAmount: 10_000n,
          initialLiquidity: 100_000n,
          question: 'Will the event occur before deadline?',
          labels: ['Alpha', 'Beta', 'Gamma'],
        }),
      );

      await h.send(
        bob,
        tradeInstruction({
          programAddress: PROGRAM_ID,
          market: marketInv,
          portfolio: bobPf,
          vaultAta: vaultInv,
          traderAta: bobAta,
          trader: bob,
          side: TradeSide.BuyYes,
          outcome: 0,
          amount: 10_000n,
          limit: 10_000n,
        }),
      );

      // Advance past close_ts, propose Invalid (null), verify premature resolve fails, advance past liveness, resolve!
      h.setClock(10_000n, 30n);
      await h.send(
        alice,
        proposeOutcomeInstruction({
          programAddress: PROGRAM_ID,
          market: marketInv,
          vaultAta: vaultInv,
          proposerAta: aliceAta,
          proposer: alice,
          outcome: null,
          evidenceUri: 'Event cancelled',
        }),
      );
      await h.expectError(
        bob,
        resolveMarketInstruction({
          programAddress: PROGRAM_ID,
          market: marketInv,
          vaultAta: vaultInv,
          bondRecipientAta: aliceAta,
          bondRecipient: alice.address,
          caller: bob,
          outcome: null,
        }),
        customErrorRegex(0x800d),
      );
      h.advanceClock(300n, 5n);
      h.svm.expireBlockhash();
      const aliceSolBeforeResolve = h.svm.getAccount(alice.address).lamports;
      await h.send(
        bob,
        resolveMarketInstruction({
          programAddress: PROGRAM_ID,
          market: marketInv,
          vaultAta: vaultInv,
          bondRecipientAta: aliceAta,
          bondRecipient: alice.address,
          caller: bob,
          outcome: null,
        }),
      );
      assert.ok(h.svm.getAccount(alice.address).lamports > aliceSolBeforeResolve);

      // Bob redeems 1/3 per share, LP withdraws, CloseMarket sweeps any 1-2 atom floor-dust, ClosePortfolios!
      const bobBeforeInv = h.readTokenBalance(bobAta);
      await h.send(
        bob,
        redeemInstruction({
          programAddress: PROGRAM_ID,
          market: marketInv,
          portfolio: bobPf,
          vaultAta: vaultInv,
          ownerAta: bobAta,
          owner: bob,
        }),
      );
      assert.ok(h.readTokenBalance(bobAta) > bobBeforeInv);
      await h.send(
        authority,
        withdrawLpAndFeesInstruction({
          programAddress: PROGRAM_ID,
          market: marketInv,
          vaultAta: vaultInv,
          authorityAta: authAta,
          authority,
        }),
      );
      await h.send(
        authority,
        closeMarketInstruction({
          programAddress: PROGRAM_ID,
          market: marketInv,
          vaultAta: vaultInv,
          authorityAta: authAta,
          authority,
        }),
      );

      const alicePfState = await portfolioKit.fetch(h.client, alicePf);
      assert.equal(alicePfState.data.markets.length, 0);
      await h.send(alice, closePortfolioInstruction({ programAddress: PROGRAM_ID, portfolio: alicePf, owner: alice }));
      await h.send(bob, closePortfolioInstruction({ programAddress: PROGRAM_ID, portfolio: bobPf, owner: bob }));
      assert.equal(h.svm.getAccount(alicePf).exists, false);
      assert.equal(h.svm.getAccount(bobPf).exists, false);
    },
  );
});
