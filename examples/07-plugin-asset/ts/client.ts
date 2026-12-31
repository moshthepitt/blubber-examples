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
import { kitInstruction, type AddressLike } from 'blubber-client/kit';
import {
  AssetIxSchema,
  type AssetIxInput,
  type AssetPluginInput,
  type AttrValueInput,
  type CreatorInput,
  type ItemStackInput,
  type TagOpInput,
} from './schema.ts';

export { AssetIxSchema };
export type { CreatorInput as CreatorArg };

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

export const createAssetIxKit = (programAddress: AddressLike) =>
  kitInstruction(AssetIxSchema, programAddress);

function buildIx(
  programAddress: Address,
  accounts: readonly (AccountMeta | AccountSignerMeta)[],
  value: AssetIxInput,
): SignedInstruction {
  return createAssetIxKit(programAddress).build(accounts, value);
}

export async function findAssetPda(
  updateAuthority: Address,
  assetId: bigint,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [encoder.encode('asset'), addressEncoder.encode(updateAuthority), b.u64().encode(assetId)],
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
  return buildIx(
    params.programAddress,
    fundedAccounts(params.asset, params.updateAuthority, params.payer),
    {
      __kind: 'CreateAsset',
      value: {
        asset_id: params.assetId,
        owner: params.owner,
        collection: params.collection,
        spare_bytes: params.spareBytes ?? 0,
        name: params.name,
        uri: params.uri,
      },
    },
  );
}

export type TagOpArg =
  | { kind: 'none' }
  | { kind: 'add'; tag: string }
  | { kind: 'remove'; tag: string };

function toTagOp(arg?: TagOpArg): TagOpInput {
  if (!arg || arg.kind === 'none') return { __kind: 'None' };
  return arg.kind === 'add'
    ? { __kind: 'Add', value: arg.tag }
    : { __kind: 'Remove', value: arg.tag };
}

export function updateMetadataInstruction(params: {
  programAddress: Address;
  asset: Address;
  updateAuthority: TransactionSigner;
  payer: TransactionSigner;
  name?: string;
  uri?: string;
  tagOp?: TagOpArg;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    fundedAccounts(params.asset, params.updateAuthority, params.payer),
    {
      __kind: 'UpdateMetadata',
      value: {
        name: params.name ?? null,
        uri: params.uri ?? null,
        tag_op: toTagOp(params.tagOp),
      },
    },
  );
}

export type AttrValueArg =
  | { kind: 'int'; value: bigint }
  | { kind: 'uint'; value: bigint }
  | { kind: 'bool'; value: boolean }
  | { kind: 'text'; value: string }
  | { kind: 'address'; value: Address }
  | { kind: 'item'; value: ItemStackInput };

function toAttrValue(v: AttrValueArg): AttrValueInput {
  switch (v.kind) {
    case 'int':
      return { __kind: 'Int', value: v.value };
    case 'uint':
      return { __kind: 'Uint', value: v.value };
    case 'bool':
      return { __kind: 'Bool', value: v.value };
    case 'text':
      return { __kind: 'Text', value: v.value };
    case 'address':
      return { __kind: 'Address', value: v.value };
    case 'item':
      return { __kind: 'Item', value: v.value };
  }
}

export function setAttributeInstruction(params: {
  programAddress: Address;
  asset: Address;
  updateAuthority: TransactionSigner;
  payer: TransactionSigner;
  key: string;
  value: AttrValueArg | null;
  expectedEditGen?: number | null;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    fundedAccounts(params.asset, params.updateAuthority, params.payer),
    {
      __kind: 'SetAttribute',
      value: {
        expected_edit_gen: params.expectedEditGen ?? null,
        key: params.key,
        value: params.value === null ? null : toAttrValue(params.value),
      },
    },
  );
}

