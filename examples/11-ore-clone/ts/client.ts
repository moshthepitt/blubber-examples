import {
  AccountRole,
  address,
  getAddressEncoder,
  getProgramDerivedAddress,
  type AccountMeta,
  type AccountSignerMeta,
  type Address,
  type Instruction,
  type TransactionSigner,
} from '@solana/kit';
import {
  AccountsRegistry,
  MinerAccount,
  Protocol,
  RoundArchive,
  createAccountsRegistryKit,
  createMinerAccountKit,
  createProtocolKit,
  createRoundArchiveKit,
} from './schema.ts';

export {
  AccountsRegistry,
  MinerAccount,
  Protocol,
  RoundArchive,
  createAccountsRegistryKit,
  createMinerAccountKit,
  createProtocolKit,
  createRoundArchiveKit,
};

export type SignedInstruction = Instruction<Address, readonly (AccountMeta | AccountSignerMeta)[]>;

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
export const TOKEN_PROGRAM_ADDRESS = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
export const ATA_PROGRAM_ADDRESS = address('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL');

export const NUM_SQUARES = 25;
export const ALL_SQUARES_MASK = 0x01ff_ffff;
export const DEFAULT_SOLO_MASK = 0x000a_aaaa;
export const TOKEN_DECIMALS = 11;
export const ONE_ORE = 100_000_000_000n;
export const FLAG_SOLO = 1 << 0;
export const FLAG_MOTHERLODE = 1 << 1;
export const FLAG_FALLBACK_ENTROPY = 1 << 2;

export const OreErrorCode = {
  InvalidConfig: 0xc001,
  ZeroAmount: 0xc002,
  InvalidSquareMask: 0xc003,
  DuplicateSquare: 0xc004,
  RoundEnded: 0xc005,
  RoundNotEnded: 0xc006,
  InvalidEntropyReveal: 0xc007,
  GracePeriodNotElapsed: 0xc008,
  MaxPendingBetsExceeded: 0xc009,
  AutomationNotConfigured: 0xc00a,
  InsufficientAutomationBalance: 0xc00b,
  InsufficientBalance: 0xc00c,
  MinerNotEmpty: 0xc00d,
  ExceedsVaultedSol: 0xc00e,
  InvalidStakeAction: 0xc00f,
  NoSettledBets: 0xc010,
  InvalidMint: 0xc011,
} as const;

export const ClaimOreMode = {
  All: 0,
  RefinedOnly: 1,
  UnrefinedOnly: 2,
} as const;

export const StakeAction = {
  Deposit: 0,
  Withdraw: 1,
  ClaimYield: 2,
} as const;

export const AutomationStrategyCode = {
  Preferred: 0,
  AllSquares: 1,
  Random: 2,
} as const;

const enc = new TextEncoder();
const addrEnc = getAddressEncoder();
const U32_MAX = 0xffff_ffff;
const U64_MAX = 0xffff_ffff_ffff_ffffn;
const MAX_ROUND_ID = 0x00ff_ffff_ffff_ffffn;

function assertU8(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 0xff) {
    throw new RangeError(`${name} out of u8 range: ${v}`);
  }
  return v;
}

function assertU32(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > U32_MAX) {
    throw new RangeError(`${name} out of u32 range: ${v}`);
  }
  return v;
}

function assertU64(v: bigint, name: string): bigint {
  if (typeof v !== 'bigint' || v < 0n || v > U64_MAX) {
    throw new RangeError(`${name} out of u64 range: ${v}`);
  }
  return v;
}

function assertBytes32(v: Uint8Array, name: string): Uint8Array {
  if (v.length !== 32) {
    throw new RangeError(`${name} must be 32 bytes, got ${v.length}`);
  }
  return v;
}

function allocIx(size: number, opcode: number) {
  const data = new Uint8Array(size);
  const dv = new DataView(data.buffer);
  let off = 0;
  data[off++] = opcode;
  return {
    data,
    u8(v: number, name: string) {
      data[off++] = assertU8(v, name);
    },
    bool(v: boolean) {
      data[off++] = v ? 1 : 0;
    },
    u32(v: number, name: string) {
      dv.setUint32(off, assertU32(v, name), true);
      off += 4;
    },
    u64(v: bigint, name: string) {
      dv.setBigUint64(off, assertU64(v, name), true);
      off += 8;
    },
    addr(v: Address) {
      data.set(addrEnc.encode(v), off);
      off += 32;
    },
    bytes32(v: Uint8Array, name: string) {
      data.set(assertBytes32(v, name), off);
      off += 32;
    },
    finish(): Uint8Array {
      if (off !== size) {
        throw new Error(`instruction payload size mismatch: wrote ${off} bytes, expected ${size}`);
      }
      return data;
    },
  };
}

