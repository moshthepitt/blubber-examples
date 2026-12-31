import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { address, generateKeyPairSigner } from '@solana/kit';
import {
  createSvmHarness,
  customErrorRegex,
  resolveSbfSo,
} from '../../../scripts/ts-test-support.mjs';
import { BlubberError } from 'blubber-client';
import {
  addDomainInstruction,
  addMarketInstruction,
  closeTraderInstruction,
  depositCapitalInstruction,
  findAta,
  findClearinghousePda,
  findTraderPda,
  findVaultPda,
  initializeClearinghouseInstruction,
  lpInsuranceInstruction,
  migrateTraderV1ToV2Instruction,
  openTraderInstruction,
  openTraderV1Instruction,
  setPausedInstruction,
  tradePerpInstruction,
  updateOracleInstruction,
  warmupAndWithdrawPnlInstruction,
  withdrawCapitalInstruction,
} from './client.ts';
import {
  getClearinghouseDataCodec,
  getPercolatorIxCodec,
  getTraderAccountDataCodec,
  getTraderAccountV1DataCodec,
} from './codama-accounts.ts';
import {
  AccountsRegistry,
  Clearinghouse,
  TraderAccount,
  TraderAccountV1,
  createAccountsRegistryKit,
  createClearinghouseKit,
  createTraderAccountKit,
} from './schema.ts';

const PROGRAM_ID = address('Perc1ator1111111111111111111111111111111111');
const ONE_USD = 1_000_000n;
const ONE_SOL = 1_000_000n;

const clearinghouseKit = createClearinghouseKit(PROGRAM_ID);
const traderKit = createTraderAccountKit(PROGRAM_ID);
const accountsKit = createAccountsRegistryKit(PROGRAM_ID);