export type PluginActionArg =
  | { kind: 'remove' }
  | { kind: 'freezeDelegate'; delegate: Address; frozen: boolean; permanent: boolean }
  | { kind: 'royalties'; basisPoints: number; creators: readonly CreatorInput[] }
  | { kind: 'appData'; authority: Address; schemaId: number; payload: Uint8Array };

function toPlugin(act: PluginActionArg): AssetPluginInput | null {
  switch (act.kind) {
    case 'remove':
      return null;
    case 'freezeDelegate':
      return {
        __kind: 'FreezeDelegate',
        delegate: act.delegate,
        frozen: act.frozen,
        permanent: act.permanent,
      };
    case 'royalties':
      return {
        __kind: 'Royalties',
        basis_points: act.basisPoints,
        creators: act.creators,
      };
    case 'appData':
      return {
        __kind: 'AppData',
        authority: act.authority,
        schema_id: act.schemaId,
        payload: act.payload,
      };
  }
}

export function setPluginInstruction(params: {
  programAddress: Address;
  asset: Address;
  authority: TransactionSigner;
  payer: TransactionSigner;
  pluginId: number;
  action: PluginActionArg;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    fundedAccounts(params.asset, params.authority, params.payer),
    {
      __kind: 'SetPlugin',
      value: {
        plugin_id: params.pluginId,
        plugin: toPlugin(params.action),
      },
    },
  );
}

export function editSetFrozenInstruction(params: {
  programAddress: Address;
  asset: Address;
  delegate: TransactionSigner;
  frozen: boolean;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.asset, role: AccountRole.WRITABLE },
      { address: params.delegate.address, role: AccountRole.READONLY_SIGNER, signer: params.delegate },
    ],
    {
      __kind: 'EditPlugin',
      value: { __kind: 'SetFrozen', frozen: params.frozen },
    },
  );
}

export function editRoyaltiesInstruction(params: {
  programAddress: Address;
  asset: Address;
  updateAuthority: TransactionSigner;
  payer: TransactionSigner;
  basisPoints: number;
  creators: readonly CreatorInput[];
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    fundedAccounts(params.asset, params.updateAuthority, params.payer),
    {
      __kind: 'EditPlugin',
      value: {
        __kind: 'EditRoyalties',
        basis_points: params.basisPoints,
        creators: params.creators,
      },
    },
  );
}

export function editWriteAppDataInstruction(params: {
  programAddress: Address;
  asset: Address;
  appAuthority: TransactionSigner;
  payer: TransactionSigner;
  pluginId: number;
  payload: Uint8Array;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    fundedAccounts(params.asset, params.appAuthority, params.payer),
    {
      __kind: 'EditPlugin',
      value: {
        __kind: 'WriteAppData',
        plugin_id: params.pluginId,
        payload: params.payload,
      },
    },
  );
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
  return buildIx(
    params.programAddress,
    [
      { address: params.src, role: AccountRole.WRITABLE },
      { address: params.dst, role: AccountRole.WRITABLE },
      { address: params.srcOwner.address, role: AccountRole.READONLY_SIGNER, signer: params.srcOwner },
      { address: params.dstOwner.address, role: AccountRole.READONLY_SIGNER, signer: params.dstOwner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'TransferItem',
      key: params.key,
      qty: params.qty,
      expected_src_gen: params.expectedSrcGen ?? null,
      expected_dst_gen: params.expectedDstGen ?? null,
    },
  );
}

export function transferOwnerInstruction(params: {
  programAddress: Address;
  asset: Address;
  owner: TransactionSigner;
  newOwner: Address;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.asset, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
    ],
    { __kind: 'TransferOwner', new_owner: params.newOwner },
  );
}

export function closeAssetInstruction(params: {
  programAddress: Address;
  asset: Address;
  owner: TransactionSigner;
  destination: Address;
}): SignedInstruction {
  return buildIx(
    params.programAddress,
    [
      { address: params.asset, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.destination, role: AccountRole.WRITABLE },
    ],
    { __kind: 'CloseAsset' },
  );
}
