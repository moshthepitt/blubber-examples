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
const encoder = new TextEncoder();
const addressEncoder = getAddressEncoder();

const I64_MIN = -(1n << 63n);
const I64_MAX = (1n << 63n) - 1n;

function assertU16(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 0xffff) {
    throw new RangeError(`${name} out of u16 range: ${v}`);
  }
  return v;
}

function assertU32(v: number, name: string): number {
  if (!Number.isInteger(v) || v < 0 || v > 0xffff_ffff) {
    throw new RangeError(`${name} out of u32 range: ${v}`);
  }
  return v;
}

function assertI64(v: bigint, name: string): bigint {
  if (typeof v !== 'bigint') {
    throw new TypeError(`${name} must be a bigint`);
  }
  if (v < I64_MIN || v > I64_MAX) {
    throw new RangeError(`${name} out of i64 range: ${v}`);
  }
  return v;
}

function pushU16Str(parts: Uint8Array[], value: string): void {
  const bytes = encoder.encode(value);
  if (bytes.length > 0xffff) {
    throw new RangeError(`string exceeds u16 length prefix (${bytes.length} bytes)`);
  }
  const len = new Uint8Array(2);
  new DataView(len.buffer).setUint16(0, bytes.length, true);
  parts.push(len, bytes);
}

function concatBytes(parts: readonly Uint8Array[]): Uint8Array {
  let total = 0;
  for (const p of parts) total += p.length;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const p of parts) {
    out.set(p, offset);
    offset += p.length;
  }
  return out;
}

export async function findBoardPda(
  owner: Address,
  programAddress: Address,
): Promise<readonly [Address, number]> {
  const [pda, bump] = await getProgramDerivedAddress({
    programAddress,
    seeds: [encoder.encode('board'), addressEncoder.encode(owner)],
  });
  return [pda, bump];
}

export function createBoardInstruction(params: {
  programAddress: Address;
  board: Address;
  owner: TransactionSigner;
  payer: TransactionSigner;
  title: string;
}): SignedInstruction {
  const parts: Uint8Array[] = [new Uint8Array([0])];
  pushU16Str(parts, params.title);
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}

export function addTaskInstruction(params: {
  programAddress: Address;
  board: Address;
  owner: TransactionSigner;
  payer: TransactionSigner;
  dueAt: bigint | null;
  body: string;
  tag: string | null;
}): SignedInstruction {
  const parts: Uint8Array[] = [new Uint8Array([1])];
  if (params.dueAt !== null) {
    const buf = new Uint8Array(9);
    buf[0] = 1;
    new DataView(buf.buffer).setBigInt64(1, assertI64(params.dueAt, 'dueAt'), true);
    parts.push(buf);
  } else {
    parts.push(new Uint8Array([0]));
  }
  pushU16Str(parts, params.body);
  if (params.tag !== null) {
    parts.push(new Uint8Array([1]));
    pushU16Str(parts, params.tag);
  } else {
    parts.push(new Uint8Array([0]));
  }
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}

export type TaskStatusArg =
  | { kind: 'open' }
  | { kind: 'blocked'; reasonCode: number; blockedBy: Address }
  | { kind: 'done'; completedAt: bigint };

export type TagAction =
  | { kind: 'keep' }
  | { kind: 'clear' }
  | { kind: 'set'; value: string };

export function updateTaskInstruction(params: {
  programAddress: Address;
  board: Address;
  owner: TransactionSigner;
  payer: TransactionSigner;
  index: number;
  status: TaskStatusArg;
  body?: string;
  tag?: TagAction;
}): SignedInstruction {
  const parts: Uint8Array[] = [];
  const head = new Uint8Array(5);
  head[0] = 2;
  new DataView(head.buffer).setUint32(1, assertU32(params.index, 'index'), true);
  parts.push(head);

  if (params.status.kind === 'open') {
    parts.push(new Uint8Array([0]));
  } else if (params.status.kind === 'blocked') {
    const buf = new Uint8Array(1 + 2 + 32);
    buf[0] = 1;
    new DataView(buf.buffer).setUint16(1, assertU16(params.status.reasonCode, 'reasonCode'), true);
    buf.set(addressEncoder.encode(params.status.blockedBy), 3);
    parts.push(buf);
  } else {
    const buf = new Uint8Array(1 + 8);
    buf[0] = 2;
    new DataView(buf.buffer).setBigInt64(1, assertI64(params.status.completedAt, 'completedAt'), true);
    parts.push(buf);
  }

  if (params.body !== undefined) {
    parts.push(new Uint8Array([1]));
    pushU16Str(parts, params.body);
  } else {
    parts.push(new Uint8Array([0]));
  }

  const tagAction = params.tag ?? { kind: 'keep' };
  if (tagAction.kind === 'keep') {
    parts.push(new Uint8Array([0]));
  } else if (tagAction.kind === 'clear') {
    parts.push(new Uint8Array([1]));
  } else {
    parts.push(new Uint8Array([2]));
    pushU16Str(parts, tagAction.value);
  }

  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    data: concatBytes(parts),
  };
}

export function markTaskDoneInstruction(params: {
  programAddress: Address;
  board: Address;
  owner: TransactionSigner;
  payer: TransactionSigner;
  index: number;
  completedAt: bigint;
}): SignedInstruction {
  return updateTaskInstruction({
    programAddress: params.programAddress,
    board: params.board,
    owner: params.owner,
    payer: params.payer,
    index: params.index,
    status: { kind: 'done', completedAt: params.completedAt },
  });
}

export function pruneCompletedInstruction(params: {
  programAddress: Address;
  board: Address;
  owner: TransactionSigner;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
    ],
    data: new Uint8Array([3]),
  };
}

export function setArchivedInstruction(params: {
  programAddress: Address;
  board: Address;
  owner: TransactionSigner;
  archived: boolean;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
    ],
    data: new Uint8Array([4, params.archived ? 1 : 0]),
  };
}

export function closeBoardInstruction(params: {
  programAddress: Address;
  board: Address;
  owner: TransactionSigner;
  destination: Address;
}): SignedInstruction {
  return {
    programAddress: params.programAddress,
    accounts: [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.destination, role: AccountRole.WRITABLE },
    ],
    data: new Uint8Array([5]),
  };
}
