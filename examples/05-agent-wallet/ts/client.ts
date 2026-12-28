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
const U64_MAX = 0xffff_ffff_ffff_ffffn;
const I64_MIN = -(1n << 63n);
const I64_MAX = (1n << 63n) - 1n;

function assertU8(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 255) {
    throw new RangeError(`${name} out of u8 range: ${v}`);
  }
  return v;
}

function assertU64(v: bigint, name: string): bigint {
  if (typeof v !== 'bigint') {
    throw new TypeError(`${name} must be a bigint`);
  }
  if (v < 0n || v > U64_MAX) {
    throw new RangeError(`${name} out of u64 range: ${v}`);
  }
  return v;
}

function assertI64(v: bigint, name: string): bigint {
  if (typeof v !== 'bigint') {
    throw new TypeError(`${name} must be a bigint`);
  }
  if (v < I64_MIN || v > I64_MAX) {
    throw new RangeError(`${name} out of i64 range: ${v}`);
  }
  return v;
}

function encodeU64Le(v: bigint, name: string): Uint8Array {
  const out = new Uint8Array(8);
  new DataView(out.buffer).setBigUint64(0, assertU64(v, name), true);
  return out;
}

function concatBytes(parts: readonly Uint8Array[]): Uint8Array {
  let total = 0;
  for (const p of parts) total += p.length;
  const out = new Uint8Array(total);
  let off = 0;
  for (const p of parts) {
    out.set(p, off);
    off += p.length;
  }
  return out;
}

function encodeU16PrefixedBytes(bytes: Uint8Array, name: string): Uint8Array {
  if (bytes.length > 0xffff) {
    throw new RangeError(`${name} length exceeds u16: ${bytes.length}`);
  }
  const out = new Uint8Array(2 + bytes.length);
  new DataView(out.buffer).setUint16(0, bytes.length, true);
  out.set(bytes, 2);
  return out;
}

export async function findAgentWalletPda(
  owner: Address,
  salt: bigint,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('agent_wallet'), addrEnc.encode(owner), encodeU64Le(salt, 'salt')],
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
  const parts: Uint8Array[] = [
    new Uint8Array([0]),
    encodeU64Le(params.salt, 'salt'),
    new Uint8Array([assertU8(params.threshold, 'threshold'), assertU8(params.guardians.length, 'guardians.length')]),
    ...params.guardians.map((g) => new Uint8Array(addrEnc.encode(g))),
  ];
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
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
  const expiryBytes =
    params.expiresAt !== null
      ? (() => {
          const b = new Uint8Array(9);
          b[0] = 1;
          new DataView(b.buffer).setBigInt64(1, assertI64(params.expiresAt, 'expiresAt'), true);
          return b;
        })()
      : new Uint8Array([0]);

  const limitParts = params.mintLimits.map((lim) => {
    const b = new Uint8Array(56);
    const dv = new DataView(b.buffer);
    b.set(addrEnc.encode(lim.mint), 0);
    dv.setBigUint64(32, assertU64(lim.perTxCap, 'perTxCap'), true);
    dv.setBigUint64(40, assertU64(lim.windowCap, 'windowCap'), true);
    dv.setBigInt64(48, assertI64(lim.windowSecs, 'windowSecs'), true);
    return b;
  });

  const parts: Uint8Array[] = [
    new Uint8Array([1]),
    new Uint8Array(addrEnc.encode(params.agent)),
    expiryBytes,
    new Uint8Array([params.active ? 1 : 0]),
    encodeU16PrefixedBytes(enc.encode(params.label), 'label'),
    new Uint8Array([assertU8(params.allowedPrograms.length, 'allowedPrograms.length')]),
    ...params.allowedPrograms.map((p) => new Uint8Array(addrEnc.encode(p))),
    new Uint8Array([assertU8(params.mintLimits.length, 'mintLimits.length')]),
    ...limitParts,
  ];

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}

