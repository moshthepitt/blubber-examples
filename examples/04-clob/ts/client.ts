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
  ClobIxSchema,
  type ClobIxInput,
  type OrderSideInput,
  type OrderTypeInput,
  type ReclaimTargetInput,
  type SelfTradeBehaviorInput,
} from './schema.ts';

export { ClobIxSchema };

export type SignedInstruction = Instruction<Address, readonly (AccountMeta | AccountSignerMeta)[]>;

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
export const TOKEN_PROGRAM_ADDRESS = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
export const ATA_PROGRAM_ADDRESS = address('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL');

export const MAX_TAKER_FEE_BPS = 1_000;
export const MAX_LABEL_BYTES = 32;
export const MAX_FILLS_PER_IX = 16;
export const MAX_BATCH_OPS = 16;
export const MAX_OPEN_ORDERS_PER_SEAT = 128;
export const RECLAIM_SPARE_THRESHOLD = 4_096;

/** Program custom error codes matching `blubber_example_clob::ClobError` (`0x4001..=0x4013`). */
export const ClobError = {
  Paused: 0x4001,
  SameMint: 0x4002,
  InvalidFeeBps: 0x4003,
  ZeroAmount: 0x4004,
  ZeroPrice: 0x4005,
  InsufficientFunds: 0x4006,
  SeatAlreadyExists: 0x4007,
  SeatNotFound: 0x4008,
  OrderNotFound: 0x4009,
  PostOnlyWouldCross: 0x400a,
  FokUnfilled: 0x400b,
  SelfTradeAborted: 0x400c,
  SlippageExceeded: 0x400d,
  OpenOrdersRemaining: 0x400e,
  MarketNotEmpty: 0x400f,
  InvalidBatch: 0x4010,
  BelowReclaimThreshold: 0x4011,
  InvalidMint: 0x4012,
  MaxOpenOrdersExceeded: 0x4013,
} as const;
export type ClobError = (typeof ClobError)[keyof typeof ClobError];

export const Side = {
  Bid: { __kind: 'Bid' },
  Ask: { __kind: 'Ask' },
} as const satisfies Record<string, OrderSideInput>;
export type Side = (typeof Side)[keyof typeof Side];

export const OrderType = {
  Limit: { __kind: 'Limit' },
  PostOnly: { __kind: 'PostOnly' },
  ImmediateOrCancel: { __kind: 'ImmediateOrCancel' },
  FillOrKill: { __kind: 'FillOrKill' },
} as const satisfies Record<string, OrderTypeInput>;
export type OrderType = (typeof OrderType)[keyof typeof OrderType];

export const SelfTradeBehavior = {
  CancelMaker: { __kind: 'CancelMaker' },
  Abort: { __kind: 'Abort' },
} as const satisfies Record<string, SelfTradeBehaviorInput>;
export type SelfTradeBehavior = (typeof SelfTradeBehavior)[keyof typeof SelfTradeBehavior];

export const ReclaimTarget = {
  Bids: { __kind: 'Bids' },
  Asks: { __kind: 'Asks' },
  Seats: { __kind: 'Seats' },
} as const satisfies Record<string, ReclaimTargetInput>;
export type ReclaimTarget = (typeof ReclaimTarget)[keyof typeof ReclaimTarget];

export interface DecodedOrderKey {
  readonly priceTicks: bigint;
  readonly seq: bigint;
}

export interface BatchPostOrderInput {
  readonly priceTicks: bigint;
  readonly baseLots: bigint;
  readonly clientOrderId: bigint;
}

const enc = new TextEncoder();
const addrEnc = getAddressEncoder();
const U64_MAX = 0xffff_ffff_ffff_ffffn;
const U128_MAX = (1n << 128n) - 1n;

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

function assertU128(v: bigint, name: string): bigint {
  if (typeof v !== 'bigint') {
    throw new TypeError(`${name} must be a bigint`);
  }
  if (v < 0n || v > U128_MAX) {
    throw new RangeError(`${name} out of u128 range: ${v}`);
  }
  return v;
}

function assertMaxFills(v: number | undefined): number {
  const maxFills = v ?? MAX_FILLS_PER_IX;
  if (!Number.isInteger(maxFills) || maxFills < 0 || maxFills > MAX_FILLS_PER_IX) {
    throw new RangeError(
      `maxFills exceeds on-chain MAX_FILLS_PER_IX (${MAX_FILLS_PER_IX}): ${maxFills}`,
    );
  }
  return maxFills;
}