describe('12-percolator off-chain codec, Codama bridge & AccountsRegistry', () => {
  it('roundtrips Clearinghouse, TraderAccountV1, and TraderAccount (ins_shares @ 80..88)', () => {
    const authority = address('11111111111111111111111111111111');
    const keeper = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
    const owner = address('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL');

    const chBytes = Clearinghouse.encode({
      authority,
      keeper,
      bump: 254,
      paused: false,
      next_domain_id: 1,
      next_market_id: 1,
      max_price_cap_bps: 1_000,
      min_warmup_slots: 10,
      total_liquidations: 0n,
      total_adl_events: 0n,
      last_crank_slot: 42n,
      domains: [
        [
          0,
          {
            collateral_mint: keeper,
            token_program: keeper,
            vault: owner,
            vault_bump: 253,
            decimals: 6,
            insurance_e6: 50n * ONE_USD,
            insurance_shares: 50n * ONE_USD,
            insurance_epoch: 0,
            residual_e6: 10n * ONE_USD,
            pnl_pos_tot_e6: 5n * ONE_USD,
            total_capital_e6: 1_000n * ONE_USD,
            fee_bps: 10,
            warmup_slots: 10,
          },
        ],
      ],
      markets: [
        [
          0,
          {
            domain_id: 0,
            oracle_price_e6: 100n * ONE_USD,
            last_oracle_slot: 42n,
            oracle_price_cap_bps: 500,
            imr_bps: 1_000,
            mmr_bps: 500,
            cum_funding_e9: 0n,
            long: {
              oi_e6: 10n * ONE_SOL,
              adl_scale_e9: 1_000_000_000n,
              adl_k_e6: 0n,
              epoch: 0,
            },
            short: {
              oi_e6: 10n * ONE_SOL,
              adl_scale_e9: 1_000_000_000n,
              adl_k_e6: 0n,
              epoch: 0,
            },
          },
        ],
      ],
      wiped_epochs: [],
    });
    const chDecoded = AccountsRegistry.decode(chBytes);
    assert.equal(chDecoded.namespace, Clearinghouse.namespace);
    const chCodama = getClearinghouseDataCodec().decode(chBytes);
    assert.equal(chCodama.markets.length, 1);
    assert.equal(chCodama.markets[0]?.[1].long.oi_e6, 10n * ONE_SOL);
    const ixCodec = getPercolatorIxCodec();
    const tradeIxBytes = ixCodec.encode({
      __kind: 'TradePerp',
      market_id: 2,
      delta_size_e6: -5_000_000n,
    });
    assert.deepEqual(ixCodec.decode(tradeIxBytes), {
      __kind: 'TradePerp',
      market_id: 2,
      delta_size_e6: -5_000_000n,
    });

    const v1Bytes = TraderAccountV1.encode({
      clearinghouse: authority,
      owner,
      domain_id: 0,
      bump: 252,
      frozen: false,
      capital_e6: 100n * ONE_USD,
      matured_pnl_e6: 0n,
      warming_pnl_e6: 0n,
      last_warmup_slot: 1n,
      warmup_rem_slots: 0,
      legs: [],
    });
    assert.equal(v1Bytes.length, 124);
    assert.equal(getTraderAccountV1DataCodec().decode(v1Bytes).capital_e6, 100n * ONE_USD);

    const v2Bytes = TraderAccount.encode({
      clearinghouse: authority,
      owner,
      ins_shares: 0x0123_4567_89ab_cdefn,
      domain_id: 0,
      bump: 252,
      frozen: false,
      ins_epoch: 0,
      capital_e6: 100n * ONE_USD,
      matured_pnl_e6: 2n * ONE_USD,
      warming_pnl_e6: 3n * ONE_USD,
      last_warmup_slot: 10n,
      warmup_rem_slots: 5,
      legs: [],
    });
    assert.equal(v2Bytes.length, 136);
    // Exact Bug C-1 offset check: `ins_shares` occupies bytes 80..88!
    const rawInsShares = new DataView(
      v2Bytes.buffer,
      v2Bytes.byteOffset,
      v2Bytes.byteLength,
    ).getBigUint64(80, true);
    assert.equal(rawInsShares, 0x0123_4567_89ab_cdefn);
    const v2Codama = getTraderAccountDataCodec().decode(v2Bytes);
    assert.equal(v2Codama.ins_shares, 0x0123_4567_89ab_cdefn);
  });

  it('rejects out-of-range instruction arguments before building instructions', async () => {
    const signer = await generateKeyPairSigner();
    assert.throws(
      () =>
        depositCapitalInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: signer.address,
          trader: signer.address,
          owner: signer,
          mint: signer.address,
          userToken: signer.address,
          vault: signer.address,
          amount: -1n,
        }),
      (err: unknown) => err instanceof BlubberError && err.kind === 'ArithmeticOverflow',
    );
    assert.throws(
      () =>
        initializeClearinghouseInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: signer.address,
          authority: signer,
          keeper: signer.address,
          maxPriceCapBps: 70_000,
          minWarmupSlots: 10,
        }),
      (err: unknown) => err instanceof BlubberError && err.kind === 'ArithmeticOverflow',
    );
  });
});

