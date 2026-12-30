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
import type { MarginModeInput } from './schema.ts';

export type SignedInstruction = Instruction<Address, readonly (AccountMeta | AccountSignerMeta)[]>;

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
export const TOKEN_PROGRAM_ADDRESS = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
export const ASSOCIATED_TOKEN_PROGRAM_ADDRESS = address(
  'ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL',
);

export const QUOTE_MARKET_ID = 0;
export const FLAG_SPOT = 1 << 0;
export const FLAG_PERP = 1 << 1;
export const FLAG_PAUSED = 1 << 2;

const enc = new TextEncoder();
const addrEnc = getAddressEncoder();
const U64_MAX = 0xffff_ffff_ffff_ffffn;
const I64_MIN = -(1n << 63n);
const I64_MAX = (1n << 63n) - 1n;

function assertU16(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 0xffff) {
    throw new RangeError(`${name} out of u16 range: ${v}`);
  }
  return v;
}

class IxWriter {
  private readonly parts: Uint8Array[] = [];

  u8(v: number, name = 'u8'): this {
    if (!Number.isInteger(v) || v < 0 || v > 0xff) {
      throw new RangeError(`${name} out of u8 range: ${v}`);
    }
    this.parts.push(new Uint8Array([v]));
    return this;
  }

  bool(v: boolean): this {
    return this.u8(v ? 1 : 0, 'bool');
  }

  u16(v: number, name = 'u16'): this {
    const out = new Uint8Array(2);
    new DataView(out.buffer).setUint16(0, assertU16(v, name), true);
    this.parts.push(out);
    return this;
  }

  bps(v: number, name = 'bps'): this {
    const n = assertU16(v, name);
    if (n > 10_000) {
      throw new RangeError(`${name} exceeds 10_000 bps: ${v}`);
    }
    return this.u16(n, name);
  }

  u64(v: bigint, name = 'u64'): this {
    if (typeof v !== 'bigint') throw new TypeError(`${name} must be a bigint`);
    if (v < 0n || v > U64_MAX) throw new RangeError(`${name} out of u64 range: ${v}`);
    const out = new Uint8Array(8);
    new DataView(out.buffer).setBigUint64(0, v, true);
    this.parts.push(out);
    return this;
  }

  i64(v: bigint, name = 'i64'): this {
    if (typeof v !== 'bigint') throw new TypeError(`${name} must be a bigint`);
    if (v < I64_MIN || v > I64_MAX) throw new RangeError(`${name} out of i64 range: ${v}`);
    const out = new Uint8Array(8);
    new DataView(out.buffer).setBigInt64(0, v, true);
    this.parts.push(out);
    return this;
  }

  addr(v: Address): this {
    this.parts.push(new Uint8Array(addrEnc.encode(v)));
    return this;
  }

  str(value: string, maxBytes = 0xffff): this {
    const bytes = enc.encode(value);
    if (bytes.length > maxBytes) {
      throw new RangeError(`string exceeds ${maxBytes} UTF-8 bytes (${bytes.length} bytes)`);
    }
    this.u16(bytes.length, 'strLen');
    this.parts.push(bytes);
    return this;
  }

  mode(mode: MarginModeInput): this {
    if (mode.__kind === 'Cross') {
      return this.u8(0, 'marginMode');
    }
    const market = assertU16(mode.value.market, 'isolatedMarket');
    if (market === QUOTE_MARKET_ID) {
      throw new RangeError('isolatedMarket must be > 0 (cannot isolate quote market)');
    }
    return this.u8(1, 'marginMode').u16(market, 'isolatedMarket');
  }

  toBytes(): Uint8Array {
    let total = 0;
    for (const p of this.parts) total += p.length;
    const out = new Uint8Array(total);
    let off = 0;
    for (const p of this.parts) {
      out.set(p, off);
      off += p.length;
    }
    return out;
  }
}

export async function findRegistryPda(
  admin: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('registry'), addrEnc.encode(admin)],
  });
  return [pda, bump] as const;
}

export async function findMarginPda(
  registry: Address,
  owner: Address,
  subaccountId: number,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const subBytes = new IxWriter().u16(subaccountId, 'subaccountId').toBytes();
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('margin'), addrEnc.encode(registry), addrEnc.encode(owner), subBytes],
  });
  return [pda, bump] as const;
}

