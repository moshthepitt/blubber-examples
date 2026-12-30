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
import type { ItemStackInput } from './schema.ts';

export interface CreatorArg {
  readonly address: Address;
  readonly share: number;
}

export type SignedInstruction = Instruction<Address, readonly (AccountMeta | AccountSignerMeta)[]>;

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
export const PLUGIN_ID_FREEZE_DELEGATE = 1;
export const PLUGIN_ID_ROYALTIES = 2;
export const PLUGIN_ID_APP_DATA_MIN = 100;

export const PluginAssetErrorCode = {
  SpareBytesTooLarge: 0x7001,
  InvalidPluginSlot: 0x7002,
  PluginSlotMismatch: 0x7003,
  FreezePluginLocked: 0x7004,
  PluginNotFound: 0x7005,
  InvalidRoyaltyBps: 0x7006,
  InvalidCreatorCount: 0x7007,
  ZeroCreatorShare: 0x7008,
  DuplicateCreator: 0x7009,
  InvalidCreatorShareSum: 0x700a,
  AssetFrozen: 0x700b,
  ItemNotFound: 0x700c,
  NotAnItem: 0x700d,
  ZeroTransferQty: 0x700e,
  ItemMismatch: 0x700f,
  InsufficientItemQty: 0x7010,
  ItemQtyOverflow: 0x7011,
  StaleEditGen: 0x7012,
  HeadroomOverflow: 0x7013,
  TransferDomainMismatch: 0x7014,
} as const;

const encoder = new TextEncoder();
const addressEncoder = getAddressEncoder();

const U64_MAX = (1n << 64n) - 1n;
const I64_MIN = -(1n << 63n);
const I64_MAX = (1n << 63n) - 1n;

function assertNever(x: never, label: string): never {
  throw new TypeError(`unsupported ${label}: ${JSON.stringify(x)}`);
}

function assertInt(v: number, max: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > max) {
    throw new RangeError(`${name} out of range (0..=${max}): ${v}`);
  }
  return v;
}

function assertBigInt(v: bigint, min: bigint, max: bigint, name: string): bigint {
  if (typeof v !== 'bigint') throw new TypeError(`${name} must be a bigint`);
  if (v < min || v > max) throw new RangeError(`${name} out of range: ${v}`);
  return v;
}

const encAddr = (a: Address): Uint8Array => new Uint8Array(addressEncoder.encode(a));
const u8 = (v: number, name: string): Uint8Array => new Uint8Array([assertInt(v, 0xff, name)]);

function u16Le(v: number, name: string): Uint8Array {
  const b = new Uint8Array(2);
  new DataView(b.buffer).setUint16(0, assertInt(v, 0xffff, name), true);
  return b;
}

function u32Le(v: number, name: string): Uint8Array {
  const b = new Uint8Array(4);
  new DataView(b.buffer).setUint32(0, assertInt(v, 0xffff_ffff, name), true);
  return b;
}

function u64Le(v: bigint, name: string): Uint8Array {
  const b = new Uint8Array(8);
  new DataView(b.buffer).setBigUint64(0, assertBigInt(v, 0n, U64_MAX, name), true);
  return b;
}

function i64Le(v: bigint, name: string): Uint8Array {
  const b = new Uint8Array(8);
  new DataView(b.buffer).setBigInt64(0, assertBigInt(v, I64_MIN, I64_MAX, name), true);
  return b;
}

function pushU16Bytes(parts: Uint8Array[], bytes: Uint8Array): void {
  parts.push(u16Le(bytes.length, 'bytes.length'), bytes);
}

function pushU16Str(parts: Uint8Array[], value: string): void {
  pushU16Bytes(parts, encoder.encode(value));
}

function pushOpt<T>(parts: Uint8Array[], value: T | null | undefined, encode: (v: T) => void): void {
  if (value !== undefined && value !== null) {
    parts.push(new Uint8Array([1]));
    encode(value);
  } else {
    parts.push(new Uint8Array([0]));
  }
}

function pushCreators(parts: Uint8Array[], basisPoints: number, creators: readonly CreatorArg[]): void {
  parts.push(u16Le(basisPoints, 'basisPoints'), u8(creators.length, 'creators.length'));
  for (const c of creators) {
    parts.push(encAddr(c.address), u8(c.share, 'share'));
  }
}