describe('12-percolator live LiteSVM E2E', () => {
  const { soPath, skipReason } = resolveSbfSo(
    'blubber_example_percolator.so',
    import.meta.dirname,
  );

  it(
    'runs Init -> AddDomain/Market -> V1->V2 Bug C-1 migrate -> Deposit -> LP Insurance -> Trade -> Oracle -> Warmup/WithdrawPnl -> Paused Flat-Exit -> CloseTrader',
    { skip: skipReason },
    async () => {
      const h = createSvmHarness(PROGRAM_ID, soPath);
      h.setClock(1_700_000_000n, 100n);

      const authority = await generateKeyPairSigner();
      const keeper = await generateKeyPairSigner();
      const alice = await generateKeyPairSigner();
      const bob = await generateKeyPairSigner();
      const usdcMint = await generateKeyPairSigner();

      for (const s of [authority, keeper, alice, bob]) {
        h.airdrop(s.address, 10_000_000_000n);
      }

      const [chPda] = await findClearinghousePda(authority.address, PROGRAM_ID);
      const [vaultPda] = await findVaultPda(chPda, 0, PROGRAM_ID);
      const [aliceTrader] = await findTraderPda(chPda, alice.address, 0, PROGRAM_ID);
      const [bobTrader] = await findTraderPda(chPda, bob.address, 0, PROGRAM_ID);

      h.seedSplMint(usdcMint.address, authority.address, 10_000_000n * ONE_USD, 6);
      const aliceAta = await findAta(alice.address, usdcMint.address);
      const bobAta = await findAta(bob.address, usdcMint.address);
      h.seedSplTokenAccount(aliceAta, usdcMint.address, alice.address, 1_000n * ONE_USD);
      h.seedSplTokenAccount(bobAta, usdcMint.address, bob.address, 1_000n * ONE_USD);

      // 1. InitializeClearinghouse + AddDomain (0) + AddMarket (0 @ $100).
      await h.send(
        authority,
        initializeClearinghouseInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          authority,
          keeper: keeper.address,
          maxPriceCapBps: 1_000, // 10%
          minWarmupSlots: 10,
        }),
      );
      await h.send(
        authority,
        addDomainInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          authority,
          mint: usdcMint.address,
          vault: vaultPda,
          feeBps: 10, // 0.1%
          warmupSlots: 10,
        }),
      );
      await h.send(
        authority,
        addMarketInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          authority,
          domainId: 0,
          oraclePriceE6: 100n * ONE_USD,
          oraclePriceCapBps: 1_000,
          imrBps: 1_000,
          mmrBps: 500,
        }),
      );

      // 2. Live Bug C-1 V1 -> V2 migration on Alice's PDA!
      await h.send(
        alice,
        openTraderV1Instruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          trader: aliceTrader,
          owner: alice,
          domainId: 0,
        }),
      );
      const aliceV1 = await accountsKit.fetch(h.client, aliceTrader);
      assert.equal(aliceV1.namespace, TraderAccountV1.namespace);
      assert.equal(h.getAccountData(aliceTrader).length, 124);

      await h.send(
        alice,
        migrateTraderV1ToV2Instruction({
          programAddress: PROGRAM_ID,
          trader: aliceTrader,
          owner: alice,
        }),
      );
      const aliceV2 = await traderKit.fetch(h.client, aliceTrader);
      assert.equal(h.getAccountData(aliceTrader).length, 136);
      assert.equal(aliceV2.data.ins_shares, 0n);

      // 3. Open native V2 trader for Bob + deposit 200 USDC each + LP insurance 50 USDC by Bob.
      await h.send(
        bob,
        openTraderInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          trader: bobTrader,
          owner: bob,
          domainId: 0,
        }),
      );
      await h.send(
        alice,
        depositCapitalInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          trader: aliceTrader,
          owner: alice,
          mint: usdcMint.address,
          userToken: aliceAta,
          vault: vaultPda,
          amount: 200n * ONE_USD,
        }),
      );
      await h.send(
        bob,
        depositCapitalInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          trader: bobTrader,
          owner: bob,
          mint: usdcMint.address,
          userToken: bobAta,
          vault: vaultPda,
          amount: 200n * ONE_USD,
        }),
      );
      await h.send(
        bob,
        lpInsuranceInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          trader: bobTrader,
          owner: bob,
          mint: usdcMint.address,
          userToken: bobAta,
          vault: vaultPda,
          isDeposit: true,
          amountOrShares: 50n * ONE_USD,
        }),
      );
      assert.equal(h.readTokenBalance(vaultPda), 450n * ONE_USD);

      // 4. TradePerp: Alice long 2 SOL @ $100, Bob short 2 SOL @ $100.
      await h.send(
        alice,
        tradePerpInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          takerTrader: aliceTrader,
          makerTrader: bobTrader,
          taker: alice,
          maker: bob,
          marketId: 0,
          deltaSizeE6: 2n * ONE_SOL,
        }),
      );

      // 5. Oracle jumps to $110 (+10%, right at cap); >10% jump rejected with PriceCapExceeded (0xC006)!
      h.advanceClock(1n, 1n);
      await h.expectError(
        keeper,
        updateOracleInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          signer: keeper,
          marketId: 0,
          newPriceE6: 120n * ONE_USD,
          fundingDeltaE9: 0n,
        }),
        customErrorRegex(0xc006),
      );
      await h.send(
        keeper,
        updateOracleInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          signer: keeper,
          marketId: 0,
          newPriceE6: 110n * ONE_USD,
          fundingDeltaE9: 0n,
        }),
      );

      // 6. Close trade @ $110: Alice gains +$20 (-fee) into warming_pnl_e6, Bob pays -$20 (-fee).
      await h.send(
        alice,
        tradePerpInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          takerTrader: aliceTrader,
          makerTrader: bobTrader,
          taker: alice,
          maker: bob,
          marketId: 0,
          deltaSizeE6: -2n * ONE_SOL,
        }),
      );
      const aliceAfterClose = await traderKit.fetch(h.client, aliceTrader);
      assert.ok(aliceAfterClose.data.warming_pnl_e6 > 0n);

      // 7. Advance 10 slots for full linear warmup, then withdraw matured PnL!
      h.advanceClock(10n, 10n);
      const aliceWarm = aliceAfterClose.data.warming_pnl_e6;
      const aliceAtaBeforePnl = h.readTokenBalance(aliceAta);
      await h.send(
        alice,
        warmupAndWithdrawPnlInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          trader: aliceTrader,
          owner: alice,
          mint: usdcMint.address,
          userToken: aliceAta,
          vault: vaultPda,
          claimE6: aliceWarm,
        }),
      );
      assert.ok(h.readTokenBalance(aliceAta) > aliceAtaBeforePnl);

      // 8. Pause clearinghouse -> flat Alice can STILL withdraw 100% of senior capital & CloseTrader!
      await h.send(
        authority,
        setPausedInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          authority,
          paused: true,
        }),
      );
      const aliceFlat = await traderKit.fetch(h.client, aliceTrader);
      assert.equal(aliceFlat.data.legs.length, 0);
      await h.send(
        alice,
        withdrawCapitalInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          trader: aliceTrader,
          owner: alice,
          mint: usdcMint.address,
          userToken: aliceAta,
          vault: vaultPda,
          amount: aliceFlat.data.capital_e6,
        }),
      );
      await h.send(
        alice,
        closeTraderInstruction({
          programAddress: PROGRAM_ID,
          trader: aliceTrader,
          owner: alice,
        }),
      );
      assert.equal(h.svm.getAccount(aliceTrader).exists, false);

      // 9. Bob withdraws LP insurance & capital while paused -> exact vault solvency!
      const bobState = await traderKit.fetch(h.client, bobTrader);
      await h.send(
        bob,
        lpInsuranceInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          trader: bobTrader,
          owner: bob,
          mint: usdcMint.address,
          userToken: bobAta,
          vault: vaultPda,
          isDeposit: false,
          amountOrShares: bobState.data.ins_shares,
        }),
      );
      await h.send(
        bob,
        withdrawCapitalInstruction({
          programAddress: PROGRAM_ID,
          clearinghouse: chPda,
          trader: bobTrader,
          owner: bob,
          mint: usdcMint.address,
          userToken: bobAta,
          vault: vaultPda,
          amount: bobState.data.capital_e6,
        }),
      );
      const chFinal = await clearinghouseKit.fetch(h.client, chPda);
      const usdcDomain = chFinal.data.domains[0]?.[1];
      assert.ok(usdcDomain !== undefined);
      assert.equal(
        h.readTokenBalance(vaultPda),
        usdcDomain.total_capital_e6 + BigInt(usdcDomain.insurance_e6) + BigInt(usdcDomain.residual_e6),
      );
    },
  );
});