function buildIx(
  programAddress: Address,
  accounts: readonly (AccountMeta | AccountSignerMeta)[],
  value: ClobIxInput,
): SignedInstruction {
  return kitInstruction(ClobIxSchema, programAddress).build(accounts, value);
}

/**
 * Encode a bid key matching `logic::encode_bid_key` bit-for-bit:
 * `((price_ticks as u128) << 64) | ((u64::MAX - seq) as u128)`.
 * Best bid (highest price, earliest sequence) sits at the map tail.
 */
export function encodeBidKey(priceTicks: bigint, seq: bigint): bigint {
  const p = assertU64(priceTicks, 'priceTicks');
  const s = assertU64(seq, 'seq');
  return (p << 64n) | (U64_MAX - s);
}

/** Decode `{ priceTicks, seq }` from a bid key matching `logic::decode_bid_key`. */
export function decodeBidKey(key: bigint): DecodedOrderKey {
  const k = assertU128(key, 'key');
  return {
    priceTicks: k >> 64n,
    seq: U64_MAX - (k & U64_MAX),
  };
}

/**
 * Encode an ask key matching `logic::encode_ask_key` bit-for-bit:
 * `(((u64::MAX - price_ticks) as u128) << 64) | ((u64::MAX - seq) as u128)`.
 * Best ask (lowest price, earliest sequence) sits at the map tail.
 */
export function encodeAskKey(priceTicks: bigint, seq: bigint): bigint {
  const p = assertU64(priceTicks, 'priceTicks');
  const s = assertU64(seq, 'seq');
  return ((U64_MAX - p) << 64n) | (U64_MAX - s);
}

/** Decode `{ priceTicks, seq }` from an ask key matching `logic::decode_ask_key`. */
export function decodeAskKey(key: bigint): DecodedOrderKey {
  const k = assertU128(key, 'key');
  return {
    priceTicks: U64_MAX - (k >> 64n),
    seq: U64_MAX - (k & U64_MAX),
  };
}

export interface MarketSeedParams {
  readonly baseLotSize: bigint;
  readonly quoteLotSize: bigint;
  readonly tickSize: bigint;
  readonly takerFeeBps: number;
}

/**
 * Pack immutable market parameters into the 26-byte seed component matching
 * `blubber_example_clob::market_params_seed` bit-for-bit.
 */
export function encodeMarketParamsSeed(params: MarketSeedParams): Uint8Array {
  const out = new Uint8Array(26);
  const dv = new DataView(out.buffer);
  dv.setBigUint64(0, assertU64(params.baseLotSize, 'baseLotSize'), true);
  dv.setBigUint64(8, assertU64(params.quoteLotSize, 'quoteLotSize'), true);
  dv.setBigUint64(16, assertU64(params.tickSize, 'tickSize'), true);
  dv.setUint16(24, assertU16(params.takerFeeBps, 'takerFeeBps'), true);
  return out;
}

export async function findMarketPda(
  authority: Address,
  baseMint: Address,
  quoteMint: Address,
  params: MarketSeedParams,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [
      enc.encode('market'),
      addrEnc.encode(authority),
      addrEnc.encode(baseMint),
      addrEnc.encode(quoteMint),
      encodeMarketParamsSeed(params),
    ],
  });
  return [pda, bump];
}

export async function findBidsPda(
  market: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('bids'), addrEnc.encode(market)],
  });
  return [pda, bump];
}

export async function findAsksPda(
  market: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('asks'), addrEnc.encode(market)],
  });
  return [pda, bump];
}

export async function findSeatsPda(
  market: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('seats'), addrEnc.encode(market)],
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

