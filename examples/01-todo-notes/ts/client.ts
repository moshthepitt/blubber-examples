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
import { TodoIxSchema, type TagActionInput, type TaskStatusInput } from './schema.ts';

export { TodoIxSchema };

export type SignedInstruction = Instruction<Address, readonly (AccountMeta | AccountSignerMeta)[]>;

export const SYSTEM_PROGRAM_ADDRESS = address('11111111111111111111111111111111');
const encoder = new TextEncoder();
const addressEncoder = getAddressEncoder();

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
  return kitInstruction(TodoIxSchema, params.programAddress).build(
    [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    { __kind: 'CreateBoard', title: params.title },
  );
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
  return kitInstruction(TodoIxSchema, params.programAddress).build(
    [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'AddTask',
      due_at: params.dueAt,
      body: params.body,
      tag: params.tag,
    },
  );
}

export type TaskStatusArg =
  | { kind: 'open' }
  | { kind: 'blocked'; reasonCode: number; blockedBy: Address }
  | { kind: 'done'; completedAt: bigint };

export type TagAction =
  | { kind: 'keep' }
  | { kind: 'clear' }
  | { kind: 'set'; value: string };

function toTaskStatus(status: TaskStatusArg): TaskStatusInput {
  if (status.kind === 'open') return { __kind: 'Open' };
  if (status.kind === 'blocked') {
    return {
      __kind: 'Blocked',
      reason_code: status.reasonCode,
      blocked_by: status.blockedBy,
    };
  }
  return { __kind: 'Done', completed_at: status.completedAt };
}

function toTagAction(tag: TagAction): TagActionInput {
  if (tag.kind === 'keep') return { __kind: 'Keep' };
  if (tag.kind === 'clear') return { __kind: 'Clear' };
  return { __kind: 'Set', value: tag.value };
}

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
  return kitInstruction(TodoIxSchema, params.programAddress).build(
    [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: params.payer },
      { address: SYSTEM_PROGRAM_ADDRESS, role: AccountRole.READONLY },
    ],
    {
      __kind: 'UpdateTask',
      value: {
        index: params.index,
        status: toTaskStatus(params.status),
        body: params.body ?? null,
        tag: toTagAction(params.tag ?? { kind: 'keep' }),
      },
    },
  );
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
  return kitInstruction(TodoIxSchema, params.programAddress).build(
    [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.WRITABLE_SIGNER, signer: params.owner },
    ],
    { __kind: 'PruneCompleted' },
  );
}

export function setArchivedInstruction(params: {
  programAddress: Address;
  board: Address;
  owner: TransactionSigner;
  archived: boolean;
}): SignedInstruction {
  return kitInstruction(TodoIxSchema, params.programAddress).build(
    [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
    ],
    { __kind: 'SetArchived', archived: params.archived },
  );
}

export function closeBoardInstruction(params: {
  programAddress: Address;
  board: Address;
  owner: TransactionSigner;
  destination: Address;
}): SignedInstruction {
  return kitInstruction(TodoIxSchema, params.programAddress).build(
    [
      { address: params.board, role: AccountRole.WRITABLE },
      { address: params.owner.address, role: AccountRole.READONLY_SIGNER, signer: params.owner },
      { address: params.destination, role: AccountRole.WRITABLE },
    ],
    { __kind: 'CloseBoard' },
  );
}
