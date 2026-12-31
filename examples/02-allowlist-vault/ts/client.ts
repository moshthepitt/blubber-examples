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
import { VaultIxSchema } from './schema.ts';

export { VaultIxSchema };

export type SignedInstruction = Instruction<Address, readonly (AccountMeta | AccountSignerMeta)[]>;

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
export const TOKEN_PROGRAM_ADDRESS = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
export const ATA_PROGRAM_ADDRESS = address('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL');

const enc = new TextEncoder();
const addrEnc = getAddressEncoder();

export async function findVaultPda(
  authority: Address,
  mint: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('vault'), addrEnc.encode(authority), addrEnc.encode(mint)],
  });
  return [pda, bump];
}

export async function findRentPayerPda(
  vault: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [enc.encode('rent_payer'), addrEnc.encode(vault)],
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

export function initVaultInstruction(params: {
  programAddress: Address;
  vault: Address;
  rentPayer: Address;
  vaultAta: Address;
  mint: Address;
  authority: TransactionSigner;
  payer: TransactionSigner;
}): SignedInstruction {
  return kitInstruction(VaultIxSchema, params.programAddress).build(
    [
      { address: params.vault, role: AccountRole.WRITABLE },
      { address: params.rentPayer, role: AccountRole.READONLY },
      { address: params.vaultAta, role: AccountRole.WRITABLE },
      { address: params.mint, role: AccountRole.READONLY },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: ATA_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'InitVault' },
  );
}

export function upsertQuotaInstruction(params: {
  programAddress: Address;
  vault: Address;
  authority: TransactionSigner;
  rentPayer: Address;
  beneficiary: Address;
  maxAmount: bigint;
  expiresAt: bigint | null;
}): SignedInstruction {
  return kitInstruction(VaultIxSchema, params.programAddress).build(
    [
      { address: params.vault, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.rentPayer, role: AccountRole.WRITABLE },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'UpsertQuota',
      beneficiary: params.beneficiary,
      max_amount: params.maxAmount,
      expires_at: params.expiresAt,
    },
  );
}

export function claimInstruction(params: {
  programAddress: Address;
  vault: Address;
  beneficiary: TransactionSigner;
  vaultAta: Address;
  beneficiaryAta: Address;
  amount: bigint;
}): SignedInstruction {
  return kitInstruction(VaultIxSchema, params.programAddress).build(
    [
      { address: params.vault, role: AccountRole.WRITABLE },
      { address: params.beneficiary.address, role: AccountRole.READONLY_SIGNER, signer: params.beneficiary },
      { address: params.vaultAta, role: AccountRole.WRITABLE },
      { address: params.beneficiaryAta, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'Claim', amount: params.amount },
  );
}

export function revokeQuotaInstruction(params: {
  programAddress: Address;
  vault: Address;
  authority: TransactionSigner;
  rentPayer: Address;
  beneficiary: Address;
}): SignedInstruction {
  return kitInstruction(VaultIxSchema, params.programAddress).build(
    [
      { address: params.vault, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.rentPayer, role: AccountRole.WRITABLE },
    ],
    { __kind: 'RevokeQuota', beneficiary: params.beneficiary },
  );
}

export function purgeExpiredInstruction(params: {
  programAddress: Address;
  vault: Address;
  authority: TransactionSigner;
  rentPayer: Address;
}): SignedInstruction {
  return kitInstruction(VaultIxSchema, params.programAddress).build(
    [
      { address: params.vault, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.rentPayer, role: AccountRole.WRITABLE },
    ],
    { __kind: 'PurgeExpired' },
  );
}

export function setPausedInstruction(params: {
  programAddress: Address;
  vault: Address;
  authority: TransactionSigner;
  paused: boolean;
}): SignedInstruction {
  return kitInstruction(VaultIxSchema, params.programAddress).build(
    [
      { address: params.vault, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
    ],
    { __kind: 'SetPaused', paused: params.paused },
  );
}

export function closeVaultInstruction(params: {
  programAddress: Address;
  vault: Address;
  vaultAta: Address;
  rentPayer: Address;
  authority: TransactionSigner;
  destination: Address;
  destinationAta: Address;
}): SignedInstruction {
  return kitInstruction(VaultIxSchema, params.programAddress).build(
    [
      { address: params.vault, role: AccountRole.WRITABLE },
      { address: params.vaultAta, role: AccountRole.WRITABLE },
      { address: params.rentPayer, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.destination, role: AccountRole.WRITABLE },
      { address: params.destinationAta, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'CloseVault' },
  );
}
