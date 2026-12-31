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
export const TOKEN_2022_PROGRAM_ADDRESS = address('TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb');
export const ASSOCIATED_TOKEN_PROGRAM_ADDRESS = address(
  'ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL',
);

const enc = new TextEncoder();
const addrEnc = getAddressEncoder();
const U32_MAX = 0xffff_ffff;
const U64_MAX = 0xffff_ffff_ffff_ffffn;
const I64_MIN = -(1n << 63n);
const I64_MAX = (1n << 63n) - 1n;

function assertU16(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 0xffff) {
    throw new RangeError(`${name} out of u16 range: ${v}`);
  }
  return v;
}

function assertU32(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > U32_MAX) {
    throw new RangeError(`${name} out of u32 range: ${v}`);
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

  u32(v: number, name = 'u32'): this {
    const out = new Uint8Array(4);
    new DataView(out.buffer).setUint32(0, assertU32(v, name), true);
    this.parts.push(out);
    return this;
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

export async function findClearinghousePda(
  authority: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('clearinghouse'), addrEnc.encode(authority)],
  });
  return [pda, bump] as const;
}

export async function findVaultPda(
  clearinghouse: Address,
  domainId: number,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const didBytes = new IxWriter().u16(domainId, 'domainId').toBytes();
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('vault'), addrEnc.encode(clearinghouse), didBytes],
  });
  return [pda, bump] as const;
}

export async function findTraderPda(
  clearinghouse: Address,
  owner: Address,
  domainId: number,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const didBytes = new IxWriter().u16(domainId, 'domainId').toBytes();
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('trader'), addrEnc.encode(clearinghouse), addrEnc.encode(owner), didBytes],
  });
  return [pda, bump] as const;
}

export async function findAta(
  wallet: Address,
  mint: Address,
  tokenProgram: Address = TOKEN_PROGRAM_ADDRESS,
): Promise<Address> {
  const [pda] = await getProgramDerivedAddress({
    programAddress: ASSOCIATED_TOKEN_PROGRAM_ADDRESS,
    seeds: [addrEnc.encode(wallet), addrEnc.encode(tokenProgram), addrEnc.encode(mint)],
  });
  return pda;
}

/** Ix 0: InitializeClearinghouse { max_price_cap_bps, min_warmup_slots } */
export function initializeClearinghouseInstruction(params: {
  programAddress: Address;
  clearinghouse: Address;
  authority: TransactionSigner;
  keeper: Address;
  maxPriceCapBps: number;
  minWarmupSlots: number;
}): SignedInstruction {
  const data = new IxWriter()
    .u8(0)
    .u16(params.maxPriceCapBps, 'maxPriceCapBps')
    .u32(params.minWarmupSlots, 'minWarmupSlots')
    .toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.clearinghouse, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.WRITABLE_SIGNER,
        signer: params.authority,
      },
      { address: params.keeper, role: AccountRole.READONLY },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/** Ix 1: AddDomain { fee_bps, warmup_slots } */
