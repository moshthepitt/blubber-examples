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
import { BlubberError } from 'blubber-client';
import { viewBlubberAccount } from 'blubber-client/kit';
import { viewAccount } from 'blubber-client/view';
import {
  ClobError,
  MAX_FILLS_PER_IX,
  OrderType,
  ReclaimTarget,
  SelfTradeBehavior,
  Side,
  TOKEN_PROGRAM_ADDRESS,
  batchUpdateInstruction,
  cancelOrderInstruction,
  closeMarketInstruction,
  closeSeatInstruction,
  createMarketInstruction,
  decodeAskKey,
  decodeBidKey,
  depositInstruction,
  encodeAskKey,
  encodeBidKey,
  findAsksPda,
  findAta,
  findBidsPda,
  findMarketPda,
  findSeatsPda,
  openSeatInstruction,
  placeOrderInstruction,
  reclaimRentInstruction,
  setPausedInstruction,
  swapInstruction,
  withdrawFeesInstruction,
  withdrawInstruction,
} from './client.ts';
import {
  AccountsRegistry,
  AsksBook,
  BidsBook,
  MarketHeader,
  Seats,
  decodeMarketHeader,
  decodeMarketHeaderFixedPrefix,
  fetchAllAccountsRegistry,
  fetchAllMarketHeaderFixedPrefixes,
  fetchAllMaybeAccountsRegistry,
  fetchMarketHeader,
  fetchProgramAccountsRegistry,
  fetchProgramMarketHeaderFixedPrefixes,
  fetchSeats,
} from './schema.ts';

const PROGRAM_ID = address('CLoBMarket111111111111111111111111111111111');
const SBF_DIR = process.env.SBF_OUT_DIR ?? resolve(import.meta.dirname, '../../../target/sbf-out');
const SO_PATH = resolve(SBF_DIR, 'blubber_example_clob.so');
const addrEnc = getAddressEncoder();
const U64_MAX = 0xffff_ffff_ffff_ffffn;

function customErrorPattern(code: ClobError): RegExp {
  return new RegExp(`custom program error: 0x${code.toString(16)}`);
}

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

describe('04-clob off-chain codec, keys & AccountsRegistry', () => {
  it('roundtrips price-time keys and places best bid / best ask at map tail', () => {
    const cases: readonly (readonly [bigint, bigint])[] = [
      [0n, 0n],
      [1n, 1n],
      [100n, 42n],
      [U64_MAX, 0n],
      [0n, U64_MAX],
      [U64_MAX, U64_MAX],
    ];
    for (const [priceTicks, seq] of cases) {
      const bidKey = encodeBidKey(priceTicks, seq);
      assert.deepEqual(decodeBidKey(bidKey), { priceTicks, seq });

      const askKey = encodeAskKey(priceTicks, seq);
      assert.deepEqual(decodeAskKey(askKey), { priceTicks, seq });
    }

    // Bid priority: higher price wins; equal price -> earlier seq wins (larger u128 sits at tail).
    assert.ok(encodeBidKey(101n, 99n) > encodeBidKey(100n, 1n));
    assert.ok(encodeBidKey(100n, 1n) > encodeBidKey(100n, 2n));

    // Ask priority: lower price wins; equal price -> earlier seq wins (larger u128 sits at tail).
    assert.ok(encodeAskKey(100n, 99n) > encodeAskKey(101n, 1n));
    assert.ok(encodeAskKey(105n, 1n) > encodeAskKey(105n, 2n));

    // Reject non-bigint and out-of-range integers before bit packing.
    assert.throws(() => encodeBidKey(100 as unknown as bigint, 1n), TypeError);
    assert.throws(() => decodeBidKey(100 as unknown as bigint), TypeError);
    assert.throws(() => encodeBidKey(-1n, 1n), RangeError);
    assert.throws(() => encodeBidKey(1n, U64_MAX + 1n), RangeError);
    assert.throws(() => encodeAskKey(U64_MAX + 1n, 1n), RangeError);
    assert.throws(() => decodeBidKey(-1n), RangeError);
    assert.throws(() => decodeAskKey(1n << 128n), RangeError);
  });

  it('rejects wrong owner and executable accounts in viewBlubberAccount and validates maxFills', async () => {
    const market = address('11111111111111111111111111111111');
    const wrongOwner = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
    const bidsBytes = BidsBook.encode({
      market,
      bump: 254,
      orders: [],
    });

    assert.throws(
      () =>
        viewBlubberAccount(
          {
            address: market,
            data: bidsBytes,
            executable: false,
            lamports: lamports(1_000_000n),
            programAddress: wrongOwner,
            space: BigInt(bidsBytes.length),
          },
          BidsBook,
          { programAddress: PROGRAM_ID },
        ),
      (err: unknown) => err instanceof BlubberError && err.kind === 'WrongOwner',
    );

    assert.throws(
      () =>
        viewBlubberAccount(
          {
            address: market,
            data: bidsBytes,
            executable: true,
            lamports: lamports(1_000_000n),
            programAddress: PROGRAM_ID,
            space: BigInt(bidsBytes.length),
          },
          BidsBook,
          { programAddress: PROGRAM_ID },
        ),
      (err: unknown) => err instanceof BlubberError && err.kind === 'Unauthorized',
    );

    const signer = await generateKeyPairSigner();
    assert.throws(
      () =>
        placeOrderInstruction({
          programAddress: PROGRAM_ID,
          market,
          bids: market,
          asks: market,
          seats: market,
          trader: signer,
          side: Side.Bid,
          orderType: OrderType.Limit,
          priceTicks: 100n,
          baseLots: 1n,
          clientOrderId: 1n,
          maxFills: MAX_FILLS_PER_IX + 1,
        }),
      RangeError,
    );
    assert.throws(
      () =>
        swapInstruction({
          programAddress: PROGRAM_ID,
          market,
          oppositeBook: market,
          seats: market,
          taker: signer,
          takerBaseAta: market,
          takerQuoteAta: market,
          baseVault: market,
          quoteVault: market,
          side: Side.Bid,
          limitPriceTicks: 100n,
          baseLots: 1n,
          maxInAtoms: 1_000n,
          minOutAtoms: 1n,
          maxFills: MAX_FILLS_PER_IX + 1,
        }),
      RangeError,
    );
  });

  it('encodes/decodes MarketHeader, BidsBook, AsksBook, Seats & AccountsRegistry and supports zero-decode views', () => {
    const auth = address('11111111111111111111111111111111');
    const mint = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');

    const headerBytes = MarketHeader.encode({
      authority: auth,
      base_mint: mint,
      quote_mint: auth,
      base_vault: mint,
      quote_vault: auth,
      bump: 255,
      bids_bump: 254,
      asks_bump: 253,
      seats_bump: 252,
      base_vault_bump: 251,
      quote_vault_bump: 250,
      paused: false,
      closing: false,
      taker_fee_bps: 25,
      base_lot_size: 100n,
      quote_lot_size: 1n,
      tick_size: 10n,
      next_seq: 7n,
      collected_quote_fees: 42n,
      total_base_locked: 1_000n,
      total_quote_locked: 50_000n,
      active_bids: 2,
      active_asks: 1,
      active_seats: 2,
      label: 'SOL/USDC',
    });
    const decodedHeader = AccountsRegistry.decode(headerBytes);
    assert.equal(decodedHeader.namespace, MarketHeader.namespace);
    if (decodedHeader.namespace === MarketHeader.namespace) {
      assert.equal(decodedHeader.data.label, 'SOL/USDC');
      assert.equal(decodedHeader.data.taker_fee_bps, 25);
    }

    const lowBidKey = encodeBidKey(99n, 2n);
    const bestBidKey = encodeBidKey(100n, 1n);
    const bidsBytes = BidsBook.encode({
      market: auth,
      bump: 254,
      orders: [
        [lowBidKey, { maker: auth, base_lots: 5n, client_order_id: 10n }],
        [bestBidKey, { maker: mint, base_lots: 12n, client_order_id: 11n }],
      ],
    });
    const decodedBids = AccountsRegistry.decode(bidsBytes);
    assert.equal(decodedBids.namespace, BidsBook.namespace);

    // Zero-decode raw wire view from blubber-client/view: O(log N) lookup & O(1) tail BBO.
    const bidsView = viewAccount(BidsBook, bidsBytes);
    const bidsMap = bidsView.get('orders');
    assert.equal(bidsMap.len, 2);
    assert.equal(bidsMap.get(bestBidKey)?.get('base_lots'), 12n);
    assert.equal(bidsMap.get(lowBidKey)?.get('client_order_id'), 10n);
    assert.equal(bidsMap.get(encodeBidKey(105n, 1n)), undefined);
    const tailBid = bidsMap.last();
    assert.ok(tailBid !== undefined);
    assert.equal(tailBid[0], bestBidKey);
    assert.equal(tailBid[1].get('maker'), mint);

    const asksBytes = AsksBook.encode({
      market: auth,
      bump: 253,
      orders: [[encodeAskKey(105n, 3n), { maker: auth, base_lots: 8n, client_order_id: 20n }]],
    });
    assert.equal(AccountsRegistry.decode(asksBytes).namespace, AsksBook.namespace);

    const seatsBytes = Seats.encode({
      market: auth,
      bump: 252,
      entries: [
        [
          auth,
          {
            base_free: 100n,
            base_locked: 200n,
            quote_free: 3_000n,
            quote_locked: 4_000n,
            open_orders: 1n,
          },
        ],
      ],
    });
    const decodedSeats = AccountsRegistry.decode(seatsBytes);
    assert.equal(decodedSeats.namespace, Seats.namespace);
    if (decodedSeats.namespace === Seats.namespace) {
      assert.equal(decodedSeats.data.entries.length, 1);
      assert.equal(decodedSeats.data.entries[0]?.[1].quote_locked, 4_000n);
    }
    assert.equal(AccountsRegistry.accounts.length, 4);
  });
});

