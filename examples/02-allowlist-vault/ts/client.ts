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
  return {
    programAddress: params.programAddress,
    accounts: [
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
    data: new Uint8Array([0]),
  };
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
  const data = new Uint8Array(1 + 32 + 8 + 1 + (params.expiresAt !== null ? 8 : 0));
  const dv = new DataView(data.buffer);
  data[0] = 1;
  data.set(addrEnc.encode(params.beneficiary), 1);
  dv.setBigUint64(33, params.maxAmount, true);
  if (params.expiresAt !== null) {
    data[41] = 1;
    dv.setBigInt64(42, params.expiresAt, true);
  } else {
    data[41] = 0;
  }
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.vault, role: AccountRole.WRITABLE },
      { address: params.authority.address, role: AccountRole.READONLY_SIGNER, signer: params.authority },
      { address: params.rentPayer, role: AccountRole.WRITABLE },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}

export function claimInstruction(params: {
  programAddress: Address;
  vault: Address;
  beneficiary: TransactionSigner;
  vaultAta: Address;
  beneficiaryAta: Address;
  amount: bigint;
}): SignedInstruction {
  const data = new Uint8Array(9);
  data[0] = 2;
  new DataView(data.buffer).setBigUint64(1, params.amount, true);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.vault, role: AccountRole.WRITABLE },
      { address: params.beneficiary.address, role: AccountRole.READONLY_SIGNER, signer: params.beneficiary },
      { address: params.vaultAta, role: AccountRole.WRITABLE },
      { address: params.beneficiaryAta, role: AccountRole.WRITABLE },
      { address: TOKEN_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data,
  };
}
