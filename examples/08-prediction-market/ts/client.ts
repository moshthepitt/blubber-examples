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
import { Market } from './schema.ts';

export type SignedInstruction = Instruction<Address, readonly (AccountMeta | AccountSignerMeta)[]>;

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
export const TOKEN_PROGRAM_ADDRESS = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
export const ATA_PROGRAM_ADDRESS = address('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL');

export const FPMM_SCALE = 1_000_000n;
export const MIN_RESERVE = 1_000n;
export const MAX_RESERVE = 1_000_000_000_000_000n;
export const MAX_TOTAL_SETS = 1_000_000_000_000_000n;
export const MAX_RESERVE_SCALED = MAX_RESERVE * FPMM_SCALE;
export const BPS_DENOM = 10_000n;
export const MARKET_RESERVES_OFFSET = 197;

export const TradeSide = {
  BuyYes: 0,
  SellYes: 1,
  BuyNo: 2,
} as const;
export type TradeSideValue = (typeof TradeSide)[keyof typeof TradeSide];

const enc = new TextEncoder();
const addrEnc = getAddressEncoder();
const U64_MAX = 0xffff_ffff_ffff_ffffn;
const I64_MIN = -(1n << 63n);
const I64_MAX = (1n << 63n) - 1n;

function assertU64(v: bigint, name: string): bigint {
  if (v < 0n || v > U64_MAX) throw new RangeError(`${name} out of u64 range: ${v}`);
  return v;
}

function assertI64(v: bigint, name: string): bigint {
  if (v < I64_MIN || v > I64_MAX) throw new RangeError(`${name} out of i64 range: ${v}`);
  return v;
}

function assertU8(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 255) throw new RangeError(`${name} out of u8 range: ${v}`);
  return v;
}

function assertU16(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 65535) throw new RangeError(`${name} out of u16 range: ${v}`);
  return v;
}

function assertU32(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 0xffff_ffff) throw new RangeError(`${name} out of u32 range: ${v}`);
  return v;
}

function encodeU16Str(s: string): Uint8Array {
  const raw = enc.encode(s);
  assertU16(raw.length, 'string length');
  const out = new Uint8Array(2 + raw.length);
  new DataView(out.buffer).setUint16(0, raw.length, true);
  out.set(raw, 2);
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

function encodeOptU8(v: number | null): Uint8Array {
  return v === null ? new Uint8Array([0]) : new Uint8Array([1, assertU8(v, 'outcome')]);
}

export async function findMarketPda(
  authority: Address,
  marketId: bigint,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const idBuf = new Uint8Array(8);
  new DataView(idBuf.buffer).setBigUint64(0, assertU64(marketId, 'marketId'), true);
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('market'), addrEnc.encode(authority), idBuf],
  });
  return [pda, bump];
}

export async function findPortfolioPda(
  owner: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('portfolio'), addrEnc.encode(owner)],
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

// ---------------------------------------------------------------------------
// Off-chain Complete-Set FPMM quoters & < 1 KiB dataSlice live odds decoder
// ---------------------------------------------------------------------------

function ceilDiv(num: bigint, den: bigint): bigint {
  if (num <= 0n) return 0n;
  return (num - 1n) / den + 1n;
}

function validQuoteInputs(reserves: readonly bigint[], outcome: number, feeBps: number): boolean {
  if (
    reserves.length < 2 ||
    reserves.length > 128 ||
    !Number.isInteger(outcome) ||
    outcome < 0 ||
    outcome >= reserves.length ||
    !Number.isInteger(feeBps) ||
    feeBps < 0 ||
    feeBps > 1_000
  ) {
    return false;
  }
  for (let i = 0; i < reserves.length; i++) {
    const r = reserves[i]!;
    if (r < MIN_RESERVE || r > MAX_RESERVE) return false;
  }
  return true;
}

export function calcFeeUp(amount: bigint, feeBps: number): bigint {
  if (feeBps === 0 || amount === 0n) return 0n;
  return ceilDiv(amount * BigInt(feeBps), BPS_DENOM);
}

export function calcBuyNoFee(netCollateral: bigint, feeBps: number): { fee: bigint; gross: bigint } {
  if (feeBps === 0 || netCollateral === 0n) return { fee: 0n, gross: netCollateral };
  const bps = BigInt(feeBps);
  const fee = ceilDiv(netCollateral * bps, BPS_DENOM - bps);
  return { fee, gross: netCollateral + fee };
}

