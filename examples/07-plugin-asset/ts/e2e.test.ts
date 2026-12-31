import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { address, generateKeyPairSigner } from '@solana/kit';
import { fromJsonValue, toJsonValue } from 'blubber-client/json';
import {
  createSvmHarness,
  customErrorRegex,
  resolveSbfSo,
} from '../../../scripts/ts-test-support.mjs';
import {
  PLUGIN_ID_APP_DATA_MIN,
  PLUGIN_ID_FREEZE_DELEGATE,
  PLUGIN_ID_ROYALTIES,
  closeAssetInstruction,
  createAssetInstruction,
  createAssetIxKit,
  editRoyaltiesInstruction,
  editSetFrozenInstruction,
  editWriteAppDataInstruction,
  findAssetPda,
  setAttributeInstruction,
  setPluginInstruction,
  transferItemInstruction,
  transferOwnerInstruction,
  updateMetadataInstruction,
} from './client.ts';
import { getAssetDataCodec, getAssetIxCodec } from './codama-accounts.ts';
import { Asset, createAssetKit, type AssetInput } from './schema.ts';

const PROGRAM_ID = address('P1ugAsset1111111111111111111111111111111111');
const assetKit = createAssetKit(PROGRAM_ID);
const assetIxKit = createAssetIxKit(PROGRAM_ID);
const { soPath, skipReason } = resolveSbfSo('blubber_example_plugin_asset.so', import.meta.dirname);

