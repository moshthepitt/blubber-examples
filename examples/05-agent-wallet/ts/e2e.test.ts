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
  getAddressEncoder,
  lamports,
  pipe,
  setTransactionMessageFeePayerSigner,
  signTransactionMessageWithSigners,
  type Address,
  type Instruction,
  type TransactionSigner,
} from '@solana/kit';
import { litesvmConnection } from '@solana/kit-plugin-litesvm';
import {
  AgentError,
  TOKEN_PROGRAM_ADDRESS,
  agentSpendInstruction,
  approveEscalationInstruction,
  closeWalletInstruction,
  executeEscalationInstruction,
  findAgentWalletPda,
  findAta,
  initWalletInstruction,
  proposeEscalationInstruction,
  pruneProposalsInstruction,
  registerSessionInstruction,
  rejectEscalationInstruction,
  revokeSessionInstruction,
  setPausedInstruction,
  updateGuardiansInstruction,
} from './client.ts';
import { AgentWallet, createAgentWalletKit } from './schema.ts';

const PROGRAM_ID = address('AgntWa11et111111111111111111111111111111111');
const walletKit = createAgentWalletKit(PROGRAM_ID);
const SBF_DIR = process.env.SBF_OUT_DIR ?? resolve(import.meta.dirname, '../../../target/sbf-out');
const SO_PATH = resolve(SBF_DIR, 'blubber_example_agent_wallet.so');
const addrEnc = getAddressEncoder();

function makeSplMintData(authority: Address, supply: bigint, decimals: number): Uint8Array {
  const data = new Uint8Array(82);
  const dv = new DataView(data.buffer);
  dv.setUint32(0, 1, true);
  data.set(addrEnc.encode(authority), 4);
  dv.setBigUint64(36, supply, true);
  data[44] = decimals;
  data[45] = 1;
  return data;
}

function makeSplTokenAccountData(mint: Address, owner: Address, amount: bigint): Uint8Array {
  const data = new Uint8Array(165);
  const dv = new DataView(data.buffer);
  data.set(addrEnc.encode(mint), 0);
  data.set(addrEnc.encode(owner), 32);
  dv.setBigUint64(64, amount, true);
  data[108] = 1;
  return data;
}

function readSplTokenBalance(data: Uint8Array): bigint {
  return new DataView(data.buffer, data.byteOffset, data.byteLength).getBigUint64(64, true);
}

describe('05-agent-wallet off-chain 3-level codec & set/list contract', () => {
  it('encodes and decodes 3-level AgentWallet with set sets, mint_limits map, and list(u8) calldata', () => {
    const owner = address('11111111111111111111111111111111');
    const guardian = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
    const agent = address('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL');
    const mint = address('So11111111111111111111111111111111111111112');
    const calldata = new Uint8Array([0xde, 0xad, 0xbe, 0xef, 0x01, 0x02]);

    const bytes = AgentWallet.encode({
      owner,
      salt: 7n,
      vault_bump: 254,
      threshold: 1,
      guardian_epoch: 1,
      next_proposal_id: 2n,
      paused: false,
      active_sessions: 1,
      active_escalations: 1,
      guardians: [guardian],
      sessions: [
        [
          agent,
          {
            expires_at: 2_000_000_000n,
            status: { __kind: 'Active' },
            label: 'dca-bot',
            allowed_programs: [TOKEN_PROGRAM_ADDRESS],
            mint_limits: [
              [
                mint,
                {
                  per_tx_cap: 500n,
                  window_cap: 1_000n,
                  window_secs: 3_600n,
                  window_start: 1_000n,
                  window_spent: 250n,
                },
              ],
            ],
          },
        ],
      ],
      escalations: [
        [
          1n,
          {
            proposer: agent,
            epoch: 1,
            expires_at: 2_000_000_000n,
            amount: 10_000n,
            mint,
            destination: guardian,
            status: { __kind: 'Pending' },
            memo: 'rebalance',
            approvals: [guardian],
            calldata,
          },
        ],
      ],
    });

    const decoded = AgentWallet.decode(bytes);
    assert.equal(decoded.salt, 7n);
    assert.equal(decoded.active_sessions, 1);
    assert.equal(decoded.sessions[0]?.[1].label, 'dca-bot');
    assert.equal(decoded.sessions[0]?.[1].mint_limits[0]?.[1].window_spent, 250n);
    const prop = decoded.escalations[0]?.[1];
    assert.ok(prop !== undefined);
    assert.deepEqual(Array.from(prop.calldata), Array.from(calldata));

    const prefix = AgentWallet.decodeFixedPrefix(
      bytes.subarray(0, AgentWallet.fixedPrefixDataSlice.length),
    );
    assert.equal(prefix.data.owner, owner);
    assert.equal(prefix.data.guardian_epoch, 1);
    assert.equal(prefix.data.active_sessions, 1);
  });
});

