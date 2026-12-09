import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:cryptography/cryptography.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:citizen_wallet_mobile/data/services/pq_wrap_service.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late PqWrapService service;
  late Map<String, dynamic> vectors;

  setUpAll(() async {
    final wasm = File('assets/pq/citizen_pq_wasm.wasm').readAsBytesSync();
    service = await PqWrapService.load(wasm);
    final vectorFile = File(
      '../../citizen-protocol/docs/test-vectors/pq/dek_wrap_hybrid.json',
    );
    vectors = jsonDecode(vectorFile.readAsStringSync()) as Map<String, dynamic>;
  });

  Map<String, dynamic> firstVector() =>
      (vectors['vectors'] as List<dynamic>).first as Map<String, dynamic>;

  test('unwraps the Rust-produced hybrid wrap', () async {
    final vector = firstVector();
    final dekHex = await service.unwrapDek(
      wrappedDekHex: vector['expected_wrapped_dek_hex'] as String,
      readerX25519Secret: _hexBytes(vector['reader_x25519_secret_hex'] as String),
      readerMlkemSeedHex: vector['reader_mlkem_seed_hex'] as String,
      authorX25519Public: await _authorPublicKey(vector),
      wrapContext: vector['wrap_context'] as String,
      readerDid: vector['reader_did'] as String,
    );
    expect(dekHex, vector['dek_hex']);
  });

  test('derives the ML-KEM-768 public key from the reader seed', () async {
    final vector = firstVector();
    final publicKeyHex = await service.mlkemPublicKeyHex(
      vector['reader_mlkem_seed_hex'] as String,
    );
    expect(publicKeyHex, vector['reader_mlkem_public_key_hex']);
    expect(publicKeyHex.length, 2368);
  });

  test('reproduces the deterministic hybrid wrap from the vector', () async {
    final vector = firstVector();
    final wrapped = await service.wrapDek(
      dekHex: vector['dek_hex'] as String,
      authorX25519Secret: _hexBytes(vector['author_x25519_secret_hex'] as String),
      readerX25519Public: _hexBytes(vector['reader_x25519_public_key_hex'] as String),
      readerMlkemPublicKeyHex: vector['reader_mlkem_public_key_hex'] as String,
      wrapContext: vector['wrap_context'] as String,
      readerDid: vector['reader_did'] as String,
      encapsulationRandomness:
          _hexBytes(vector['mlkem_encapsulation_randomness_hex'] as String),
      wrapNonce: _hexBytes(vector['nonce_hex'] as String),
    );
    expect(wrapped, vector['expected_wrapped_dek_hex']);
    expect(wrapped.length, 2322);
  });

  test('roundtrips a fresh wrap through unwrap', () async {
    final vector = firstVector();
    final dekHex = vector['dek_hex'] as String;
    final authorPublic = await _authorPublicKey(vector);
    final wrapped = await service.wrapDek(
      dekHex: dekHex,
      authorX25519Secret: _hexBytes(vector['author_x25519_secret_hex'] as String),
      readerX25519Public: _hexBytes(vector['reader_x25519_public_key_hex'] as String),
      readerMlkemPublicKeyHex: vector['reader_mlkem_public_key_hex'] as String,
      wrapContext: 'entry:fresh-roundtrip',
      readerDid: vector['reader_did'] as String,
      encapsulationRandomness: _pseudoRandomBytes(32, 7),
      wrapNonce: _pseudoRandomBytes(24, 11),
    );
    final unwrapped = await service.unwrapDek(
      wrappedDekHex: wrapped,
      readerX25519Secret: _hexBytes(vector['reader_x25519_secret_hex'] as String),
      readerMlkemSeedHex: vector['reader_mlkem_seed_hex'] as String,
      authorX25519Public: authorPublic,
      wrapContext: 'entry:fresh-roundtrip',
      readerDid: vector['reader_did'] as String,
    );
    expect(unwrapped, dekHex);
  });

  test('rejects a wrap under a different context', () async {
    final vector = firstVector();
    await expectLater(
      service.unwrapDek(
        wrappedDekHex: vector['expected_wrapped_dek_hex'] as String,
        readerX25519Secret: _hexBytes(vector['reader_x25519_secret_hex'] as String),
        readerMlkemSeedHex: vector['reader_mlkem_seed_hex'] as String,
        authorX25519Public: await _authorPublicKey(vector),
        wrapContext: 'entry:other',
        readerDid: vector['reader_did'] as String,
      ),
      throwsA(isA<PqWrapException>()),
    );
  });
}

Future<Uint8List> _authorPublicKey(Map<String, dynamic> vector) async {
  final declared = vector['author_x25519_public_key_hex'] as String?;
  if (declared != null) {
    return _hexBytes(declared);
  }
  final keyPair = await X25519().newKeyPairFromSeed(
    _hexBytes(vector['author_x25519_secret_hex'] as String),
  );
  final publicKey = await keyPair.extractPublicKey();
  return Uint8List.fromList(publicKey.bytes);
}

Uint8List _pseudoRandomBytes(int length, int seed) {
  final bytes = Uint8List(length);
  var state = seed;
  for (var index = 0; index < length; index++) {
    state = (state * 1103515245 + 12345) & 0x7fffffff;
    bytes[index] = state & 0xff;
  }
  return bytes;
}

Uint8List _hexBytes(String hex) {
  final bytes = Uint8List(hex.length ~/ 2);
  for (var index = 0; index < bytes.length; index++) {
    bytes[index] = int.parse(hex.substring(index * 2, index * 2 + 2), radix: 16);
  }
  return bytes;
}
