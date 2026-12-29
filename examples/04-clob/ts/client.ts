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
  Bid: 0,
  Ask: 1,
} as const;
export type Side = (typeof Side)[keyof typeof Side];

export const OrderType = {
  Limit: 0,
  PostOnly: 1,
  ImmediateOrCancel: 2,
  FillOrKill: 3,
} as const;
export type OrderType = (typeof OrderType)[keyof typeof OrderType];

export const SelfTradeBehavior = {
  CancelMaker: 0,
  Abort: 1,
} as const;
export type SelfTradeBehavior = (typeof SelfTradeBehavior)[keyof typeof SelfTradeBehavior];

export const ReclaimTarget = {
  Bids: 0,
  Asks: 1,
  Seats: 2,
} as const;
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

function assertU8(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 0xff) {
    throw new RangeError(`${name} out of u8 range: ${v}`);
  }
  return v;
}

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
  const maxFills = assertU8(v ?? MAX_FILLS_PER_IX, 'maxFills');
  if (maxFills > MAX_FILLS_PER_IX) {
    throw new RangeError(
      `maxFills exceeds on-chain MAX_FILLS_PER_IX (${MAX_FILLS_PER_IX}): ${maxFills}`,
    );
  }
  return maxFills;
}

function setBigUint128Le(dv: DataView, byteOffset: number, value: bigint): void {
  dv.setBigUint64(byteOffset, value & U64_MAX, true);
  dv.setBigUint64(byteOffset + 8, value >> 64n, true);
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

/** Opcode 0: `CreateMarket`. */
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
  const labelBytes = enc.encode(params.label);
  if (labelBytes.length > MAX_LABEL_BYTES) {
    throw new RangeError(`label exceeds ${MAX_LABEL_BYTES} UTF-8 bytes (${labelBytes.length})`);
  }
  const data = new Uint8Array(1 + 8 + 8 + 8 + 2 + 2 + labelBytes.length);
  const dv = new DataView(data.buffer);
  data[0] = 0;
  dv.setBigUint64(1, assertU64(params.baseLotSize, 'baseLotSize'), true);
  dv.setBigUint64(9, assertU64(params.quoteLotSize, 'quoteLotSize'), true);
  dv.setBigUint64(17, assertU64(params.tickSize, 'tickSize'), true);
  dv.setUint16(25, assertU16(params.takerFeeBps, 'takerFeeBps'), true);
  dv.setUint16(27, labelBytes.length, true);
  data.set(labelBytes, 29);

  return {
    programAddress: params.programAddress,
    accounts: [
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
    data,
  };
}

/** Opcode 1: `OpenSeat`. */
export function openSeatInstruction(params: {
  programAddress: Address;
  market: Address;
  seats: Address;
  trader: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.WRITABLE_SIGNER, signer: params.trader },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: new Uint8Array([1]),
  };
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

function vaultTransferInstruction(opcode: 2 | 3, params: VaultTransferParams): SignedInstruction {
  const data = new Uint8Array(1 + 8 + 8);
  const dv = new DataView(data.buffer);
  data[0] = opcode;
  dv.setBigUint64(1, assertU64(params.baseAmount, 'baseAmount'), true);
  dv.setBigUint64(9, assertU64(params.quoteAmount, 'quoteAmount'), true);

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.READONLY_SIGNER, signer: params.trader },
      { address: params.traderBaseAta, role: AccountRole.WRITABLE },
      { address: params.traderQuoteAta, role: AccountRole.WRITABLE },
      { address: params.baseVault, role: AccountRole.WRITABLE },
      { address: params.quoteVault, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/** Opcode 2: `Deposit`. */
export function depositInstruction(params: VaultTransferParams): SignedInstruction {
  return vaultTransferInstruction(2, params);
}

/** Opcode 3: `Withdraw`. */
export function withdrawInstruction(params: VaultTransferParams): SignedInstruction {
  return vaultTransferInstruction(3, params);
}

/**
 * Opcode 4: `PlaceOrder` (`Limit` / `PostOnly` / `ImmediateOrCancel` / `FillOrKill`).
 *
 * `maxFills` defaults to `MAX_FILLS_PER_IX` (`16`). The on-chain program clamps
 * fills per instruction to `MAX_FILLS_PER_IX` (`16`); values above `16` are
 * rejected here so callers do not silently expect more fills in one instruction.
 */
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
  const maxFills = assertMaxFills(params.maxFills);
  const stp = assertU8(params.selfTradeBehavior ?? SelfTradeBehavior.CancelMaker, 'selfTradeBehavior');
  const data = new Uint8Array(1 + 1 + 1 + 8 + 8 + 8 + 1 + 1);
  const dv = new DataView(data.buffer);
  data[0] = 4;
  data[1] = assertU8(params.side, 'side');
  data[2] = assertU8(params.orderType, 'orderType');
  dv.setBigUint64(3, assertU64(params.priceTicks, 'priceTicks'), true);
  dv.setBigUint64(11, assertU64(params.baseLots, 'baseLots'), true);
  dv.setBigUint64(19, assertU64(params.clientOrderId, 'clientOrderId'), true);
  data[27] = maxFills;
  data[28] = stp;

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.bids, role: AccountRole.WRITABLE },
      { address: params.asks, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.WRITABLE_SIGNER, signer: params.trader },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/** Opcode 5: `CancelOrder`. Pass `bids` when `side === Side.Bid`, `asks` when `side === Side.Ask`. */
export function cancelOrderInstruction(params: {
  programAddress: Address;
  market: Address;
  book: Address;
  seats: Address;
  trader: TransactionSigner;
  side: Side;
  orderKey: bigint;
}): SignedInstruction {
  const data = new Uint8Array(1 + 1 + 16);
  const dv = new DataView(data.buffer);
  data[0] = 5;
  data[1] = assertU8(params.side, 'side');
  setBigUint128Le(dv, 2, assertU128(params.orderKey, 'orderKey'));

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.book, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.READONLY_SIGNER, signer: params.trader },
    ],
    data,
  };
}