export function quoteBuyYes(
  reserves: readonly bigint[],
  outcome: number,
  collateralIn: bigint,
  feeBps: number,
  totalSets?: bigint,
): { rINew: bigint; fee: bigint; netIn: bigint; sharesOut: bigint } | null {
  if (
    !validQuoteInputs(reserves, outcome, feeBps) ||
    collateralIn <= 0n ||
    collateralIn > MAX_RESERVE ||
    (totalSets !== undefined && totalSets < 0n)
  ) {
    return null;
  }
  const fee = calcFeeUp(collateralIn, feeBps);
  const netIn = collateralIn - fee;
  if (netIn <= 0n) return null;
  if (totalSets !== undefined && totalSets + netIn > MAX_TOTAL_SETS) return null;
  const rI = reserves[outcome]!;
  let ending = rI * FPMM_SCALE;
  for (let j = 0; j < reserves.length; j++) {
    if (j === outcome) continue;
    const rJ = reserves[j]!;
    const rJNew = rJ + netIn;
    if (rJNew > MAX_RESERVE) return null;
    ending = ceilDiv(ending * rJ, rJNew);
  }
  const rINew = ceilDiv(ending, FPMM_SCALE);
  if (rINew < MIN_RESERVE) return null;
  const sharesOut = netIn + (rI - rINew);
  return { rINew, fee, netIn, sharesOut };
}

function evalDrain(
  reserves: readonly bigint[],
  outcome: number,
  drain: bigint,
): { rINew: bigint; deltaI: bigint } | null {
  if (reserves.length < 2 || drain <= 0n || outcome < 0 || outcome >= reserves.length) return null;
  const rI = reserves[outcome]!;
  let ending = rI * FPMM_SCALE;
  for (let j = 0; j < reserves.length; j++) {
    if (j === outcome) continue;
    const rJ = reserves[j]!;
    if (rJ < drain + MIN_RESERVE) return null;
    ending = ceilDiv(ending * rJ, rJ - drain);
    if (ending > MAX_RESERVE_SCALED) return null;
  }
  const rINew = ceilDiv(ending, FPMM_SCALE);
  if (rINew <= rI || rINew > MAX_RESERVE) return null;
  return { rINew, deltaI: rINew - rI };
}

function maxPossibleDrain(reserves: readonly bigint[], outcome: number): bigint {
  let minOther = MAX_RESERVE;
  for (let j = 0; j < reserves.length; j++) {
    if (j === outcome) continue;
    const rJ = reserves[j]!;
    if (rJ < minOther) minOther = rJ;
  }
  return minOther > MIN_RESERVE ? minOther - MIN_RESERVE : 0n;
}

function searchMaxDrain<T>(
  hiInit: bigint,
  tryMid: (mid: bigint) => { ok: boolean; value?: T },
): T | null {
  let lo = 1n;
  let hi = hiInit;
  let best: T | null = null;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1n;
    const step = tryMid(mid);
    if (step.ok) {
      if (step.value !== undefined) best = step.value;
      lo = mid + 1n;
    } else {
      hi = mid - 1n;
    }
  }
  return best;
}

/**
 * Off-chain binary search for `SellYes`: finds the largest pool `drain` whose
 * exact on-chain `sharesIn <= maxSharesIn`.
 */
export function quoteSellYes(
  reserves: readonly bigint[],
  outcome: number,
  maxSharesIn: bigint,
  feeBps: number,
): { drain: bigint; sharesIn: bigint; fee: bigint; netPayout: bigint } | null {
  if (!validQuoteInputs(reserves, outcome, feeBps) || maxSharesIn <= 0n) return null;
  const hiMax = maxPossibleDrain(reserves, outcome);
  if (hiMax <= 0n) return null;
  const hiInit = hiMax < maxSharesIn ? hiMax : maxSharesIn;
  return searchMaxDrain(hiInit, (mid) => {
    const ev = evalDrain(reserves, outcome, mid);
    if (ev === null) return { ok: false };
    const sharesIn = ev.deltaI + mid;
    if (sharesIn > maxSharesIn) return { ok: false };
    const fee = calcFeeUp(mid, feeBps);
    const netPayout = mid - fee;
    return netPayout > 0n
      ? { ok: true, value: { drain: mid, sharesIn, fee, netPayout } }
      : { ok: true };
  });
}

/**
 * Off-chain binary search for `BuyNo`: finds the largest pool `drain` whose
 * exact on-chain `grossCollateral <= maxCollateralIn`.
 */
