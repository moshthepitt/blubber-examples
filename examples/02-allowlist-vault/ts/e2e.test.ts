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
import {
  claimInstruction,
  findAta,
  findRentPayerPda,
  findVaultPda,
  initVaultInstruction,
  TOKEN_PROGRAM_ADDRESS,
  upsertQuotaInstruction,
} from './client.ts';
import {
  VaultConfig,
  fetchProgramVaultConfigs,
  fetchVaultConfig,
} from './schema.ts';

const PROGRAM_ID = address('A11owVau1t111111111111111111111111111111111');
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
  const requireSbf = process.env.REQUIRE_SBF === '1';
  const skipReason =
    !requireSbf && !existsSync(SO_PATH)
      ? `compiled SBF binary not found at ${SO_PATH} (run scripts/sbf-stack-check.sh)`
      : false;

  it('initializes vault + ATA, upserts quota with PDA payer, claims via SPL Token CPI, and filters via where:', { skip: skipReason }, async () => {
    assert.ok(existsSync(SO_PATH), `REQUIRE_SBF=1 but missing ${SO_PATH}`);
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

    // Insert 4 more beneficiaries so entry #5 crosses the 256-byte initial reserve
    // and triggers the signed `PdaPayer` System CPI from `rentPayerPda`.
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
          expiresAt: null,
        }),
      );
    }

    const rentPayerAfter = client.svm.getAccount(rentPayerPda);
    assert.equal(rentPayerAfter.exists, true);
    assert.ok(
      rentPayerAfter.lamports < rentPayerBefore.lamports,
      '5th quota insert must cross 256B reserve and draw growth rent from rentPayerPda',
    );

    await send(
      alice,
      claimInstruction({
        programAddress: PROGRAM_ID,
        vault: vaultPda,
        beneficiary: alice,
        vaultAta,
        beneficiaryAta: aliceAta,
        amount: 600n,
      }),
    );

    const fetched = await fetchVaultConfig(client, vaultPda, { programAddress: PROGRAM_ID });
    assert.equal(fetched.data.total_allocated, 1_400n);
    assert.equal(fetched.data.total_claimed, 600n);
    assert.equal(fetched.data.quotas.length, 5);
    const aliceEntry = fetched.data.quotas.find(([k]) => k === alice.address)?.[1];
    assert.equal(aliceEntry?.claimed, 600n);
    assert.equal(aliceEntry?.expires_at, 2_000_000_000n);

    const activeVaults = await fetchProgramVaultConfigs(client, PROGRAM_ID, {
      where: { mint: mint.address, paused: false },
    });
    assert.equal(activeVaults.length, 1);
    const pausedVaults = await fetchProgramVaultConfigs(client, PROGRAM_ID, {
      where: { mint: mint.address, paused: true },
    });
    assert.equal(pausedVaults.length, 0);

    const rawAliceAta = client.svm.getAccount(aliceAta);
    assert.equal(rawAliceAta.exists, true);
    const aliceBal = new DataView(
      rawAliceAta.data.buffer,
      rawAliceAta.data.byteOffset,
      rawAliceAta.data.byteLength,
    ).getBigUint64(64, true);
    assert.equal(aliceBal, 600n);
  });
});