function fundedAccounts(
  asset: Address,
  authority: TransactionSigner,
  payer: TransactionSigner,
): readonly (AccountMeta | AccountSignerMeta)[] {
  return [
    { address: asset, role: AccountRole.WRITABLE },
    { address: authority.address, role: AccountRole.READONLY_SIGNER, signer: authority },
    { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
    { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
  ];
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

export async function findAssetPda(
  updateAuthority: Address,
  assetId: bigint,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [encoder.encode('asset'), encAddr(updateAuthority), u64Le(assetId, 'assetId')],
  });
  return [pda, bump];
}

export function createAssetInstruction(params: {
  programAddress: Address;
  asset: Address;
  updateAuthority: TransactionSigner;
  payer: TransactionSigner;
  assetId: bigint;
  owner: Address;
  collection: Address | null;
  name: string;
  uri: string;
  spareBytes?: number;
}): SignedInstruction {
  const parts: Uint8Array[] = [
    new Uint8Array([0]),
    u64Le(params.assetId, 'assetId'),
    encAddr(params.owner),
  ];
  pushOpt(parts, params.collection, (c) => parts.push(encAddr(c)));
  pushU16Str(parts, params.name);
  pushU16Str(parts, params.uri);
  parts.push(u32Le(params.spareBytes ?? 0, 'spareBytes'));
  return {
    programAddress: params.programAddress,
    accounts: fundedAccounts(params.asset, params.updateAuthority, params.payer),
    data: concatBytes(parts),
  };
}

export type TagOpArg =
  | { kind: 'none' }
  | { kind: 'add'; tag: string }
  | { kind: 'remove'; tag: string };

export function updateMetadataInstruction(params: {
  programAddress: Address;
  asset: Address;
  updateAuthority: TransactionSigner;
  payer: TransactionSigner;
  name?: string;
  uri?: string;
  tagOp?: TagOpArg;
}): SignedInstruction {
  const parts: Uint8Array[] = [new Uint8Array([1])];
  pushOpt(parts, params.name, (n) => pushU16Str(parts, n));
  pushOpt(parts, params.uri, (u) => pushU16Str(parts, u));
  const tagOp = params.tagOp ?? { kind: 'none' };
  switch (tagOp.kind) {
    case 'none':
      parts.push(new Uint8Array([0]));
      break;
    case 'add':
      parts.push(new Uint8Array([1]));
      pushU16Str(parts, tagOp.tag);
      break;
    case 'remove':
      parts.push(new Uint8Array([2]));
      pushU16Str(parts, tagOp.tag);
      break;
    default:
      assertNever(tagOp, 'TagOpArg');
  }
  return {
    programAddress: params.programAddress,
    accounts: fundedAccounts(params.asset, params.updateAuthority, params.payer),
    data: concatBytes(parts),
  };
}

export type AttrValueArg =
  | { kind: 'int'; value: bigint }
  | { kind: 'uint'; value: bigint }
  | { kind: 'bool'; value: boolean }
  | { kind: 'text'; value: string }
  | { kind: 'address'; value: Address }
  | { kind: 'item'; value: ItemStackInput };

export function setAttributeInstruction(params: {
  programAddress: Address;
  asset: Address;
  updateAuthority: TransactionSigner;
  payer: TransactionSigner;
  key: string;
  value: AttrValueArg | null;
  expectedEditGen?: number | null;
}): SignedInstruction {
  const parts: Uint8Array[] = [new Uint8Array([2])];
  pushU16Str(parts, params.key);
  pushOpt(parts, params.value, (v) => {
    switch (v.kind) {
      case 'int':
        parts.push(new Uint8Array([0]), i64Le(v.value, 'int'));
        break;
      case 'uint':
        parts.push(new Uint8Array([1]), u64Le(v.value, 'uint'));
        break;
      case 'bool':
        parts.push(new Uint8Array([2, v.value ? 1 : 0]));
        break;
      case 'text':
        parts.push(new Uint8Array([3]));
        pushU16Str(parts, v.value);
        break;
      case 'address':
        parts.push(new Uint8Array([4]), encAddr(v.value));
        break;
      case 'item':
        parts.push(
          new Uint8Array([5]),
          u32Le(v.value.item_id, 'item_id'),
          u32Le(v.value.qty, 'qty'),
          u16Le(v.value.durability, 'durability'),
          u16Le(v.value.level, 'level'),
        );
        break;
      default:
        assertNever(v, 'AttrValueArg');
    }
  });
  pushOpt(parts, params.expectedEditGen, (g) => parts.push(u16Le(g, 'expectedEditGen')));
  return {
    programAddress: params.programAddress,
    accounts: fundedAccounts(params.asset, params.updateAuthority, params.payer),
    data: concatBytes(parts),
  };
}

export type PluginActionArg =
  | { kind: 'remove' }
  | { kind: 'freezeDelegate'; delegate: Address; frozen: boolean; permanent: boolean }
  | { kind: 'royalties'; basisPoints: number; creators: readonly CreatorArg[] }
  | { kind: 'appData'; authority: Address; schemaId: number; payload: Uint8Array };

export function setPluginInstruction(params: {
  programAddress: Address;
  asset: Address;
  authority: TransactionSigner;
  payer: TransactionSigner;
  pluginId: number;
  action: PluginActionArg;
}): SignedInstruction {
  const parts: Uint8Array[] = [new Uint8Array([3]), u16Le(params.pluginId, 'pluginId')];
  const act = params.action;
  switch (act.kind) {
    case 'remove':
      parts.push(new Uint8Array([0]));
      break;
    case 'freezeDelegate':
      parts.push(
        new Uint8Array([1, 0]),
        encAddr(act.delegate),
        new Uint8Array([act.frozen ? 1 : 0, act.permanent ? 1 : 0]),
      );
      break;
    case 'royalties':
      parts.push(new Uint8Array([1, 1]));
      pushCreators(parts, act.basisPoints, act.creators);
      break;
    case 'appData':
      parts.push(new Uint8Array([1, 2]), encAddr(act.authority), u16Le(act.schemaId, 'schemaId'));
      pushU16Bytes(parts, act.payload);
      break;
    default:
      assertNever(act, 'PluginActionArg');
  }
  return {
    programAddress: params.programAddress,
    accounts: fundedAccounts(params.asset, params.authority, params.payer),
    data: concatBytes(parts),
  };
}

export function editSetFrozenInstruction(params: {
  programAddress: Address;
  asset: Address;
  delegate: TransactionSigner;
  frozen: boolean;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.asset, role: AccountRole.WRITABLE },
      { address: params.delegate.address, role: AccountRole.READONLY_SIGNER, signer: params.delegate },
    ],
    data: new Uint8Array([4, 0, params.frozen ? 1 : 0]),
  };
}

