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
import { kitInstruction } from 'blubber-client/kit';
import {
  AccountsRegistry,
  MinerAccount,
  OreIxSchema,
  Protocol,
  RoundArchive,
  createAccountsRegistryKit,
  createMinerAccountKit,
  createProtocolKit,
  createRoundArchiveKit,
  type AutomationStrategyInput,
  type ClaimOreModeInput,
  type StakeActionInput,
} from './schema.ts';

export {
  AccountsRegistry,
  MinerAccount,
  OreIxSchema,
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
  NoSettledBets: 0xc010,
  InvalidMint: 0xc011,
} as const;

export const ClaimOreMode = {
  All: { __kind: 'All' },
  RefinedOnly: { __kind: 'RefinedOnly' },
  UnrefinedOnly: { __kind: 'UnrefinedOnly' },
} as const satisfies Record<string, ClaimOreModeInput>;
export type ClaimOreMode = (typeof ClaimOreMode)[keyof typeof ClaimOreMode];

export const StakeAction = {
  Deposit: { __kind: 'Deposit' },
  Withdraw: { __kind: 'Withdraw' },
  ClaimYield: { __kind: 'ClaimYield' },
} as const satisfies Record<string, StakeActionInput>;
export type StakeAction = (typeof StakeAction)[keyof typeof StakeAction];

export const AutomationStrategyCode = {
  Preferred: { __kind: 'Preferred' },
  AllSquares: { __kind: 'AllSquares' },
  Random: { __kind: 'Random' },
} as const satisfies Record<string, AutomationStrategyInput>;
export type AutomationStrategyCode =
  (typeof AutomationStrategyCode)[keyof typeof AutomationStrategyCode];

const enc = new TextEncoder();
const addrEnc = getAddressEncoder();
const U64_MAX = 0xffff_ffff_ffff_ffffn;
const MAX_ROUND_ID = 0x00ff_ffff_ffff_ffffn;

function assertU64(v: bigint, name: string): bigint {
  if (typeof v !== 'bigint' || v < 0n || v > U64_MAX) {
    throw new RangeError(`${name} out of u64 range: ${v}`);
  }
  return v;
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
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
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
    {
      __kind: 'Initialize',
      value: {
        fee_recipient: params.feeRecipient,
        entropy_authority: params.entropyAuthority,
        round_duration_slots: params.roundDurationSlots,
        entropy_grace_slots: params.entropyGraceSlots,
        archive_retention: params.archiveRetention,
        solo_mask: params.soloMask,
        entropy_commit: params.entropyCommit,
      },
    },
  );
}

/** Ix 1: CreateMiner (142 B idle unified user PDA). */
export function createMinerInstruction(params: {
  programAddress: Address;
  miner: Address;
  authority: TransactionSigner;
  payer?: TransactionSigner;
}): SignedInstruction {
  const payer = params.payer ?? params.authority;
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
      { address: params.miner, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.authority,
      },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'CreateMiner' },
  );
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
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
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
    {
      __kind: 'Deploy',
      value: {
        __kind: 'Manual',
        amount_per_square: params.amountPerSquare,
        square_mask: params.squareMask,
      },
    },
  );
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
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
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
    {
      __kind: 'Deploy',
      value: { __kind: 'Automated' },
    },
  );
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
        strategy: AutomationStrategyInput;
        reload: boolean;
        depositSol: bigint;
        withdrawSol: bigint;
      };
}): SignedInstruction {
  const payer = params.payer ?? params.authority;
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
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
    {
      __kind: 'ConfigureAutomation',
      config:
        params.config === null
          ? null
          : {
              executor: params.config.executor,
              amount_per_square: params.config.amountPerSquare,
              fee_per_deploy: params.config.feePerDeploy,
              mask: params.config.mask,
              strategy: params.config.strategy,
              reload: params.config.reload,
              deposit_sol: params.config.depositSol,
              withdraw_sol: params.config.withdrawSol,
            },
    },
  );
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
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.archive, role: AccountRole.WRITABLE },
      { address: params.oreVault, role: AccountRole.WRITABLE },
      { address: params.oreMint, role: AccountRole.WRITABLE },
      { address: params.caller.address, role: AccountRole.READONLY_SIGNER, signer: params.caller },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'Reset',
      value: {
        use_fallback: params.useFallback,
        reveal_seed: params.useFallback ? new Uint8Array(32) : params.revealSeed,
        next_commit: params.nextCommit ?? new Uint8Array(32),
      },
    },
  );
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
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
      { address: params.protocol, role: AccountRole.WRITABLE },
      { address: params.archive, role: AccountRole.READONLY },
      { address: params.miner, role: AccountRole.WRITABLE },
      { address: params.authority, role: AccountRole.WRITABLE },
    ],
    { __kind: 'Checkpoint', max_bets: params.maxBets ?? 32 },
  );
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
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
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
    { __kind: 'ClaimSol', amount: params.amount ?? 0n },
  );
}

/** Ix 7: ClaimOre (`All`, `RefinedOnly` [0% tax], or `UnrefinedOnly` [10% tax]). */
export function claimOreInstruction(params: {
  programAddress: Address;
  protocol: Address;
  oreVault: Address;
  miner: Address;
  authority: TransactionSigner;
  minerOreAta: Address;
  mode?: ClaimOreModeInput;
}): SignedInstruction {
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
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
    { __kind: 'ClaimOre', mode: params.mode ?? ClaimOreMode.All },
  );
}

/** Ix 8: ManageStake (`Deposit`, `Withdraw`, or `ClaimYield`). */
export function manageStakeInstruction(params: {
  programAddress: Address;
  protocol: Address;
  oreVault: Address;
  miner: Address;
  authority: TransactionSigner;
  minerOreAta: Address;
  action: StakeActionInput;
  amount: bigint;
}): SignedInstruction {
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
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
    { __kind: 'ManageStake', action: params.action, amount: params.amount },
  );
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
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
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
    {
      __kind: 'Bury',
      sol_spent: params.solSpent,
      ore_bought: params.oreBought,
      sweep_admin_fees: params.sweepAdminFees,
    },
  );
}

/** Ix 10: CloseMiner (permanent [0xFF; 8] tombstone + 100% rent drain). */
export function closeMinerInstruction(params: {
  programAddress: Address;
  miner: Address;
  authority: TransactionSigner;
  destination: Address;
}): SignedInstruction {
  return kitInstruction(OreIxSchema, params.programAddress).build(
    [
      { address: params.miner, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.authority,
      },
      { address: params.destination, role: AccountRole.WRITABLE },
    ],
    { __kind: 'CloseMiner' },
  );
}