export async function findAta(wallet: Address, mint: Address): Promise<Address> {
  const [pda] = await getProgramDerivedAddress({
    programAddress: ASSOCIATED_TOKEN_PROGRAM_ADDRESS,
    seeds: [addrEnc.encode(wallet), addrEnc.encode(TOKEN_PROGRAM_ADDRESS), addrEnc.encode(mint)],
  });
  return pda;
}

export function initRegistryInstruction(params: {
  programAddress: Address;
  registry: Address;
  quoteVaultAta: Address;
  quoteMint: Address;
  admin: TransactionSigner;
  payer?: TransactionSigner;
}): SignedInstruction {
  const payer = params.payer ?? params.admin;
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.registry, role: AccountRole.WRITABLE },
      { address: params.quoteVaultAta, role: AccountRole.WRITABLE },
      { address: params.quoteMint, role: AccountRole.READONLY },
      { address: params.admin.address, role: AccountRole.READONLY_SIGNER, signer: params.admin },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: ASSOCIATED_TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: new Uint8Array([0]),
  };
}

export function upsertMarketInstruction(params: {
  programAddress: Address;
  registry: Address;
  admin: TransactionSigner;
  payer?: TransactionSigner;
  marketId: number;
  mint: Address;
  priceE6: bigint;
  cumFundingE6: bigint;
  initAssetWeightBps: number;
  maintAssetWeightBps: number;
  initLiabWeightBps: number;
  maintLiabWeightBps: number;
  liqBonusBps: number;
  flags: number;
  /** Required when listing a new spot-enabled market. */
  vaultAta?: Address;
}): SignedInstruction {
  const payer = params.payer ?? params.admin;
  const data = new IxWriter()
    .u8(1)
    .u16(params.marketId, 'marketId')
    .addr(params.mint)
    .u64(params.priceE6, 'priceE6')
    .i64(params.cumFundingE6, 'cumFundingE6')
    .u16(params.initAssetWeightBps, 'initAssetWeightBps')
    .u16(params.maintAssetWeightBps, 'maintAssetWeightBps')
    .u16(params.initLiabWeightBps, 'initLiabWeightBps')
    .u16(params.maintLiabWeightBps, 'maintLiabWeightBps')
    .u16(params.liqBonusBps, 'liqBonusBps')
    .u8(params.flags, 'flags')
    .toBytes();

  const accounts: (AccountMeta | AccountSignerMeta)[] = [
    { address: params.registry, role: AccountRole.WRITABLE },
    { address: params.admin.address, role: AccountRole.READONLY_SIGNER, signer: params.admin },
    { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
    { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
  ];
  if (params.vaultAta !== undefined) {
    accounts.push(
      { address: params.vaultAta, role: AccountRole.WRITABLE },
      { address: params.mint, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: ASSOCIATED_TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    );
  }
  return { programAddress: params.programAddress, accounts, data };
}

export function initMarginV1Instruction(params: {
  programAddress: Address;
  registry: Address;
  margin: Address;
  owner: TransactionSigner;
  payer?: TransactionSigner;
  subaccountId: number;
  initialDeposit: bigint;
  label: string;
  ownerQuoteAta?: Address;
  quoteVaultAta?: Address;
}): SignedInstruction {
  const payer = params.payer ?? params.owner;
  const data = new IxWriter()
    .u8(2)
    .u16(params.subaccountId, 'subaccountId')
    .u64(params.initialDeposit, 'initialDeposit')
    .str(params.label, 64)
    .toBytes();

  const hasDeposit = params.initialDeposit > 0n;
  const accounts: (AccountMeta | AccountSignerMeta)[] = [
    { address: params.registry, role: hasDeposit ? AccountRole.WRITABLE : AccountRole.READONLY },
    { address: params.margin, role: AccountRole.WRITABLE },
    { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
    { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
    { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
  ];
  if (hasDeposit) {
    if (!params.ownerQuoteAta || !params.quoteVaultAta) {
      throw new Error('ownerQuoteAta and quoteVaultAta are required when initialDeposit > 0');
    }
    accounts.push(
      { address: params.ownerQuoteAta, role: AccountRole.WRITABLE },
      { address: params.quoteVaultAta, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    );
  }
  return { programAddress: params.programAddress, accounts, data };
}

export function upgradeV1ToV2Instruction(params: {
  programAddress: Address;
  margin: Address;
  /** Omit to use `Payer::Prepaid` (requires `margin` to hold rent for `+8 B`). */
  payer?: TransactionSigner;
}): SignedInstruction {
  const accounts: (AccountMeta | AccountSignerMeta)[] = [
    { address: params.margin, role: AccountRole.WRITABLE },
  ];
  if (params.payer) {
    accounts.push(
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    );
  }
  return { programAddress: params.programAddress, accounts, data: new Uint8Array([3]) };
}

export function initMarginInstruction(params: {
  programAddress: Address;
  registry: Address;
  margin: Address;
  owner: TransactionSigner;
  /** Omit to use `Payer::Prepaid` (requires `margin` PDA to be pre-funded). */
  payer?: TransactionSigner;
  subaccountId: number;
  marginMode: MarginModeInput;
  maxMarginRatioBps: number;
  label: string;
}): SignedInstruction {
  const data = new IxWriter()
    .u8(4)
    .u16(params.subaccountId, 'subaccountId')
    .mode(params.marginMode)
    .bps(params.maxMarginRatioBps, 'maxMarginRatioBps')
    .str(params.label, 64)
    .toBytes();

  const accounts: (AccountMeta | AccountSignerMeta)[] = [
    { address: params.registry, role: AccountRole.READONLY },
    { address: params.margin, role: AccountRole.WRITABLE },
    { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
  ];
  if (params.payer) {
    accounts.push({
      address: params.payer.address,
      role: AccountRole.WRITABLE_SIGNER,
      signer: params.payer,
    });
  }
  accounts.push({ address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY });
  return { programAddress: params.programAddress, accounts, data };
}

type SpotTransferParams = {
  programAddress: Address;
  registry: Address;
  margin: Address;
  owner: TransactionSigner;
  ownerAta: Address;
  vaultAta: Address;
  payer?: TransactionSigner;
  marketId: number;
  amount: bigint;
};

function spotTransferInstruction(disc: 5 | 6, params: SpotTransferParams): SignedInstruction {
  const payer = params.payer ?? params.owner;
  const data = new IxWriter()
    .u8(disc)
    .u16(params.marketId, 'marketId')
    .u64(params.amount, 'amount')
    .toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.registry, role: AccountRole.WRITABLE },
      { address: params.margin, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: params.ownerAta, role: AccountRole.WRITABLE },
      { address: params.vaultAta, role: AccountRole.WRITABLE },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export function depositInstruction(params: SpotTransferParams): SignedInstruction {
  return spotTransferInstruction(5, params);
}

export function withdrawInstruction(params: SpotTransferParams): SignedInstruction {
  return spotTransferInstruction(6, params);
}

export function tradePerpInstruction(params: {
  programAddress: Address;
  registry: Address;
  longMargin: Address;
  shortMargin: Address;
  longOwner: TransactionSigner;
  shortOwner: TransactionSigner;
  payer?: TransactionSigner;
  marketId: number;
  baseQty: bigint;
  tradePriceE6: bigint;
}): SignedInstruction {
  const payer = params.payer ?? params.longOwner;
  const data = new IxWriter()
    .u8(7)
    .u16(params.marketId, 'marketId')
    .u64(params.baseQty, 'baseQty')
    .u64(params.tradePriceE6, 'tradePriceE6')
    .toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.registry, role: AccountRole.READONLY },
      { address: params.longMargin, role: AccountRole.WRITABLE },
      { address: params.shortMargin, role: AccountRole.WRITABLE },
      {
        address: params.longOwner.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.longOwner,
      },
      {
        address: params.shortOwner.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.shortOwner,
      },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export function settlePnlInstruction(params: {
  programAddress: Address;
  registry: Address;
  loserMargin: Address;
  winnerMargin: Address;
  /** Omit to use `Payer::Prepaid` when both accounts already have a quote spot slot. */
  payer?: TransactionSigner;
  marketId: number;
  maxAmount: bigint;
}): SignedInstruction {
  const data = new IxWriter()
    .u8(8)
    .u16(params.marketId, 'marketId')
    .u64(params.maxAmount, 'maxAmount')
    .toBytes();
  const accounts: (AccountMeta | AccountSignerMeta)[] = [
    { address: params.registry, role: AccountRole.READONLY },
    { address: params.loserMargin, role: AccountRole.WRITABLE },
    { address: params.winnerMargin, role: AccountRole.WRITABLE },
  ];
  if (params.payer) {
    accounts.push(
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    );
  }
  return { programAddress: params.programAddress, accounts, data };
}

/**
 * Flat-perp settlement (`base_size == 0 && quote_entry_e6 != 0`) against the protocol quote
 * surplus (`quoteVaultAta.amount - quote.net_balance`).
 *
 * - Flat negative perps (`quote_entry_e6 < 0`, **permissionless**): any signer (`owner` field
 *   = caller) may realize backed losses up to `spot_maint` into `spots[QUOTE]` regardless of
 *   `maint_health_e6`; pass optional `payer` if partial realization needs `+10 B` for a new
 *   `QUOTE` spot slot (`minPayout` acts as optional max debit when `> 0n`, or `0n` for full).
 * - Flat positive perps (`quote_entry_e6 > 0`, **owner-only**): claims up to vault surplus
 *   with `minPayout` slippage guard against front-running (`check_healthy_with_cap` on write-off).
 */
export function settleFlatPerpInstruction(params: {
  programAddress: Address;
  registry: Address;
  margin: Address;
  owner: TransactionSigner;
  quoteVaultAta: Address;
  /** Optional payer for partial flat-perp realization when `margin` lacks a quote spot slot. */
  payer?: TransactionSigner;
  marketId: number;
  minPayout: bigint;
}): SignedInstruction {
  const data = new IxWriter()
    .u8(8)
    .u16(params.marketId, 'marketId')
    .u64(params.minPayout, 'minPayout')
    .toBytes();
  const accounts: (AccountMeta | AccountSignerMeta)[] = [
    { address: params.registry, role: AccountRole.WRITABLE },
    { address: params.margin, role: AccountRole.WRITABLE },
    { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
    { address: params.quoteVaultAta, role: AccountRole.READONLY },
  ];
  if (params.payer) {
    accounts.push(
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    );
  }
  return { programAddress: params.programAddress, accounts, data };
}

type LiquidateBaseParams = {
  programAddress: Address;
  registry: Address;
  borrowerMargin: Address;
  liquidatorMargin: Address;
  liquidatorOwner: TransactionSigner;
  payer?: TransactionSigner;
};

function liquidateAccounts(params: LiquidateBaseParams): (AccountMeta | AccountSignerMeta)[] {
  const payer = params.payer ?? params.liquidatorOwner;
  return [
    { address: params.registry, role: AccountRole.READONLY },
    { address: params.borrowerMargin, role: AccountRole.WRITABLE },
    { address: params.liquidatorMargin, role: AccountRole.WRITABLE },
    {
      address: params.liquidatorOwner.address,
      role: AccountRole.READONLY_SIGNER,
      signer: params.liquidatorOwner,
    },
    { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
    { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
  ];
}

export function liquidateSpotInstruction(
  params: LiquidateBaseParams & {
    debtMarketId: number;
    collMarketId: number;
    maxRepay: bigint;
  },
): SignedInstruction {
  const data = new IxWriter()
    .u8(9)
    .u8(0)
    .u16(params.debtMarketId, 'debtMarketId')
    .u16(params.collMarketId, 'collMarketId')
    .u64(params.maxRepay, 'maxRepay')
    .toBytes();
  return { programAddress: params.programAddress, accounts: liquidateAccounts(params), data };
}

export function liquidatePerpInstruction(
  params: LiquidateBaseParams & {
    perpMarketId: number;
    maxBaseQty: bigint;
  },
): SignedInstruction {
  const data = new IxWriter()
    .u8(9)
    .u8(1)
    .u16(params.perpMarketId, 'perpMarketId')
    .u64(params.maxBaseQty, 'maxBaseQty')
    .toBytes();
  return { programAddress: params.programAddress, accounts: liquidateAccounts(params), data };
}

export function updateConfigInstruction(params: {
  programAddress: Address;
  registry: Address;
  margin: Address;
  owner: TransactionSigner;
  payer?: TransactionSigner;
  marginMode: MarginModeInput;
  maxMarginRatioBps: number;
  reduceOnly: boolean;
  label: string;
}): SignedInstruction {
  const payer = params.payer ?? params.owner;
  const data = new IxWriter()
    .u8(10)
    .mode(params.marginMode)
    .bps(params.maxMarginRatioBps, 'maxMarginRatioBps')
    .bool(params.reduceOnly)
    .str(params.label, 64)
    .toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.registry, role: AccountRole.READONLY },
      { address: params.margin, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export function closeMarginInstruction(params: {
  programAddress: Address;
  margin: Address;
  owner: TransactionSigner;
  destination?: Address;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.margin, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.destination ?? params.owner.address, role: AccountRole.WRITABLE },
    ],
    data: new Uint8Array([11]),
  };
}
