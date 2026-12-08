import 'dart:convert';
import 'dart:io';

import 'package:citizen_wallet_mobile/core/utils/canonical_json.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('canonical JSON conformance vectors match the protocol', () {
    final file =
        File('../../citizen-protocol/docs/test-vectors/canonical_json_conformance.json');
    final vectors = jsonDecode(file.readAsStringSync()) as Map<String, dynamic>;
    final entries = vectors['vectors'] as List<dynamic>;

    expect(entries, isNotEmpty);
    for (final entry in entries) {
      final vector = entry as Map<String, dynamic>;
      expect(
        canonicalJson(vector['input']),
        vector['expected_canonical_json'],
        reason: 'canonical mismatch for ${vector['id']}',
      );
    }
  });

  test('canonicalJson keeps explicit null object values', () {
    expect(
      canonicalJson(<String, dynamic>{'keep': 'value', 'explicit_null': null}),
      '{"explicit_null":null,"keep":"value"}',
    );
  });

  test('canonicalJson sorts non-ASCII keys by UTF-8 byte order', () {
    final output = canonicalJson(<String, dynamic>{
      'é': 2,
      'z': 1,
      '名': 3,
      'Z': 4,
      'a': 5,
      'É': 6,
    });
    expect(output, '{"Z":4,"a":5,"z":1,"É":6,"é":2,"名":3}');
  });
}