describe('04-clob live LiteSVM E2E', () => {
  const requireSbf = process.env.REQUIRE_SBF === '1' || process.env.SBF_OUT_DIR !== undefined;
  const skipReason =
    !requireSbf && !existsSync(SO_PATH)
      ? `compiled SBF binary not found at ${SO_PATH} (run scripts/sbf-stack-check.sh)`
      : false;

  it('runs full 13-instruction CLOB lifecycle, raw-wire views, prefix streaming, and crankless wallet swap', { skip: skipReason }, async () => {
    assert.ok(existsSync(SO_PATH), `SBF binary required but missing at ${SO_PATH}`);
    const client = createClient().use(litesvmConnection());
    client.svm.addProgramFromFile(PROGRAM_ID, SO_PATH);

    const authority = await generateKeyPairSigner();
    const rentRecipient = await generateKeyPairSigner();
    const alice = await generateKeyPairSigner();
    const bob = await generateKeyPairSigner();
    const charlie = await generateKeyPairSigner();
    const baseMint = await generateKeyPairSigner();
    const quoteMint = await generateKeyPairSigner();

    client.svm.airdrop(authority.address, lamports(10_000_000_000n));
    client.svm.airdrop(rentRecipient.address, lamports(1_000_000n));
    client.svm.airdrop(alice.address, lamports(5_000_000_000n));
    client.svm.airdrop(bob.address, lamports(5_000_000_000n));
    client.svm.airdrop(charlie.address, lamports(5_000_000_000n));

    const marketParams = {
      baseLotSize: 100n,
      quoteLotSize: 1n,
      tickSize: 10n,
      takerFeeBps: 25,
    };
    const [marketPda] = await findMarketPda(
      authority.address,
      baseMint.address,
      quoteMint.address,
      marketParams,
      PROGRAM_ID,
    );
    const [bidsPda] = await findBidsPda(marketPda, PROGRAM_ID);
    const [asksPda] = await findAsksPda(marketPda, PROGRAM_ID);
    const [seatsPda] = await findSeatsPda(marketPda, PROGRAM_ID);

    const baseVault = await findAta(marketPda, baseMint.address);
    const quoteVault = await findAta(marketPda, quoteMint.address);

    const aliceBaseAta = await findAta(alice.address, baseMint.address);
    const aliceQuoteAta = await findAta(alice.address, quoteMint.address);
    const bobBaseAta = await findAta(bob.address, baseMint.address);
    const bobQuoteAta = await findAta(bob.address, quoteMint.address);
    const charlieBaseAta = await findAta(charlie.address, baseMint.address);
    const charlieQuoteAta = await findAta(charlie.address, quoteMint.address);
    const authorityBaseAta = await findAta(authority.address, baseMint.address);
    const authorityQuoteAta = await findAta(authority.address, quoteMint.address);

    const seedMint = (mintAddr: Address): void => {
      client.svm.setAccount({
        address: mintAddr,
        data: makeSplMintData(authority.address, 100_000_000n, 6),
        executable: false,
        lamports: lamports(2_000_000n),
        programAddress: TOKEN_PROGRAM_ADDRESS,
        space: 82n,
      });
    };
    const seedAta = (ataAddr: Address, mintAddr: Address, ownerAddr: Address, amount: bigint): void => {
      client.svm.setAccount({
        address: ataAddr,
        data: makeSplTokenAccountData(mintAddr, ownerAddr, amount),
        executable: false,
        lamports: lamports(2_500_000n),
        programAddress: TOKEN_PROGRAM_ADDRESS,
        space: 165n,
      });
    };

    seedMint(baseMint.address);
    seedMint(quoteMint.address);
    seedAta(aliceBaseAta, baseMint.address, alice.address, 10_000n);
    seedAta(aliceQuoteAta, quoteMint.address, alice.address, 1_000_000n);
    seedAta(bobBaseAta, baseMint.address, bob.address, 10_000n);
    seedAta(bobQuoteAta, quoteMint.address, bob.address, 1_000_000n);
    seedAta(charlieBaseAta, baseMint.address, charlie.address, 5_000n);
    seedAta(charlieQuoteAta, quoteMint.address, charlie.address, 1_000_000n);
    seedAta(authorityBaseAta, baseMint.address, authority.address, 0n);
    seedAta(authorityQuoteAta, quoteMint.address, authority.address, 0n);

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

    // 1. CreateMarket (baseLotSize=100, quoteLotSize=1, tickSize=10, takerFeeBps=25).
    await send(
      authority,
      createMarketInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        bids: bidsPda,
        asks: asksPda,
        seats: seatsPda,
        baseMint: baseMint.address,
        quoteMint: quoteMint.address,
        baseVault,
        quoteVault,
        authority,
        payer: authority,
        baseLotSize: 100n,
        quoteLotSize: 1n,
        tickSize: 10n,
        takerFeeBps: 25,
        label: 'SOL/USDC',
      }),
    );

    const initialHeader = await fetchMarketHeader(client, marketPda, { programAddress: PROGRAM_ID });
    assert.equal(initialHeader.data.label, 'SOL/USDC');
    assert.equal(initialHeader.data.next_seq, 1n);
    assert.equal(initialHeader.data.taker_fee_bps, 25);
    assert.equal(initialHeader.data.paused, false);
    assert.equal(initialHeader.data.closing, false);

    // Reject out-of-range builder inputs before serialization.
    assert.throws(
      () =>
        depositInstruction({
          programAddress: PROGRAM_ID,
          market: marketPda,
          seats: seatsPda,
          trader: alice,
          traderBaseAta: aliceBaseAta,
          traderQuoteAta: aliceQuoteAta,
          baseVault,
          quoteVault,
          baseAmount: -1n,
          quoteAmount: 0n,
        }),
      RangeError,
    );

    // 2. SetPaused: pause blocks OpenSeat (ClobError.Paused), then unpause.
    await send(
      authority,
      setPausedInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        authority,
        paused: true,
      }),
    );
    await assert.rejects(
      send(
        alice,
        openSeatInstruction({
          programAddress: PROGRAM_ID,
          market: marketPda,
          seats: seatsPda,
          trader: alice,
        }),
      ),
      customErrorPattern(ClobError.Paused),
    );
    await send(
      authority,
      setPausedInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        authority,
        paused: false,
      }),
    );

    // Expire blockhash so Alice's retry of OpenSeat gets a fresh transaction signature.
    client.svm.expireBlockhash();

    // 3. OpenSeat + Deposit for Alice and Bob (Charlie never opens a seat).
    await send(
      alice,
      openSeatInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        seats: seatsPda,
        trader: alice,
      }),
    );
    await send(
      bob,
      openSeatInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        seats: seatsPda,
        trader: bob,
      }),
    );
    await send(
      alice,
      depositInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        seats: seatsPda,
        trader: alice,
        traderBaseAta: aliceBaseAta,
        traderQuoteAta: aliceQuoteAta,
        baseVault,
        quoteVault,
        baseAmount: 5_000n,
        quoteAmount: 500_000n,
      }),
    );
    await send(
      bob,
      depositInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        seats: seatsPda,
        trader: bob,
        traderBaseAta: bobBaseAta,
        traderQuoteAta: bobQuoteAta,
        baseVault,
        quoteVault,
        baseAmount: 5_000n,
        quoteAmount: 500_000n,
      }),
    );

    // 4. PlaceOrder: PostOnly bid (seq=1) & two PostOnly asks (seq=2, seq=3).
    const aliceBidKey = encodeBidKey(100n, 1n);
    const bobAsk1Key = encodeAskKey(105n, 2n);
    const bobAsk2Key = encodeAskKey(110n, 3n);

    await send(
      alice,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        bids: bidsPda,
        asks: asksPda,
        seats: seatsPda,
        trader: alice,
        side: Side.Bid,
        orderType: OrderType.PostOnly,
        priceTicks: 100n,
        baseLots: 10n,
        clientOrderId: 101n,
      }),
    );
    await send(
      bob,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        bids: bidsPda,
        asks: asksPda,
        seats: seatsPda,
        trader: bob,
        side: Side.Ask,
        orderType: OrderType.PostOnly,
        priceTicks: 105n,
        baseLots: 10n,
        clientOrderId: 201n,
      }),
    );
    await send(
      bob,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        bids: bidsPda,
        asks: asksPda,
        seats: seatsPda,
        trader: bob,
        side: Side.Ask,
        orderType: OrderType.PostOnly,
        priceTicks: 110n,
        baseLots: 10n,
        clientOrderId: 202n,
      }),
    );

    // PostOnly crossing best ask (105) must reject with PostOnlyWouldCross.
    await assert.rejects(
      send(
        alice,
        placeOrderInstruction({
          programAddress: PROGRAM_ID,
          market: marketPda,
          bids: bidsPda,
          asks: asksPda,
          seats: seatsPda,
          trader: alice,
          side: Side.Bid,
          orderType: OrderType.PostOnly,
          priceTicks: 105n,
          baseLots: 1n,
          clientOrderId: 999n,
        }),
      ),
      customErrorPattern(ClobError.PostOnlyWouldCross),
    );

    // 5. PlaceOrder: Limit crossing partial fill (Alice buys 6 of Bob's 10 lots at 105).
    // Fill quote = 6 * 105 * 10 = 6,300; fee = ceil(6,300 * 25 / 10,000) = 16.
    await send(
      alice,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        bids: bidsPda,
        asks: asksPda,
        seats: seatsPda,
        trader: alice,
        side: Side.Bid,
        orderType: OrderType.Limit,
        priceTicks: 105n,
        baseLots: 6n,
        clientOrderId: 102n,
        selfTradeBehavior: SelfTradeBehavior.CancelMaker,
      }),
    );

    // 6. PlaceOrder: IOC sweep (Alice bids 10 lots at 105 -> fills remaining 4 lots, cancels 6).
    // Fill quote = 4 * 105 * 10 = 4,200; fee = ceil(4,200 * 25 / 10,000) = 11. Total fees = 27.
    await send(
      alice,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        bids: bidsPda,
        asks: asksPda,
        seats: seatsPda,
        trader: alice,
        side: Side.Bid,
        orderType: OrderType.ImmediateOrCancel,
        priceTicks: 105n,
        baseLots: 10n,
        clientOrderId: 103n,
      }),
    );

    // 7. BatchUpdate: Bob atomically cancels Ask #2 (110, seq=3) and posts two new asks (seq=4, seq=5).
    const bobAskAKey = encodeAskKey(108n, 4n);
    const bobAskBKey = encodeAskKey(112n, 5n);
    await send(
      bob,
      batchUpdateInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        ownBook: asksPda,
        oppositeBook: bidsPda,
        seats: seatsPda,
        trader: bob,
        side: Side.Ask,
        cancelKeys: [bobAsk2Key],
        postOrders: [
          { priceTicks: 108n, baseLots: 5n, clientOrderId: 203n },
          { priceTicks: 112n, baseLots: 8n, clientOrderId: 204n },
        ],
      }),
    );

    // 8. Zero-decode raw wire orderbook views (`blubber-client/kit` + `blubber-client/view`)
    //    and `fetchAllMarketHeaderFixedPrefixes` streaming without transferring trailing label bytes.
    const rawBids = client.svm.getAccount(bidsPda);
    assert.equal(rawBids.exists, true);
    const viewedBids = viewBlubberAccount(rawBids, BidsBook, { programAddress: PROGRAM_ID });
    const bidsMap = viewedBids.data.get('orders');
    assert.equal(bidsMap.len, 1);
    const aliceBidSlot = bidsMap.get(aliceBidKey);
    assert.ok(aliceBidSlot !== undefined, 'O(log N) MapView.get must locate Alice resting bid');
    assert.equal(aliceBidSlot.get('maker'), alice.address);
    assert.equal(aliceBidSlot.get('base_lots'), 10n);
    assert.equal(aliceBidSlot.get('client_order_id'), 101n);
    const bestBidEntry = bidsMap.last();
    assert.ok(bestBidEntry !== undefined);
    assert.deepEqual(decodeBidKey(bestBidEntry[0]), { priceTicks: 100n, seq: 1n });

    const rawAsks = client.svm.getAccount(asksPda);
    assert.equal(rawAsks.exists, true);
    const viewedAsks = viewBlubberAccount(rawAsks, AsksBook, { programAddress: PROGRAM_ID });
    const asksMap = viewedAsks.data.get('orders');
    assert.equal(asksMap.len, 2);
    assert.equal(asksMap.get(bobAsk1Key), undefined);
    assert.equal(asksMap.get(bobAsk2Key), undefined);
    assert.equal(asksMap.get(bobAskAKey)?.get('base_lots'), 5n);
    assert.equal(asksMap.get(bobAskBKey)?.get('base_lots'), 8n);
    const bestAskEntry = asksMap.last();
    assert.ok(bestAskEntry !== undefined);
    assert.equal(bestAskEntry[0], bobAskAKey);
    assert.deepEqual(decodeAskKey(bestAskEntry[0]), { priceTicks: 108n, seq: 4n });

    // Also confirm direct `blubber-client/view` `viewAccount` matches on authenticated raw bytes.
    assert.equal(rawAsks.programAddress, PROGRAM_ID);
    assert.equal(rawAsks.executable, false);
    const directAsksView = viewAccount(AsksBook, rawAsks.data);
    assert.equal(directAsksView.get('orders').get(bobAskAKey)?.get('client_order_id'), 203n);

    const headerPrefixes = await fetchAllMarketHeaderFixedPrefixes(client, [marketPda], {
      programAddress: PROGRAM_ID,
    });
    assert.equal(headerPrefixes.length, 1);
    assert.equal(headerPrefixes[0]?.exists, true);
    if (headerPrefixes[0]?.exists) {
      assert.equal(headerPrefixes[0].data.active_bids, 1);
      assert.equal(headerPrefixes[0].data.active_asks, 2);
      assert.equal(headerPrefixes[0].data.active_seats, 2);
      assert.equal(headerPrefixes[0].data.next_seq, 6n);
      assert.equal(headerPrefixes[0].data.collected_quote_fees, 27n);
    }

    const registryAccounts = await fetchProgramAccountsRegistry(client, PROGRAM_ID);
    assert.deepEqual(
      registryAccounts.map((a) => a.namespace).sort(),
      [AsksBook.namespace, BidsBook.namespace, MarketHeader.namespace, Seats.namespace].sort(),
    );

    // 9. Swap: crankless wallet-to-wallet swap by Charlie with NO seat!
    // Bid swap: Charlie buys 5 lots at 108 from Bob's Ask A.
    // Quote = 5 * 108 * 10 = 5,400; fee = ceil(5,400 * 25 / 10,000) = 14 -> pays 5,414 quote, gets 500 base.
    await send(
      charlie,
      swapInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        oppositeBook: asksPda,
        seats: seatsPda,
        taker: charlie,
        takerBaseAta: charlieBaseAta,
        takerQuoteAta: charlieQuoteAta,
        baseVault,
        quoteVault,
        side: Side.Bid,
        limitPriceTicks: 108n,
        baseLots: 5n,
        maxInAtoms: 5_414n,
        minOutAtoms: 500n,
      }),
    );

    const charlieBaseAfterBuy = client.svm.getAccount(charlieBaseAta);
    const charlieQuoteAfterBuy = client.svm.getAccount(charlieQuoteAta);
    assert.equal(charlieBaseAfterBuy.exists, true);
    assert.equal(charlieQuoteAfterBuy.exists, true);
    assert.equal(readSplTokenBalance(charlieBaseAfterBuy.data), 5_500n);
    assert.equal(readSplTokenBalance(charlieQuoteAfterBuy.data), 1_000_000n - 5_414n);

    // Ask swap with maxInAtoms too tight (299 < 300) must reject with SlippageExceeded.
    await assert.rejects(
      send(
        charlie,
        swapInstruction({
          programAddress: PROGRAM_ID,
          market: marketPda,
          oppositeBook: bidsPda,
          seats: seatsPda,
          taker: charlie,
          takerBaseAta: charlieBaseAta,
          takerQuoteAta: charlieQuoteAta,
          baseVault,
          quoteVault,
          side: Side.Ask,
          limitPriceTicks: 100n,
          baseLots: 3n,
          maxInAtoms: 299n,
          minOutAtoms: 2_992n,
        }),
      ),
      customErrorPattern(ClobError.SlippageExceeded),
    );

    // Ask swap: Charlie sells 3 lots at 100 into Alice's resting Bid (10 -> 7 lots remaining).
    // Quote = 3 * 100 * 10 = 3,000; fee = ceil(3,000 * 25 / 10,000) = 8 -> sends 300 base, gets 2,992 quote.
    await send(
      charlie,
      swapInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        oppositeBook: bidsPda,
        seats: seatsPda,
        taker: charlie,
        takerBaseAta: charlieBaseAta,
        takerQuoteAta: charlieQuoteAta,
        baseVault,
        quoteVault,
        side: Side.Ask,
        limitPriceTicks: 100n,
        baseLots: 3n,
        maxInAtoms: 300n,
        minOutAtoms: 2_992n,
      }),
    );

    const charlieBaseAfterSell = client.svm.getAccount(charlieBaseAta);
    const charlieQuoteAfterSell = client.svm.getAccount(charlieQuoteAta);
    assert.equal(charlieBaseAfterSell.exists, true);
    assert.equal(charlieQuoteAfterSell.exists, true);
    assert.equal(readSplTokenBalance(charlieBaseAfterSell.data), 5_200n);
    assert.equal(readSplTokenBalance(charlieQuoteAfterSell.data), 1_000_000n - 5_414n + 2_992n);

    // Confirm Charlie still has no seat entry.
    const seatsAfterSwap = await fetchSeats(client, seatsPda, { programAddress: PROGRAM_ID });
    assert.equal(
      seatsAfterSwap.data.entries.find(([k]) => k === charlie.address),
      undefined,
    );

    // 10. ReclaimRent: rejects below 4,096 B hysteresis threshold, then succeeds once spare >= 4,096 B.
    await assert.rejects(
      send(
        authority,
        reclaimRentInstruction({
          programAddress: PROGRAM_ID,
          market: marketPda,
          target: bidsPda,
          authority,
          recipient: rentRecipient.address,
          targetKind: ReclaimTarget.Bids,
        }),
      ),
      customErrorPattern(ClobError.BelowReclaimThreshold),
    );

    // Grow BidsBook past 4,096 B spare by posting 64 temporary bids (4 batches of 16) and cancelling them.
    const tempBidBatches: bigint[][] = [];
    let nextTempSeq = 6n;
    for (let batch = 0; batch < 4; batch++) {
      const postOrders = [];
      const keys: bigint[] = [];
      for (let i = 0; i < 16; i++) {
        const seq = nextTempSeq++;
        postOrders.push({ priceTicks: 50n, baseLots: 1n, clientOrderId: 1_000n + seq });
        keys.push(encodeBidKey(50n, seq));
      }
      keys.sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
      tempBidBatches.push(keys);
      await send(
        alice,
        batchUpdateInstruction({
          programAddress: PROGRAM_ID,
          market: marketPda,
          ownBook: bidsPda,
          oppositeBook: asksPda,
          seats: seatsPda,
          trader: alice,
          side: Side.Bid,
          cancelKeys: [],
          postOrders,
        }),
      );
    }
    for (const cancelKeys of tempBidBatches) {
      await send(
        alice,
        batchUpdateInstruction({
          programAddress: PROGRAM_ID,
          market: marketPda,
          ownBook: bidsPda,
          oppositeBook: asksPda,
          seats: seatsPda,
          trader: alice,
          side: Side.Bid,
          cancelKeys,
          postOrders: [],
        }),
      );
    }

    const bidsBeforeReclaim = client.svm.getAccount(bidsPda);
    const recipientBeforeReclaim = client.svm.getAccount(rentRecipient.address);
    assert.equal(bidsBeforeReclaim.exists, true);
    assert.equal(recipientBeforeReclaim.exists, true);
    // Expire blockhash so the identical ReclaimRent transaction gets a fresh signature.
    client.svm.expireBlockhash();
    await send(
      authority,
      reclaimRentInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        target: bidsPda,
        authority,
        recipient: rentRecipient.address,
        targetKind: ReclaimTarget.Bids,
      }),
    );
    const bidsAfterReclaim = client.svm.getAccount(bidsPda);
    const recipientAfterReclaim = client.svm.getAccount(rentRecipient.address);
    assert.equal(bidsAfterReclaim.exists, true);
    assert.equal(recipientAfterReclaim.exists, true);
    assert.ok(bidsAfterReclaim.data.length < bidsBeforeReclaim.data.length);
    assert.ok(bidsAfterReclaim.lamports < bidsBeforeReclaim.lamports);
    assert.equal(
      recipientAfterReclaim.lamports - recipientBeforeReclaim.lamports,
      bidsBeforeReclaim.lamports - bidsAfterReclaim.lamports,
    );

    // 11. WithdrawFees: authority collects all 49 quote fee atoms (16 + 11 + 14 + 8).
    await send(
      authority,
      withdrawFeesInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        authority,
        quoteVault,
        feeDestinationAta: authorityQuoteAta,
        amount: 49n,
      }),
    );
    const authQuoteAfterFees = client.svm.getAccount(authorityQuoteAta);
    assert.equal(authQuoteAfterFees.exists, true);
    assert.equal(readSplTokenBalance(authQuoteAfterFees.data), 49n);

    // 12. CancelOrder: Alice cancels her remaining 7-lot bid, Bob cancels his 8-lot ask.
    await send(
      alice,
      cancelOrderInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        book: bidsPda,
        seats: seatsPda,
        trader: alice,
        side: Side.Bid,
        orderKey: aliceBidKey,
      }),
    );
    await send(
      bob,
      cancelOrderInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        book: asksPda,
        seats: seatsPda,
        trader: bob,
        side: Side.Ask,
        orderKey: bobAskBKey,
      }),
    );

    // 13. Withdraw: both traders withdraw all free balances to zero out vault custody.
    const rawSeatsBeforeWithdraw = client.svm.getAccount(seatsPda);
    assert.equal(rawSeatsBeforeWithdraw.exists, true);
    const seatsView = viewBlubberAccount(rawSeatsBeforeWithdraw, Seats, { programAddress: PROGRAM_ID });
    const aliceSeat = seatsView.data.get('entries').get(alice.address);
    const bobSeat = seatsView.data.get('entries').get(bob.address);
    assert.ok(aliceSeat !== undefined && bobSeat !== undefined);
    // Exact final balances:
    // Alice: base = 5,000 + 600 + 400 + 300 = 6,300;
    //        quote = 500,000 - 6,316 - 4,211 - 3,000 = 486,473.
    // Bob:   base = 5,000 - 600 - 400 - 500 = 3,500;
    //        quote = 500,000 + 6,300 + 4,200 + 5,400 = 515,900.
    assert.equal(aliceSeat.get('base_free'), 6_300n);
    assert.equal(aliceSeat.get('quote_free'), 486_473n);
    assert.equal(aliceSeat.get('base_locked'), 0n);
    assert.equal(aliceSeat.get('quote_locked'), 0n);
    assert.equal(aliceSeat.get('open_orders'), 0n);
    assert.equal(bobSeat.get('base_free'), 3_500n);
    assert.equal(bobSeat.get('quote_free'), 515_900n);
    assert.equal(bobSeat.get('base_locked'), 0n);
    assert.equal(bobSeat.get('quote_locked'), 0n);
    assert.equal(bobSeat.get('open_orders'), 0n);

    await send(
      alice,
      withdrawInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        seats: seatsPda,
        trader: alice,
        traderBaseAta: aliceBaseAta,
        traderQuoteAta: aliceQuoteAta,
        baseVault,
        quoteVault,
        baseAmount: aliceSeat.get('base_free'),
        quoteAmount: aliceSeat.get('quote_free'),
      }),
    );
    await send(
      bob,
      withdrawInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        seats: seatsPda,
        trader: bob,
        traderBaseAta: bobBaseAta,
        traderQuoteAta: bobQuoteAta,
        baseVault,
        quoteVault,
        baseAmount: bobSeat.get('base_free'),
        quoteAmount: bobSeat.get('quote_free'),
      }),
    );

    const rawBaseVaultEnd = client.svm.getAccount(baseVault);
    const rawQuoteVaultEnd = client.svm.getAccount(quoteVault);
    assert.equal(rawBaseVaultEnd.exists, true);
    assert.equal(rawQuoteVaultEnd.exists, true);
    assert.equal(readSplTokenBalance(rawBaseVaultEnd.data), 0n);
    assert.equal(readSplTokenBalance(rawQuoteVaultEnd.data), 0n);

    // 14. CloseSeat: Alice closes her own seat, then authority pauses and evicts Bob's empty seat.
    await send(
      alice,
      closeSeatInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        seats: seatsPda,
        signer: alice,
      }),
    );
    await send(
      authority,
      setPausedInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        authority,
        paused: true,
      }),
    );
    await send(
      authority,
      closeSeatInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        seats: seatsPda,
        signer: authority,
        seatOwner: bob.address,
      }),
    );
    // Authority eviction permanently latches closing=true and blocks SetPaused(false).
    const headerAfterEvict = await fetchMarketHeader(client, marketPda, { programAddress: PROGRAM_ID });
    assert.equal(headerAfterEvict.data.closing, true);
    await assert.rejects(
      send(
        authority,
        setPausedInstruction({
          programAddress: PROGRAM_ID,
          market: marketPda,
          authority,
          paused: false,
        }),
      ),
      customErrorPattern(ClobError.Paused),
    );

    // 15. CloseMarket: sweeps unsolicited vault dust to authority ATAs, closes both SPL vaults and all 4 PDAs.
    client.svm.setAccount({
      address: baseVault,
      data: makeSplTokenAccountData(baseMint.address, marketPda, 77n),
      executable: false,
      lamports: rawBaseVaultEnd.lamports,
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 165n,
    });
    client.svm.setAccount({
      address: quoteVault,
      data: makeSplTokenAccountData(quoteMint.address, marketPda, 33n),
      executable: false,
      lamports: rawQuoteVaultEnd.lamports,
      programAddress: TOKEN_PROGRAM_ADDRESS,
      space: 165n,
    });

    await send(
      authority,
      closeMarketInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        bids: bidsPda,
        asks: asksPda,
        seats: seatsPda,
        baseVault,
        quoteVault,
        authorityBaseAta,
        authorityQuoteAta,
        authority,
        recipient: authority.address,
      }),
    );

    const authBaseAfterClose = client.svm.getAccount(authorityBaseAta);
    const authQuoteAfterClose = client.svm.getAccount(authorityQuoteAta);
    assert.equal(authBaseAfterClose.exists, true);
    assert.equal(authQuoteAfterClose.exists, true);
    assert.equal(readSplTokenBalance(authBaseAfterClose.data), 77n);
    assert.equal(readSplTokenBalance(authQuoteAfterClose.data), 49n + 33n);

    const closedBaseVault = client.svm.getAccount(baseVault);
    const closedQuoteVault = client.svm.getAccount(quoteVault);
    assert.ok(!closedBaseVault.exists || closedBaseVault.lamports === 0n);
    assert.ok(!closedQuoteVault.exists || closedQuoteVault.lamports === 0n);

    assert.equal(client.svm.getAccount(marketPda).exists, false);
    assert.equal(client.svm.getAccount(bidsPda).exists, false);
    assert.equal(client.svm.getAccount(asksPda).exists, false);
    assert.equal(client.svm.getAccount(seatsPda).exists, false);
  });

  async function createClobFixture() {
    assert.ok(existsSync(SO_PATH), `SBF binary required but missing at ${SO_PATH}`);
    const client = createClient().use(litesvmConnection());
    client.svm.addProgramFromFile(PROGRAM_ID, SO_PATH);

    const authority = await generateKeyPairSigner();
    const rentRecipient = await generateKeyPairSigner();
    const alice = await generateKeyPairSigner();
    const bob = await generateKeyPairSigner();
    const charlie = await generateKeyPairSigner();
    const baseMint = await generateKeyPairSigner();
    const quoteMint = await generateKeyPairSigner();

    client.svm.airdrop(authority.address, lamports(10_000_000_000n));
    client.svm.airdrop(rentRecipient.address, lamports(1_000_000n));
    client.svm.airdrop(alice.address, lamports(5_000_000_000n));
    client.svm.airdrop(bob.address, lamports(5_000_000_000n));
    client.svm.airdrop(charlie.address, lamports(5_000_000_000n));

    const marketParams = {
      baseLotSize: 100n,
      quoteLotSize: 1n,
      tickSize: 10n,
      takerFeeBps: 25,
    };
    const [marketPda] = await findMarketPda(
      authority.address,
      baseMint.address,
      quoteMint.address,
      marketParams,
      PROGRAM_ID,
    );
    const [bidsPda] = await findBidsPda(marketPda, PROGRAM_ID);
    const [asksPda] = await findAsksPda(marketPda, PROGRAM_ID);
    const [seatsPda] = await findSeatsPda(marketPda, PROGRAM_ID);
    const baseVault = await findAta(marketPda, baseMint.address);
    const quoteVault = await findAta(marketPda, quoteMint.address);

    const aliceBaseAta = await findAta(alice.address, baseMint.address);
    const aliceQuoteAta = await findAta(alice.address, quoteMint.address);
    const bobBaseAta = await findAta(bob.address, baseMint.address);
    const bobQuoteAta = await findAta(bob.address, quoteMint.address);
    const charlieBaseAta = await findAta(charlie.address, baseMint.address);
    const charlieQuoteAta = await findAta(charlie.address, quoteMint.address);
    const authorityBaseAta = await findAta(authority.address, baseMint.address);
    const authorityQuoteAta = await findAta(authority.address, quoteMint.address);

    const seedMint = (mintAddr: Address): void => {
      client.svm.setAccount({
        address: mintAddr,
        data: makeSplMintData(authority.address, 100_000_000n, 6),
        executable: false,
        lamports: lamports(2_000_000n),
        programAddress: TOKEN_PROGRAM_ADDRESS,
        space: 82n,
      });
    };
    const seedAta = (ataAddr: Address, mintAddr: Address, ownerAddr: Address, amount: bigint): void => {
      client.svm.setAccount({
        address: ataAddr,
        data: makeSplTokenAccountData(mintAddr, ownerAddr, amount),
        executable: false,
        lamports: lamports(2_500_000n),
        programAddress: TOKEN_PROGRAM_ADDRESS,
        space: 165n,
      });
    };

    seedMint(baseMint.address);
    seedMint(quoteMint.address);
    seedAta(aliceBaseAta, baseMint.address, alice.address, 10_000n);
    seedAta(aliceQuoteAta, quoteMint.address, alice.address, 1_000_000n);
    seedAta(bobBaseAta, baseMint.address, bob.address, 10_000n);
    seedAta(bobQuoteAta, quoteMint.address, bob.address, 1_000_000n);
    seedAta(charlieBaseAta, baseMint.address, charlie.address, 5_000n);
    seedAta(charlieQuoteAta, quoteMint.address, charlie.address, 1_000_000n);
    seedAta(authorityBaseAta, baseMint.address, authority.address, 0n);
    seedAta(authorityQuoteAta, quoteMint.address, authority.address, 0n);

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

    await send(
      authority,
      createMarketInstruction({
        programAddress: PROGRAM_ID,
        market: marketPda,
        bids: bidsPda,
        asks: asksPda,
        seats: seatsPda,
        baseMint: baseMint.address,
        quoteMint: quoteMint.address,
        baseVault,
        quoteVault,
        authority,
        payer: authority,
        baseLotSize: 100n,
        quoteLotSize: 1n,
        tickSize: 10n,
        takerFeeBps: 25,
        label: 'SOL/USDC',
      }),
    );

    for (const [trader, baseAta, quoteAta] of [
      [alice, aliceBaseAta, aliceQuoteAta],
      [bob, bobBaseAta, bobQuoteAta],
    ] as const) {
      await send(
        trader,
        openSeatInstruction({
          programAddress: PROGRAM_ID,
          market: marketPda,
          seats: seatsPda,
          trader,
        }),
      );
      await send(
        trader,
        depositInstruction({
          programAddress: PROGRAM_ID,
          market: marketPda,
          seats: seatsPda,
          trader,
          traderBaseAta: baseAta,
          traderQuoteAta: quoteAta,
          baseVault,
          quoteVault,
          baseAmount: 10_000n,
          quoteAmount: 500_000n,
        }),
      );
    }

    return {
      client,
      authority,
      rentRecipient,
      alice,
      bob,
      charlie,
      marketPda,
      bidsPda,
      asksPda,
      seatsPda,
      baseVault,
      quoteVault,
      aliceBaseAta,
      aliceQuoteAta,
      bobBaseAta,
      bobQuoteAta,
      charlieBaseAta,
      charlieQuoteAta,
      authorityBaseAta,
      authorityQuoteAta,
      send,
    };
  }

  it('exercises FillOrKill, SelfTradeBehavior (Abort & CancelMaker), and blubber-client@0.5.0 Kit helpers', { skip: skipReason }, async () => {
    const f = await createClobFixture();

    // Bob posts 5 lots ask at 105 (seq=1).
    await f.send(
      f.bob,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        bids: f.bidsPda,
        asks: f.asksPda,
        seats: f.seatsPda,
        trader: f.bob,
        side: Side.Ask,
        orderType: OrderType.PostOnly,
        priceTicks: 105n,
        baseLots: 5n,
        clientOrderId: 1n,
      }),
    );

    // FillOrKill requesting 6 lots against 5 resting lots must fail with FokUnfilled.
    await assert.rejects(
      f.send(
        f.alice,
        placeOrderInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          bids: f.bidsPda,
          asks: f.asksPda,
          seats: f.seatsPda,
          trader: f.alice,
          side: Side.Bid,
          orderType: OrderType.FillOrKill,
          priceTicks: 105n,
          baseLots: 6n,
          clientOrderId: 2n,
        }),
      ),
      customErrorPattern(ClobError.FokUnfilled),
    );

    // FillOrKill requesting exact 5 lots fills completely.
    // Quote = 5 * 105 * 10 = 5,250; fee = ceil(5,250 * 25 / 10,000) = 14.
    await f.send(
      f.alice,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        bids: f.bidsPda,
        asks: f.asksPda,
        seats: f.seatsPda,
        trader: f.alice,
        side: Side.Bid,
        orderType: OrderType.FillOrKill,
        priceTicks: 105n,
        baseLots: 5n,
        clientOrderId: 3n,
      }),
    );
    const headerAfterFok = await fetchMarketHeader(f.client, f.marketPda, {
      programAddress: PROGRAM_ID,
    });
    assert.equal(headerAfterFok.data.active_asks, 0);
    assert.equal(headerAfterFok.data.collected_quote_fees, 14n);

    // Alice posts a resting ask (seq=2), then crosses herself with Abort and CancelMaker.
    await f.send(
      f.alice,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        bids: f.bidsPda,
        asks: f.asksPda,
        seats: f.seatsPda,
        trader: f.alice,
        side: Side.Ask,
        orderType: OrderType.PostOnly,
        priceTicks: 110n,
        baseLots: 4n,
        clientOrderId: 4n,
      }),
    );

    await assert.rejects(
      f.send(
        f.alice,
        placeOrderInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          bids: f.bidsPda,
          asks: f.asksPda,
          seats: f.seatsPda,
          trader: f.alice,
          side: Side.Bid,
          orderType: OrderType.Limit,
          priceTicks: 110n,
          baseLots: 3n,
          clientOrderId: 5n,
          selfTradeBehavior: SelfTradeBehavior.Abort,
        }),
      ),
      customErrorPattern(ClobError.SelfTradeAborted),
    );

    await f.send(
      f.alice,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        bids: f.bidsPda,
        asks: f.asksPda,
        seats: f.seatsPda,
        trader: f.alice,
        side: Side.Bid,
        orderType: OrderType.Limit,
        priceTicks: 110n,
        baseLots: 3n,
        clientOrderId: 6n,
        selfTradeBehavior: SelfTradeBehavior.CancelMaker,
      }),
    );

    const headerAfterStp = await fetchMarketHeader(f.client, f.marketPda, {
      programAddress: PROGRAM_ID,
    });
    assert.equal(headerAfterStp.data.active_asks, 0);
    assert.equal(headerAfterStp.data.active_bids, 1);
    assert.equal(headerAfterStp.data.collected_quote_fees, 14n);

    // blubber-client@0.4.1 Kit behaviours:
    // 1. Sync decodeMarketHeader & decodeMarketHeaderFixedPrefix helpers.
    const rawHeader = f.client.svm.getAccount(f.marketPda);
    assert.equal(rawHeader.exists, true);
    const decodedHeader = decodeMarketHeader(rawHeader, { programAddress: PROGRAM_ID });
    const decodedPrefix = decodeMarketHeaderFixedPrefix(rawHeader, { programAddress: PROGRAM_ID });
    assert.equal(decodedHeader.data.label, 'SOL/USDC');
    assert.equal(decodedPrefix.data.active_bids, 1);
    assert.equal(decodedPrefix.data.collected_quote_fees, 14n);

    const missing = await generateKeyPairSigner();
    const rawMissing = f.client.svm.getAccount(missing.address);
    assert.equal(rawMissing.exists, false);
    assert.equal(decodeMarketHeader(rawMissing, { programAddress: PROGRAM_ID }).exists, false);
    assert.equal(
      decodeMarketHeaderFixedPrefix(rawMissing, { programAddress: PROGRAM_ID }).exists,
      false,
    );

    // 2. fetchAllAccountsRegistry throws on missing address vs fetchAllMaybeAccountsRegistry returning { exists: false }.
    await assert.rejects(
      fetchAllAccountsRegistry(f.client, [f.marketPda, missing.address], {
        programAddress: PROGRAM_ID,
      }),
    );
    const maybeRegistry = await fetchAllMaybeAccountsRegistry(
      f.client,
      [f.marketPda, f.bidsPda, missing.address],
      { programAddress: PROGRAM_ID },
    );
    assert.equal(maybeRegistry.length, 3);
    assert.equal(maybeRegistry[0]?.exists, true);
    assert.equal(maybeRegistry[1]?.exists, true);
    assert.equal(maybeRegistry[2]?.exists, false);

    // 3. fetchAllMarketHeaderFixedPrefixes returns { exists: false } for missing address.
    const maybePrefixes = await fetchAllMarketHeaderFixedPrefixes(
      f.client,
      [f.marketPda, missing.address],
      { programAddress: PROGRAM_ID },
    );
    assert.equal(maybePrefixes.length, 2);
    assert.equal(maybePrefixes[0]?.exists, true);
    assert.equal(maybePrefixes[1]?.exists, false);

    // 4. fetchProgramMarketHeaderFixedPrefixes with `where: { paused }` filter.
    const unpausedBefore = await fetchProgramMarketHeaderFixedPrefixes(f.client, PROGRAM_ID, {
      where: { paused: false },
    });
    const pausedBefore = await fetchProgramMarketHeaderFixedPrefixes(f.client, PROGRAM_ID, {
      where: { paused: true },
    });
    assert.equal(unpausedBefore.length, 1);
    assert.equal(pausedBefore.length, 0);

    await f.send(
      f.authority,
      setPausedInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        authority: f.authority,
        paused: true,
      }),
    );
    const unpausedAfter = await fetchProgramMarketHeaderFixedPrefixes(f.client, PROGRAM_ID, {
      where: { paused: false },
    });
    const pausedAfter = await fetchProgramMarketHeaderFixedPrefixes(f.client, PROGRAM_ID, {
      where: { paused: true },
    });
    assert.equal(unpausedAfter.length, 0);
    assert.equal(pausedAfter.length, 1);
    assert.equal(pausedAfter[0]?.data.paused, true);
  });

  it('preserves anti-trap pause guarantees (CancelOrder, cancel-only BatchUpdate, Withdraw, self-CloseSeat)', { skip: skipReason }, async () => {
    const f = await createClobFixture();

    // Alice posts one single bid (seq=1) and two batch bids (seq=2, seq=3).
    const singleBidKey = encodeBidKey(90n, 1n);
    const batchKey1 = encodeBidKey(80n, 2n);
    const batchKey2 = encodeBidKey(85n, 3n);
    await f.send(
      f.alice,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        bids: f.bidsPda,
        asks: f.asksPda,
        seats: f.seatsPda,
        trader: f.alice,
        side: Side.Bid,
        orderType: OrderType.PostOnly,
        priceTicks: 90n,
        baseLots: 2n,
        clientOrderId: 1n,
      }),
    );
    await f.send(
      f.alice,
      batchUpdateInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        ownBook: f.bidsPda,
        oppositeBook: f.asksPda,
        seats: f.seatsPda,
        trader: f.alice,
        side: Side.Bid,
        cancelKeys: [],
        postOrders: [
          { priceTicks: 80n, baseLots: 1n, clientOrderId: 2n },
          { priceTicks: 85n, baseLots: 1n, clientOrderId: 3n },
        ],
      }),
    );

    // Pause the market.
    await f.send(
      f.authority,
      setPausedInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        authority: f.authority,
        paused: true,
      }),
    );

    // Posting via BatchUpdate while paused must still be rejected.
    await assert.rejects(
      f.send(
        f.alice,
        batchUpdateInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          ownBook: f.bidsPda,
          oppositeBook: f.asksPda,
          seats: f.seatsPda,
          trader: f.alice,
          side: Side.Bid,
          cancelKeys: [],
          postOrders: [{ priceTicks: 75n, baseLots: 1n, clientOrderId: 4n }],
        }),
      ),
      customErrorPattern(ClobError.Paused),
    );

    // 1. CancelOrder succeeds while paused.
    await f.send(
      f.alice,
      cancelOrderInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        book: f.bidsPda,
        seats: f.seatsPda,
        trader: f.alice,
        side: Side.Bid,
        orderKey: singleBidKey,
      }),
    );

    // 2. Cancel-only BatchUpdate (postOrders: []) succeeds while paused.
    const cancelKeys = [batchKey1, batchKey2].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    await f.send(
      f.alice,
      batchUpdateInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        ownBook: f.bidsPda,
        oppositeBook: f.asksPda,
        seats: f.seatsPda,
        trader: f.alice,
        side: Side.Bid,
        cancelKeys,
        postOrders: [],
      }),
    );

    // 3. Withdraw succeeds while paused.
    await f.send(
      f.alice,
      withdrawInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        seats: f.seatsPda,
        trader: f.alice,
        traderBaseAta: f.aliceBaseAta,
        traderQuoteAta: f.aliceQuoteAta,
        baseVault: f.baseVault,
        quoteVault: f.quoteVault,
        baseAmount: 10_000n,
        quoteAmount: 500_000n,
      }),
    );

    // 4. Self-CloseSeat succeeds while paused and does not latch closing=true.
    await f.send(
      f.alice,
      closeSeatInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        seats: f.seatsPda,
        signer: f.alice,
      }),
    );

    const header = await fetchMarketHeader(f.client, f.marketPda, { programAddress: PROGRAM_ID });
    assert.equal(header.data.paused, true);
    assert.equal(header.data.closing, false);
    assert.equal(header.data.active_bids, 0);
    assert.equal(header.data.active_seats, 1);
  });

  it('enforces negative paths for BatchUpdate, Swap, CloseSeat, WithdrawFees, and CloseMarket', { skip: skipReason }, async () => {
    const f = await createClobFixture();

    const bidKeyLow = encodeBidKey(90n, 1n);
    const bidKeyHigh = encodeBidKey(95n, 2n);
    await f.send(
      f.alice,
      batchUpdateInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        ownBook: f.bidsPda,
        oppositeBook: f.asksPda,
        seats: f.seatsPda,
        trader: f.alice,
        side: Side.Bid,
        cancelKeys: [],
        postOrders: [
          { priceTicks: 90n, baseLots: 1n, clientOrderId: 1n },
          { priceTicks: 95n, baseLots: 1n, clientOrderId: 2n },
        ],
      }),
    );
    await f.send(
      f.bob,
      placeOrderInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        bids: f.bidsPda,
        asks: f.asksPda,
        seats: f.seatsPda,
        trader: f.bob,
        side: Side.Ask,
        orderType: OrderType.PostOnly,
        priceTicks: 105n,
        baseLots: 5n,
        clientOrderId: 3n,
      }),
    );

    // Unsorted and duplicate BatchUpdate cancelKeys reject with InvalidBatch.
    await assert.rejects(
      f.send(
        f.alice,
        batchUpdateInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          ownBook: f.bidsPda,
          oppositeBook: f.asksPda,
          seats: f.seatsPda,
          trader: f.alice,
          side: Side.Bid,
          cancelKeys: [bidKeyHigh, bidKeyLow],
          postOrders: [],
        }),
      ),
      customErrorPattern(ClobError.InvalidBatch),
    );
    await assert.rejects(
      f.send(
        f.alice,
        batchUpdateInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          ownBook: f.bidsPda,
          oppositeBook: f.asksPda,
          seats: f.seatsPda,
          trader: f.alice,
          side: Side.Bid,
          cancelKeys: [bidKeyLow, bidKeyLow],
          postOrders: [],
        }),
      ),
      customErrorPattern(ClobError.InvalidBatch),
    );

    // Swap with minOutAtoms === 0n rejects with ZeroAmount.
    await assert.rejects(
      f.send(
        f.charlie,
        swapInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          oppositeBook: f.asksPda,
          seats: f.seatsPda,
          taker: f.charlie,
          takerBaseAta: f.charlieBaseAta,
          takerQuoteAta: f.charlieQuoteAta,
          baseVault: f.baseVault,
          quoteVault: f.quoteVault,
          side: Side.Bid,
          limitPriceTicks: 105n,
          baseLots: 2n,
          maxInAtoms: 5_000n,
          minOutAtoms: 0n,
        }),
      ),
      customErrorPattern(ClobError.ZeroAmount),
    );

    // Swap with minOutAtoms exceeding actual output (200 base atoms) rejects with SlippageExceeded.
    await assert.rejects(
      f.send(
        f.charlie,
        swapInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          oppositeBook: f.asksPda,
          seats: f.seatsPda,
          taker: f.charlie,
          takerBaseAta: f.charlieBaseAta,
          takerQuoteAta: f.charlieQuoteAta,
          baseVault: f.baseVault,
          quoteVault: f.quoteVault,
          side: Side.Bid,
          limitPriceTicks: 105n,
          baseLots: 2n,
          maxInAtoms: 5_000n,
          minOutAtoms: 201n,
        }),
      ),
      customErrorPattern(ClobError.SlippageExceeded),
    );

    // Valid swap accrues 6 quote fee atoms (quote = 2 * 105 * 10 = 2,100; fee = ceil(2,100 * 25 / 10,000) = 6).
    await f.send(
      f.charlie,
      swapInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        oppositeBook: f.asksPda,
        seats: f.seatsPda,
        taker: f.charlie,
        takerBaseAta: f.charlieBaseAta,
        takerQuoteAta: f.charlieQuoteAta,
        baseVault: f.baseVault,
        quoteVault: f.quoteVault,
        side: Side.Bid,
        limitPriceTicks: 105n,
        baseLots: 2n,
        maxInAtoms: 2_106n,
        minOutAtoms: 200n,
      }),
    );

    // WithdrawFees exceeding collected_quote_fees (7 > 6) rejects with InsufficientFunds.
    await assert.rejects(
      f.send(
        f.authority,
        withdrawFeesInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          authority: f.authority,
          quoteVault: f.quoteVault,
          feeDestinationAta: f.authorityQuoteAta,
          amount: 7n,
        }),
      ),
      customErrorPattern(ClobError.InsufficientFunds),
    );

    // CloseSeat with open orders rejects with OpenOrdersRemaining.
    await assert.rejects(
      f.send(
        f.alice,
        closeSeatInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          seats: f.seatsPda,
          signer: f.alice,
        }),
      ),
      customErrorPattern(ClobError.OpenOrdersRemaining),
    );

    // Cancel Alice's bids so open_orders === 0, then CloseSeat with free funds rejects with InsufficientFunds.
    await f.send(
      f.alice,
      batchUpdateInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        ownBook: f.bidsPda,
        oppositeBook: f.asksPda,
        seats: f.seatsPda,
        trader: f.alice,
        side: Side.Bid,
        cancelKeys: [bidKeyLow, bidKeyHigh],
        postOrders: [],
      }),
    );
    f.client.svm.expireBlockhash();
    await assert.rejects(
      f.send(
        f.alice,
        closeSeatInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          seats: f.seatsPda,
          signer: f.alice,
        }),
      ),
      customErrorPattern(ClobError.InsufficientFunds),
    );

    // CloseMarket while seats, orders, and fees remain rejects with MarketNotEmpty.
    await assert.rejects(
      f.send(
        f.authority,
        closeMarketInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          bids: f.bidsPda,
          asks: f.asksPda,
          seats: f.seatsPda,
          baseVault: f.baseVault,
          quoteVault: f.quoteVault,
          authorityBaseAta: f.authorityBaseAta,
          authorityQuoteAta: f.authorityQuoteAta,
          authority: f.authority,
          recipient: f.authority.address,
        }),
      ),
      customErrorPattern(ClobError.MarketNotEmpty),
    );
  });

  it('reclaims rent on AsksBook and Seats once spare bytes reach the hysteresis threshold', { skip: skipReason }, async () => {
    const f = await createClobFixture();

    // 1. ReclaimRent on AsksBook: rejects below threshold, then shrinks after 64 temporary asks.
    await assert.rejects(
      f.send(
        f.authority,
        reclaimRentInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          target: f.asksPda,
          authority: f.authority,
          recipient: f.rentRecipient.address,
          targetKind: ReclaimTarget.Asks,
        }),
      ),
      customErrorPattern(ClobError.BelowReclaimThreshold),
    );

    const askBatches: bigint[][] = [];
    let nextSeq = 1n;
    for (let batch = 0; batch < 4; batch++) {
      const postOrders = [];
      const keys: bigint[] = [];
      for (let i = 0; i < 16; i++) {
        const seq = nextSeq++;
        postOrders.push({ priceTicks: 200n, baseLots: 1n, clientOrderId: 2_000n + seq });
        keys.push(encodeAskKey(200n, seq));
      }
      keys.sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
      askBatches.push(keys);
      await f.send(
        f.alice,
        batchUpdateInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          ownBook: f.asksPda,
          oppositeBook: f.bidsPda,
          seats: f.seatsPda,
          trader: f.alice,
          side: Side.Ask,
          cancelKeys: [],
          postOrders,
        }),
      );
    }
    for (const cancelKeys of askBatches) {
      await f.send(
        f.alice,
        batchUpdateInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          ownBook: f.asksPda,
          oppositeBook: f.bidsPda,
          seats: f.seatsPda,
          trader: f.alice,
          side: Side.Ask,
          cancelKeys,
          postOrders: [],
        }),
      );
    }

    const asksBefore = f.client.svm.getAccount(f.asksPda);
    const recipientBeforeAsks = f.client.svm.getAccount(f.rentRecipient.address);
    assert.equal(asksBefore.exists, true);
    assert.equal(recipientBeforeAsks.exists, true);
    f.client.svm.expireBlockhash();
    await f.send(
      f.authority,
      reclaimRentInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        target: f.asksPda,
        authority: f.authority,
        recipient: f.rentRecipient.address,
        targetKind: ReclaimTarget.Asks,
      }),
    );
    const asksAfter = f.client.svm.getAccount(f.asksPda);
    const recipientAfterAsks = f.client.svm.getAccount(f.rentRecipient.address);
    assert.equal(asksAfter.exists, true);
    assert.equal(recipientAfterAsks.exists, true);
    assert.ok(asksAfter.data.length < asksBefore.data.length);
    assert.ok(asksAfter.lamports < asksBefore.lamports);
    assert.equal(
      recipientAfterAsks.lamports - recipientBeforeAsks.lamports,
      asksBefore.lamports - asksAfter.lamports,
    );

    // 2. ReclaimRent on Seats: rejects below threshold, then shrinks after 60 temporary seats open & close.
    await assert.rejects(
      f.send(
        f.authority,
        reclaimRentInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          target: f.seatsPda,
          authority: f.authority,
          recipient: f.rentRecipient.address,
          targetKind: ReclaimTarget.Seats,
        }),
      ),
      customErrorPattern(ClobError.BelowReclaimThreshold),
    );

    const tempTraders: TransactionSigner[] = [];
    for (let i = 0; i < 60; i++) {
      const trader = await generateKeyPairSigner();
      f.client.svm.airdrop(trader.address, lamports(50_000_000n));
      tempTraders.push(trader);
      await f.send(
        trader,
        openSeatInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          seats: f.seatsPda,
          trader,
        }),
      );
    }
    for (const trader of tempTraders) {
      await f.send(
        trader,
        closeSeatInstruction({
          programAddress: PROGRAM_ID,
          market: f.marketPda,
          seats: f.seatsPda,
          signer: trader,
        }),
      );
    }

    const seatsBefore = f.client.svm.getAccount(f.seatsPda);
    const recipientBeforeSeats = f.client.svm.getAccount(f.rentRecipient.address);
    assert.equal(seatsBefore.exists, true);
    assert.equal(recipientBeforeSeats.exists, true);
    f.client.svm.expireBlockhash();
    await f.send(
      f.authority,
      reclaimRentInstruction({
        programAddress: PROGRAM_ID,
        market: f.marketPda,
        target: f.seatsPda,
        authority: f.authority,
        recipient: f.rentRecipient.address,
        targetKind: ReclaimTarget.Seats,
      }),
    );
    const seatsAfter = f.client.svm.getAccount(f.seatsPda);
    const recipientAfterSeats = f.client.svm.getAccount(f.rentRecipient.address);
    assert.equal(seatsAfter.exists, true);
    assert.equal(recipientAfterSeats.exists, true);
    assert.ok(seatsAfter.data.length < seatsBefore.data.length);
    assert.ok(seatsAfter.lamports < seatsBefore.lamports);
    assert.equal(
      recipientAfterSeats.lamports - recipientBeforeSeats.lamports,
      seatsBefore.lamports - seatsAfter.lamports,
    );
  });
});