export function quoteBuyNo(
  reserves: readonly bigint[],
  outcome: number,
  maxCollateralIn: bigint,
  feeBps: number,
  totalSets?: bigint,
): { drain: bigint; netCollateral: bigint; fee: bigint; grossCollateral: bigint; noSharesOut: bigint } | null {
  if (
    !validQuoteInputs(reserves, outcome, feeBps) ||
    maxCollateralIn <= 0n ||
    (totalSets !== undefined && (totalSets < 0n || totalSets >= MAX_TOTAL_SETS))
  ) {
    return null;
  }
  const hiMax = maxPossibleDrain(reserves, outcome);
  if (hiMax <= 0n) return null;
  return searchMaxDrain(hiMax, (mid) => {
    const ev = evalDrain(reserves, outcome, mid);
    if (ev === null) return { ok: false };
    const netCollateral = ev.deltaI;
    if (totalSets !== undefined && totalSets + netCollateral > MAX_TOTAL_SETS) return { ok: false };
    const { fee, gross } = calcBuyNoFee(netCollateral, feeBps);
    if (gross > maxCollateralIn) return { ok: false };
    return {
      ok: true,
      value: {
        drain: mid,
        netCollateral,
        fee,
        grossCollateral: gross,
        noSharesOut: netCollateral + mid,
      },
    };
  });
}

/** Exact RPC `dataSlice(0, length)` byte count needed to stream all `N` live odds. */
export function marketLiveOddsSliceLength(outcomeCount: number): number {
  return MARKET_RESERVES_OFFSET + 4 + 8 * assertU8(outcomeCount, 'outcomeCount');
}

/**
 * Zero-copy decoder for RPC `dataSlice(0, 197 + 4 + 8 * N)` (`1,001 B < 1 KiB` at `N = 100`).
 * Verifies the `Market` discriminator, wire header, directory span, and live reserves.
 */
export function decodeLiveOdds(slice: Uint8Array): {
  outcomeCount: number;
  feeBps: number;
  totalSets: bigint;
  reserves: bigint[];
  probabilities: number[];
} {
  if (slice.length < MARKET_RESERVES_OFFSET + 4) {
    throw new RangeError(`dataSlice too short: ${slice.length}`);
  }
  for (let i = 0; i < 8; i++) {
    if (slice[i] !== Market.discriminator[i]) {
      throw new Error('Market discriminator mismatch');
    }
  }
  if (slice[12] !== 2 || slice[13] !== 0) {
    throw new Error(`Unsupported Market header: version=${slice[12]}, flags=${slice[13]}`);
  }
  const dv = new DataView(slice.buffer, slice.byteOffset, slice.byteLength);
  const usedLen = dv.getUint32(8, true);
  const feeBps = dv.getUint16(132, true);
  const outcomeCount = slice[134]!;
  const totalSets = dv.getBigUint64(145, true);
  const listLen = dv.getUint32(MARKET_RESERVES_OFFSET, true);
  if (listLen !== outcomeCount) {
    throw new Error(`reserves length (${listLen}) != outcome_count (${outcomeCount})`);
  }
  const reservesBytes = 4 + 8 * listLen;
  if (dv.getUint32(185, true) !== reservesBytes) {
    throw new Error(`reserves directory span mismatch: ${dv.getUint32(185, true)} != ${reservesBytes}`);
  }
  const needed = MARKET_RESERVES_OFFSET + reservesBytes;
  if (slice.length < needed) {
    throw new RangeError(`dataSlice truncated: got ${slice.length}, need ${needed}`);
  }
  if (usedLen < needed) {
    throw new Error(`Market used_len (${usedLen}) < needed (${needed})`);
  }
  const reserves: bigint[] = [];
  let invSum = 0;
  for (let i = 0; i < listLen; i++) {
    const r = dv.getBigUint64(MARKET_RESERVES_OFFSET + 4 + i * 8, true);
    reserves.push(r);
    invSum += r > 0n ? 1 / Number(r) : 0;
  }
  const probabilities = reserves.map((r) => (r > 0n && invSum > 0 ? 1 / Number(r) / invSum : 0));
  return { outcomeCount, feeBps, totalSets, reserves, probabilities };
}

// ---------------------------------------------------------------------------
// 13 Instruction builders (`0..=12`)
// ---------------------------------------------------------------------------

