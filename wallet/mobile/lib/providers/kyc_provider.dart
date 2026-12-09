import 'dart:math';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../core/utils/canonical_json.dart';
import '../data/models/wallet_models.dart';
import '../data/services/crypto_service.dart';
import '../data/services/kyc_service.dart';
import 'service_providers.dart';

enum KycPhase { unknown, notSubmitted, submitted, approved, revoked }

class KycState {
  final bool loading;
  final KycPhase phase;
  final List<String> jurisdictionPath;
  final String? verifiedBy;
  final DateTime? submittedAt;
  final bool submitting;
  final String? error;
  final String? notice;

  const KycState({
    this.loading = false,
    this.phase = KycPhase.unknown,
    this.jurisdictionPath = const [],
    this.verifiedBy,
    this.submittedAt,
    this.submitting = false,
    this.error,
    this.notice,
  });

  KycState copyWith({
    bool? loading,
    KycPhase? phase,
    List<String>? jurisdictionPath,
    String? verifiedBy,
    DateTime? submittedAt,
    bool? submitting,
    String? error,
    bool clearError = false,
    String? notice,
    bool clearNotice = false,
  }) {
    return KycState(
      loading: loading ?? this.loading,
      phase: phase ?? this.phase,
      jurisdictionPath: jurisdictionPath ?? this.jurisdictionPath,
      verifiedBy: verifiedBy ?? this.verifiedBy,
      submittedAt: submittedAt ?? this.submittedAt,
      submitting: submitting ?? this.submitting,
      error: clearError ? null : (error ?? this.error),
      notice: clearNotice ? null : (notice ?? this.notice),
    );
  }
}

class KycNotifier extends StateNotifier<KycState> {
  KycNotifier(this._service, this._crypto) : super(const KycState());

  static const hybridWrapAlgorithm = 'x25519-mlkem768-hkdfsha256-xchacha20poly1305';

  final KycService _service;
  final KycPayloadCrypto _crypto;

  Future<void> refresh(StoredWallet wallet) async {
    state = state.copyWith(loading: true, clearError: true);
    try {
      final signer = await _crypto.getOrCreateProtocolSigner(wallet);
      final result = await _service.fetchStatus(did: signer.did);
      state = state.copyWith(
        loading: false,
        phase: _phaseFor(result.status),
        jurisdictionPath: result.jurisdictionPath,
        verifiedBy: result.verifiedBy,
        submittedAt: result.submittedAt,
      );
    } catch (error) {
      state = state.copyWith(loading: false, error: error.toString());
    }
  }

