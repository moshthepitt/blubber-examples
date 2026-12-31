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
import {
  AccountsRegistry,
  ClmmIxSchema,
  Pool,
  Position,
  createAccountsRegistryKit,
  createPoolKit,
  createPositionKit,
} from './schema.ts';

export {
  AccountsRegistry,
  ClmmIxSchema,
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
const I32_MIN = -0x8000_0000;
const I32_MAX = 0x7fff_ffff;

function assertStrictlyAscendingBins(entries: readonly { binId: number }[]): void {
  let prev: number | undefined;
  for (const e of entries) {
    if (!Number.isInteger(e.binId) || e.binId < I32_MIN || e.binId > I32_MAX) {
      throw new RangeError(`binId out of range [${I32_MIN}, ${I32_MAX}]: ${e.binId}`);
    }
    if (prev !== undefined && e.binId <= prev) {
      throw new RangeError(`binId must be strictly ascending: ${e.binId} <= ${prev}`);
    }
    prev = e.binId;
  }
}

export async function findPoolPda(
  authority: Address,
  tokenXMint: Address,
  tokenYMint: Address,
  binStepBps: number,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [
      enc.encode('pool'),
      addrEnc.encode(authority),
      addrEnc.encode(tokenXMint),
      addrEnc.encode(tokenYMint),
      b.u16().encode(binStepBps),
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
  return kitInstruction(ClmmIxSchema, params.programAddress).build(
    [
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
    {
      __kind: 'InitializePool',
      bin_step_bps: params.binStepBps,
      base_fee_bps: params.baseFeeBps,
      protocol_share_bps: params.protocolShareBps,
      active_id: params.activeId,
    },
  );
}

export function openPositionInstruction(params: {
  programAddress: Address;
  pool: Address;
  position: Address;
  owner: TransactionSigner;
}): SignedInstruction {
  return kitInstruction(ClmmIxSchema, params.programAddress).build(
    [
      { address: params.pool, role: AccountRole.READONLY },
      { address: params.position, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'OpenPosition' },
  );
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
  return kitInstruction(ClmmIxSchema, params.programAddress).build(
    [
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
    {
      __kind: 'AddLiquidity',
      entries: params.entries.map((e) => ({
        bin_id: e.binId,
        amount_x: e.amountX,
        amount_y: e.amountY,
      })),
    },
  );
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
  return kitInstruction(ClmmIxSchema, params.programAddress).build(
    [
      { address: params.pool, role: AccountRole.WRITABLE },
      { address: params.position, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: params.userX, role: AccountRole.WRITABLE },
      { address: params.userY, role: AccountRole.WRITABLE },
      { address: params.vaultX, role: AccountRole.WRITABLE },
      { address: params.vaultY, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'RemoveLiquidity',
      min_out_x: params.minOutX,
      min_out_y: params.minOutY,
      entries: params.entries.map((e) => ({
        bin_id: e.binId,
        burn_shares: e.burnShares,
      })),
    },
  );
}

export function closePositionInstruction(params: {
  programAddress: Address;
  position: Address;
  owner: TransactionSigner;
}): SignedInstruction {
  return kitInstruction(ClmmIxSchema, params.programAddress).build(
    [
      { address: params.position, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
    ],
    { __kind: 'ClosePosition' },
  );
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
  return kitInstruction(ClmmIxSchema, params.programAddress).build(
    [
      { address: params.pool, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.READONLY_SIGNER, signer: params.trader },
      { address: params.userX, role: AccountRole.WRITABLE },
      { address: params.userY, role: AccountRole.WRITABLE },
      { address: params.vaultX, role: AccountRole.WRITABLE },
      { address: params.vaultY, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'Swap',
      x_for_y: params.xForY,
      amount_in: params.amountIn,
      min_amount_out: params.minAmountOut,
    },
  );
}

export function setPausedInstruction(params: {
  programAddress: Address;
  pool: Address;
  authority: TransactionSigner;
  paused: boolean;
}): SignedInstruction {
  return kitInstruction(ClmmIxSchema, params.programAddress).build(
    [
      { address: params.pool, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.authority,
      },
    ],
    { __kind: 'SetPaused', paused: params.paused },
  );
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
  return kitInstruction(ClmmIxSchema, params.programAddress).build(
    [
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
    { __kind: 'CollectProtocolFees' },
  );
}

export function closePoolInstruction(params: {
  programAddress: Address;
  pool: Address;
  authority: TransactionSigner;
  vaultX: Address;
  vaultY: Address;
}): SignedInstruction {
  return kitInstruction(ClmmIxSchema, params.programAddress).build(
    [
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
    { __kind: 'ClosePool' },
  );
}
