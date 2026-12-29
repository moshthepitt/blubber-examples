import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { address } from '@solana/kit';
import {
  getBalanceLedgerDataCodec,
  getTreasuryLedgerDataCodec,
} from './codama-accounts.ts';
import { BalanceLedger, TreasuryLedger } from './schema.ts';

describe('06-anchor-dropin TypeScript schema & Codama adapter', () => {
  it('roundtrips TreasuryLedger through both Blubber schema and Codama codec', () => {
    const authority = address('11111111111111111111111111111111');
    const alice = address('22222222222222222222222222222222222222222222');
    const bob = address('33333333333333333333333333333333333333333333');

    const input = {
      authority,
      fee_bps: 75,
      balances: [
        [alice, 1_000n],
        [bob, 2_500n],
      ] as [typeof alice, bigint][],
      notes: ['migrated', 'invoice-42'],
    };

    const codamaCodec = getTreasuryLedgerDataCodec();
    const bytes = codamaCodec.encode(input);
    const decoded = TreasuryLedger.decode(bytes);
    const decodedViaCodama = codamaCodec.decode(bytes);
    const view = TreasuryLedger.view(bytes);
    const verified = TreasuryLedger.viewVerified(bytes);

    assert.equal(decoded.authority, authority);
    assert.equal(decoded.fee_bps, 75);
    assert.deepEqual(decoded.notes, ['migrated', 'invoice-42']);
    assert.deepEqual(decoded.balances, [
      [alice, 1_000n],
      [bob, 2_500n],
    ]);
    assert.equal(view.get('balances').get(alice), 1_000n);
    assert.equal(view.get('balances').get(bob), 2_500n);
    assert.equal(verified.get('balances').get(alice), 1_000n);
    assert.deepEqual(decodedViaCodama, decoded);
  });

  it('roundtrips BalanceLedger through the generated Codama codec', () => {
    const authority = address('11111111111111111111111111111111');
    const holder = address('44444444444444444444444444444444444444444444');

    const codamaCodec = getBalanceLedgerDataCodec();
    const bytes = BalanceLedger.encode({
      authority,
      fee_bps: 50,
      balances: [[holder, 9_999n]],
    });
    const decoded = codamaCodec.decode(bytes);
    const view = BalanceLedger.view(bytes);
    const verified = BalanceLedger.viewVerified(bytes);

    assert.equal(decoded.authority, authority);
    assert.equal(decoded.fee_bps, 50);
    assert.deepEqual(decoded.balances, [[holder, 9_999n]]);
    assert.equal(view.get('balances').get(holder), 9_999n);
    assert.equal(verified.get('balances').get(holder), 9_999n);
  });
});
