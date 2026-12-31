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
import { LaunchpadIxSchema } from './schema.ts';

export { LaunchpadIxSchema };

export type SignedInstruction = Instruction<Address, readonly (AccountMeta | AccountSignerMeta)[]>;

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
const enc = new TextEncoder();
const addrEnc = getAddressEncoder();

export async function findGlobalPda(programAddress: Address): Promise<Address> {
  const [pda] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('global')],
  });
  return pda;
}

export async function findCurvePda(mint: Address, programAddress: Address): Promise<Address> {
  const [pda] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('curve'), addrEnc.encode(mint)],
  });
  return pda;
}

export async function findSolVaultPda(mint: Address, programAddress: Address): Promise<Address> {
  const [pda] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('sol_vault'), addrEnc.encode(mint)],
  });
  return pda;
}

export function initGlobalInstruction(params: {
  programAddress: Address;
  global: Address;
  admin: TransactionSigner;
  payer?: TransactionSigner;
  feeVault: Address;
  defaultFeeBps: number;
  initialVirtualSol: bigint;
  initialVirtualTokens: bigint;
  graduationSolThreshold: bigint;
  protocolName: string;
}): SignedInstruction {
  const payer = params.payer ?? params.admin;
  return kitInstruction(LaunchpadIxSchema, params.programAddress).build(
    [
      { address: params.global, role: AccountRole.WRITABLE },
      { address: params.admin.address, role: AccountRole.READONLY_SIGNER, signer: params.admin },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'InitGlobal',
      value: {
        fee_vault: params.feeVault,
        default_fee_bps: params.defaultFeeBps,
        initial_virtual_sol: params.initialVirtualSol,
        initial_virtual_tokens: params.initialVirtualTokens,
        graduation_sol_threshold: params.graduationSolThreshold,
        protocol_name: params.protocolName,
      },
    },
  );
}

export type FeeSplitInput = {
  recipient: Address;
  shareBps: number;
};

export type GraduationTargetArg =
  | { kind: 'raydium'; pool: Address }
  | { kind: 'customDex'; label: string; pool: Address };

export function launchCurveInstruction(params: {
  programAddress: Address;
  global: Address;
  curve: Address;
  solVault: Address;
  mint: TransactionSigner;
  creator: TransactionSigner;
  payer?: TransactionSigner;
  name: string;
  symbol: string;
  uri: string;
  feeSplits?: readonly FeeSplitInput[];
}): SignedInstruction {
  const splits = params.feeSplits ?? [];
  if (splits.length > 4) {
    throw new RangeError(`feeSplits supports at most 4 recipients (got ${splits.length})`);
  }
  const payer = params.payer ?? params.creator;
  return kitInstruction(LaunchpadIxSchema, params.programAddress).build(
    [
      { address: params.global, role: AccountRole.READONLY },
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.solVault, role: AccountRole.WRITABLE },
      { address: params.mint.address, role: AccountRole.READONLY_SIGNER, signer: params.mint },
      { address: params.creator.address, role: AccountRole.READONLY_SIGNER, signer: params.creator },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'LaunchCurve',
      value: {
        name: params.name,
        symbol: params.symbol,
        uri: params.uri,
        fee_splits: splits.map((s) => ({ recipient: s.recipient, share_bps: s.shareBps })),
      },
    },
  );
}

export function setPresaleCapInstruction(params: {
  programAddress: Address;
  curve: Address;
  creator: TransactionSigner;
  payer?: TransactionSigner;
  buyer: Address;
  maxSol: bigint;
}): SignedInstruction {
  const payer = params.payer ?? params.creator;
  return kitInstruction(LaunchpadIxSchema, params.programAddress).build(
    [
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.creator.address, role: AccountRole.READONLY_SIGNER, signer: params.creator },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'SetPresaleCap', buyer: params.buyer, max_sol: params.maxSol },
  );
}

export function buyInstruction(params: {
  programAddress: Address;
  global: Address;
  curve: Address;
  solVault: Address;
  buyer: TransactionSigner;
  feeVault: Address;
  solIn: bigint;
  minTokensOut: bigint;
}): SignedInstruction {
  return kitInstruction(LaunchpadIxSchema, params.programAddress).build(
    [
      { address: params.global, role: AccountRole.READONLY },
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.solVault, role: AccountRole.WRITABLE },
      { address: params.buyer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.buyer },
      { address: params.feeVault, role: AccountRole.WRITABLE },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'Buy', sol_in: params.solIn, min_tokens_out: params.minTokensOut },
  );
}

export function updateMetadataInstruction(params: {
  programAddress: Address;
  curve: Address;
  creator: TransactionSigner;
  payer?: TransactionSigner;
  uri: string;
  tag: string | null;
}): SignedInstruction {
  const payer = params.payer ?? params.creator;
  return kitInstruction(LaunchpadIxSchema, params.programAddress).build(
    [
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.creator.address, role: AccountRole.READONLY_SIGNER, signer: params.creator },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'UpdateMetadata', uri: params.uri, tag: params.tag },
  );
}

export function graduateInstruction(params: {
  programAddress: Address;
  curve: Address;
  creator: TransactionSigner;
  payer?: TransactionSigner;
  target: GraduationTargetArg;
}): SignedInstruction {
  const payer = params.payer ?? params.creator;
  return kitInstruction(LaunchpadIxSchema, params.programAddress).build(
    [
      { address: params.curve, role: AccountRole.WRITABLE },
      { address: params.creator.address, role: AccountRole.WRITABLE_SIGNER, signer: params.creator },
      { address: payer.address, role: AccountRole.WRITABLE_SIGNER, signer: payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'Graduate',
      value:
        params.target.kind === 'raydium'
          ? { __kind: 'Raydium', pool: params.target.pool }
          : { __kind: 'CustomDex', label: params.target.label, pool: params.target.pool },
    },
  );
}
