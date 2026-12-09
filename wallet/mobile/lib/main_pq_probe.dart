import 'dart:convert';
import 'dart:io';

import 'package:cryptography/cryptography.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import 'data/services/pq_wrap_service.dart';

/// Headless device probe for the post-quantum wrap host.
///
/// Runs the Rust-produced vector on the device and prints a marker that the
/// host captures with `xcrun devicectl device process launch --console`, so
/// validation works even when Flutter's VM service cannot be reached.
Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  try {
    final wasm = await rootBundle.load('assets/pq/citizen_pq_wasm.wasm');
    final service = await PqWrapService.load(wasm.buffer.asUint8List());
    final vectors = jsonDecode(
      await rootBundle.loadString('assets/pq/dek_wrap_hybrid.json'),
    ) as Map<String, dynamic>;
    final vector = (vectors['vectors'] as List<dynamic>).first as Map<String, dynamic>;

    final dekHex = await service.unwrapDek(
      wrappedDekHex: vector['expected_wrapped_dek_hex'] as String,
      readerX25519Secret: _hexBytes(vector['reader_x25519_secret_hex'] as String),
      readerMlkemSeedHex: vector['reader_mlkem_seed_hex'] as String,
      authorX25519Public: await _authorPublicKey(vector),
      wrapContext: vector['wrap_context'] as String,
      readerDid: vector['reader_did'] as String,
    );
    final matches = dekHex.toLowerCase() == (vector['dek_hex'] as String).toLowerCase();
    _record('PQ_PROBE_RESULT ${matches ? "OK" : "MISMATCH"} $dekHex');
  } catch (error, stack) {
    _record('PQ_PROBE_RESULT ERROR $error $stack');
  }
  runApp(const SizedBox.shrink());
}

/// Result file: release builds on iOS do not forward Dart stdout to the system
/// console, so the probe records its verdict in the app container instead.
void _record(String message) {
  // ignore: avoid_print
  print(message);
  try {
    final file = File('${Directory.systemTemp.path}/pq_probe_result.txt');
    file.writeAsStringSync('$message\n');
  } catch (_) {
    // Best effort: the console fallback above still applies.
  }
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
