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
  AccountsRegistry,
  Pool,
  Position,
  addLiquidityInstruction,
  closePoolInstruction,
  closePositionInstruction,
  collectProtocolFeesInstruction,
  findPoolPda,
  findPositionPda,
  findVaultXPda,
  findVaultYPda,
  initializePoolInstruction,
  openPositionInstruction,
  removeLiquidityInstruction,
  setPausedInstruction,
  swapInstruction,
} from './client.ts';

const PROGRAM_ID = address('CLMM111111111111111111111111111111111111111');
const { soPath, skipReason } = resolveSbfSo('blubber_example_sparse_clmm.so', import.meta.dirname);

describe('10-sparse-clmm off-chain codec & contract', () => {
  it('encodes and decodes Pool & Position with signed BinId maps and AccountsRegistry', () => {
    const auth = address('11111111111111111111111111111111');
    const mintX = address('So11111111111111111111111111111111111111112');
    const mintY = address('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v');

    const poolBytes = Pool.encode({
      authority: auth,
      token_x_mint: mintX,
      token_y_mint: mintY,
      vault_x: auth,
      vault_y: auth,
      bump: 255,
      vault_x_bump: 254,
      vault_y_bump: 253,
      paused: false,
      bin_step_bps: 10,
      base_fee_bps: 25,
      protocol_share_bps: 2000,
      active_id: 0,
      protocol_fee_x: 0n,
      protocol_fee_y: 0n,
      total_reserve_x: 500_000n,
      total_reserve_y: 1_000_000n,
      bins: [
        [-2500, { reserve_x: 0n, reserve_y: 500_000n, total_shares: 500_000n }],
        [0, { reserve_x: 250_000n, reserve_y: 500_000n, total_shares: 750_000n }],
        [3000, { reserve_x: 250_000n, reserve_y: 0n, total_shares: 250_000n }],
      ],
    });
    assert.equal(poolBytes.length, 226 + 3 * 36);

    const view = Pool.view(poolBytes);
    assert.equal(view.get('bin_step_bps'), 10);
    assert.equal(view.get('active_id'), 0);
    const binsView = view.get('bins');
    assert.equal(binsView.len, 3);
    assert.equal(binsView.get(-2500)?.get('reserve_y'), 500_000n);
    assert.equal(binsView.get(3000)?.get('reserve_x'), 250_000n);

    const decoded = Pool.decode(poolBytes);
    assert.equal(decoded.bins[0]?.[0], -2500);
    assert.equal(decoded.bins[2]?.[0], 3000);

    const posBytes = Position.encode({
      pool: auth,
      owner: mintX,
      bump: 251,
      shares: [
        [-2500, 500_000n],
        [3000, 250_000n],
      ],
    });
    assert.equal(posBytes.length, 85 + 2 * 20);
    const regPool = AccountsRegistry.decode(poolBytes);
    assert.equal(regPool.namespace, 'Pool');
    const regPos = AccountsRegistry.decode(posBytes);
    assert.equal(regPos.namespace, 'Position');
  });

  it('rejects unsorted or duplicate binId batches client-side', async () => {
    const owner = await generateKeyPairSigner();
    const placeholderAddr = address('11111111111111111111111111111111');
    for (const bad of [
      [
        { binId: 10, amountX: 1n, amountY: 0n },
        { binId: 10, amountX: 1n, amountY: 0n },
      ],
      [
        { binId: 10, amountX: 1n, amountY: 0n },
        { binId: -5, amountX: 0n, amountY: 1n },
      ],
    ]) {
      assert.throws(
        () =>
          addLiquidityInstruction({
            programAddress: PROGRAM_ID,
            pool: placeholderAddr,
            position: placeholderAddr,
            owner,
            userX: placeholderAddr,
            userY: placeholderAddr,
            vaultX: placeholderAddr,
            vaultY: placeholderAddr,
            entries: bad,
          }),
        RangeError,
      );
    }
    for (const bad of [
      [
        { binId: 5, burnShares: 1n },
        { binId: 5, burnShares: 1n },
      ],
      [
        { binId: 5, burnShares: 1n },
        { binId: 4, burnShares: 1n },
      ],
    ]) {
      assert.throws(
        () =>
          removeLiquidityInstruction({
            programAddress: PROGRAM_ID,
            pool: placeholderAddr,
            position: placeholderAddr,
            owner,
            userX: placeholderAddr,
            userY: placeholderAddr,
            vaultX: placeholderAddr,
            vaultY: placeholderAddr,
            minOutX: 0n,
            minOutY: 0n,
            entries: bad,
          }),
        RangeError,
      );
    }
  });
});

