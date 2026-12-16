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
const enc = new TextEncoder();
const addrEnc = getAddressEncoder();
const U64_MAX = 0xffff_ffff_ffff_ffffn;

function assertU16(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 0xffff) {
    throw new RangeError(`${name} out of u16 range: ${v}`);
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

function pushU16Str(parts: Uint8Array[], value: string): void {
  const bytes = enc.encode(value);
  if (bytes.length > 0xffff) {
    throw new RangeError(`string exceeds u16 length prefix (${bytes.length} bytes)`);
  }
  const len = new Uint8Array(2);
  new DataView(len.buffer).setUint16(0, bytes.length, true);
  parts.push(len, bytes);
}

function concatBytes(parts: readonly Uint8Array[]): Uint8Array {
  let total = 0;
  for (const p of parts) total += p.length;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const p of parts) {
    out.set(p, offset);
    offset += p.length;
  }
  return out;
}

export async function findGlobalPda(programAddress: Address): Promise<Address> {
  const [pda] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('global')],
  });
  return pda;
}

export async function findCurvePda(mint: Address, programAddress: Address): Promise<Address> {
  const [pda] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('curve'), addrEnc.encode(mint)],
  });
  return pda;
}

export async function findSolVaultPda(mint: Address, programAddress: Address): Promise<Address> {
  const [pda] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('sol_vault'), addrEnc.encode(mint)],
  });
  return pda;
}

export function initGlobalInstruction(params: {
  programAddress: Address;
  global: Address;
  admin: TransactionSigner;
  payer?: TransactionSigner;
  feeVault: Address;
  defaultFeeBps: number;
  initialVirtualSol: bigint;
  initialVirtualTokens: bigint;
  graduationSolThreshold: bigint;
  protocolName: string;
}): SignedInstruction {
  const payer = params.payer ?? params.admin;
  const header = new Uint8Array(1 + 32 + 2 + 8 + 8 + 8);
  const dv = new DataView(header.buffer);
  header[0] = 0;
  header.set(addrEnc.encode(params.feeVault), 1);
  dv.setUint16(33, assertU16(params.defaultFeeBps, 'defaultFeeBps'), true);
  dv.setBigUint64(35, assertU64(params.initialVirtualSol, 'initialVirtualSol'), true);
  dv.setBigUint64(43, assertU64(params.initialVirtualTokens, 'initialVirtualTokens'), true);
  dv.setBigUint64(51, assertU64(params.graduationSolThreshold, 'graduationSolThreshold'), true);
  const parts: Uint8Array[] = [header];
  pushU16Str(parts, params.protocolName);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.global, role: AccountRole.WRITABLE },
      { address: params.admin.address, role: AccountRole.READONLY_SIGNER, signer: params.admin },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}

export type FeeSplitInput = {
  recipient: Address;
  shareBps: number;
};

export type GraduationTargetArg =
  | { kind: 'raydium'; pool: Address }
  | { kind: 'customDex'; label: string; pool: Address };

export function launchCurveInstruction(params: {
  programAddress: Address;
  global: Address;
  curve: Address;
  solVault: Address;
  mint: TransactionSigner;
  creator: TransactionSigner;
  payer?: TransactionSigner;
  name: string;
  symbol: string;
  uri: string;
  feeSplits?: readonly FeeSplitInput[];
}): SignedInstruction {
  const splits = params.feeSplits ?? [];
  if (splits.length > 4) {
    throw new RangeError(`feeSplits supports at most 4 recipients (got ${splits.length})`);
  }
  const payer = params.payer ?? params.creator;
  const parts: Uint8Array[] = [new Uint8Array([1])];
  pushU16Str(parts, params.name);
  pushU16Str(parts, params.symbol);
  pushU16Str(parts, params.uri);
  parts.push(new Uint8Array([splits.length]));
  for (const split of splits) {
    const entry = new Uint8Array(34);
    entry.set(addrEnc.encode(split.recipient), 0);
    new DataView(entry.buffer).setUint16(32, assertU16(split.shareBps, 'shareBps'), true);
    parts.push(entry);
  }
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.global, role: AccountRole.READONLY },
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.solVault, role: AccountRole.WRITABLE },
      { address: params.mint.address, role: AccountRole.READONLY_SIGNER, signer: params.mint },
      { address: params.creator.address, role: AccountRole.READONLY_SIGNER, signer: params.creator },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}

export function setPresaleCapInstruction(params: {
  programAddress: Address;
  curve: Address;
  creator: TransactionSigner;
  payer?: TransactionSigner;
  buyer: Address;
  maxSol: bigint;
}): SignedInstruction {
  const payer = params.payer ?? params.creator;
  const data = new Uint8Array(1 + 32 + 8);
  data[0] = 2;
  data.set(addrEnc.encode(params.buyer), 1);
  new DataView(data.buffer).setBigUint64(33, assertU64(params.maxSol, 'maxSol'), true);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.creator.address, role: AccountRole.READONLY_SIGNER, signer: params.creator },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export function buyInstruction(params: {
  programAddress: Address;
  global: Address;
  curve: Address;
  solVault: Address;
  buyer: TransactionSigner;
  feeVault: Address;
  solIn: bigint;
  minTokensOut: bigint;
}): SignedInstruction {
  const data = new Uint8Array(17);
  const dv = new DataView(data.buffer);
  data[0] = 3;
  dv.setBigUint64(1, assertU64(params.solIn, 'solIn'), true);
  dv.setBigUint64(9, assertU64(params.minTokensOut, 'minTokensOut'), true);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.global, role: AccountRole.READONLY },
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.solVault, role: AccountRole.WRITABLE },
      { address: params.buyer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.buyer },
      { address: params.feeVault, role: AccountRole.WRITABLE },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export function updateMetadataInstruction(params: {
  programAddress: Address;
  curve: Address;
  creator: TransactionSigner;
  payer?: TransactionSigner;
  uri: string;
  tag: string | null;
}): SignedInstruction {
  const payer = params.payer ?? params.creator;
  const parts: Uint8Array[] = [new Uint8Array([4])];
  pushU16Str(parts, params.uri);
  if (params.tag !== null) {
    parts.push(new Uint8Array([1]));
    pushU16Str(parts, params.tag);
  } else {
    parts.push(new Uint8Array([0]));
  }
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.creator.address, role: AccountRole.READONLY_SIGNER, signer: params.creator },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}

export function graduateInstruction(params: {
  programAddress: Address;
  curve: Address;
  creator: TransactionSigner;
  payer?: TransactionSigner;
  target: GraduationTargetArg;
}): SignedInstruction {
  const payer = params.payer ?? params.creator;
  const parts: Uint8Array[] = [];
  if (params.target.kind === 'raydium') {
    parts.push(new Uint8Array([5, 1]), new Uint8Array(addrEnc.encode(params.target.pool)));
  } else {
    parts.push(new Uint8Array([5, 2]));
    pushU16Str(parts, params.target.label);
    parts.push(new Uint8Array(addrEnc.encode(params.target.pool)));
  }
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.creator.address, role: AccountRole.WRITABLE_SIGNER, signer: params.creator },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}
