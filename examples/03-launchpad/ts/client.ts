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
  feeVault: Address;
  defaultFeeBps: number;
  initialVirtualSol: bigint;
  initialVirtualTokens: bigint;
  graduationSolThreshold: bigint;
  protocolName: string;
}): SignedInstruction {
  const header = new Uint8Array(1 + 32 + 2 + 8 + 8 + 8);
  const dv = new DataView(header.buffer);
  header[0] = 0;
  header.set(addrEnc.encode(params.feeVault), 1);
  dv.setUint16(33, params.defaultFeeBps, true);
  dv.setBigUint64(35, params.initialVirtualSol, true);
  dv.setBigUint64(43, params.initialVirtualTokens, true);
  dv.setBigUint64(51, params.graduationSolThreshold, true);
  const parts: Uint8Array[] = [header];
  pushU16Str(parts, params.protocolName);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.global, role: AccountRole.WRITABLE },
      { address: params.admin.address, role: AccountRole.READONLY_SIGNER, signer: params.admin },
      { address: params.admin.address, role: AccountRole.WRITABLE_SIGNER, signer: params.admin },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}

export function launchCurveInstruction(params: {
  programAddress: Address;
  global: Address;
  curve: Address;
  mint: TransactionSigner;
  creator: TransactionSigner;
  name: string;
  symbol: string;
  uri: string;
}): SignedInstruction {
  const parts: Uint8Array[] = [new Uint8Array([1])];
  pushU16Str(parts, params.name);
  pushU16Str(parts, params.symbol);
  pushU16Str(parts, params.uri);
  parts.push(new Uint8Array([0])); // 0 fee splits
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.global, role: AccountRole.READONLY },
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.mint.address, role: AccountRole.READONLY_SIGNER, signer: params.mint },
      { address: params.creator.address, role: AccountRole.READONLY_SIGNER, signer: params.creator },
      { address: params.creator.address, role: AccountRole.WRITABLE_SIGNER, signer: params.creator },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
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
  dv.setBigUint64(1, params.solIn, true);
  dv.setBigUint64(9, params.minTokensOut, true);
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