const w = (addr: Address): AccountMeta => ({ address: addr, role: AccountRole.WRITABLE });
const r = (addr: Address): AccountMeta => ({ address: addr, role: AccountRole.READONLY });
const ws = (signer: TransactionSigner): AccountSignerMeta => ({
  address: signer.address,
  role: AccountRole.WRITABLE_SIGNER,
  signer,
});
const rs = (signer: TransactionSigner): AccountSignerMeta => ({
  address: signer.address,
  role: AccountRole.READONLY_SIGNER,
  signer,
});

export function createMarketInstruction(params: {
  programAddress: Address;
  market: Address;
  vaultAta: Address;
  collateralMint: Address;
  authority: TransactionSigner;
  authorityAta: Address;
  marketId: bigint;
  arbiter: Address;
  closeTs: bigint;
  livenessSecs: number;
  feeBps: number;
  bondAmount: bigint;
  initialLiquidity: bigint;
  question: string;
  labels: readonly string[];
}): SignedInstruction {
  const head = new Uint8Array(1 + 8 + 32 + 8 + 4 + 2 + 8 + 8);
  const dv = new DataView(head.buffer);
  head[0] = 0;
  dv.setBigUint64(1, assertU64(params.marketId, 'marketId'), true);
  head.set(addrEnc.encode(params.arbiter), 9);
  dv.setBigInt64(41, assertI64(params.closeTs, 'closeTs'), true);
  dv.setUint32(49, assertU32(params.livenessSecs, 'livenessSecs'), true);
  dv.setUint16(53, assertU16(params.feeBps, 'feeBps'), true);
  dv.setBigUint64(55, assertU64(params.bondAmount, 'bondAmount'), true);
  dv.setBigUint64(63, assertU64(params.initialLiquidity, 'initialLiquidity'), true);
  const parts: Uint8Array[] = [
    head,
    encodeU16Str(params.question),
    new Uint8Array([assertU8(params.labels.length, 'labels.length')]),
    ...params.labels.map(encodeU16Str),
  ];
  return {
    programAddress: params.programAddress,
    accounts: [
      w(params.market),
      w(params.vaultAta),
      r(params.collateralMint),
      ws(params.authority),
      w(params.authorityAta),
      r(SYSTEM_PROGRAM_ADDRESS),
      r(TOKEN_PROGRAM_ADDRESS),
      r(ATA_PROGRAM_ADDRESS),
    ],
    data: concatBytes(parts),
  };
}

export function addOutcomesInstruction(params: {
  programAddress: Address;
  market: Address;
  vaultAta: Address;
  authority: TransactionSigner;
  authorityAta: Address;
  initialLiquidity: bigint;
  labels: readonly string[];
}): SignedInstruction {
  const head = new Uint8Array(10);
  head[0] = 1;
  new DataView(head.buffer).setBigUint64(1, assertU64(params.initialLiquidity, 'initialLiquidity'), true);
  head[9] = assertU8(params.labels.length, 'labels.length');
  return {
    programAddress: params.programAddress,
    accounts: [
      w(params.market),
      w(params.vaultAta),
      ws(params.authority),
      w(params.authorityAta),
      r(SYSTEM_PROGRAM_ADDRESS),
      r(TOKEN_PROGRAM_ADDRESS),
    ],
    data: concatBytes([head, ...params.labels.map(encodeU16Str)]),
  };
}

export function initPortfolioInstruction(params: {
  programAddress: Address;
  portfolio: Address;
  owner: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [w(params.portfolio), ws(params.owner), r(SYSTEM_PROGRAM_ADDRESS)],
    data: new Uint8Array([2]),
  };
}

export function tradeInstruction(params: {
  programAddress: Address;
  market: Address;
  portfolio: Address;
  vaultAta: Address;
  traderAta: Address;
  trader: TransactionSigner;
  side: TradeSideValue;
  outcome: number;
  amount: bigint;
  limit: bigint;
}): SignedInstruction {
  const data = new Uint8Array(1 + 1 + 1 + 8 + 8);
  const dv = new DataView(data.buffer);
  data[0] = 3;
  data[1] = params.side;
  data[2] = assertU8(params.outcome, 'outcome');
  dv.setBigUint64(3, assertU64(params.amount, 'amount'), true);
  dv.setBigUint64(11, assertU64(params.limit, 'limit'), true);
  return {
    programAddress: params.programAddress,
    accounts: [
      w(params.market),
      w(params.portfolio),
      w(params.vaultAta),
      w(params.traderAta),
      ws(params.trader),
      r(SYSTEM_PROGRAM_ADDRESS),
      r(TOKEN_PROGRAM_ADDRESS),
    ],
    data,
  };
}

