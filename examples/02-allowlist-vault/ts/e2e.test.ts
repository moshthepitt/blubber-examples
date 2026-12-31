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
  getAddressEncoder,
  lamports,
  pipe,
  setTransactionMessageFeePayerSigner,
  signTransactionMessageWithSigners,
  type Address,
  type Instruction,
  type TransactionSigner,
} from '@solana/kit';
import { litesvmConnection } from '@solana/kit-plugin-litesvm';
import { BlubberError } from 'blubber-client';
import {
  claimInstruction,
  closeVaultInstruction,
  findAta,
  findRentPayerPda,
  findVaultPda,
  initVaultInstruction,
  purgeExpiredInstruction,
  revokeQuotaInstruction,
  setPausedInstruction,
  TOKEN_PROGRAM_ADDRESS,
  upsertQuotaInstruction,
} from './client.ts';
import { VaultConfig, createVaultConfigKit } from './schema.ts';

const PROGRAM_ID = address('A11owVau1t111111111111111111111111111111111');
const vaultKit = createVaultConfigKit(PROGRAM_ID);
const SBF_DIR = process.env.SBF_OUT_DIR ?? resolve(import.meta.dirname, '../../../target/sbf-out');
const SO_PATH = resolve(SBF_DIR, 'blubber_example_allowlist_vault.so');
const addrEnc = getAddressEncoder();

function makeSplMintData(authority: Address, supply: bigint, decimals: number): Uint8Array {
  const data = new Uint8Array(82);
  const dv = new DataView(data.buffer);
  dv.setUint32(0, 1, true);
  data.set(addrEnc.encode(authority), 4);
  dv.setBigUint64(36, supply, true);
  data[44] = decimals;
  data[45] = 1;
  return data;
}

function makeSplTokenAccountData(mint: Address, owner: Address, amount: bigint): Uint8Array {
  const data = new Uint8Array(165);
  const dv = new DataView(data.buffer);
  data.set(addrEnc.encode(mint), 0);
  data.set(addrEnc.encode(owner), 32);
  dv.setBigUint64(64, amount, true);
  data[108] = 1;
  return data;
}

describe('02-allowlist-vault off-chain codec & contract', () => {
  it('encodes and decodes VaultConfig with sorted Address -> QuotaEntry map', () => {
    const auth = address('11111111111111111111111111111111');
    const mint = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
    const bytes = VaultConfig.encode({
      authority: auth,
      mint,
      bump: 255,
      rent_payer_bump: 254,
      vault_ata_bump: 253,
      paused: false,
      total_allocated: 1_000n,
      total_claimed: 250n,
      quotas: [[auth, { max_amount: 1_000n, claimed: 250n, expires_at: 2_000_000_000n }]],
    });
    const decoded = VaultConfig.decode(bytes);
    assert.equal(decoded.total_allocated, 1_000n);
    assert.equal(decoded.quotas.length, 1);
    assert.equal(decoded.quotas[0]?.[1].claimed, 250n);
  });
});