/**
 * Opcode 6: `BatchUpdate` (atomic PostOnly market-maker requote).
 * `cancelKeys` must be strictly ascending `u128` order keys on `ownBook`.
 */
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
  const cancelLen = assertU8(params.cancelKeys.length, 'cancelKeys.length');
  const postLen = assertU8(params.postOrders.length, 'postOrders.length');
  if (cancelLen > MAX_BATCH_OPS) {
    throw new RangeError(`cancelKeys exceeds MAX_BATCH_OPS (${MAX_BATCH_OPS}): ${cancelLen}`);
  }
  if (postLen > MAX_BATCH_OPS) {
    throw new RangeError(`postOrders exceeds MAX_BATCH_OPS (${MAX_BATCH_OPS}): ${postLen}`);
  }
  const data = new Uint8Array(1 + 1 + 1 + cancelLen * 16 + 1 + postLen * 24);
  const dv = new DataView(data.buffer);
  let offset = 0;
  data[offset++] = 6;
  data[offset++] = assertU8(params.side, 'side');
  data[offset++] = cancelLen;
  for (let i = 0; i < cancelLen; i++) {
    setBigUint128Le(dv, offset, assertU128(params.cancelKeys[i]!, `cancelKeys[${i}]`));
    offset += 16;
  }
  data[offset++] = postLen;
  for (let i = 0; i < postLen; i++) {
    const order = params.postOrders[i]!;
    dv.setBigUint64(offset, assertU64(order.priceTicks, `postOrders[${i}].priceTicks`), true);
    offset += 8;
    dv.setBigUint64(offset, assertU64(order.baseLots, `postOrders[${i}].baseLots`), true);
    offset += 8;
    dv.setBigUint64(offset, assertU64(order.clientOrderId, `postOrders[${i}].clientOrderId`), true);
    offset += 8;
  }

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.ownBook, role: AccountRole.WRITABLE },
      { address: params.oppositeBook, role: AccountRole.READONLY },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.trader.address, role: AccountRole.WRITABLE_SIGNER, signer: params.trader },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/**
 * Opcode 7: `Swap` (crankless wallet-to-wallet IOC swap with no taker seat).
 * Pass `asks` as `oppositeBook` when `side === Side.Bid`, or `bids` when `side === Side.Ask`.
 *
 * `maxFills` defaults to `MAX_FILLS_PER_IX` (`16`). The on-chain program clamps
 * fills per instruction to `MAX_FILLS_PER_IX` (`16`); values above `16` are
 * rejected here so callers do not silently expect more fills in one instruction.
 */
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
  const maxFills = assertMaxFills(params.maxFills);
  const data = new Uint8Array(1 + 1 + 8 + 8 + 8 + 8 + 1);
  const dv = new DataView(data.buffer);
  data[0] = 7;
  data[1] = assertU8(params.side, 'side');
  dv.setBigUint64(2, assertU64(params.limitPriceTicks, 'limitPriceTicks'), true);
  dv.setBigUint64(10, assertU64(params.baseLots, 'baseLots'), true);
  dv.setBigUint64(18, assertU64(params.maxInAtoms, 'maxInAtoms'), true);
  dv.setBigUint64(26, assertU64(params.minOutAtoms, 'minOutAtoms'), true);
  data[34] = maxFills;

  return {
    programAddress: params.programAddress,
    accounts: [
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
    data,
  };
}

