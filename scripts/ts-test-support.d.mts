import type { Address, Instruction, TransactionSigner } from '@solana/kit';

export declare const SYSTEM_PROGRAM_ADDRESS: Address;
export declare const TOKEN_PROGRAM_ADDRESS: Address;
export declare const ASSOCIATED_TOKEN_PROGRAM_ADDRESS: Address;

export declare function findAta(owner: Address, mint: Address): Promise<Address>;
export declare function makeSplMintData(
  authority: Address,
  supply: bigint,
  decimals: number,
): Uint8Array;
export declare function makeSplTokenAccountData(
  mint: Address,
  owner: Address,
  amount: bigint,
): Uint8Array;
export declare function readSplTokenBalance(data: Uint8Array): bigint;
export declare function customErrorRegex(code: number): RegExp;
export declare function resolveSbfSo(
  soFilename: string,
  callerDir: string,
): { soPath: string; skipReason: string | false };

export interface SvmHarness {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  client: any;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  svm: any;
  send(feePayer: TransactionSigner, ix: Instruction): Promise<unknown>;
  sendMany(feePayer: TransactionSigner, ixs: readonly Instruction[]): Promise<unknown>;
  expectError(
    feePayer: TransactionSigner,
    ixOrIxs: Instruction | readonly Instruction[],
    pattern: RegExp,
  ): Promise<void>;
  airdrop(target: Address, amountLamports?: bigint): void;
  setClock(unixTimestamp: bigint, slot?: bigint): void;
  advanceClock(deltaSecs: bigint, deltaSlots?: bigint): void;
  seedSplMint(mintAddr: Address, authority: Address, supply: bigint, decimals: number): void;
  seedSplTokenAccount(
    ataAddr: Address,
    mintAddr: Address,
    ownerAddr: Address,
    amount: bigint,
  ): void;
  getAccountData(addr: Address): Uint8Array;
  readTokenBalance(ataAddr: Address): bigint;
}

export declare function createSvmHarness(programId: Address, soPath: string): SvmHarness;