/** Pack `(roundId, square)` into a sortable `BetKey` (`0 <= roundId < 2^56`, `0 <= square < 25`). */
export function packBetKey(roundId: bigint, square: number): bigint {
  if (typeof roundId !== 'bigint' || roundId < 0n || roundId > MAX_ROUND_ID) {
    throw new RangeError(`roundId out of 56-bit range: ${roundId}`);
  }
  if (!Number.isInteger(square) || square < 0 || square >= NUM_SQUARES) {
    throw new RangeError(`square out of 0..${NUM_SQUARES} range: ${square}`);
  }
  return (roundId << 8n) | BigInt(square);
}

/** Unpack a `BetKey` into `{ roundId, square }`. */
export function unpackBetKey(key: bigint): { roundId: bigint; square: number } {
  const valid = assertU64(key, 'key');
  const square = Number(valid & 0xffn);
  if (square >= NUM_SQUARES) {
    throw new RangeError(`square out of 0..${NUM_SQUARES} range: ${square}`);
  }
  return { roundId: valid >> 8n, square };
}

export async function findProtocolPda(programAddress: Address): Promise<readonly [Address, number]> {
  return getProgramDerivedAddress({ programAddress, seeds: [enc.encode('protocol')] });
}

export async function findArchivePda(programAddress: Address): Promise<readonly [Address, number]> {
  return getProgramDerivedAddress({ programAddress, seeds: [enc.encode('archive')] });
}

export async function findSolVaultPda(programAddress: Address): Promise<readonly [Address, number]> {
  return getProgramDerivedAddress({ programAddress, seeds: [enc.encode('sol_vault')] });
}

export async function findMinerPda(
  authority: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  return getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('miner'), addrEnc.encode(authority)],
  });
}

export async function findAta(wallet: Address, mint: Address): Promise<Address> {
  const [ata] = await getProgramDerivedAddress({
    programAddress: ATA_PROGRAM_ADDRESS,
    seeds: [addrEnc.encode(wallet), addrEnc.encode(TOKEN_PROGRAM_ADDRESS), addrEnc.encode(mint)],
  });
  return ata;
}

/** Ix 0: Initialize Protocol, RoundArchive, SolVault, and OreVault ATA. */
export function initializeInstruction(params: {
  programAddress: Address;
  protocol: Address;
  archive: Address;
  solVault: Address;
  oreVault: Address;
  oreMint: Address;
  admin: TransactionSigner;
  payer?: TransactionSigner;
  feeRecipient: Address;
  entropyAuthority: Address;
  roundDurationSlots: bigint;
  entropyGraceSlots: bigint;
  archiveRetention: number;
  soloMask: number;
  entropyCommit: Uint8Array;
}): SignedInstruction {
  const payer = params.payer ?? params.admin;
  const w = allocIx(1 + 32 + 32 + 8 + 8 + 4 + 4 + 32, 0);
  w.addr(params.feeRecipient);
  w.addr(params.entropyAuthority);
  w.u64(params.roundDurationSlots, 'roundDurationSlots');
  w.u64(params.entropyGraceSlots, 'entropyGraceSlots');
  w.u32(params.archiveRetention, 'archiveRetention');
  w.u32(params.soloMask, 'soloMask');
  w.bytes32(params.entropyCommit, 'entropyCommit');

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.archive, role: AccountRole.WRITABLE },
      { address: params.solVault, role: AccountRole.WRITABLE },
      { address: params.oreVault, role: AccountRole.WRITABLE },
      { address: params.oreMint, role: AccountRole.READONLY },
      { address: params.admin.address, role: AccountRole.READONLY_SIGNER, signer: params.admin },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: ATA_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: w.finish(),
  };
}

/** Ix 1: CreateMiner (142 B idle unified user PDA). */
export function createMinerInstruction(params: {
  programAddress: Address;
  miner: Address;
  authority: TransactionSigner;
  payer?: TransactionSigner;
}): SignedInstruction {
  const payer = params.payer ?? params.authority;
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.miner, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.authority,
      },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: new Uint8Array([1]),
  };
}