describe('05-agent-wallet live LiteSVM E2E', () => {
  const requireSbf = process.env.REQUIRE_SBF === '1' || process.env.SBF_OUT_DIR !== undefined;
  const skipReason =
    !requireSbf && !existsSync(SO_PATH)
      ? `compiled SBF binary not found at ${SO_PATH} (run scripts/sbf-stack-check.sh)`
      : false;

  it('runs full 12-instruction AI-agent wallet & guardian multisig lifecycle', { skip: skipReason }, async () => {
    assert.ok(existsSync(SO_PATH), `SBF binary required but missing at ${SO_PATH}`);
    const client = createClient().use(litesvmConnection());
    client.svm.addProgramFromFile(PROGRAM_ID, SO_PATH);

    const clock = client.svm.getClock();
    clock.unixTimestamp = 1_000n;
    client.svm.setClock(clock);

    const owner = await generateKeyPairSigner();
    const guardianA = await generateKeyPairSigner();
    const guardianB = await generateKeyPairSigner();
    const guardianC = await generateKeyPairSigner();
    const agent = await generateKeyPairSigner();
    const mint = await generateKeyPairSigner();
    const recipientOwner = await generateKeyPairSigner();

    for (const s of [owner, guardianA, guardianB, guardianC, agent]) {
      client.svm.airdrop(s.address, lamports(10_000_000_000n));
    }

    const salt = 42n;
    const [walletPda] = await findAgentWalletPda(owner.address, salt, PROGRAM_ID);
    const walletAta = await findAta(walletPda, mint.address);
    const destAta = await findAta(recipientOwner.address, mint.address);

    client.svm.setAccount({
      address: mint.address,
      data: makeSplMintData(owner.address, 1_000_000n, 6),
      executable: false,
      lamports: lamports(2_000_000n),
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 82n,
    });
    client.svm.setAccount({
      address: walletAta,
      data: makeSplTokenAccountData(mint.address, walletPda, 100_000n),
      executable: false,
      lamports: lamports(2_500_000n),
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 165n,
    });
    client.svm.setAccount({
      address: destAta,
      data: makeSplTokenAccountData(mint.address, recipientOwner.address, 0n),
      executable: false,
      lamports: lamports(2_500_000n),
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 165n,
    });

    const send = async (feePayer: TransactionSigner, ix: Instruction): Promise<void> => {
      const tx = await pipe(
        createTransactionMessage({ version: 0 }),
        (m) => setTransactionMessageFeePayerSigner(feePayer, m),
        (m) => client.svm.setTransactionMessageLifetimeUsingLatestBlockhash(m),
        (m) => appendTransactionMessageInstruction(ix, m),
        (m) => signTransactionMessageWithSigners(m),
      );
      const res = client.svm.sendTransaction(tx);
      if ('err' in res && typeof res.err === 'function') {
        throw new Error(`tx failed: ${res.toString()}`);
      }
    };

    // 1. InitWallet (2-of-3 guardians)
    await send(
      owner,
      initWalletInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        owner,
        payer: owner,
        salt,
        threshold: 2,
        guardians: [guardianA.address, guardianB.address, guardianC.address],
      }),
    );

    // 2. RegisterSession (3-level nested Map -> AgentSession -> Map<Address, SpendWindow> + List + Str)
    await send(
      owner,
      registerSessionInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        owner,
        payer: owner,
        agent: agent.address,
        expiresAt: 10_000n,
        active: true,
        label: 'dca-agent-v1',
        allowedPrograms: [TOKEN_PROGRAM_ADDRESS],
        mintLimits: [
          {
            mint: mint.address,
            perTxCap: 500n,
            windowCap: 1_000n,
            windowSecs: 3_600n,
          },
        ],
      }),
    );

    // 3. AgentSpend within rolling window + verify zero-decode wire view & fixed-prefix fetch!
    await send(
      agent,
      agentSpendInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        agent,
        walletToken: walletAta,
        destinationToken: destAta,
        mint: mint.address,
        amount: 400n,
      }),
    );
    const rawDestAfterSpend = client.svm.getAccount(destAta);
    assert.equal(rawDestAfterSpend.exists, true);
    assert.equal(readSplTokenBalance(rawDestAfterSpend.data), 400n);

    // Zero-decode 3-level nested wire view!
    const rawWallet = client.svm.getAccount(walletPda);
    assert.equal(rawWallet.exists, true);
    const viewed = walletKit.view(rawWallet);
    assert.equal(viewed.data.get('active_sessions'), 1);
    const sessView = viewed.data.get('sessions').get(agent.address);
    assert.equal(sessView?.get('label'), 'dca-agent-v1');
    assert.equal(sessView?.get('mint_limits').get(mint.address)?.get('window_spent'), 400n);
    assert.equal(
      walletKit.viewVerified(rawWallet).data.get('sessions').get(agent.address)?.get('mint_limits').get(mint.address)?.get('window_spent'),
      400n,
    );

    // Fixed-prefix RPC dataSlice helper + where: filter
    const prefixes = await walletKit.fetchFixedPrefix(client, [walletPda]);
    assert.equal(prefixes[0]?.exists, true);
    if (prefixes[0]?.exists) {
      assert.equal(prefixes[0].data.active_sessions, 1);
      assert.equal(prefixes[0].data.paused, false);
    }
    const activeWallets = await walletKit.fetchProgram(client, {
      where: { owner: owner.address, paused: false },
    });
    assert.equal(activeWallets.length, 1);

    // 4. Guardian emergency pause blocks AgentSpend, owner unpauses.
    await send(guardianA, setPausedInstruction({ programAddress: PROGRAM_ID, wallet: walletPda, authority: guardianA, paused: true }));
    await assert.rejects(
      send(
        agent,
        agentSpendInstruction({
          programAddress: PROGRAM_ID,
          wallet: walletPda,
          agent,
          walletToken: walletAta,
          destinationToken: destAta,
          mint: mint.address,
          amount: 100n,
        }),
      ),
      new RegExp(`custom program error: 0x${AgentError.WalletPaused.toString(16)}`),
    );
    await send(owner, setPausedInstruction({ programAddress: PROGRAM_ID, wallet: walletPda, authority: owner, paused: false }));

    // 5. ProposeEscalation with binary calldata (`b.list(b.u8())`), 2 approvals, ExecuteEscalation!
    const calldata = new Uint8Array([0xca, 0xfe, 0xba, 0xbe, 0x99]);
    await send(
      agent,
      proposeEscalationInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        proposer: agent,
        payer: agent,
        mint: mint.address,
        destination: destAta,
        amount: 25_000n,
        expiresAt: 8_000n,
        memo: 'treasury rebalance',
        calldata,
      }),
    );
    await send(guardianA, approveEscalationInstruction({ programAddress: PROGRAM_ID, wallet: walletPda, guardian: guardianA, payer: guardianA, proposalId: 1n }));
    await send(guardianB, approveEscalationInstruction({ programAddress: PROGRAM_ID, wallet: walletPda, guardian: guardianB, payer: guardianB, proposalId: 1n }));
    await send(
      guardianA,
      executeEscalationInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        executor: guardianA,
        walletToken: walletAta,
        destinationToken: destAta,
        proposalId: 1n,
      }),
    );

    const fetched = await walletKit.fetch(client, walletPda);
    const executedProposal = fetched.data.escalations.find(([id]) => id === 1n)?.[1];
    assert.equal(executedProposal?.status.__kind, 'Executed');
    assert.deepEqual(Array.from(executedProposal?.calldata ?? []), Array.from(calldata));
    const rawDestAfterExec = client.svm.getAccount(destAta);
    assert.equal(rawDestAfterExec.exists, true);
    assert.equal(readSplTokenBalance(rawDestAfterExec.data), 25_400n);

    // 6. Propose #2 (rejected by guardian) + #3 (invalidated by UpdateGuardians) -> PruneProposals + RevokeSession + CloseWallet!
    await send(
      agent,
      proposeEscalationInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        proposer: agent,
        payer: agent,
        mint: mint.address,
        destination: destAta,
        amount: 2_000n,
        expiresAt: 8_000n,
        memo: 'rejected hostile proposal',
        calldata: new Uint8Array([0xfe]),
      }),
    );
    await send(
      guardianB,
      rejectEscalationInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        authority: guardianB,
        proposalId: 2n,
      }),
    );
    const afterReject = await walletKit.fetch(client, walletPda);
    assert.equal(afterReject.data.escalations.find(([id]) => id === 2n)?.[1].status.__kind, 'Rejected');

    await send(
      owner,
      proposeEscalationInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        proposer: owner,
        payer: owner,
        mint: mint.address,
        destination: destAta,
        amount: 1_000n,
        expiresAt: 8_000n,
        memo: 'stale after rotation',
        calldata: new Uint8Array([1, 2]),
      }),
    );
    await send(
      owner,
      updateGuardiansInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        owner,
        payer: owner,
        newThreshold: 2,
        guardians: [guardianA.address, guardianB.address],
      }),
    );

    const beforePrune = client.svm.getAccount(walletPda);
    assert.equal(beforePrune.exists, true);
    await send(
      guardianA,
      pruneProposalsInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        authority: guardianA,
        recipient: owner.address,
      }),
    );
    const afterPrune = client.svm.getAccount(walletPda);
    assert.equal(afterPrune.exists, true);
    assert.ok(afterPrune.data.length < beforePrune.data.length);

    await send(
      guardianB,
      revokeSessionInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        authority: guardianB,
        recipient: owner.address,
        agent: agent.address,
      }),
    );
    await send(
      owner,
      closeWalletInstruction({
        programAddress: PROGRAM_ID,
        wallet: walletPda,
        owner,
        destination: owner.address,
      }),
    );
    assert.equal(client.svm.getAccount(walletPda).exists, false);
  });
});
