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
import { b } from 'blubber-client';
import { kitInstruction } from 'blubber-client/kit';
import { WalletIxSchema } from './schema.ts';

export { WalletIxSchema };

export type SignedInstruction = Instruction<Address, readonly (AccountMeta | AccountSignerMeta)[]>;

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
export const TOKEN_PROGRAM_ADDRESS = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
export const ATA_PROGRAM_ADDRESS = address('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL');

export const AgentError = {
  WalletPaused: 0x5001,
  InvalidGuardianConfig: 0x5002,
  DuplicateEntry: 0x5003,
  InvalidSpendWindow: 0x5004,
  SessionNotFound: 0x5005,
  SessionInactive: 0x5006,
  SessionExpired: 0x5007,
  ProgramNotAllowed: 0x5008,
  MintNotAllowed: 0x5009,
  ZeroAmount: 0x500a,
  ExceedsPerTxCap: 0x500b,
  ExceedsWindowCap: 0x500c,
  ProposalNotFound: 0x500d,
  ProposalNotPending: 0x500e,
  ProposalExpired: 0x500f,
  StaleProposalEpoch: 0x5010,
  AlreadyApproved: 0x5011,
  InsufficientApprovals: 0x5012,
  DestinationMismatch: 0x5013,
  WalletNotEmpty: 0x5014,
  TooManyEscalations: 0x5015,
} as const;
export type AgentError = (typeof AgentError)[keyof typeof AgentError];

const enc = new TextEncoder();
const addrEnc = getAddressEncoder();

export async function findAgentWalletPda(
  owner: Address,
  salt: bigint,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('agent_wallet'), addrEnc.encode(owner), b.u64().encode(salt)],
  });
  return [pda, bump];
}

export async function findAta(wallet: Address, mint: Address): Promise<Address> {
  const [ata] = await getProgramDerivedAddress({
    programAddress: ATA_PROGRAM_ADDRESS,
    seeds: [addrEnc.encode(wallet), addrEnc.encode(TOKEN_PROGRAM_ADDRESS), addrEnc.encode(mint)],
  });
  return ata;
}

export interface MintSpendLimitInput {
  mint: Address;
  perTxCap: bigint;
  windowCap: bigint;
  windowSecs: bigint;
}

export function initWalletInstruction(params: {
  programAddress: Address;
  wallet: Address;
  owner: TransactionSigner;
  payer: TransactionSigner;
  salt: bigint;
  threshold: number;
  guardians: readonly Address[];
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'InitWallet',
      salt: params.salt,
      threshold: params.threshold,
      guardians: params.guardians,
    },
  );
}

export function registerSessionInstruction(params: {
  programAddress: Address;
  wallet: Address;
  owner: TransactionSigner;
  payer: TransactionSigner;
  agent: Address;
  expiresAt: bigint | null;
  active: boolean;
  label: string;
  allowedPrograms: readonly Address[];
  mintLimits: readonly MintSpendLimitInput[];
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'RegisterSession',
      value: {
        agent: params.agent,
        expires_at: params.expiresAt,
        active: params.active,
        label: params.label,
        allowed_programs: params.allowedPrograms,
        mint_limits: params.mintLimits.map((lim) => ({
          mint: lim.mint,
          per_tx_cap: lim.perTxCap,
          window_cap: lim.windowCap,
          window_secs: lim.windowSecs,
        })),
      },
    },
  );
}

export function revokeSessionInstruction(params: {
  programAddress: Address;
  wallet: Address;
  authority: TransactionSigner;
  recipient: Address;
  agent: Address;
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.recipient, role: AccountRole.WRITABLE },
    ],
    { __kind: 'RevokeSession', agent: params.agent },
  );
}

export function agentSpendInstruction(params: {
  programAddress: Address;
  wallet: Address;
  agent: TransactionSigner;
  walletToken: Address;
  destinationToken: Address;
  mint: Address;
  amount: bigint;
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.agent.address, role: AccountRole.READONLY_SIGNER, signer: params.agent },
      { address: params.walletToken, role: AccountRole.WRITABLE },
      { address: params.destinationToken, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'AgentSpend', mint: params.mint, amount: params.amount },
  );
}

export function proposeEscalationInstruction(params: {
  programAddress: Address;
  wallet: Address;
  proposer: TransactionSigner;
  payer: TransactionSigner;
  mint: Address;
  destination: Address;
  amount: bigint;
  expiresAt: bigint;
  memo: string;
  calldata: Uint8Array;
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.proposer.address, role: AccountRole.READONLY_SIGNER, signer: params.proposer },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'ProposeEscalation',
      value: {
        mint: params.mint,
        destination: params.destination,
        amount: params.amount,
        expires_at: params.expiresAt,
        memo: params.memo,
        calldata: params.calldata,
      },
    },
  );
}

export function approveEscalationInstruction(params: {
  programAddress: Address;
  wallet: Address;
  guardian: TransactionSigner;
  payer: TransactionSigner;
  proposalId: bigint;
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.guardian.address, role: AccountRole.READONLY_SIGNER, signer: params.guardian },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'ApproveEscalation', proposal_id: params.proposalId },
  );
}

export function executeEscalationInstruction(params: {
  programAddress: Address;
  wallet: Address;
  executor: TransactionSigner;
  walletToken: Address;
  destinationToken: Address;
  proposalId: bigint;
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.executor.address, role: AccountRole.READONLY_SIGNER, signer: params.executor },
      { address: params.walletToken, role: AccountRole.WRITABLE },
      { address: params.destinationToken, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'ExecuteEscalation', proposal_id: params.proposalId },
  );
}

export function updateGuardiansInstruction(params: {
  programAddress: Address;
  wallet: Address;
  owner: TransactionSigner;
  payer: TransactionSigner;
  newThreshold: number;
  guardians: readonly Address[];
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'UpdateGuardians',
      new_threshold: params.newThreshold,
      guardians: params.guardians,
    },
  );
}

export function pruneProposalsInstruction(params: {
  programAddress: Address;
  wallet: Address;
  authority: TransactionSigner;
  recipient: Address;
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.recipient, role: AccountRole.WRITABLE },
    ],
    { __kind: 'PruneProposals' },
  );
}

export function setPausedInstruction(params: {
  programAddress: Address;
  wallet: Address;
  authority: TransactionSigner;
  paused: boolean;
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
    ],
    { __kind: 'SetPaused', paused: params.paused },
  );
}

export function closeWalletInstruction(params: {
  programAddress: Address;
  wallet: Address;
  owner: TransactionSigner;
  destination: Address;
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.destination, role: AccountRole.WRITABLE },
    ],
    { __kind: 'CloseWallet' },
  );
}

export function rejectEscalationInstruction(params: {
  programAddress: Address;
  wallet: Address;
  authority: TransactionSigner;
  proposalId: bigint;
}): SignedInstruction {
  return kitInstruction(WalletIxSchema, params.programAddress).build(
    [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
    ],
    { __kind: 'RejectEscalation', proposal_id: params.proposalId },
  );
}
