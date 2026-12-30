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
  Pool,
  Position,
  createAccountsRegistryKit,
  createPoolKit,
  createPositionKit,
} from './schema.ts';

export {
  AccountsRegistry,
  Pool,
  Position,
  createAccountsRegistryKit,
  createPoolKit,
  createPositionKit,
};

export type SignedInstruction = Instruction<Address, readonly (AccountMeta | AccountSignerMeta)[]>;

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
export const TOKEN_PROGRAM_ADDRESS = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');

const enc = new TextEncoder();
const addrEnc = getAddressEncoder();

const U16_MAX = 0xffff;
const I32_MIN = -0x8000_0000;
const I32_MAX = 0x7fff_ffff;
const U64_MAX = 0xffff_ffff_ffff_ffffn;
const U128_MAX = (1n << 128n) - 1n;

function assertIntRange(v: number, min: number, max: number, name: string): number {
  if (!Number.isInteger(v) || v < min || v > max) {
    throw new RangeError(`${name} out of range [${min}, ${max}]: ${v}`);
  }
  return v;
}

function assertBigIntRange(v: bigint, max: bigint, name: string): bigint {
  if (v < 0n || v > max) {
    throw new RangeError(`${name} out of range [0, ${max}]: ${v}`);
  }
  return v;
}

function assertStrictlyAscendingBins(entries: readonly { binId: number }[]): void {
  let prev: number | undefined;
  for (const e of entries) {
    const id = assertIntRange(e.binId, I32_MIN, I32_MAX, 'binId');
    if (prev !== undefined && id <= prev) {
      throw new RangeError(`binId must be strictly ascending: ${id} <= ${prev}`);
    }
    prev = id;
  }
}

function writeU128LE(dv: DataView, offset: number, value: bigint): void {
  const v = assertBigIntRange(value, U128_MAX, 'u128');
  dv.setBigUint64(offset, v & U64_MAX, true);
  dv.setBigUint64(offset + 8, v >> 64n, true);
}

export async function findPoolPda(
  authority: Address,
  tokenXMint: Address,
  tokenYMint: Address,
  binStepBps: number,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const stepBuf = new Uint8Array(2);
  new DataView(stepBuf.buffer).setUint16(
    0,
    assertIntRange(binStepBps, 0, U16_MAX, 'binStepBps'),
    true,
  );
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [
      enc.encode('pool'),
      addrEnc.encode(authority),
      addrEnc.encode(tokenXMint),
      addrEnc.encode(tokenYMint),
      stepBuf,
    ],
  });
  return [pda, bump];
}

async function findVaultPda(
  seed: 'vault_x' | 'vault_y',
  pool: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode(seed), addrEnc.encode(pool)],
  });
  return [pda, bump];
}

export const findVaultXPda = (
  pool: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> => findVaultPda('vault_x', pool, programAddress);

export const findVaultYPda = (
  pool: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> => findVaultPda('vault_y', pool, programAddress);

export async function findPositionPda(
  pool: Address,
  owner: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('position'), addrEnc.encode(pool), addrEnc.encode(owner)],
  });
  return [pda, bump];
}

export function initializePoolInstruction(params: {
  programAddress: Address;
  pool: Address;
  authority: TransactionSigner;
  tokenXMint: Address;
  tokenYMint: Address;
  vaultX: Address;
  vaultY: Address;
  binStepBps: number;
  baseFeeBps: number;
  protocolShareBps: number;
  activeId: number;
}): SignedInstruction {
  const data = new Uint8Array(1 + 2 + 2 + 2 + 4);
  const dv = new DataView(data.buffer);
  data[0] = 0;
  dv.setUint16(1, assertIntRange(params.binStepBps, 0, U16_MAX, 'binStepBps'), true);
  dv.setUint16(3, assertIntRange(params.baseFeeBps, 0, U16_MAX, 'baseFeeBps'), true);
  dv.setUint16(5, assertIntRange(params.protocolShareBps, 0, U16_MAX, 'protocolShareBps'), true);
  dv.setInt32(7, assertIntRange(params.activeId, I32_MIN, I32_MAX, 'activeId'), true);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.pool, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.WRITABLE_SIGNER,
        signer: params.authority,
      },
      { address: params.tokenXMint, role: AccountRole.READONLY },
      { address: params.tokenYMint, role: AccountRole.READONLY },
      { address: params.vaultX, role: AccountRole.WRITABLE },
      { address: params.vaultY, role: AccountRole.WRITABLE },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export function openPositionInstruction(params: {
  programAddress: Address;
  pool: Address;
  position: Address;
  owner: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.pool, role: AccountRole.READONLY },
      { address: params.position, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: new Uint8Array([1]),
  };
}

export interface AddBinEntry {
  binId: number;
  amountX: bigint;
  amountY: bigint;
}