/** Ix 2: Deploy (Manual mode). */
export function deployManualInstruction(params: {
  programAddress: Address;
  protocol: Address;
  solVault: Address;
  miner: Address;
  authority: TransactionSigner;
  payer?: TransactionSigner;
  amountPerSquare: bigint;
  squareMask: number;
}): SignedInstruction {
  const payer = params.payer ?? params.authority;
  const w = allocIx(1 + 1 + 8 + 4, 2);
  w.u8(0, 'mode');
  w.u64(params.amountPerSquare, 'amountPerSquare');
  w.u32(params.squareMask, 'squareMask');

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.solVault, role: AccountRole.WRITABLE },
      { address: params.miner, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.WRITABLE_SIGNER,
        signer: params.authority,
      },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: w.finish(),
  };
}

/** Ix 2: Deploy (Automated mode; rent growth funded from SolVault via Payer::Pda). */
export function deployAutomatedInstruction(params: {
  programAddress: Address;
  protocol: Address;
  solVault: Address;
  miner: Address;
  executor: TransactionSigner;
  payer?: TransactionSigner;
}): SignedInstruction {
  const payer = params.payer ?? params.executor;
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.solVault, role: AccountRole.WRITABLE },
      { address: params.miner, role: AccountRole.WRITABLE },
      {
        address: params.executor.address,
        role: AccountRole.WRITABLE_SIGNER,
        signer: params.executor,
      },
      { address: payer.address, role: AccountRole.READONLY_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: new Uint8Array([2, 1]),
  };
}

/** Ix 3: ConfigureAutomation (enable/update or disable & trim rent). */
export function configureAutomationInstruction(params: {
  programAddress: Address;
  protocol: Address;
  solVault: Address;
  miner: Address;
  authority: TransactionSigner;
  payer?: TransactionSigner;
  config:
    | null
    | {
        executor: Address;
        amountPerSquare: bigint;
        feePerDeploy: bigint;
        mask: number;
        strategy: number;
        reload: boolean;
        depositSol: bigint;
        withdrawSol: bigint;
      };
}): SignedInstruction {
  const payer = params.payer ?? params.authority;
  let data: Uint8Array;
  if (params.config === null) {
    data = new Uint8Array([3, 0]);
  } else {
    const w = allocIx(1 + 1 + 32 + 8 + 8 + 4 + 1 + 1 + 8 + 8, 3);
    w.bool(true);
    w.addr(params.config.executor);
    w.u64(params.config.amountPerSquare, 'amountPerSquare');
    w.u64(params.config.feePerDeploy, 'feePerDeploy');
    w.u32(params.config.mask, 'mask');
    w.u8(params.config.strategy, 'strategy');
    w.bool(params.config.reload);
    w.u64(params.config.depositSol, 'depositSol');
    w.u64(params.config.withdrawSol, 'withdrawSol');
    data = w.finish();
  }

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.solVault, role: AccountRole.WRITABLE },
      { address: params.miner, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.WRITABLE_SIGNER,
        signer: params.authority,
      },
      {
        address: payer.address,
        role: params.config === null ? AccountRole.READONLY_SIGNER : AccountRole.WRITABLE_SIGNER,
        signer: payer,
      },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/** Ix 4: Reset active round (commit-reveal or permissionless void/refund grace-timeout fallback). */
export function resetInstruction(
  params: {
    programAddress: Address;
    protocol: Address;
    archive: Address;
    oreVault: Address;
    oreMint: Address;
    caller: TransactionSigner;
    payer?: TransactionSigner;
  } & (
    | {
        useFallback: false;
        revealSeed: Uint8Array;
        nextCommit: Uint8Array;
      }
    | {
        useFallback: true;
        nextCommit?: Uint8Array;
      }
  ),
): SignedInstruction {
  const payer = params.payer ?? params.caller;
  const w = allocIx(1 + 1 + 32 + 32, 4);
  w.bool(params.useFallback);
  w.bytes32(params.useFallback ? new Uint8Array(32) : params.revealSeed, 'revealSeed');
  w.bytes32(params.nextCommit ?? new Uint8Array(32), 'nextCommit');

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.archive, role: AccountRole.WRITABLE },
      { address: params.oreVault, role: AccountRole.WRITABLE },
      { address: params.oreMint, role: AccountRole.WRITABLE },
      { address: params.caller.address, role: AccountRole.READONLY_SIGNER, signer: params.caller },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: w.finish(),
  };
}