/** Ix 0: `CreateMarket`. */
export function createMarketInstruction(params: {
  programAddress: Address;
  market: Address;
  bids: Address;
  asks: Address;
  seats: Address;
  baseMint: Address;
  quoteMint: Address;
  baseVault: Address;
  quoteVault: Address;
  authority: TransactionSigner;
  payer?: TransactionSigner;
  baseLotSize: bigint;
  quoteLotSize: bigint;
  tickSize: bigint;
  takerFeeBps: number;
  label: string;
}): SignedInstruction {
  const payer = params.payer ?? params.authority;
  if (enc.encode(params.label).length > MAX_LABEL_BYTES) {
    throw new RangeError(`label exceeds ${MAX_LABEL_BYTES} UTF-8 bytes`);
  }
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.bids, role: AccountRole.WRITABLE },
      { address: params.asks, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.baseMint, role: AccountRole.READONLY },
      { address: params.quoteMint, role: AccountRole.READONLY },
      { address: params.baseVault, role: AccountRole.WRITABLE },
      { address: params.quoteVault, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: ATA_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'CreateMarket',
      value: {
        base_lot_size: params.baseLotSize,
        quote_lot_size: params.quoteLotSize,
        tick_size: params.tickSize,
        taker_fee_bps: params.takerFeeBps,
        label: params.label,
      },
    },
  );
}

/** Ix 1: `OpenSeat`. */
export function openSeatInstruction(params: {
  programAddress: Address;
  market: Address;
  seats: Address;
  trader: TransactionSigner;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.WRITABLE_SIGNER, signer: params.trader },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'OpenSeat' },
  );
}

export interface VaultTransferParams {
  programAddress: Address;
  market: Address;
  seats: Address;
  trader: TransactionSigner;
  traderBaseAta: Address;
  traderQuoteAta: Address;
  baseVault: Address;
  quoteVault: Address;
  baseAmount: bigint;
  quoteAmount: bigint;
}

function vaultTransferInstruction(kind: 'Deposit' | 'Withdraw', params: VaultTransferParams): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.READONLY_SIGNER, signer: params.trader },
      { address: params.traderBaseAta, role: AccountRole.WRITABLE },
      { address: params.traderQuoteAta, role: AccountRole.WRITABLE },
      { address: params.baseVault, role: AccountRole.WRITABLE },
      { address: params.quoteVault, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: kind, base_amount: params.baseAmount, quote_amount: params.quoteAmount },
  );
}

/** Ix 2: `Deposit`. */
export function depositInstruction(params: VaultTransferParams): SignedInstruction {
  return vaultTransferInstruction('Deposit', params);
}

/** Ix 3: `Withdraw`. */
export function withdrawInstruction(params: VaultTransferParams): SignedInstruction {
  return vaultTransferInstruction('Withdraw', params);
}

/** Ix 4: `PlaceOrder` (`Limit` / `PostOnly` / `ImmediateOrCancel` / `FillOrKill`). */
export function placeOrderInstruction(params: {
  programAddress: Address;
  market: Address;
  bids: Address;
  asks: Address;
  seats: Address;
  trader: TransactionSigner;
  side: Side;
  orderType: OrderType;
  priceTicks: bigint;
  baseLots: bigint;
  clientOrderId: bigint;
  maxFills?: number;
  selfTradeBehavior?: SelfTradeBehavior;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.bids, role: AccountRole.WRITABLE },
      { address: params.asks, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.WRITABLE_SIGNER, signer: params.trader },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'PlaceOrder',
      side: params.side,
      order_type: params.orderType,
      price_ticks: params.priceTicks,
      base_lots: params.baseLots,
      client_order_id: params.clientOrderId,
      max_fills: assertMaxFills(params.maxFills),
      stp: params.selfTradeBehavior ?? SelfTradeBehavior.CancelMaker,
    },
  );
}

/** Ix 5: `CancelOrder`. Pass `bids` when `side === Side.Bid`, `asks` when `side === Side.Ask`. */
export function cancelOrderInstruction(params: {
  programAddress: Address;
  market: Address;
  book: Address;
  seats: Address;
  trader: TransactionSigner;
  side: Side;
  orderKey: bigint;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.book, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.READONLY_SIGNER, signer: params.trader },
    ],
    { __kind: 'CancelOrder', side: params.side, order_key: params.orderKey },
  );
}

