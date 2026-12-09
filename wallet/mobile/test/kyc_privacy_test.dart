import 'package:flutter_test/flutter_test.dart';

import 'package:citizen_wallet_mobile/data/models/wallet_models.dart';
import 'package:citizen_wallet_mobile/data/services/crypto_service.dart';
import 'package:citizen_wallet_mobile/data/services/kyc_service.dart';
import 'package:citizen_wallet_mobile/providers/kyc_provider.dart';

final _adminX25519 = 'aa' * 32;
final _adminMlkem = 'bb' * 1184; // 2368 hex chars

class _CapturingKycService extends KycService {
  final List<Map<String, dynamic>> submitted = [];

  @override
  Future<KycStatusResult> fetchStatus({required String did, String explorerBaseUrl = ''}) async {
    return const KycStatusResult(status: 'not_submitted');
  }

  @override
  Future<KycAdminKeys> fetchAdminKeys({String explorerBaseUrl = ''}) async {
    return KycAdminKeys(
      x25519PublicKeyHex: _adminX25519,
      mlkemPublicKeyHex: _adminMlkem,
    );
  }

  @override
  Future<Map<String, dynamic>> submitEntry({
    required Map<String, dynamic> entry,
    String explorerBaseUrl = '',
  }) async {
    submitted.add(entry);
    return {'status': 'queued'};
  }
}

class _FakeCrypto implements KycPayloadCrypto {
  @override
  Future<ProtocolSigner> getOrCreateProtocolSigner(StoredWallet wallet) async {
    return ProtocolSigner(
      did: 'did:key:ed25519:${'cc' * 32}',
      verifyingKeyHex: 'cc' * 32,
    );
  }

  @override
  Future<KycEnvelope> encryptKycPayload({
    required StoredWallet wallet,
    required Map<String, dynamic> fields,
    required String adminX25519PublicKeyHex,
    required String adminMlkemPublicKeyHex,
    required String wrapContext,
  }) async {
    // Deterministic stand-in for the real WASM wrap; the provider must not
    // leak the plaintext fields regardless of what the ciphertext is.
    return KycEnvelope(
      ciphertextHex: 'ab' * 64,
      nonceHex: 'cd' * 12,
      payloadCommitment: 'sha256:${'ef' * 32}',
      authorX25519PublicKeyHex: '11' * 32,
      readerDid: 'did:key:x25519:${_adminX25519}',
      wrappedDekHex: '0222' + '33' * 1159,
    );
  }

  @override
  Future<String> signWithEd25519(StoredWallet wallet, String message) async {
    return 'ee' * 64;
  }
}

StoredWallet _wallet() => StoredWallet(
      id: 'w1',
      name: 'Test wallet',
      createdAt: '2026-01-01T00:00:00Z',
      privateKeyHex: '11' * 32,
    );

void main() {
  test('submitted KYC entry never carries plaintext PII', () async {
    final service = _CapturingKycService();
    final notifier = KycNotifier(service, _FakeCrypto());
    addTearDown(notifier.dispose);

    const fullName = 'Ada Secret Lovelace';
    const address = '12 Confidential Lane, Johannesburg';
    const dob = '1985-03-07';

    final ok = await notifier.submit(
      wallet: _wallet(),
      fullName: fullName,
      address: address,
      dateOfBirth: dob,
    );
    expect(ok, isTrue);
    expect(service.submitted.length, 1);

    final entry = service.submitted.single;
    final serialized = entry.toString();

    // No PII anywhere in the entry, its payload, or nested structures.
    expect(serialized.contains(fullName), isFalse);
    expect(serialized.contains(address), isFalse);
    expect(serialized.contains(dob), isFalse);
    expect(serialized.contains('full_name'), isFalse);
    expect(serialized.contains('address'), isFalse);

    // The confidentiality envelope is present and well formed.
    expect(entry['privacy_flag'], isTrue);
    expect(entry['privacy_mode'], 'hybrid');
    expect(entry['ciphertext_hex'], isNotEmpty);
    expect(entry['nonce_hex'], isNotEmpty);
    expect(entry['payload_commitment'], startsWith('sha256:'));

    final payload = entry['payload'] as Map<String, dynamic>;
    final wraps = payload['key_wrapped_secrets'] as List<dynamic>;
    expect(wraps.length, 1);
    final wrap = wraps.single as Map<String, dynamic>;
    expect(wrap['reader_id'], 'did:key:x25519:$_adminX25519');
    expect(wrap['wrap_algorithm'], KycNotifier.hybridWrapAlgorithm);

    // Consent receipt binds the subject, the ciphertext hash, and the reader.
    final consent = entry['consent_receipt'] as Map<String, dynamic>;
    expect(consent['subject_did'], 'did:key:ed25519:${'cc' * 32}');
    expect(consent['data_hash'], entry['payload_commitment']);
    expect((consent['authorized_readers'] as List<dynamic>).single, wrap['reader_id']);
    expect(consent['expires_at'] as int, greaterThan(consent['granted_at'] as int));

    // The wrap context is bound to the entry id and admin reader DID.
    final wrapContext = payload['wrap_context'] as String;
    expect(wrapContext, '${entry['entry_id']}:${wrap['reader_id']}');
    // Self-submission under the wallet DID, as the ledger policy requires.
    expect(entry['object_id'], entry['author']);
  });

  test('refuses to submit without a hybrid admin key', () async {
    final service = _NoMlkemKycService();
    final notifier = KycNotifier(service, _FakeCrypto());
    addTearDown(notifier.dispose);

    final ok = await notifier.submit(
      wallet: _wallet(),
      fullName: 'Ada Lovelace',
      address: 'Somewhere',
    );
    expect(ok, isFalse);
    expect(service.submitted, isEmpty);
    expect(notifier.state.error, contains('ML-KEM'));
  });

  test('refuses to submit empty identity fields', () async {
    final service = _CapturingKycService();
    final notifier = KycNotifier(service, _FakeCrypto());
    addTearDown(notifier.dispose);

    final ok = await notifier.submit(wallet: _wallet(), fullName: ' ', address: '');
    expect(ok, isFalse);
    expect(service.submitted, isEmpty);
  });
}

class _NoMlkemKycService extends KycService {
  final List<Map<String, dynamic>> submitted = [];

  @override
  Future<KycStatusResult> fetchStatus({required String did, String explorerBaseUrl = ''}) async {
    return const KycStatusResult(status: 'not_submitted');
  }

  @override
  Future<KycAdminKeys> fetchAdminKeys({String explorerBaseUrl = ''}) async {
    return KycAdminKeys(x25519PublicKeyHex: _adminX25519);
  }

  @override
  Future<Map<String, dynamic>> submitEntry({
    required Map<String, dynamic> entry,
    String explorerBaseUrl = '',
  }) async {
    submitted.add(entry);
    return {'status': 'queued'};
  }
}
