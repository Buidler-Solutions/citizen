import 'dart:io';
import 'dart:typed_data';

import 'package:cryptography/cryptography.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:citizen_wallet_mobile/data/services/crypto_service.dart';
import 'package:citizen_wallet_mobile/core/utils/hex_utils.dart';
import 'package:citizen_wallet_mobile/data/services/pq_wrap_service.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  const walletSecretSeed = 7;
  // Produced by the browser extension derivation for the same secret, so the two
  // wallets agree on the post-quantum half of a shared address.
  const expectedMldsaSeedHex =
      'be959d66bf0ab64feb272e39d68d784f41f4e0855fe63b23fc07a0cf991382b9';

  late PqWrapService wasm;
  late Uint8List secret;

  setUpAll(() async {
    final bytes = File('assets/pq/citizen_pq_wasm.wasm').readAsBytesSync();
    wasm = await PqWrapService.load(bytes);
    secret = Uint8List.fromList(List<int>.filled(32, walletSecretSeed));
  });

  test('login ML-DSA seed matches the extension derivation', () async {
    final seedHex = await CryptoService().deriveLoginMldsaSeedHex(secret);
    expect(seedHex, expectedMldsaSeedHex);
  });

  test('hybrid login public key carries the Ed25519 half first', () async {
    final ed25519 = Ed25519();
    final keyPair = await ed25519.newKeyPairFromSeed(secret);
    final ed25519Public = (await keyPair.extractPublicKey()).bytes;
    final ed25519PublicHex =
        ed25519Public.map((b) => b.toRadixString(16).padLeft(2, '0')).join();

    final publicKeyHex = await wasm.hybridPublicKeyHex(
      ed25519SeedHex: bytesToHex(secret),
      mldsaSeedHex: await CryptoService().deriveLoginMldsaSeedHex(secret),
    );

    expect(publicKeyHex.length, 3968);
    expect(publicKeyHex.substring(0, 64), ed25519PublicHex);
  });

  test('hybrid login signature uses the relay wire format', () async {
    final signature = await wasm.hybridLoginSignature(
      ed25519SeedHex: bytesToHex(secret),
      mldsaSeedHex: await CryptoService().deriveLoginMldsaSeedHex(secret),
      domain: CryptoService.hybridLoginDomain,
      message: 'Citizen Wallet Login\nNonce: abcd',
    );

    expect(signature.startsWith('hybrid-ed25519-mldsa65:'), isTrue);
    expect(signature.length, 6769);
  });

  test('signs a mesh binding with the same login identity', () async {
    final crypto = CryptoService();
    final seeds = (
      ed25519SeedHex: bytesToHex(secret),
      mldsaSeedHex: await crypto.deriveLoginMldsaSeedHex(secret),
    );
    final publicKeyHex = await wasm.hybridPublicKeyHex(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
    );

    final signed = await crypto.signMeshBindingWithSeeds(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
      request: <String, dynamic>{
        'format': 'citizen-mesh-binding/v1',
        'mesh': 'mesh.home',
        'node_id': 'did:key:hybrid-ed25519-mldsa65:node',
        'public_key': 'node-key',
        'role': 'validator',
        'wallet_did': '',
        'wallet_public_key': '',
        'issued_at_ms': 1000000,
        'not_after_ms': 2000000,
        'nonce': 7,
      },
    );

    expect(signed['wallet_public_key'], publicKeyHex);
    expect(
      signed['wallet_did'],
      'did:key:hybrid-ed25519-mldsa65:$publicKeyHex',
    );
    expect(
      (signed['signature'] as String).startsWith('hybrid-ed25519-mldsa65:'),
      isTrue,
    );
    expect((signed['signature'] as String).length, 6769);
  });

  test('refuses to sign an already signed mesh binding', () async {
    final crypto = CryptoService();
    final seeds = (
      ed25519SeedHex: bytesToHex(secret),
      mldsaSeedHex: await crypto.deriveLoginMldsaSeedHex(secret),
    );
    final signed = await crypto.signMeshBindingWithSeeds(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
      request: <String, dynamic>{
        'mesh': 'mesh.home',
        'node_id': 'did:key:hybrid-ed25519-mldsa65:node',
        'public_key': 'node-key',
        'role': 'validator',
        'issued_at_ms': 1000000,
        'not_after_ms': 2000000,
      },
    );
    expect(
      () => crypto.signMeshBindingWithSeeds(
        ed25519SeedHex: seeds.ed25519SeedHex,
        mldsaSeedHex: seeds.mldsaSeedHex,
        request: signed,
      ),
      throwsA(isA<StateError>()),
    );
  });
}