/** Opcode 8: `ReclaimRent` (`pinocchio::trim` on `BidsBook`, `AsksBook`, or `Seats` once spare reaches the 4 KiB minimum spare threshold). */
export function reclaimRentInstruction(params: {
  programAddress: Address;
  market: Address;
  target: Address;
  authority: TransactionSigner;
  recipient: Address;
  targetKind: ReclaimTarget;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.market, role: AccountRole.READONLY },
      { address: params.target, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.recipient, role: AccountRole.WRITABLE },
    ],
    data: new Uint8Array([8, assertU8(params.targetKind, 'targetKind')]),
  };
}

/**
 * Opcode 9: `CloseSeat`.
 * Seat owners can close their own empty seat at any time (`seatOwner` defaults to `signer.address`).
 * The market authority can pass another empty `seatOwner` while the market is paused to evict
 * abandoned seats before `CloseMarket`.
 */
export function closeSeatInstruction(params: {
  programAddress: Address;
  market: Address;
  seats: Address;
  signer: TransactionSigner;
  seatOwner?: Address;
}): SignedInstruction {
  const seatOwner = params.seatOwner ?? params.signer.address;
  const data = new Uint8Array(1 + 32);
  data[0] = 9;
  data.set(addrEnc.encode(seatOwner), 1);

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.seats, role: AccountRole.WRITABLE },
      { address: params.signer.address, role: AccountRole.READONLY_SIGNER, signer: params.signer },
    ],
    data,
  };
}

/** Opcode 10: `WithdrawFees`. `feeDestinationAta` must be an SPL quote token account owned by `authority`. */
export function withdrawFeesInstruction(params: {
  programAddress: Address;
  market: Address;
  authority: TransactionSigner;
  quoteVault: Address;
  feeDestinationAta: Address;
  amount: bigint;
}): SignedInstruction {
  const data = new Uint8Array(1 + 8);
  data[0] = 10;
  new DataView(data.buffer).setBigUint64(1, assertU64(params.amount, 'amount'), true);

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.quoteVault, role: AccountRole.WRITABLE },
      { address: params.feeDestinationAta, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/** Opcode 11: `SetPaused`. */
export function setPausedInstruction(params: {
  programAddress: Address;
  market: Address;
  authority: TransactionSigner;
  paused: boolean;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.market, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
    ],
    data: new Uint8Array([11, params.paused ? 1 : 0]),
  };
}

/** Opcode 12: `CloseMarket`. Sweeps any unsolicited vault dust, closes both SPL vaults, and closes all 4 PDAs. */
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
  return {
    programAddress: params.programAddress,
    accounts: [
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
    data: new Uint8Array([12]),
  };
}