export function editRoyaltiesInstruction(params: {
  programAddress: Address;
  asset: Address;
  updateAuthority: TransactionSigner;
  payer: TransactionSigner;
  basisPoints: number;
  creators: readonly CreatorArg[];
}): SignedInstruction {
  const parts: Uint8Array[] = [new Uint8Array([4, 1])];
  pushCreators(parts, params.basisPoints, params.creators);
  return {
    programAddress: params.programAddress,
    accounts: fundedAccounts(params.asset, params.updateAuthority, params.payer),
    data: concatBytes(parts),
  };
}

export function editWriteAppDataInstruction(params: {
  programAddress: Address;
  asset: Address;
  appAuthority: TransactionSigner;
  payer: TransactionSigner;
  pluginId: number;
  payload: Uint8Array;
}): SignedInstruction {
  const parts: Uint8Array[] = [new Uint8Array([4, 2]), u16Le(params.pluginId, 'pluginId')];
  pushU16Bytes(parts, params.payload);
  return {
    programAddress: params.programAddress,
    accounts: fundedAccounts(params.asset, params.appAuthority, params.payer),
    data: concatBytes(parts),
  };
}

export function transferItemInstruction(params: {
  programAddress: Address;
  src: Address;
  dst: Address;
  srcOwner: TransactionSigner;
  dstOwner: TransactionSigner;
  payer: TransactionSigner;
  key: string;
  qty: number;
  expectedSrcGen?: number | null;
  expectedDstGen?: number | null;
}): SignedInstruction {
  const parts: Uint8Array[] = [new Uint8Array([5])];
  pushU16Str(parts, params.key);
  parts.push(u32Le(params.qty, 'qty'));
  pushOpt(parts, params.expectedSrcGen, (g) => parts.push(u16Le(g, 'expectedSrcGen')));
  pushOpt(parts, params.expectedDstGen, (g) => parts.push(u16Le(g, 'expectedDstGen')));
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.src, role: AccountRole.WRITABLE },
      { address: params.dst, role: AccountRole.WRITABLE },
      { address: params.srcOwner.address, role: AccountRole.READONLY_SIGNER, signer: params.srcOwner },
      { address: params.dstOwner.address, role: AccountRole.READONLY_SIGNER, signer: params.dstOwner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}

export function transferOwnerInstruction(params: {
  programAddress: Address;
  asset: Address;
  owner: TransactionSigner;
  newOwner: Address;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.asset, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
    ],
    data: concatBytes([new Uint8Array([6]), encAddr(params.newOwner)]),
  };
}

export function closeAssetInstruction(params: {
  programAddress: Address;
  asset: Address;
  owner: TransactionSigner;
  destination: Address;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.asset, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.destination, role: AccountRole.WRITABLE },
    ],
    data: new Uint8Array([7]),
  };
}
