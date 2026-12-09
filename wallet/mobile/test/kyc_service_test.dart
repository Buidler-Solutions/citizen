import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import 'package:citizen_wallet_mobile/data/services/kyc_service.dart';

void main() {
  test('parses an approved status with jurisdiction', () async {
    final client = MockClient((request) async {
      expect(request.url.pathSegments.last, 'did:key:ed25519:abc');
      return http.Response(
        jsonEncode({
          'did': 'did:key:ed25519:abc',
          'kyc_status': 'approved',
          'verified_by': 'did:key:ed25519:admin',
          'jurisdiction_path': ['ZA', 'GP', 'JHB'],
          'submitted_at': '2026-12-10T10:00:00Z',
        }),
        200,
        headers: {'content-type': 'application/json'},
      );
    });
    final service = KycService(client: client);
    final result = await service.fetchStatus(
      did: 'did:key:ed25519:abc',
      explorerBaseUrl: 'http://explorer.test',
    );
    expect(result.status, 'approved');
    expect(result.isApproved, isTrue);
    expect(result.jurisdictionPath, ['ZA', 'GP', 'JHB']);
    expect(result.verifiedBy, 'did:key:ed25519:admin');
    expect(result.submittedAt, isNotNull);
  });

  test('parses a not-submitted status', () async {
    final client = MockClient((request) async {
      return http.Response(
        jsonEncode({'did': 'did:key:ed25519:abc', 'kyc_status': 'not_submitted'}),
        200,
        headers: {'content-type': 'application/json'},
      );
    });
    final service = KycService(client: client);
    final result = await service.fetchStatus(
      did: 'did:key:ed25519:abc',
      explorerBaseUrl: 'http://explorer.test',
    );
    expect(result.status, 'not_submitted');
    expect(result.jurisdictionPath, isEmpty);
  });

  test('fetchAdminKeys returns the x25519 and ML-KEM keys', () async {
    final client = MockClient((request) async {
      expect(request.url.path, '/civic/admin/kyc-public-key');
      return http.Response(
        jsonEncode({
          'public_key': 'aa' * 32,
          'kyc_mlkem_public_key': 'bb' * 1184,
          'source': 'namespace',
        }),
        200,
        headers: {'content-type': 'application/json'},
      );
    });
    final service = KycService(client: client);
    final keys = await service.fetchAdminKeys(explorerBaseUrl: 'http://explorer.test');
    expect(keys.x25519PublicKeyHex, 'aa' * 32);
    expect(keys.mlkemPublicKeyHex, 'bb' * 1184);
  });

  test('fetchAdminKeys fails loudly when no key is published', () async {
    final client = MockClient((request) async {
      return http.Response(
        jsonEncode({'public_key': null, 'message': 'No KYC encryption public key has been set'}),
        404,
        headers: {'content-type': 'application/json'},
      );
    });
    final service = KycService(client: client);
    await expectLater(
      service.fetchAdminKeys(explorerBaseUrl: 'http://explorer.test'),
      throwsA(isA<Exception>()),
    );
  });

  test('submitEntry posts the signed entry', () async {
    late Map<String, dynamic> posted;
    final client = MockClient((request) async {
      expect(request.method, 'POST');
      expect(request.url.path, '/entries/submit');
      posted = jsonDecode(request.body) as Map<String, dynamic>;
      return http.Response(
        jsonEncode({'entry_id': posted['entry_id'], 'status': 'queued'}),
        200,
        headers: {'content-type': 'application/json'},
      );
    });
    final service = KycService(client: client);
    final receipt = await service.submitEntry(
      entry: {
        'entry_id': '5f0f1f0e-0000-4000-8000-000000000000',
        'namespace': 'identity.kyc',
        'action': 'SUBMIT_KYC',
      },
      explorerBaseUrl: 'http://explorer.test',
    );
    expect(posted['namespace'], 'identity.kyc');
    expect(receipt['status'], 'queued');
  });
}