describe('10-sparse-clmm live LiteSVM E2E', () => {
  it(
    'runs full 9-instruction sparse-CLMM lifecycle with sparse-teleport swap, live rent refunds, and pause safety',
    { skip: skipReason },
    async () => {
      const harness = createSvmHarness(PROGRAM_ID, soPath);

      const authority = await generateKeyPairSigner();
      const lp = await generateKeyPairSigner();
      const trader = await generateKeyPairSigner();
      const mintX = await generateKeyPairSigner();
      const mintY = await generateKeyPairSigner();
      harness.airdrop(authority.address);
      harness.airdrop(lp.address);
      harness.airdrop(trader.address);

      harness.seedSplMint(mintX.address, authority.address, 10_000_000_000n, 6);
      harness.seedSplMint(mintY.address, authority.address, 10_000_000_000n, 6);

      const binStepBps = 10;
      const [poolPda] = await findPoolPda(
        authority.address,
        mintX.address,
        mintY.address,
        binStepBps,
        PROGRAM_ID,
      );
      const [vaultX] = await findVaultXPda(poolPda, PROGRAM_ID);
      const [vaultY] = await findVaultYPda(poolPda, PROGRAM_ID);
      const [positionPda] = await findPositionPda(poolPda, lp.address, PROGRAM_ID);

      // Seed 1 lamport on vaultX to prove InitializePool is immune to pre-funded PDA griefing!
      harness.airdrop(vaultX, 1n);

      const lpX = await findAta(lp.address, mintX.address);
      const lpY = await findAta(lp.address, mintY.address);
      const traderX = await findAta(trader.address, mintX.address);
      const traderY = await findAta(trader.address, mintY.address);
      const feeX = await findAta(authority.address, mintX.address);
      const feeY = await findAta(authority.address, mintY.address);

      harness.seedSplTokenAccount(lpX, mintX.address, lp.address, 5_000_000n);
      harness.seedSplTokenAccount(lpY, mintY.address, lp.address, 5_000_000n);
      harness.seedSplTokenAccount(traderX, mintX.address, trader.address, 5_000_000n);
      harness.seedSplTokenAccount(traderY, mintY.address, trader.address, 5_000_000n);
      harness.seedSplTokenAccount(feeX, mintX.address, authority.address, 0n);
      harness.seedSplTokenAccount(feeY, mintY.address, authority.address, 0n);

      // 1. InitializePool (0)
      await harness.send(
        authority,
        initializePoolInstruction({
          programAddress: PROGRAM_ID,
          pool: poolPda,
          authority,
          tokenXMint: mintX.address,
          tokenYMint: mintY.address,
          vaultX,
          vaultY,
          binStepBps,
          baseFeeBps: 30,
          protocolShareBps: 2_000,
          activeId: 0,
        }),
      );
      assert.equal(harness.getAccountData(poolPda).length, 226);

      // 2. OpenPosition (1)
      await harness.send(
        lp,
        openPositionInstruction({
          programAddress: PROGRAM_ID,
          pool: poolPda,
          position: positionPda,
          owner: lp,
        }),
      );
      assert.equal(harness.getAccountData(positionPda).length, 85);

      // 3. AddLiquidity (2) across 3 sparse bins separated by thousands of empty bins: -2500, 0, +3000.
      await harness.send(
        lp,
        addLiquidityInstruction({
          programAddress: PROGRAM_ID,
          pool: poolPda,
          position: positionPda,
          owner: lp,
          userX: lpX,
          userY: lpY,
          vaultX,
          vaultY,
          entries: [
            { binId: -2500, amountX: 0n, amountY: 1_000_000n },
            { binId: 0, amountX: 500_000n, amountY: 500_000n },
            { binId: 3000, amountX: 1_000_000n, amountY: 0n },
          ],
        }),
      );
      assert.equal(harness.getAccountData(poolPda).length, 226 + 3 * 36);
      assert.equal(harness.getAccountData(positionPda).length, 85 + 3 * 20);

      // 4. Multi-bin sparse-teleport Swap (5): X -> Y crosses bin 0 AND teleports 2,500 empty bins to bin -2500!
      const traderYBefore = harness.readTokenBalance(traderY);
      await harness.send(
        trader,
        swapInstruction({
          programAddress: PROGRAM_ID,
          pool: poolPda,
          trader,
          userX: traderX,
          userY: traderY,
          vaultX,
          vaultY,
          xForY: true,
          amountIn: 900_000n,
          minAmountOut: 520_000n,
        }),
      );
      const traderYAfter = harness.readTokenBalance(traderY);
      assert.ok(traderYAfter - traderYBefore > 520_000n, 'expected multi-bin output > 520_000');

      const poolAfterSwap = Pool.view(harness.getAccountData(poolPda));
      assert.equal(poolAfterSwap.get('active_id'), -2500, 'active_id must teleport to bin -2500');
      assert.ok(poolAfterSwap.get('protocol_fee_x') > 0n, 'expected accrued protocol fee in X');

      // 5. SetPaused(true) (6): blocks Swap and AddLiquidity, but ALLOWS RemoveLiquidity & ClosePosition!
      await harness.send(
        authority,
        setPausedInstruction({
          programAddress: PROGRAM_ID,
          pool: poolPda,
          authority,
          paused: true,
        }),
      );
      await harness.expectError(
        trader,
        swapInstruction({
          programAddress: PROGRAM_ID,
          pool: poolPda,
          trader,
          userX: traderX,
          userY: traderY,
          vaultX,
          vaultY,
          xForY: false,
          amountIn: 10_000n,
          minAmountOut: 1n,
        }),
        customErrorRegex(0xa001),
      );
      await harness.expectError(
        lp,
        addLiquidityInstruction({
          programAddress: PROGRAM_ID,
          pool: poolPda,
          position: positionPda,
          owner: lp,
          userX: lpX,
          userY: lpY,
          vaultX,
          vaultY,
          entries: [{ binId: 3000, amountX: 1_000n, amountY: 0n }],
        }),
        customErrorRegex(0xa001),
      );

      // 6. RemoveLiquidity (3) while PAUSED - deletes all 3 emptied bins; Pool shrinks via Handle::trim(None) (anti-MEV recycling) while Position refunds rent live!
      const posDecoded = Position.decode(harness.getAccountData(positionPda));
      assert.equal(posDecoded.shares.length, 3);
      const poolLamportsBefore = BigInt(harness.svm.getAccount(poolPda).lamports);
      const posLamportsBefore = BigInt(harness.svm.getAccount(positionPda).lamports);

      await harness.send(
        lp,
        removeLiquidityInstruction({
          programAddress: PROGRAM_ID,
          pool: poolPda,
          position: positionPda,
          owner: lp,
          userX: lpX,
          userY: lpY,
          vaultX,
          vaultY,
          minOutX: 1n,
          minOutY: 1n,
          entries: posDecoded.shares.map(([binId, burnShares]) => ({ binId, burnShares })),
        }),
      );

      assert.equal(harness.getAccountData(poolPda).length, 226, 'Pool must shrink back to 226 B');
      assert.equal(
        harness.getAccountData(positionPda).length,
        85,
        'Position must shrink back to 85 B',
      );
      assert.equal(
        BigInt(harness.svm.getAccount(poolPda).lamports),
        poolLamportsBefore,
        'Pool must keep high-water-mark lamports for recycling (anti-MEV rent sniping)',
      );
      assert.ok(
        BigInt(harness.svm.getAccount(positionPda).lamports) < posLamportsBefore,
        'Position must refund rent lamports live on bin deletion',
      );

      // 7. ClosePosition (4) while PAUSED - drains 100% of rent & writes tombstone.
      await harness.send(
        lp,
        closePositionInstruction({
          programAddress: PROGRAM_ID,
          position: positionPda,
          owner: lp,
        }),
      );
      const closedPos = harness.svm.getAccount(positionPda);
      assert.ok(
        closedPos === null ||
          closedPos === undefined ||
          closedPos.exists === false ||
          closedPos.lamports === 0n,
      );

      // 8. CollectProtocolFees (7)
      await harness.send(
        authority,
        collectProtocolFeesInstruction({
          programAddress: PROGRAM_ID,
          pool: poolPda,
          authority,
          recipientX: feeX,
          recipientY: feeY,
          vaultX,
          vaultY,
        }),
      );
      assert.ok(harness.readTokenBalance(feeX) > 0n);

      // 9. ClosePool (8) - closes both vaults and tombstones Pool.
      await harness.send(
        authority,
        closePoolInstruction({
          programAddress: PROGRAM_ID,
          pool: poolPda,
          authority,
          vaultX,
          vaultY,
        }),
      );
      const closedPool = harness.svm.getAccount(poolPda);
      assert.ok(
        closedPool === null ||
          closedPool === undefined ||
          closedPool.exists === false ||
          closedPool.lamports === 0n,
      );
    },
  );
});
