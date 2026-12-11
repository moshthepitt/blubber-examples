import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, it } from 'node:test';
import {
  address,
  appendTransactionMessageInstruction,
  createClient,
  createTransactionMessage,
  generateKeyPairSigner,
  lamports,
  pipe,
  setTransactionMessageFeePayerSigner,
  signTransactionMessageWithSigners,
  type Instruction,
} from '@solana/kit';
import { litesvmConnection } from '@solana/kit-plugin-litesvm';
import {
  addTaskInstruction,
  closeBoardInstruction,
  createBoardInstruction,
  findBoardPda,
  markTaskDoneInstruction,
  pruneCompletedInstruction,
  setArchivedInstruction,
} from './client.ts';
import {
  Board,
  decodeBoard,
  decodeBoardFixedPrefix,
  fetchBoard,
  fetchProgramBoardFixedPrefixes,
  fetchProgramBoards,
} from './schema.ts';

const PROGRAM_ID = address('TodoNotes1111111111111111111111111111111111');
const SBF_DIR = process.env.SBF_OUT_DIR ?? resolve(import.meta.dirname, '../../../target/sbf-out');
const SO_PATH = resolve(SBF_DIR, 'blubber_example_todo_notes.so');

describe('01-todo-notes off-chain codec & contract', () => {
  it('roundtrips Board with padded TaskStatus enum and Option/FixedOption fields', () => {
    const owner = address('11111111111111111111111111111111');
    const bytes = Board.encode({
      owner,
      bump: 254,
      archived: false,
      next_id: 2,
      title: 'Off-chain test',
      tasks: [
        {
          id: 0,
          due_at: 1_800_000_000n,
          status: { __kind: 'Blocked', reason_code: 42, blocked_by: owner },
          body: 'Fix stack frames',
          tag: 'sbf',
        },
        {
          id: 1,
          due_at: null,
          status: { __kind: 'Open' },
          body: 'Ship examples',
          tag: null,
        },
      ],
    });
    const decoded = Board.decode(bytes);
    assert.equal(decoded.title, 'Off-chain test');
    assert.equal(decoded.tasks.length, 2);
    assert.deepEqual(decoded.tasks[0]?.status, {
      __kind: 'Blocked',
      reason_code: 42,
      blocked_by: owner,
    });
    assert.equal(decoded.tasks[1]?.tag, null);
  });
});

describe('01-todo-notes live LiteSVM E2E', () => {
  const requireSbf = process.env.REQUIRE_SBF === '1';
  const skipReason =
    !requireSbf && !existsSync(SO_PATH)
      ? `compiled SBF binary not found at ${SO_PATH} (run scripts/sbf-stack-check.sh)`
      : false;

  it('creates, adds, prunes with refund, filters via where/fixed-prefix, and closes', { skip: skipReason }, async () => {
    assert.ok(existsSync(SO_PATH), `REQUIRE_SBF=1 but missing ${SO_PATH}`);
    const client = createClient().use(litesvmConnection());
    client.svm.addProgramFromFile(PROGRAM_ID, SO_PATH);

    const owner = await generateKeyPairSigner();
    client.svm.airdrop(owner.address, lamports(10_000_000_000n));
    const [boardPda] = await findBoardPda(owner.address, PROGRAM_ID);

    const send = async (ix: Instruction): Promise<void> => {
      const tx = await pipe(
        createTransactionMessage({ version: 0 }),
        (m) => setTransactionMessageFeePayerSigner(owner, m),
        (m) => client.svm.setTransactionMessageLifetimeUsingLatestBlockhash(m),
        (m) => appendTransactionMessageInstruction(ix, m),
        (m) => signTransactionMessageWithSigners(m),
      );
      const res = client.svm.sendTransaction(tx);
      if ('err' in res && typeof res.err === 'function') {
        throw new Error(`tx failed: ${res.toString()}`);
      }
    };

    await send(
      createBoardInstruction({
        programAddress: PROGRAM_ID,
        board: boardPda,
        owner,
        payer: owner,
        title: 'Launch Checklist',
      }),
    );
    await send(
      addTaskInstruction({
        programAddress: PROGRAM_ID,
        board: boardPda,
        owner,
        payer: owner,
        dueAt: 1_800_000_000n,
        body: 'Verify contracts',
        tag: 'ci',
      }),
    );
    await send(
      addTaskInstruction({
        programAddress: PROGRAM_ID,
        board: boardPda,
        owner,
        payer: owner,
        dueAt: null,
        body: 'Publish crates',
        tag: null,
      }),
    );

    const fetched = await fetchBoard(client, boardPda, { programAddress: PROGRAM_ID });
    assert.equal(fetched.data.title, 'Launch Checklist');
    assert.equal(fetched.data.tasks.length, 2);

    const raw = client.svm.getAccount(boardPda);
    assert.equal(raw.exists, true);
    const decoded = decodeBoard(raw, { programAddress: PROGRAM_ID });
    const prefix = decodeBoardFixedPrefix(raw, { programAddress: PROGRAM_ID });
    assert.equal(decoded.data.owner, owner.address);
    assert.equal(prefix.data.archived, false);
    assert.equal(prefix.data.next_id, 2);

    const activeBoards = await fetchProgramBoards(client, PROGRAM_ID, {
      where: { owner: owner.address, archived: false },
    });
    assert.equal(activeBoards.length, 1);
    const archivedBoards = await fetchProgramBoards(client, PROGRAM_ID, {
      where: { owner: owner.address, archived: true },
    });
    assert.equal(archivedBoards.length, 0);

    const prefixes = await fetchProgramBoardFixedPrefixes(client, PROGRAM_ID, {
      where: { archived: false },
    });
    assert.equal(prefixes.length, 1);
    assert.equal(prefixes[0]?.data.next_id, 2);

    // Mark task 0 done and prune.
    await send(
      markTaskDoneInstruction({
        programAddress: PROGRAM_ID,
        board: boardPda,
        owner,
        payer: owner,
        index: 0,
        completedAt: 1_800_000_500n,
      }),
    );
    const boardBeforePrune = client.svm.getAccount(boardPda);
    assert.equal(boardBeforePrune.exists, true);
    const lenBeforePrune = boardBeforePrune.data.length;
    const lamportsBeforePrune = boardBeforePrune.lamports;

    await send(pruneCompletedInstruction({ programAddress: PROGRAM_ID, board: boardPda, owner }));

    const boardAfterPrune = client.svm.getAccount(boardPda);
    assert.equal(boardAfterPrune.exists, true);
    assert.ok(boardAfterPrune.data.length < lenBeforePrune, 'prune must shrink board account');
    assert.ok(
      boardAfterPrune.lamports < lamportsBeforePrune,
      'prune must refund excess rent lamports to owner',
    );

    const afterPrune = await fetchBoard(client, boardPda, { programAddress: PROGRAM_ID });
    assert.equal(afterPrune.data.tasks.length, 1);
    assert.equal(afterPrune.data.tasks[0]?.body, 'Publish crates');

    // Archive and close cleanly.
    await send(
      setArchivedInstruction({
        programAddress: PROGRAM_ID,
        board: boardPda,
        owner,
        archived: true,
      }),
    );
    await send(
      closeBoardInstruction({
        programAddress: PROGRAM_ID,
        board: boardPda,
        owner,
        destination: owner.address,
      }),
    );
    const closed = client.svm.getAccount(boardPda);
    assert.equal(closed.exists, false);
  });
});