describe('02-allowlist-vault live LiteSVM E2E', () => {
  const requireSbf = process.env.REQUIRE_SBF === '1' || process.env.SBF_OUT_DIR !== undefined;
  const skipReason =
    !requireSbf && !existsSync(SO_PATH)
      ? `compiled SBF binary not found at ${SO_PATH} (run scripts/sbf-stack-check.sh)`
      : false;

  it('runs full 7-instruction vault lifecycle: init, PDA-paid upsert, pause/unpause, claim, purge, revoke, and close', { skip: skipReason }, async () => {
    assert.ok(existsSync(SO_PATH), `SBF binary required but missing at ${SO_PATH}`);
    const client = createClient().use(litesvmConnection());
    client.svm.addProgramFromFile(PROGRAM_ID, SO_PATH);

    const authority = await generateKeyPairSigner();
    const alice = await generateKeyPairSigner();
    const mint = await generateKeyPairSigner();
    client.svm.airdrop(authority.address, lamports(10_000_000_000n));
    client.svm.airdrop(alice.address, lamports(1_000_000_000n));

    const [vaultPda] = await findVaultPda(authority.address, mint.address, PROGRAM_ID);
    const [rentPayerPda] = await findRentPayerPda(vaultPda, PROGRAM_ID);
    const vaultAta = await findAta(vaultPda, mint.address);
    const aliceAta = await findAta(alice.address, mint.address);
    const authorityAta = await findAta(authority.address, mint.address);

    // Seed SPL mint, rent payer PDA balance, and Alice's ATA in LiteSVM.
    client.svm.airdrop(rentPayerPda, lamports(5_000_000n));
    client.svm.setAccount({
      address: mint.address,
      data: makeSplMintData(authority.address, 1_000_000n, 6),
      executable: false,
      lamports: lamports(2_000_000n),
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 82n,
    });
    client.svm.setAccount({
      address: aliceAta,
      data: makeSplTokenAccountData(mint.address, alice.address, 0n),
      executable: false,
      lamports: lamports(2_500_000n),
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 165n,
    });
    client.svm.setAccount({
      address: authorityAta,
      data: makeSplTokenAccountData(mint.address, authority.address, 0n),
      executable: false,
      lamports: lamports(2_500_000n),
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 165n,
    });

    const send = async (feePayer: TransactionSigner, ix: Instruction): Promise<void> => {
      const tx = await pipe(
        createTransactionMessage({ version: 0 }),
        (m) => setTransactionMessageFeePayerSigner(feePayer, m),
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
      authority,
      initVaultInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        rentPayer: rentPayerPda,
        vaultAta,
        mint: mint.address,
        authority,
        payer: authority,
      }),
    );

    // Credit vault ATA with 1,000 tokens to fund claims.
    client.svm.setAccount({
      address: vaultAta,
      data: makeSplTokenAccountData(mint.address, vaultPda, 1_000n),
      executable: false,
      lamports: lamports(2_500_000n),
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 165n,
    });

    const rentPayerBefore = client.svm.getAccount(rentPayerPda);
    assert.equal(rentPayerBefore.exists, true);

    await send(
      authority,
      upsertQuotaInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        authority,
        rentPayer: rentPayerPda,
        beneficiary: alice.address,
        maxAmount: 1_000n,
        expiresAt: 2_000_000_000n,
      }),
    );

    // Reject out-of-range bigints before serialization.
    assert.throws(
      () =>
        upsertQuotaInstruction({
          programAddress: PROGRAM_ID,
          vault: vaultPda,
          authority,
          rentPayer: rentPayerPda,
          beneficiary: alice.address,
          maxAmount: -1n,
          expiresAt: null,
        }),
      (err: unknown) => err instanceof BlubberError && err.kind === 'ArithmeticOverflow',
    );
    assert.throws(
      () =>
        upsertQuotaInstruction({
          programAddress: PROGRAM_ID,
          vault: vaultPda,
          authority,
          rentPayer: rentPayerPda,
          beneficiary: alice.address,
          maxAmount: 100n,
          expiresAt: 1n << 63n,
        }),
      (err: unknown) => err instanceof BlubberError && err.kind === 'ArithmeticOverflow',
    );

    // Insert 4 more beneficiaries with expiry=1_500 so entry #5 crosses the 256-byte reserve
    // and triggers the signed `Payer::Pda` System CPI from `rentPayerPda`.
    for (let i = 0; i < 4; i++) {
      const extra = await generateKeyPairSigner();
      await send(
        authority,
        upsertQuotaInstruction({
          programAddress: PROGRAM_ID,
          vault: vaultPda,
          authority,
          rentPayer: rentPayerPda,
          beneficiary: extra.address,
          maxAmount: 100n,
          expiresAt: 1_500n,
        }),
      );
    }
    // Also exercise `expiresAt: null` update on Alice (re-upsert with no expiry -> then restore expiry).
    await send(
      authority,
      upsertQuotaInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        authority,
        rentPayer: rentPayerPda,
        beneficiary: alice.address,
        maxAmount: 1_000n,
        expiresAt: null,
      }),
    );
    const aliceNoExpiry = await vaultKit.fetch(client, vaultPda);
    assert.equal(
      aliceNoExpiry.data.quotas.find(([k]) => k === alice.address)?.[1].expires_at,
      null,
    );
    client.svm.expireBlockhash();
    await send(
      authority,
      upsertQuotaInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        authority,
        rentPayer: rentPayerPda,
        beneficiary: alice.address,
        maxAmount: 1_000n,
        expiresAt: 2_000_000_000n,
      }),
    );

    const rentPayerAfter = client.svm.getAccount(rentPayerPda);
    assert.equal(rentPayerAfter.exists, true);
    assert.ok(
      rentPayerAfter.lamports < rentPayerBefore.lamports,
      '5th quota insert must cross 256B reserve and draw growth rent from rentPayerPda',
    );

    // Pause -> verify where: filter flips and claim is rejected -> unpause.
    await send(
      authority,
      setPausedInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        authority,
        paused: true,
      }),
    );
    const pausedVaults = await vaultKit.fetchProgram(client, {
      where: { mint: mint.address, paused: true },
    });
    assert.equal(pausedVaults.length, 1);
    const unpausedWhilePaused = await vaultKit.fetchProgram(client, {
      where: { mint: mint.address, paused: false },
    });
    assert.equal(unpausedWhilePaused.length, 0);
    await assert.rejects(
      send(
        alice,
        claimInstruction({
          programAddress: PROGRAM_ID,
          vault: vaultPda,
          beneficiary: alice,
          vaultAta,
          beneficiaryAta: aliceAta,
          amount: 100n,
        }),
      ),
      /custom program error: 0x2001/,
    );
    await send(
      authority,
      setPausedInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        authority,
        paused: false,
      }),
    );

    // Claim all 1,000 tokens via SPL Token CPI (draining vaultAta to 0 tokens).
    await send(
      alice,
      claimInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        beneficiary: alice,
        vaultAta,
        beneficiaryAta: aliceAta,
        amount: 1_000n,
      }),
    );

    const fetched = await vaultKit.fetch(client, vaultPda);
    assert.equal(fetched.data.total_allocated, 1_400n);
    assert.equal(fetched.data.total_claimed, 1_000n);
    assert.equal(fetched.data.quotas.length, 5);
    const aliceEntry = fetched.data.quotas.find(([k]) => k === alice.address)?.[1];
    assert.equal(aliceEntry?.claimed, 1_000n);
    assert.equal(aliceEntry?.expires_at, 2_000_000_000n);

    // Zero-decode wire view: O(log N) binary search on the raw account bytes.
    const rawVault = client.svm.getAccount(vaultPda);
    assert.equal(rawVault.exists, true);
    const viewedVault = vaultKit.view(rawVault);
    assert.equal(viewedVault.data.get('total_claimed'), 1_000n);
    assert.equal(viewedVault.data.get('quotas').get(alice.address)?.get('claimed'), 1_000n);
    const verifiedVault = vaultKit.viewVerified(rawVault);
    assert.equal(verifiedVault.data.get('quotas').get(alice.address)?.get('claimed'), 1_000n);

    const activeVaults = await vaultKit.fetchProgram(client, {
      where: { mint: mint.address, paused: false },
    });
    assert.equal(activeVaults.length, 1);

    const rawAliceAta = client.svm.getAccount(aliceAta);
    assert.equal(rawAliceAta.exists, true);
    const aliceBal = new DataView(
      rawAliceAta.data.buffer,
      rawAliceAta.data.byteOffset,
      rawAliceAta.data.byteLength,
    ).getBigUint64(64, true);
    assert.equal(aliceBal, 1_000n);

    // Advance LiteSVM clock past 1_500 and purge all 4 expired quotas (shrink + rent refund).
    const clock = client.svm.getClock();
    clock.unixTimestamp = 2_000n;
    client.svm.setClock(clock);
    const vaultBeforePurge = client.svm.getAccount(vaultPda);
    assert.equal(vaultBeforePurge.exists, true);
    const rpBeforePurge = client.svm.getAccount(rentPayerPda);
    assert.equal(rpBeforePurge.exists, true);

    await send(
      authority,
      purgeExpiredInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        authority,
        rentPayer: rentPayerPda,
      }),
    );

    const vaultAfterPurge = client.svm.getAccount(vaultPda);
    const rpAfterPurge = client.svm.getAccount(rentPayerPda);
    assert.equal(vaultAfterPurge.exists, true);
    assert.equal(rpAfterPurge.exists, true);
    assert.ok(vaultAfterPurge.data.length < vaultBeforePurge.data.length);
    assert.ok(rpAfterPurge.lamports > rpBeforePurge.lamports);

    const afterPurge = await vaultKit.fetch(client, vaultPda);
    assert.equal(afterPurge.data.quotas.length, 1);
    assert.equal(afterPurge.data.total_allocated, 1_000n);

    // Revoke Alice's fully-claimed quota and close the vault, ATA, and rentPayer PDA.
    await send(
      authority,
      revokeQuotaInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        authority,
        rentPayer: rentPayerPda,
        beneficiary: alice.address,
      }),
    );
    await send(
      authority,
      closeVaultInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        vaultAta,
        rentPayer: rentPayerPda,
        authority,
        destination: authority.address,
        destinationAta: authorityAta,
      }),
    );
    assert.equal(client.svm.getAccount(vaultPda).exists, false);
    assert.equal(client.svm.getAccount(vaultAta).exists, false);
    assert.equal(client.svm.getAccount(rentPayerPda).exists, false);
  });
});