export function addDomainInstruction(params: {
  programAddress: Address;
  clearinghouse: Address;
  authority: TransactionSigner;
  mint: Address;
  vault: Address;
  tokenProgram?: Address;
  feeBps: number;
  warmupSlots: number;
}): SignedInstruction {
  const data = new IxWriter()
    .u8(1)
    .u16(params.feeBps, 'feeBps')
    .u32(params.warmupSlots, 'warmupSlots')
    .toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.clearinghouse, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.WRITABLE_SIGNER,
        signer: params.authority,
      },
      { address: params.mint, role: AccountRole.READONLY },
      { address: params.vault, role: AccountRole.WRITABLE },
      { address: params.tokenProgram ?? TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/** Ix 2: AddMarket { domain_id, oracle_price_e6, oracle_price_cap_bps, imr_bps, mmr_bps } */
export function addMarketInstruction(params: {
  programAddress: Address;
  clearinghouse: Address;
  authority: TransactionSigner;
  domainId: number;
  oraclePriceE6: bigint;
  oraclePriceCapBps: number;
  imrBps: number;
  mmrBps: number;
}): SignedInstruction {
  const data = new IxWriter()
    .u8(2)
    .u16(params.domainId, 'domainId')
    .u64(params.oraclePriceE6, 'oraclePriceE6')
    .u16(params.oraclePriceCapBps, 'oraclePriceCapBps')
    .u16(params.imrBps, 'imrBps')
    .u16(params.mmrBps, 'mmrBps')
    .toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.clearinghouse, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.WRITABLE_SIGNER,
        signer: params.authority,
      },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/** Ix 3: OpenTrader { domain_id } */
export function openTraderInstruction(params: {
  programAddress: Address;
  clearinghouse: Address;
  trader: Address;
  owner: TransactionSigner;
  domainId: number;
}): SignedInstruction {
  const data = new IxWriter().u8(3).u16(params.domainId, 'domainId').toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.clearinghouse, role: AccountRole.READONLY },
      { address: params.trader, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/** Ix 14: OpenTraderV1 { domain_id } */
export function openTraderV1Instruction(params: {
  programAddress: Address;
  clearinghouse: Address;
  trader: Address;
  owner: TransactionSigner;
  domainId: number;
}): SignedInstruction {
  const data = new IxWriter().u8(14).u16(params.domainId, 'domainId').toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.clearinghouse, role: AccountRole.READONLY },
      { address: params.trader, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

type TokenVaultParams = {
  programAddress: Address;
  clearinghouse: Address;
  trader: Address;
  owner: TransactionSigner;
  mint: Address;
  userToken: Address;
  vault: Address;
  tokenProgram?: Address;
};

function tokenVaultAccounts(params: TokenVaultParams): (AccountMeta | AccountSignerMeta)[] {
  return [
    { address: params.clearinghouse, role: AccountRole.WRITABLE },
    { address: params.trader, role: AccountRole.WRITABLE },
    { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
    { address: params.mint, role: AccountRole.READONLY },
    { address: params.userToken, role: AccountRole.WRITABLE },
    { address: params.vault, role: AccountRole.WRITABLE },
    { address: params.tokenProgram ?? TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
  ];
}

/** Ix 4: DepositCapital { amount } */
export function depositCapitalInstruction(
  params: TokenVaultParams & { amount: bigint },
): SignedInstruction {
  const data = new IxWriter().u8(4).u64(params.amount, 'amount').toBytes();
  return {
    programAddress: params.programAddress,
    accounts: tokenVaultAccounts(params),
    data,
  };
}

/** Ix 5: WithdrawCapital { amount } */
export function withdrawCapitalInstruction(
  params: TokenVaultParams & { amount: bigint },
): SignedInstruction {
  const data = new IxWriter().u8(5).u64(params.amount, 'amount').toBytes();
  return {
    programAddress: params.programAddress,
    accounts: tokenVaultAccounts(params),
    data,
  };
}

/** Ix 6: UpdateOracle { market_id, new_price_e6, funding_delta_e9 } */
export function updateOracleInstruction(params: {
  programAddress: Address;
  clearinghouse: Address;
  signer: TransactionSigner;
  marketId: number;
  newPriceE6: bigint;
  fundingDeltaE9: bigint;
}): SignedInstruction {
  const data = new IxWriter()
    .u8(6)
    .u16(params.marketId, 'marketId')
    .u64(params.newPriceE6, 'newPriceE6')
    .i64(params.fundingDeltaE9, 'fundingDeltaE9')
    .toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.clearinghouse, role: AccountRole.WRITABLE },
      { address: params.signer.address, role: AccountRole.READONLY_SIGNER, signer: params.signer },
    ],
    data,
  };
}

/** Ix 7: TradePerp { market_id, delta_size_e6 } */
export function tradePerpInstruction(params: {
  programAddress: Address;
  clearinghouse: Address;
  takerTrader: Address;
  makerTrader: Address;
  taker: TransactionSigner;
  maker: TransactionSigner;
  marketId: number;
  deltaSizeE6: bigint;
}): SignedInstruction {
  const data = new IxWriter()
    .u8(7)
    .u16(params.marketId, 'marketId')
    .i64(params.deltaSizeE6, 'deltaSizeE6')
    .toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.clearinghouse, role: AccountRole.WRITABLE },
      { address: params.takerTrader, role: AccountRole.WRITABLE },
      { address: params.makerTrader, role: AccountRole.WRITABLE },
      { address: params.taker.address, role: AccountRole.WRITABLE_SIGNER, signer: params.taker },
      { address: params.maker.address, role: AccountRole.READONLY_SIGNER, signer: params.maker },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/** Ix 8: WarmupAndWithdrawPnl { claim_e6 } */
export function warmupAndWithdrawPnlInstruction(
  params: TokenVaultParams & { claimE6: bigint },
): SignedInstruction {
  const data = new IxWriter().u8(8).u64(params.claimE6, 'claimE6').toBytes();
  return {
    programAddress: params.programAddress,
    accounts: tokenVaultAccounts(params),
    data,
  };
}

/** Ix 9: Liquidate { market_id } */
export function liquidateInstruction(params: {
  programAddress: Address;
  clearinghouse: Address;
  victimTrader: Address;
  liqTrader: Address;
  liquidator: TransactionSigner;
  marketId: number;
}): SignedInstruction {
  const data = new IxWriter().u8(9).u16(params.marketId, 'marketId').toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.clearinghouse, role: AccountRole.WRITABLE },
      { address: params.victimTrader, role: AccountRole.WRITABLE },
      { address: params.liqTrader, role: AccountRole.WRITABLE },
      {
        address: params.liquidator.address,
        role: AccountRole.WRITABLE_SIGNER,
        signer: params.liquidator,
      },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

/** Ix 10: LpInsurance { is_deposit, amount_or_shares } */
export function lpInsuranceInstruction(
  params: TokenVaultParams & { isDeposit: boolean; amountOrShares: bigint },
): SignedInstruction {
  const data = new IxWriter()
    .u8(10)
    .bool(params.isDeposit)
    .u64(params.amountOrShares, 'amountOrShares')
    .toBytes();
  return {
    programAddress: params.programAddress,
    accounts: tokenVaultAccounts(params),
    data,
  };
}

/** Ix 11: MigrateTraderV1ToV2 */
export function migrateTraderV1ToV2Instruction(params: {
  programAddress: Address;
  trader: Address;
  owner: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.trader, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: new Uint8Array([11]),
  };
}

/** Ix 12: CloseTrader */
export function closeTraderInstruction(params: {
  programAddress: Address;
  trader: Address;
  owner: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.trader, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
    ],
    data: new Uint8Array([12]),
  };
}

/** Ix 13: SetPaused { paused } */
export function setPausedInstruction(params: {
  programAddress: Address;
  clearinghouse: Address;
  authority: TransactionSigner;
  paused: boolean;
}): SignedInstruction {
  const data = new IxWriter().u8(13).bool(params.paused).toBytes();
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.clearinghouse, role: AccountRole.WRITABLE },
      {
        address: params.authority.address,
        role: AccountRole.READONLY_SIGNER,
        signer: params.authority,
      },
    ],
    data,
  };
}