  /// Encrypts the identity fields for the civic admin reader and submits a
  /// signed `SUBMIT_KYC` entry. The plaintext never leaves the device except
  /// inside the hybrid-wrapped ciphertext.
  Future<bool> submit({
    required StoredWallet wallet,
    required String fullName,
    required String address,
    String? dateOfBirth,
  }) async {
    if (fullName.trim().isEmpty || address.trim().isEmpty) {
      state = state.copyWith(error: 'Full name and address are required.');
      return false;
    }
    state = state.copyWith(submitting: true, clearError: true, clearNotice: true);
    try {
      final keys = await _service.fetchAdminKeys();
      final mlkem = keys.mlkemPublicKeyHex;
      if (mlkem == null || mlkem.length != 2368) {
        throw Exception(
          'The civic administrator KYC key does not include an ML-KEM public key, '
          'so a hybrid wrap cannot be built.',
        );
      }

      final signer = await _crypto.getOrCreateProtocolSigner(wallet);
      final entryId = _uuidV4();
      final adminReaderDid = 'did:key:x25519:${keys.x25519PublicKeyHex.toLowerCase()}';
      final wrapContext = '$entryId:$adminReaderDid';

      final fields = <String, dynamic>{
        'full_name': fullName.trim(),
        'address': address.trim(),
        if (dateOfBirth != null && dateOfBirth.trim().isNotEmpty)
          'date_of_birth': dateOfBirth.trim(),
        'jurisdiction': 'pending_review',
      };

      final envelope = await _crypto.encryptKycPayload(
        wallet: wallet,
        fields: fields,
        adminX25519PublicKeyHex: keys.x25519PublicKeyHex,
        adminMlkemPublicKeyHex: mlkem,
        wrapContext: wrapContext,
      );

      final payload = <String, dynamic>{
        'schema_version': '1.0.0',
        'submitted_at': DateTime.now().toUtc().toIso8601String(),
        'wrap_context': wrapContext,
        'hybrid_author_x25519_public_key': envelope.authorX25519PublicKeyHex,
        'key_wrapped_secrets': [
          {
            'reader_id': envelope.readerDid,
            'wrapped_dek': envelope.wrappedDekHex,
            'wrap_algorithm': hybridWrapAlgorithm,
          },
        ],
      };

      final timestamp = DateTime.now().millisecondsSinceEpoch ~/ 1000;
      final signingPayload = canonicalJson(<String, dynamic>{
        'entry_id': entryId,
        'namespace': 'identity.kyc',
        'action': 'SUBMIT_KYC',
        'object_id': signer.did,
        'payload': payload,
        'author': signer.did,
        'timestamp': timestamp,
      });
      final signature = await _crypto.signWithEd25519(wallet, signingPayload);

      final entry = <String, dynamic>{
        'entry_id': entryId,
        'namespace': 'identity.kyc',
        'action': 'SUBMIT_KYC',
        'object_id': signer.did,
        'payload': payload,
        'author': signer.did,
        'signature': signature,
        'timestamp': timestamp,
        'privacy_flag': true,
        'privacy_mode': 'hybrid',
        'ciphertext_hex': envelope.ciphertextHex,
        'nonce_hex': envelope.nonceHex,
        'payload_commitment': envelope.payloadCommitment,
        'authorized_readers': [envelope.readerDid],
        'key_wrapped_secrets': payload['key_wrapped_secrets'],
        'consent_receipt': {
          'subject_did': signer.did,
          'data_hash': envelope.payloadCommitment,
          'policy_ref': 'citizen.kyc.encrypted.v1',
          'granted_at': timestamp,
          'expires_at': timestamp + 3650 * 24 * 60 * 60,
          'authorized_readers': [envelope.readerDid],
        },
      };

      await _service.submitEntry(entry: entry);
      state = state.copyWith(
        submitting: false,
        notice: 'KYC submitted. A civic administrator will review the encrypted payload.',
      );
      await refresh(wallet);
      return true;
    } catch (error) {
      state = state.copyWith(submitting: false, error: error.toString());
      return false;
    }
  }

  void clearError() => state = state.copyWith(clearError: true);

  void clearNotice() => state = state.copyWith(clearNotice: true);

  KycPhase _phaseFor(String status) {
    return switch (status) {
      'not_submitted' => KycPhase.notSubmitted,
      'submitted' => KycPhase.submitted,
      'approved' => KycPhase.approved,
      'revoked' => KycPhase.revoked,
      _ => KycPhase.unknown,
    };
  }

  String _uuidV4() {
    final random = Random.secure();
    final bytes = List<int>.generate(16, (_) => random.nextInt(256));
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    final hex = bytes.map((b) => b.toRadixString(16).padLeft(2, '0')).join();
    return '${hex.substring(0, 8)}-${hex.substring(8, 12)}-${hex.substring(12, 16)}-'
        '${hex.substring(16, 20)}-${hex.substring(20)}';
  }
}

final kycServiceProvider = Provider<KycService>((ref) => KycService());

final kycProvider = StateNotifierProvider<KycNotifier, KycState>((ref) {
  return KycNotifier(
    ref.read(kycServiceProvider),
    ref.read(cryptoServiceProvider),
  );
});