export function revokeSessionInstruction(params: {
  programAddress: Address;
  wallet: Address;
  authority: TransactionSigner;
  recipient: Address;
  agent: Address;
}): SignedInstruction {
  const data = new Uint8Array(33);
  data[0] = 2;
  data.set(addrEnc.encode(params.agent), 1);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.recipient, role: AccountRole.WRITABLE },
    ],
    data,
  };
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
  const data = new Uint8Array(1 + 32 + 8);
  data[0] = 3;
  data.set(addrEnc.encode(params.mint), 1);
  new DataView(data.buffer).setBigUint64(33, assertU64(params.amount, 'amount'), true);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.agent.address, role: AccountRole.READONLY_SIGNER, signer: params.agent },
      { address: params.walletToken, role: AccountRole.WRITABLE },
      { address: params.destinationToken, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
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
  const fixed = new Uint8Array(1 + 32 + 32 + 8 + 8);
  const dv = new DataView(fixed.buffer);
  fixed[0] = 4;
  fixed.set(addrEnc.encode(params.mint), 1);
  fixed.set(addrEnc.encode(params.destination), 33);
  dv.setBigUint64(65, assertU64(params.amount, 'amount'), true);
  dv.setBigInt64(73, assertI64(params.expiresAt, 'expiresAt'), true);

  const data = concatBytes([
    fixed,
    encodeU16PrefixedBytes(enc.encode(params.memo), 'memo'),
    encodeU16PrefixedBytes(params.calldata, 'calldata'),
  ]);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.proposer.address, role: AccountRole.READONLY_SIGNER, signer: params.proposer },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export function approveEscalationInstruction(params: {
  programAddress: Address;
  wallet: Address;
  guardian: TransactionSigner;
  payer: TransactionSigner;
  proposalId: bigint;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.guardian.address, role: AccountRole.READONLY_SIGNER, signer: params.guardian },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes([new Uint8Array([5]), encodeU64Le(params.proposalId, 'proposalId')]),
  };
}

export function executeEscalationInstruction(params: {
  programAddress: Address;
  wallet: Address;
  executor: TransactionSigner;
  walletToken: Address;
  destinationToken: Address;
  proposalId: bigint;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.executor.address, role: AccountRole.READONLY_SIGNER, signer: params.executor },
      { address: params.walletToken, role: AccountRole.WRITABLE },
      { address: params.destinationToken, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes([new Uint8Array([6]), encodeU64Le(params.proposalId, 'proposalId')]),
  };
}

export function updateGuardiansInstruction(params: {
  programAddress: Address;
  wallet: Address;
  owner: TransactionSigner;
  payer: TransactionSigner;
  newThreshold: number;
  guardians: readonly Address[];
}): SignedInstruction {
  const parts: Uint8Array[] = [
    new Uint8Array([7, assertU8(params.newThreshold, 'newThreshold'), assertU8(params.guardians.length, 'guardians.length')]),
    ...params.guardians.map((g) => new Uint8Array(addrEnc.encode(g))),
  ];
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}

export function pruneProposalsInstruction(params: {
  programAddress: Address;
  wallet: Address;
  authority: TransactionSigner;
  recipient: Address;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.recipient, role: AccountRole.WRITABLE },
    ],
    data: new Uint8Array([8]),
  };
}

export function setPausedInstruction(params: {
  programAddress: Address;
  wallet: Address;
  authority: TransactionSigner;
  paused: boolean;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
    ],
    data: new Uint8Array([9, params.paused ? 1 : 0]),
  };
}

export function closeWalletInstruction(params: {
  programAddress: Address;
  wallet: Address;
  owner: TransactionSigner;
  destination: Address;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.destination, role: AccountRole.WRITABLE },
    ],
    data: new Uint8Array([10]),
  };
}

export function rejectEscalationInstruction(params: {
  programAddress: Address;
  wallet: Address;
  authority: TransactionSigner;
  proposalId: bigint;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.wallet, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
    ],
    data: concatBytes([new Uint8Array([11]), encodeU64Le(params.proposalId, 'proposalId')]),
  };
}