/** Ix 6: `BatchUpdate` (atomic PostOnly market-maker requote). */
export function batchUpdateInstruction(params: {
  programAddress: Address;
  market: Address;
  ownBook: Address;
  oppositeBook: Address;
  seats: Address;
  trader: TransactionSigner;
  side: Side;
  cancelKeys: readonly bigint[];
  postOrders: readonly BatchPostOrderInput[];
}): SignedInstruction {
  if (params.cancelKeys.length > MAX_BATCH_OPS) {
    throw new RangeError(`cancelKeys exceeds MAX_BATCH_OPS (${MAX_BATCH_OPS}): ${params.cancelKeys.length}`);
  }
  if (params.postOrders.length > MAX_BATCH_OPS) {
    throw new RangeError(`postOrders exceeds MAX_BATCH_OPS (${MAX_BATCH_OPS}): ${params.postOrders.length}`);
  }
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.ownBook, role: AccountRole.WRITABLE },
      { address: params.oppositeBook, role: AccountRole.READONLY },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.WRITABLE_SIGNER, signer: params.trader },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'BatchUpdate',
      value: {
        side: params.side,
        cancel_keys: params.cancelKeys,
        post_orders: params.postOrders.map((o) => ({
          price_ticks: o.priceTicks,
          base_lots: o.baseLots,
          client_order_id: o.clientOrderId,
        })),
      },
    },
  );
}

/** Ix 7: `Swap` (crankless wallet-to-wallet IOC swap with no taker seat). */
export function swapInstruction(params: {
  programAddress: Address;
  market: Address;
  oppositeBook: Address;
  seats: Address;
  taker: TransactionSigner;
  takerBaseAta: Address;
  takerQuoteAta: Address;
  baseVault: Address;
  quoteVault: Address;
  side: Side;
  limitPriceTicks: bigint;
  baseLots: bigint;
  maxInAtoms: bigint;
  minOutAtoms: bigint;
  maxFills?: number;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.oppositeBook, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.taker.address, role: AccountRole.READONLY_SIGNER, signer: params.taker },
      { address: params.takerBaseAta, role: AccountRole.WRITABLE },
      { address: params.takerQuoteAta, role: AccountRole.WRITABLE },
      { address: params.baseVault, role: AccountRole.WRITABLE },
      { address: params.quoteVault, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'Swap',
      side: params.side,
      limit_price_ticks: params.limitPriceTicks,
      base_lots: params.baseLots,
      max_in_atoms: params.maxInAtoms,
      min_out_atoms: params.minOutAtoms,
      max_fills: assertMaxFills(params.maxFills),
    },
  );
}

/** Ix 8: `ReclaimRent`. */
export function reclaimRentInstruction(params: {
  programAddress: Address;
  market: Address;
  target: Address;
  authority: TransactionSigner;
  recipient: Address;
  targetKind: ReclaimTarget;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.READONLY },
      { address: params.target, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.recipient, role: AccountRole.WRITABLE },
    ],
    { __kind: 'ReclaimRent', target: params.targetKind },
  );
}

/** Ix 9: `CloseSeat`. */
export function closeSeatInstruction(params: {
  programAddress: Address;
  market: Address;
  seats: Address;
  signer: TransactionSigner;
  seatOwner?: Address;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.signer.address, role: AccountRole.READONLY_SIGNER, signer: params.signer },
    ],
    { __kind: 'CloseSeat', seat_owner: params.seatOwner ?? params.signer.address },
  );
}

/** Ix 10: `WithdrawFees`. */
export function withdrawFeesInstruction(params: {
  programAddress: Address;
  market: Address;
  authority: TransactionSigner;
  quoteVault: Address;
  feeDestinationAta: Address;
  amount: bigint;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.quoteVault, role: AccountRole.WRITABLE },
      { address: params.feeDestinationAta, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'WithdrawFees', amount: params.amount },
  );
}

/** Ix 11: `SetPaused`. */
export function setPausedInstruction(params: {
  programAddress: Address;
  market: Address;
  authority: TransactionSigner;
  paused: boolean;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
    ],
    { __kind: 'SetPaused', paused: params.paused },
  );
}

/** Ix 12: `CloseMarket`. */
export function closeMarketInstruction(params: {
  programAddress: Address;
  market: Address;
  bids: Address;
  asks: Address;
  seats: Address;
  baseVault: Address;
  quoteVault: Address;
  authorityBaseAta: Address;
  authorityQuoteAta: Address;
  authority: TransactionSigner;
  recipient: Address;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.bids, role: AccountRole.WRITABLE },
      { address: params.asks, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.baseVault, role: AccountRole.WRITABLE },
      { address: params.quoteVault, role: AccountRole.WRITABLE },
      { address: params.authorityBaseAta, role: AccountRole.WRITABLE },
      { address: params.authorityQuoteAta, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.recipient, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'CloseMarket' },
  );
}
