import 'dart:convert';

import '../../core/utils/canonical_json.dart';
import '../models/wallet_models.dart';
import 'crypto_service.dart';

/// Processes Citizen request methods for any pairing transport.
///
/// The same method contract is used by the Citizen Link relay and by
/// WalletConnect sessions, so the wallet answers both identically.
class CitizenRequestProcessor {
  CitizenRequestProcessor([CryptoService? crypto]) : _crypto = crypto ?? CryptoService();

  final CryptoService _crypto;

  Future<Map<String, dynamic>> process({
    required String method,
    required dynamic params,
    required StoredWallet wallet,
  }) async {
    final crypto = _crypto;
    switch (method) {
      case 'ctzn_signAuthChallenge':
        // dApps that know about post-quantum keys pass {"message", "scheme"}.
        // Everything else keeps the classical Ed25519 answer.
        final request = _extractParam(params);
        final requestMap = request is Map ? request : null;
        final message = (requestMap?['message'] ?? request) as String;
        final scheme = requestMap?['scheme'] as String?;
        final domain = requestMap?['domain'] as String?;
        final signer = await crypto.getOrCreateProtocolSigner(wallet);
        if (scheme == 'citizen_hybrid_ed25519_mldsa65') {
          final signature = await crypto.signAuthChallengeHybrid(
            wallet,
            message,
            domain: domain ?? CryptoService.hybridLoginDomain,
          );
          return {
            'signer': signer.did,
            'verifyingKey': signer.verifyingKeyHex,
            'loginPublicKeyHex': await crypto.hybridLoginPublicKeyHex(wallet),
            'algorithm': 'hybrid-ed25519-mldsa65',
            'signature': signature,
            'signatureEncoding': 'hex',
          };
        }
        final signature = await crypto.signAuthChallenge(wallet, message);
        return {
          'signer': signer.did,
          'verifyingKey': signer.verifyingKeyHex,
          'algorithm': 'ed25519',
          'signature': signature,
          'signatureEncoding': 'base64url',
        };

      case 'ctzn_signCitizenTx':
        final payload = _extractParam(params);
        final payloadMap = payload is String
            ? jsonDecode(payload) as Map<String, dynamic>
            : payload as Map<String, dynamic>;
        final signingPayload = canonicalJson(payloadMap);
        final payloadHash = await crypto.sha256DigestHex(signingPayload);
        final signResult = await crypto.signProtocolPayload(wallet, signingPayload);
        return {
          'signer': signResult.signerDid,
          'verifyingKey': signResult.verifyingKey,
          'signature': signResult.signature,
          'signingPayload': signingPayload,
          'payloadHash': payloadHash,
          'algorithm': 'ed25519',
          'signatureScope': 'canonical_payload_v1',
        };

      case 'ctzn_decryptTransaction':
        final decryptParams = _extractParam(params) as Map<String, dynamic>;
        final plaintext = await crypto.decryptOwnedTransactionCiphertext(
          wallet: wallet,
          authorPublicKeyHex: decryptParams['authorPublicKeyHex'] as String,
          ciphertextHex: decryptParams['ciphertextHex'] as String,
          nonceHex: decryptParams['nonceHex'] as String,
          wrappedDekHex: decryptParams['wrappedDekHex'] as String,
        );
        return {
          'plaintext': plaintext,
          'plaintextJson': _tryParseJson(plaintext),
        };

      case 'ctzn_getKeyMaterial':
        final material = await crypto.getKeyMaterial(wallet);
        return {
          'signer': {
            'did': material.signer.did,
            'verifyingKey': material.signer.verifyingKeyHex,
            'algorithm': 'ed25519',
          },
          'reader': {
            'readerDid': material.reader.did,
            'publicKeyHex': material.reader.publicKeyHex,
            'mlkemPublicKeyHex': material.reader.mlkemPublicKeyHex,
            'algorithm': 'x25519',
          },
        };

      case 'ctzn_getEncryptionPublicKey':
        final reader = await crypto.getOrCreateEncryptionReaderKey(wallet);
        return {
          'readerDid': reader.did,
          'publicKeyHex': reader.publicKeyHex,
          'mlkemPublicKeyHex': reader.mlkemPublicKeyHex,
          'algorithm': 'x25519',
        };

      case 'ctzn_getCitizenSigner':
        final signer = await crypto.getOrCreateProtocolSigner(wallet);
        return {
          'did': signer.did,
          'verifyingKey': signer.verifyingKeyHex,
          'algorithm': 'ed25519',
        };

      default:
        throw Exception('Unknown request method: $method');
    }
  }

  dynamic _extractParam(dynamic params) {
    if (params is List && params.isNotEmpty) return params.first;
    return params;
  }

  dynamic _tryParseJson(String input) {
    try {
      return jsonDecode(input);
    } catch (_) {
      return null;
    }
  }
}