/** Ix 5: Checkpoint up to `maxBets` (`1..=32`) settled bets (permissionless). */
export function checkpointInstruction(params: {
  programAddress: Address;
  protocol: Address;
  archive: Address;
  miner: Address;
  authority: Address;
  maxBets?: number;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.archive, role: AccountRole.READONLY },
      { address: params.miner, role: AccountRole.WRITABLE },
      { address: params.authority, role: AccountRole.WRITABLE },
    ],
    data: new Uint8Array([5, assertU8(params.maxBets ?? 32, 'maxBets')]),
  };
}

/** Ix 6: ClaimSol from SolVault (`amount = 0n` claims full `rewards_sol`). */
export function claimSolInstruction(params: {
  programAddress: Address;
  protocol: Address;
  solVault: Address;
  miner: Address;
  authority: TransactionSigner;
  amount?: bigint;
}): SignedInstruction {
  const w = allocIx(9, 6);
  w.u64(params.amount ?? 0n, 'amount');

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.solVault, role: AccountRole.WRITABLE },
      { address: params.miner, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.WRITABLE_SIGNER,
        signer: params.authority,
      },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: w.finish(),
  };
}

/** Ix 7: ClaimOre (`mode`: 0 = All, 1 = RefinedOnly [0% tax], 2 = UnrefinedOnly [10% tax]). */
export function claimOreInstruction(params: {
  programAddress: Address;
  protocol: Address;
  oreVault: Address;
  miner: Address;
  authority: TransactionSigner;
  minerOreAta: Address;
  mode?: number;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.oreVault, role: AccountRole.WRITABLE },
      { address: params.miner, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.authority,
      },
      { address: params.minerOreAta, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: new Uint8Array([7, assertU8(params.mode ?? ClaimOreMode.All, 'mode')]),
  };
}

/** Ix 8: ManageStake (`action`: 0 = Deposit, 1 = Withdraw, 2 = ClaimYield). */
export function manageStakeInstruction(params: {
  programAddress: Address;
  protocol: Address;
  oreVault: Address;
  miner: Address;
  authority: TransactionSigner;
  minerOreAta: Address;
  action: number;
  amount: bigint;
}): SignedInstruction {
  const w = allocIx(10, 8);
  w.u8(params.action, 'action');
  w.u64(params.amount, 'amount');

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.oreVault, role: AccountRole.WRITABLE },
      { address: params.miner, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.authority,
      },
      { address: params.minerOreAta, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: w.finish(),
  };
}

/** Ix 9: Bury (Admin Buyback & Bury 90/10 + optional admin_fees_sol sweep). */
export function buryInstruction(params: {
  programAddress: Address;
  protocol: Address;
  solVault: Address;
  oreVault: Address;
  oreMint: Address;
  admin: TransactionSigner;
  adminOreAta: Address;
  feeRecipient: Address;
  solSpent: bigint;
  oreBought: bigint;
  sweepAdminFees: boolean;
}): SignedInstruction {
  const w = allocIx(1 + 8 + 8 + 1, 9);
  w.u64(params.solSpent, 'solSpent');
  w.u64(params.oreBought, 'oreBought');
  w.bool(params.sweepAdminFees);

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.solVault, role: AccountRole.WRITABLE },
      { address: params.oreVault, role: AccountRole.WRITABLE },
      { address: params.oreMint, role: AccountRole.WRITABLE },
      { address: params.admin.address, role: AccountRole.WRITABLE_SIGNER, signer: params.admin },
      { address: params.adminOreAta, role: AccountRole.WRITABLE },
      { address: params.feeRecipient, role: AccountRole.WRITABLE },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: w.finish(),
  };
}

/** Ix 10: CloseMiner (permanent [0xFF; 8] tombstone + 100% rent drain). */
export function closeMinerInstruction(params: {
  programAddress: Address;
  miner: Address;
  authority: TransactionSigner;
  destination: Address;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.miner, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.authority,
      },
      { address: params.destination, role: AccountRole.WRITABLE },
    ],
    data: new Uint8Array([10]),
  };
}
