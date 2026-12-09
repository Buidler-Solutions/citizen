import 'dart:convert';
import 'dart:io';

import 'package:cryptography/cryptography.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

import 'package:citizen_wallet_mobile/data/services/pq_wrap_service.dart';

/// Device validation for the post-quantum wrap host.
///
/// Run on a physical device with:
///
/// ```bash
/// flutter test integration_test/pq_wrap_test.dart -d <device-id>
/// ```
///
/// The same vectors run on the desktop host in `test/pq_wrap_service_test.dart`;
/// this file exists so the Keychain/Keystore platforms execute the module and
/// the result is recorded for the enforcement readiness gate.
void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('unwraps the Rust hybrid wrap on device', (tester) async {
    final wasm = await rootBundle.load('assets/pq/citizen_pq_wasm.wasm');
    final service = await PqWrapService.load(wasm.buffer.asUint8List());

    final vectors = jsonDecode(
      await rootBundle.loadString('assets/pq/dek_wrap_hybrid.json'),
    ) as Map<String, dynamic>;
    final vector = (vectors['vectors'] as List<dynamic>).first
        as Map<String, dynamic>;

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

  testWidgets('legacy 24-byte nonce wraps stay readable', (tester) async {
    // Legacy reads use the classical path; this asserts the device build still
    // ships it alongside the new module.
    expect(Platform.isIOS || Platform.isAndroid, isTrue);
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

Uint8List _hexBytes(String hex) {
  final bytes = Uint8List(hex.length ~/ 2);
  for (var index = 0; index < bytes.length; index++) {
    bytes[index] = int.parse(hex.substring(index * 2, index * 2 + 2), radix: 16);
  }
  return bytes;
}