export function addLiquidityInstruction(params: {
  programAddress: Address;
  pool: Address;
  position: Address;
  owner: TransactionSigner;
  userX: Address;
  userY: Address;
  vaultX: Address;
  vaultY: Address;
  entries: readonly AddBinEntry[];
}): SignedInstruction {
  if (params.entries.length === 0 || params.entries.length > 16) {
    throw new RangeError(`entries length must be 1..=16, got ${params.entries.length}`);
  }
  assertStrictlyAscendingBins(params.entries);
  const data = new Uint8Array(2 + params.entries.length * 20);
  const dv = new DataView(data.buffer);
  data[0] = 2;
  data[1] = params.entries.length;
  let off = 2;
  for (const e of params.entries) {
    dv.setInt32(off, e.binId, true);
    dv.setBigUint64(off + 4, assertBigIntRange(e.amountX, U64_MAX, 'amountX'), true);
    dv.setBigUint64(off + 12, assertBigIntRange(e.amountY, U64_MAX, 'amountY'), true);
    off += 20;
  }
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.pool, role: AccountRole.WRITABLE },
      { address: params.position, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: params.userX, role: AccountRole.WRITABLE },
      { address: params.userY, role: AccountRole.WRITABLE },
      { address: params.vaultX, role: AccountRole.WRITABLE },
      { address: params.vaultY, role: AccountRole.WRITABLE },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export interface RemoveBinEntry {
  binId: number;
  burnShares: bigint;
}

export function removeLiquidityInstruction(params: {
  programAddress: Address;
  pool: Address;
  position: Address;
  owner: TransactionSigner;
  userX: Address;
  userY: Address;
  vaultX: Address;
  vaultY: Address;
  minOutX: bigint;
  minOutY: bigint;
  entries: readonly RemoveBinEntry[];
}): SignedInstruction {
  if (params.entries.length === 0 || params.entries.length > 16) {
    throw new RangeError(`entries length must be 1..=16, got ${params.entries.length}`);
  }
  assertStrictlyAscendingBins(params.entries);
  const data = new Uint8Array(2 + 16 + params.entries.length * 20);
  const dv = new DataView(data.buffer);
  data[0] = 3;
  data[1] = params.entries.length;
  dv.setBigUint64(2, assertBigIntRange(params.minOutX, U64_MAX, 'minOutX'), true);
  dv.setBigUint64(10, assertBigIntRange(params.minOutY, U64_MAX, 'minOutY'), true);
  let off = 18;
  for (const e of params.entries) {
    dv.setInt32(off, e.binId, true);
    writeU128LE(dv, off + 4, e.burnShares);
    off += 20;
  }
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.pool, role: AccountRole.WRITABLE },
      { address: params.position, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: params.userX, role: AccountRole.WRITABLE },
      { address: params.userY, role: AccountRole.WRITABLE },
      { address: params.vaultX, role: AccountRole.WRITABLE },
      { address: params.vaultY, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export function closePositionInstruction(params: {
  programAddress: Address;
  position: Address;
  owner: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.position, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
    ],
    data: new Uint8Array([4]),
  };
}

export function swapInstruction(params: {
  programAddress: Address;
  pool: Address;
  trader: TransactionSigner;
  userX: Address;
  userY: Address;
  vaultX: Address;
  vaultY: Address;
  xForY: boolean;
  amountIn: bigint;
  minAmountOut: bigint;
}): SignedInstruction {
  const data = new Uint8Array(1 + 1 + 8 + 8);
  const dv = new DataView(data.buffer);
  data[0] = 5;
  data[1] = params.xForY ? 1 : 0;
  dv.setBigUint64(2, assertBigIntRange(params.amountIn, U64_MAX, 'amountIn'), true);
  dv.setBigUint64(10, assertBigIntRange(params.minAmountOut, U64_MAX, 'minAmountOut'), true);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.pool, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.READONLY_SIGNER, signer: params.trader },
      { address: params.userX, role: AccountRole.WRITABLE },
      { address: params.userY, role: AccountRole.WRITABLE },
      { address: params.vaultX, role: AccountRole.WRITABLE },
      { address: params.vaultY, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export function setPausedInstruction(params: {
  programAddress: Address;
  pool: Address;
  authority: TransactionSigner;
  paused: boolean;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.pool, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.authority,
      },
    ],
    data: new Uint8Array([6, params.paused ? 1 : 0]),
  };
}

export function collectProtocolFeesInstruction(params: {
  programAddress: Address;
  pool: Address;
  authority: TransactionSigner;
  recipientX: Address;
  recipientY: Address;
  vaultX: Address;
  vaultY: Address;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.pool, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.authority,
      },
      { address: params.recipientX, role: AccountRole.WRITABLE },
      { address: params.recipientY, role: AccountRole.WRITABLE },
      { address: params.vaultX, role: AccountRole.WRITABLE },
      { address: params.vaultY, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: new Uint8Array([7]),
  };
}

export function closePoolInstruction(params: {
  programAddress: Address;
  pool: Address;
  authority: TransactionSigner;
  vaultX: Address;
  vaultY: Address;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.pool, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.WRITABLE_SIGNER,
        signer: params.authority,
      },
      { address: params.vaultX, role: AccountRole.WRITABLE },
      { address: params.vaultY, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: new Uint8Array([8]),
  };
}
