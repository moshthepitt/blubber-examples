import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { resolve } from 'node:path';
import {
  address,
  appendTransactionMessageInstruction,
  appendTransactionMessageInstructions,
  createClient,
  createTransactionMessage,
  getAddressEncoder,
  getProgramDerivedAddress,
  lamports,
  pipe,
  setTransactionMessageFeePayerSigner,
  signTransactionMessageWithSigners,
} from '@solana/kit';
import { litesvmConnection } from '@solana/kit-plugin-litesvm';

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
export const TOKEN_PROGRAM_ADDRESS = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
export const ASSOCIATED_TOKEN_PROGRAM_ADDRESS = address(
  'ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL',
);

const addrEnc = getAddressEncoder();

export async function findAta(owner, mint) {
  const [ata] = await getProgramDerivedAddress({
    programAddress: ASSOCIATED_TOKEN_PROGRAM_ADDRESS,
    seeds: [
      addrEnc.encode(owner),
      addrEnc.encode(TOKEN_PROGRAM_ADDRESS),
      addrEnc.encode(mint),
    ],
  });
  return ata;
}

export function makeSplMintData(authority, supply, decimals) {
  const data = new Uint8Array(82);
  const dv = new DataView(data.buffer);
  dv.setUint32(0, 1, true);
  data.set(addrEnc.encode(authority), 4);
  dv.setBigUint64(36, supply, true);
  data[44] = decimals;
  data[45] = 1;
  return data;
}

export function makeSplTokenAccountData(mint, owner, amount) {
  const data = new Uint8Array(165);
  const dv = new DataView(data.buffer);
  data.set(addrEnc.encode(mint), 0);
  data.set(addrEnc.encode(owner), 32);
  dv.setBigUint64(64, amount, true);
  data[108] = 1;
  return data;
}

export function readSplTokenBalance(data) {
  return new DataView(data.buffer, data.byteOffset, data.byteLength).getBigUint64(64, true);
}

export function customErrorRegex(code) {
  return new RegExp(`custom program error: 0x${code.toString(16)}\\b`, 'i');
}

export function resolveSbfSo(soFilename, callerDir) {
  const sbfDir = process.env.SBF_OUT_DIR ?? resolve(callerDir, '../../../target/sbf-out');
  const soPath = resolve(sbfDir, soFilename);
  const requireSbf = process.env.REQUIRE_SBF === '1' || process.env.SBF_OUT_DIR !== undefined;
  const skipReason =
    !requireSbf && !existsSync(soPath)
      ? `compiled SBF binary not found at ${soPath} (run scripts/sbf-stack-check.sh)`
      : false;
  return { soPath, skipReason };
}

export function createSvmHarness(programId, soPath) {
  assert.ok(existsSync(soPath), `SBF binary required but missing at ${soPath}`);
  const client = createClient().use(litesvmConnection());
  client.svm.addProgramFromFile(programId, soPath);

  const sendMany = async (feePayer, ixs) => {
    const tx = await pipe(
      createTransactionMessage({ version: 0 }),
      (m) => setTransactionMessageFeePayerSigner(feePayer, m),
      (m) => client.svm.setTransactionMessageLifetimeUsingLatestBlockhash(m),
      (m) =>
        ixs.length === 1
          ? appendTransactionMessageInstruction(ixs[0], m)
          : appendTransactionMessageInstructions(ixs, m),
      (m) => signTransactionMessageWithSigners(m),
    );
    const res = client.svm.sendTransaction(tx);
    if ('err' in res && typeof res.err === 'function') {
      throw new Error(`tx failed: ${res.toString()}`);
    }
    return res;
  };

  const send = (feePayer, ix) => sendMany(feePayer, [ix]);

  const expectError = async (feePayer, ixOrIxs, pattern) => {
    const ixs = Array.isArray(ixOrIxs) ? ixOrIxs : [ixOrIxs];
    await assert.rejects(() => sendMany(feePayer, ixs), pattern);
  };

  const airdrop = (target, amountLamports = 10_000_000_000n) => {
    client.svm.airdrop(target, lamports(amountLamports));
  };

  const setClock = (unixTimestamp, slot) => {
    const clock = client.svm.getClock();
    clock.unixTimestamp = unixTimestamp;
    if (slot !== undefined) {
      clock.slot = slot;
    }
    client.svm.setClock(clock);
  };

  const advanceClock = (deltaSecs, deltaSlots = 0n) => {
    const clock = client.svm.getClock();
    clock.unixTimestamp += deltaSecs;
    clock.slot += deltaSlots;
    client.svm.setClock(clock);
  };

  const seedSplMint = (mintAddr, authority, supply, decimals) => {
    client.svm.setAccount({
      address: mintAddr,
      data: makeSplMintData(authority, supply, decimals),
      executable: false,
      lamports: lamports(2_000_000n),
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 82n,
    });
  };

  const seedSplTokenAccount = (ataAddr, mintAddr, ownerAddr, amount) => {
    client.svm.setAccount({
      address: ataAddr,
      data: makeSplTokenAccountData(mintAddr, ownerAddr, amount),
      executable: false,
      lamports: lamports(2_500_000n),
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 165n,
    });
  };

  const getAccountData = (addr) => {
    const acct = client.svm.getAccount(addr);
    assert.ok(acct !== null && acct !== undefined, `expected account at ${addr}`);
    return new Uint8Array(acct.data);
  };

  const readTokenBalance = (ataAddr) => readSplTokenBalance(getAccountData(ataAddr));

  return {
    client,
    svm: client.svm,
    send,
    sendMany,
    expectError,
    airdrop,
    setClock,
    advanceClock,
    seedSplMint,
    seedSplTokenAccount,
    getAccountData,
    readTokenBalance,
  };
}
