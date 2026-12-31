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
import { MarginIxSchema, type MarginModeInput } from './schema.ts';

export { MarginIxSchema };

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

function checkBps(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 10_000) {
    throw new RangeError(`${name} exceeds 10_000 bps: ${v}`);
  }
  return v;
}

function checkLabel(label: string): string {
  const len = enc.encode(label).length;
  if (len > 64) {
    throw new RangeError(`string exceeds 64 UTF-8 bytes (${len} bytes)`);
  }
  return label;
}

function checkMarginMode(mode: MarginModeInput): MarginModeInput {
  if (mode.__kind === 'Isolated' && mode.market === QUOTE_MARKET_ID) {
    throw new RangeError('isolatedMarket must be > 0 (cannot isolate quote market)');
  }
  return mode;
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
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [
      enc.encode('margin'),
      addrEnc.encode(registry),
      addrEnc.encode(owner),
      b.u16().encode(subaccountId),
    ],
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
  return kitInstruction(MarginIxSchema, params.programAddress).build(
    [
      { address: params.registry, role: AccountRole.WRITABLE },
      { address: params.quoteVaultAta, role: AccountRole.WRITABLE },
      { address: params.quoteMint, role: AccountRole.READONLY },
      { address: params.admin.address, role: AccountRole.READONLY_SIGNER, signer: params.admin },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: ASSOCIATED_TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'InitRegistry' },
  );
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
  return kitInstruction(MarginIxSchema, params.programAddress).build(accounts, {
    __kind: 'UpsertMarket',
    value: {
      market_id: params.marketId,
      mint: params.mint,
      price_e6: params.priceE6,
      cum_funding_e6: params.cumFundingE6,
      init_asset_weight_bps: params.initAssetWeightBps,
      maint_asset_weight_bps: params.maintAssetWeightBps,
      init_liab_weight_bps: params.initLiabWeightBps,
      maint_liab_weight_bps: params.maintLiabWeightBps,
      liq_bonus_bps: params.liqBonusBps,
      flags: params.flags,
    },
  });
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
  return kitInstruction(MarginIxSchema, params.programAddress).build(accounts, {
    __kind: 'InitMarginV1',
    subaccount_id: params.subaccountId,
    initial_deposit: params.initialDeposit,
    label: checkLabel(params.label),
  });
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
  return kitInstruction(MarginIxSchema, params.programAddress).build(accounts, {
    __kind: 'UpgradeV1ToV2',
  });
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
  return kitInstruction(MarginIxSchema, params.programAddress).build(accounts, {
    __kind: 'InitMargin',
    subaccount_id: params.subaccountId,
    margin_mode: checkMarginMode(params.marginMode),
    max_margin_ratio_bps: checkBps(params.maxMarginRatioBps, 'maxMarginRatioBps'),
    label: checkLabel(params.label),
  });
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

function spotTransferInstruction(
  kind: 'Deposit' | 'Withdraw',
  params: SpotTransferParams,
): SignedInstruction {
  const payer = params.payer ?? params.owner;
  return kitInstruction(MarginIxSchema, params.programAddress).build(
    [
      { address: params.registry, role: AccountRole.WRITABLE },
      { address: params.margin, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: params.ownerAta, role: AccountRole.WRITABLE },
      { address: params.vaultAta, role: AccountRole.WRITABLE },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: kind, market_id: params.marketId, amount: params.amount },
  );
}

export function depositInstruction(params: SpotTransferParams): SignedInstruction {
  return spotTransferInstruction('Deposit', params);
}

export function withdrawInstruction(params: SpotTransferParams): SignedInstruction {
  return spotTransferInstruction('Withdraw', params);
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
  return kitInstruction(MarginIxSchema, params.programAddress).build(
    [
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
    {
      __kind: 'TradePerp',
      market_id: params.marketId,
      base_qty: params.baseQty,
      trade_price_e6: params.tradePriceE6,
    },
  );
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
  return kitInstruction(MarginIxSchema, params.programAddress).build(accounts, {
    __kind: 'SettlePnl',
    market_id: params.marketId,
    amount_arg: params.maxAmount,
  });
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
  return kitInstruction(MarginIxSchema, params.programAddress).build(accounts, {
    __kind: 'SettlePnl',
    market_id: params.marketId,
    amount_arg: params.minPayout,
  });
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
  return kitInstruction(MarginIxSchema, params.programAddress).build(liquidateAccounts(params), {
    __kind: 'Liquidate',
    value: {
      __kind: 'Spot',
      debt: params.debtMarketId,
      coll: params.collMarketId,
      max_repay: params.maxRepay,
    },
  });
}

export function liquidatePerpInstruction(
  params: LiquidateBaseParams & {
    perpMarketId: number;
    maxBaseQty: bigint;
  },
): SignedInstruction {
  return kitInstruction(MarginIxSchema, params.programAddress).build(liquidateAccounts(params), {
    __kind: 'Liquidate',
    value: {
      __kind: 'Perp',
      market: params.perpMarketId,
      max_base: params.maxBaseQty,
    },
  });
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
  return kitInstruction(MarginIxSchema, params.programAddress).build(
    [
      { address: params.registry, role: AccountRole.READONLY },
      { address: params.margin, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'UpdateConfig',
      margin_mode: checkMarginMode(params.marginMode),
      max_margin_ratio_bps: checkBps(params.maxMarginRatioBps, 'maxMarginRatioBps'),
      reduce_only: params.reduceOnly,
      label: checkLabel(params.label),
    },
  );
}

export function closeMarginInstruction(params: {
  programAddress: Address;
  margin: Address;
  owner: TransactionSigner;
  destination?: Address;
}): SignedInstruction {
  return kitInstruction(MarginIxSchema, params.programAddress).build(
    [
      { address: params.margin, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.destination ?? params.owner.address, role: AccountRole.WRITABLE },
    ],
    { __kind: 'CloseMargin' },
  );
}