export function releaseCollateralInstruction(params: {
  programAddress: Address;
  market: Address;
  portfolio: Address;
  vaultAta: Address;
  ownerAta: Address;
  owner: TransactionSigner;
  amount?: bigint;
}): SignedInstruction {
  const data = new Uint8Array(9);
  data[0] = 4;
  new DataView(data.buffer).setBigUint64(1, assertU64(params.amount ?? 0n, 'amount'), true);
  return {
    programAddress: params.programAddress,
    accounts: [
      w(params.market),
      w(params.portfolio),
      w(params.vaultAta),
      w(params.ownerAta),
      ws(params.owner),
      r(TOKEN_PROGRAM_ADDRESS),
    ],
    data,
  };
}

export function proposeOutcomeInstruction(params: {
  programAddress: Address;
  market: Address;
  vaultAta: Address;
  proposerAta: Address;
  proposer: TransactionSigner;
  outcome: number | null;
  evidenceUri: string;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      w(params.market),
      w(params.vaultAta),
      w(params.proposerAta),
      ws(params.proposer),
      r(SYSTEM_PROGRAM_ADDRESS),
      r(TOKEN_PROGRAM_ADDRESS),
    ],
    data: concatBytes([new Uint8Array([5]), encodeOptU8(params.outcome), encodeU16Str(params.evidenceUri)]),
  };
}

export function updateEvidenceInstruction(params: {
  programAddress: Address;
  market: Address;
  proposer: TransactionSigner;
  evidenceUri: string;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [w(params.market), ws(params.proposer), r(SYSTEM_PROGRAM_ADDRESS)],
    data: concatBytes([new Uint8Array([6]), encodeU16Str(params.evidenceUri)]),
  };
}

export function disputeOutcomeInstruction(params: {
  programAddress: Address;
  market: Address;
  vaultAta: Address;
  disputerAta: Address;
  disputer: TransactionSigner;
  disputeReason: string;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      w(params.market),
      w(params.vaultAta),
      w(params.disputerAta),
      ws(params.disputer),
      r(SYSTEM_PROGRAM_ADDRESS),
      r(TOKEN_PROGRAM_ADDRESS),
    ],
    data: concatBytes([new Uint8Array([7]), encodeU16Str(params.disputeReason)]),
  };
}

export function resolveMarketInstruction(params: {
  programAddress: Address;
  market: Address;
  vaultAta: Address;
  bondRecipientAta: Address;
  bondRecipient: Address;
  caller: TransactionSigner;
  outcome: number | null;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      w(params.market),
      w(params.vaultAta),
      w(params.bondRecipientAta),
      w(params.bondRecipient),
      rs(params.caller),
      r(TOKEN_PROGRAM_ADDRESS),
    ],
    data: concatBytes([new Uint8Array([8]), encodeOptU8(params.outcome)]),
  };
}

export function redeemInstruction(params: {
  programAddress: Address;
  market: Address;
  portfolio: Address;
  vaultAta: Address;
  ownerAta: Address;
  owner: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      w(params.market),
      w(params.portfolio),
      w(params.vaultAta),
      w(params.ownerAta),
      ws(params.owner),
      r(TOKEN_PROGRAM_ADDRESS),
    ],
    data: new Uint8Array([9]),
  };
}

export function withdrawLpAndFeesInstruction(params: {
  programAddress: Address;
  market: Address;
  vaultAta: Address;
  authorityAta: Address;
  authority: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      w(params.market),
      w(params.vaultAta),
      w(params.authorityAta),
      rs(params.authority),
      r(TOKEN_PROGRAM_ADDRESS),
    ],
    data: new Uint8Array([10]),
  };
}

export function closeMarketInstruction(params: {
  programAddress: Address;
  market: Address;
  vaultAta: Address;
  authorityAta: Address;
  authority: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      w(params.market),
      w(params.vaultAta),
      w(params.authorityAta),
      ws(params.authority),
      r(TOKEN_PROGRAM_ADDRESS),
    ],
    data: new Uint8Array([11]),
  };
}

export function closePortfolioInstruction(params: {
  programAddress: Address;
  portfolio: Address;
  owner: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [w(params.portfolio), ws(params.owner)],
    data: new Uint8Array([12]),
  };
}