describe('07-plugin-asset off-chain codec, JSON & Codama adapter', () => {
  it('roundtrips Asset via Blubber codec, Codama adapter, and lossless blubber-client/json', () => {
    const owner = address('11111111111111111111111111111111');
    const auth = address('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
    const sample: AssetInput = {
      owner,
      update_authority: auth,
      collection: auth,
      asset_id: 42n,
      bump: 254,
      frozen: true,
      royalty_bps: 500,
      name: 'Paladin',
      uri: 'https://arweave.net/paladin',
      tags: ['genesis', 'rpg'],
      attributes: [
        ['class', { __kind: 'Text' as const, value: 'Knight' }],
        [
          'inv:sword',
          {
            __kind: 'Item' as const,
            value: { item_id: 101, qty: 3, durability: 95, level: 4 },
          },
        ],
        ['karma', { __kind: 'Int' as const, value: -12n }],
        ['xp', { __kind: 'Uint' as const, value: 9_001n }],
      ],
      plugins: [
        [
          PLUGIN_ID_FREEZE_DELEGATE,
          {
            __kind: 'FreezeDelegate' as const,
            delegate: auth,
            frozen: true,
            permanent: true,
          },
        ],
        [
          PLUGIN_ID_ROYALTIES,
          {
            __kind: 'Royalties' as const,
            basis_points: 500,
            creators: [{ address: auth, share: 100 }],
          },
        ],
        [
          PLUGIN_ID_APP_DATA_MIN,
          {
            __kind: 'AppData' as const,
            authority: owner,
            schema_id: 7,
            payload: new Uint8Array([1, 2, 3, 4]),
          },
        ],
      ],
    };

    const codamaCodec = getAssetDataCodec();
    const bytes = codamaCodec.encode(sample);
    const decoded = codamaCodec.decode(bytes);
    assert.equal(decoded.asset_id, 42n);
    assert.equal(decoded.frozen, true);
    assert.equal(decoded.royalty_bps, 500);
    assert.equal(decoded.tags.length, 2);

    // Codama instruction codec + `kitInstruction` decode roundtrip.
    const ixCodec = getAssetIxCodec();
    const ixBytes = ixCodec.encode({
      __kind: 'TransferOwner',
      new_owner: owner,
    });
    assert.deepEqual(ixCodec.decode(ixBytes), {
      __kind: 'TransferOwner',
      new_owner: owner,
    });
    const decodedIx = assetIxKit.decode({
      programAddress: PROGRAM_ID,
      accounts: [],
      data: ixBytes,
    });
    assert.deepEqual(decodedIx, { __kind: 'TransferOwner', new_owner: owner });

    // Lossless JSON roundtrip (`bigint` fields encoded as strings, restored exactly).
    const jsonObj = toJsonValue(Asset, decoded);
    const serialized = JSON.stringify(jsonObj);
    const restored = fromJsonValue(Asset, JSON.parse(serialized));
    assert.deepEqual(restored, decoded);
    assert.equal(typeof jsonObj.asset_id, 'string');
    assert.equal(restored.asset_id, 42n);
  });
});

describe('07-plugin-asset live LiteSVM E2E', () => {
  it(
    'runs full lifecycle: metadata, attributes, plugins, P2P trade, OCC, dataSlice, Codama decode, and 0-lamport close',
    { skip: skipReason },
    async () => {
      const h = createSvmHarness(PROGRAM_ID, soPath);
      const authority = await generateKeyPairSigner();
      const alice = await generateKeyPairSigner();
      const bob = await generateKeyPairSigner();
      const delegate = await generateKeyPairSigner();
      const appAuth = await generateKeyPairSigner();
      const collection = await generateKeyPairSigner();

      h.airdrop(authority.address);
      h.airdrop(alice.address);
      h.airdrop(bob.address);
      h.airdrop(delegate.address);
      h.airdrop(appAuth.address);

      const [aliceAsset] = await findAssetPda(authority.address, 1n, PROGRAM_ID);
      const [bobAsset] = await findAssetPda(authority.address, 2n, PROGRAM_ID);

      // 1. Create two characters.
      await h.send(
        authority,
        createAssetInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          updateAuthority: authority,
          payer: authority,
          assetId: 1n,
          owner: alice.address,
          collection: collection.address,
          name: 'Aria',
          uri: 'https://arweave.net/aria',
          spareBytes: 256,
        }),
      );
      await h.send(
        authority,
        createAssetInstruction({
          programAddress: PROGRAM_ID,
          asset: bobAsset,
          updateAuthority: authority,
          payer: authority,
          assetId: 2n,
          owner: bob.address,
          collection: collection.address,
          name: 'Bram',
          uri: 'https://arweave.net/bram',
          spareBytes: 0,
        }),
      );

      // 2. UpdateMetadata + SetAttribute (ItemStack + Text relic) + OCC check.
      await h.send(
        authority,
        updateMetadataInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          updateAuthority: authority,
          payer: authority,
          name: 'Archmage Aria',
          tagOp: { kind: 'add', tag: 'founder' },
        }),
      );

      const fetchedAsset = await assetKit.fetch(h.client, aliceAsset);
      const curGen = fetchedAsset.blubber.editGen;
      await h.send(
        authority,
        setAttributeInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          updateAuthority: authority,
          payer: authority,
          key: 'inv:potion',
          value: {
            kind: 'item',
            value: { item_id: 7, qty: 10, durability: 100, level: 2 },
          },
          expectedEditGen: curGen,
        }),
      );

      // Stale edit_gen OCC rejection (`0x7012`).
      await h.expectError(
        authority,
        setAttributeInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          updateAuthority: authority,
          payer: authority,
          key: 'xp',
          value: { kind: 'uint', value: 500n },
          expectedEditGen: curGen,
        }),
        customErrorRegex(0x7012),
      );

      await h.send(
        authority,
        setAttributeInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          updateAuthority: authority,
          payer: authority,
          key: 'relic:title',
          value: { kind: 'text', value: 'Slayer of Wyrms' },
        }),
      );

      // 3. Install Royalties, edit royalties, install AppData & write as appAuth, install FreezeDelegate & toggle.
      await h.send(
        authority,
        setPluginInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          authority,
          payer: authority,
          pluginId: PLUGIN_ID_ROYALTIES,
          action: {
            kind: 'royalties',
            basisPoints: 500,
            creators: [{ address: authority.address, share: 100 }],
          },
        }),
      );
      await h.send(
        authority,
        editRoyaltiesInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          updateAuthority: authority,
          payer: authority,
          basisPoints: 250,
          creators: [{ address: authority.address, share: 100 }],
        }),
      );
      await h.send(
        authority,
        setPluginInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          authority,
          payer: authority,
          pluginId: PLUGIN_ID_APP_DATA_MIN,
          action: {
            kind: 'appData',
            authority: appAuth.address,
            schemaId: 1,
            payload: new Uint8Array([1, 2, 3]),
          },
        }),
      );
      await h.send(
        appAuth,
        editWriteAppDataInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          appAuthority: appAuth,
          payer: appAuth,
          pluginId: PLUGIN_ID_APP_DATA_MIN,
          payload: new Uint8Array([9, 8, 7, 6, 5]),
        }),
      );
      await h.send(
        alice,
        setPluginInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          authority: alice,
          payer: alice,
          pluginId: PLUGIN_ID_FREEZE_DELEGATE,
          action: {
            kind: 'freezeDelegate',
            delegate: delegate.address,
            frozen: false,
            permanent: false,
          },
        }),
      );
      await h.send(
        delegate,
        editSetFrozenInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          delegate,
          frozen: true,
        }),
      );

      // Frozen transfer rejected (`0x700B`).
      await h.expectError(
        alice,
        transferOwnerInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          owner: alice,
          newOwner: bob.address,
        }),
        customErrorRegex(0x700b),
      );

      // Unfreeze so P2P item trade can proceed.
      await h.send(
        delegate,
        editSetFrozenInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          delegate,
          frozen: false,
        }),
      );

      // 4. P2P TransferItem: partial stack move (new key) -> merge -> zero-copy Str relic move.
      await h.send(
        alice,
        transferItemInstruction({
          programAddress: PROGRAM_ID,
          src: aliceAsset,
          dst: bobAsset,
          srcOwner: alice,
          dstOwner: bob,
          payer: alice,
          key: 'inv:potion',
          qty: 4,
        }),
      );
      await h.send(
        alice,
        transferItemInstruction({
          programAddress: PROGRAM_ID,
          src: aliceAsset,
          dst: bobAsset,
          srcOwner: alice,
          dstOwner: bob,
          payer: alice,
          key: 'inv:potion',
          qty: 6,
        }),
      );
      await h.send(
        alice,
        transferItemInstruction({
          programAddress: PROGRAM_ID,
          src: aliceAsset,
          dst: bobAsset,
          srcOwner: alice,
          dstOwner: bob,
          payer: alice,
          key: 'relic:title',
          qty: 1,
        }),
      );

      // Decode live SBF bytes with Codama adapter (`getAssetDataCodec()`) and verify lossless JSON!
      const bobRaw = h.getAccountData(bobAsset);
      const bobCodama = getAssetDataCodec().decode(bobRaw);
      assert.equal(bobCodama.owner, bob.address);
      const potion = bobCodama.attributes.find(([k]) => k === 'inv:potion')?.[1];
      assert.deepEqual(potion, {
        __kind: 'Item',
        value: { item_id: 7, qty: 10, durability: 100, level: 2 },
      });
      const relic = bobCodama.attributes.find(([k]) => k === 'relic:title')?.[1];
      assert.deepEqual(relic, { __kind: 'Text', value: 'Slayer of Wyrms' });

      const roundtripped = fromJsonValue(Asset, JSON.parse(JSON.stringify(toJsonValue(Asset, bobCodama))));
      assert.deepEqual(roundtripped, bobCodama);

      // 5. `fetchFixedPrefix` (`dataSlice(0, 125)`) + `where` filters over live SBF accounts.
      const prefixes = await assetKit.fetchFixedPrefix(h.client, [aliceAsset, bobAsset]);
      assert.equal(prefixes.length, 2);
      assert.equal(prefixes[0]?.exists, true);
      assert.equal(prefixes[0]?.data.royalty_bps, 250);
      assert.equal(prefixes[0]?.data.frozen, false);
      assert.equal(prefixes[1]?.exists, true);
      assert.equal(prefixes[1]?.data.asset_id, 2n);

      const byCollection = await assetKit.fetchProgramFixedPrefixes(h.client, {
        where: { collection: collection.address, frozen: false },
      });
      assert.equal(byCollection.length, 2);

      // 6. TransferOwner + CloseAsset (0-lamport drain).
      // Advance blockhash so retrying the same TransferOwner ix (which failed while frozen) is distinct.
      h.svm.expireBlockhash();
      await h.send(
        alice,
        transferOwnerInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          owner: alice,
          newOwner: bob.address,
        }),
      );
      await h.send(
        bob,
        closeAssetInstruction({
          programAddress: PROGRAM_ID,
          asset: aliceAsset,
          owner: bob,
          destination: bob.address,
        }),
      );
      const closed = h.svm.getAccount(aliceAsset);
      assert.equal(closed.exists, false);
    },
  );
});
