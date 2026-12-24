import 'dart:convert';
import 'dart:math';
import 'dart:typed_data';

import 'package:cryptography/cryptography.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import '../../core/utils/canonical_json.dart';
import '../../core/utils/hex_utils.dart';
import '../models/wallet_models.dart';
import 'pq_wrap_service.dart';

/// Narrow contract the KYC submission path depends on, so the flow can be
/// unit tested without the singleton WASM host.
abstract class KycPayloadCrypto {
  Future<ProtocolSigner> getOrCreateProtocolSigner(StoredWallet wallet);
  Future<KycEnvelope> encryptKycPayload({
    required StoredWallet wallet,
    required Map<String, dynamic> fields,
    required String adminX25519PublicKeyHex,
    required String adminMlkemPublicKeyHex,
    required String wrapContext,
  });
  Future<String> signWithEd25519(StoredWallet wallet, String message);
}

class CryptoService implements KycPayloadCrypto {
  static final CryptoService _instance = CryptoService._internal();
  factory CryptoService() => _instance;
  CryptoService._internal();

  final _ed25519 = Ed25519();
  final _x25519 = X25519();
  final _sha256 = Sha256();
  final _hmacSha512 = Hmac.sha512();
  final _chacha20 = Chacha20.poly1305Aead();
  final _xchacha20 = Xchacha20.poly1305Aead();
  final _aesGcm = AesGcm.with256bits();

  static const _defaultDerivationPath = "m/44'/930'/0'/0'/0'";
  static const readerMlkemSeedInfo = 'citizen.wallet.reader.mlkem.v1';
  static const loginMldsaSeedInfo = 'citizen.wallet.login.mldsa.v1';
  static const hybridLoginDomain = 'citizen.login.v1';
  static const _hybridWrapBytes = 1 + 24 + 1088 + 32 + 16;
  static const _legacyXchachaWrapBytes = 24 + 32 + 16;
  static const _legacyChachaWrapBytes = 12 + 32 + 16;

  Future<PqWrapService>? _pqWrapService;

  Future<PqWrapService> _loadPqWrapService() {
    return _pqWrapService ??= rootBundle
        .load('assets/pq/citizen_pq_wasm.wasm')
        .then((data) => PqWrapService.load(data.buffer.asUint8List()));
  }

  // ─── Hashing ──────────────────────────────────────────────

  Future<String> sha256Hex(String input) async {
    final bytes = utf8.encode(input);
    final digest = await _sha256.hash(bytes);
    return bytesToHex(digest.bytes);
  }

  Future<String> sha256DigestHex(String input) async {
    final hex = await sha256Hex(input);
    return 'sha256:$hex';
  }

  /// Derived login identifier shown by dApps: ctzn:<first 40 hex of sha256(key)>
  Future<String> citizenLoginAddress(String verifyingKeyHex) async {
    final normalized = verifyingKeyHex.trim().toLowerCase();
    if (!RegExp(r'^[0-9a-f]{64}$').hasMatch(normalized)) {
      throw Exception('Signer verifying key must be 32 bytes of hex.');
    }
    final bytes = <int>[
      for (var index = 0; index < normalized.length; index += 2)
        int.parse(normalized.substring(index, index + 2), radix: 16),
    ];
    final digest = await Sha256().hash(bytes);
    final hex = digest.bytes.map((byte) => byte.toRadixString(16).padLeft(2, '0')).join();
    return 'ctzn:${hex.substring(0, 40)}';
  }

  // ─── SLIP-0010 Ed25519 Derivation ────────────────────────

  Future<Uint8List> _hmacSha512Mac(List<int> key, List<int> data) async {
    final mac = await _hmacSha512.calculateMac(
      data,
      secretKey: SecretKey(key),
    );
    return Uint8List.fromList(mac.bytes);
  }

  List<int> _parseHardenedDerivationPath(String path) {
    final trimmed = path.trim();
    if (!trimmed.startsWith('m')) {
      throw ArgumentError('Derivation path must start with m.');
    }
    final parts = trimmed.split('/').skip(1).where((p) => p.isNotEmpty).toList();
    return parts.map((part) {
      if (!part.endsWith("'")) {
        throw ArgumentError('Only hardened derivation path segments are supported.');
      }
      final index = int.parse(part.substring(0, part.length - 1));
      if (index < 0) throw ArgumentError('Invalid hardened derivation index.');
      return index;
    }).toList();
  }

  Future<Uint8List> deriveEd25519SecretFromMnemonic(
    String mnemonicPhrase,
    String derivationPath,
  ) async {
    final seed = await _mnemonicToSeed(mnemonicPhrase);

    var i = await _hmacSha512Mac(utf8.encode('ed25519 seed'), seed);
    var key = i.sublist(0, 32);
    var chainCode = i.sublist(32);

    final pathIndices = _parseHardenedDerivationPath(derivationPath);
    for (final index in pathIndices) {
      final data = Uint8List(1 + key.length + 4);
      data[0] = 0x00;
      data.setRange(1, 1 + key.length, key);
      final offset = 1 + key.length;
      data[offset] = (index >> 24) & 0xff;
      data[offset + 1] = (index >> 16) & 0xff;
      data[offset + 2] = (index >> 8) & 0xff;
      data[offset + 3] = index & 0xff;

      i = await _hmacSha512Mac(chainCode, data);
      key = i.sublist(0, 32);
      chainCode = i.sublist(32);
    }

    return Uint8List.fromList(key);
  }

  Future<List<int>> _mnemonicToSeed(String mnemonicPhrase) async {
    final normalized = mnemonicPhrase.trim();
    final salt = utf8.encode('mnemonic');
    final password = utf8.encode(normalized);

    final pbkdf2 = Pbkdf2(
      macAlgorithm: Hmac.sha512(),
      iterations: 2048,
      bits: 512,
    );
    final seed = await pbkdf2.deriveKey(
      secretKey: SecretKey(password),
      nonce: salt,
    );
    return seed.extractBytes();
  }

  // ─── Ed25519 Signer ───────────────────────────────────────

  Future<ProtocolSigner> getOrCreateProtocolSigner(StoredWallet walletRecord) async {
    final secret = await _resolveProtocolSecret(walletRecord);
    final keyPair = await _ed25519.newKeyPairFromSeed(secret);
    final pubKey = await keyPair.extractPublicKey();
    final verifyingKeyHex = bytesToHex(pubKey.bytes);

    return ProtocolSigner(
      did: 'did:key:ed25519:$verifyingKeyHex',
      verifyingKeyHex: verifyingKeyHex,
    );
  }

  Future<String> signWithEd25519(StoredWallet wallet, String message) async {
    final secret = await _resolveProtocolSecret(wallet);
    final keyPair = await _ed25519.newKeyPairFromSeed(secret);
    final signature = await _ed25519.sign(utf8.encode(message), keyPair: keyPair);
    return bytesToHex(signature.bytes);
  }

  Future<({String signature, String signerDid, String verifyingKey})> signProtocolPayload(
    StoredWallet wallet,
    String signingPayload,
  ) async {
    final signer = await getOrCreateProtocolSigner(wallet);
    final signatureHex = await signWithEd25519(wallet, signingPayload);
    return (
      signature: signatureHex,
      signerDid: signer.did,
      verifyingKey: signer.verifyingKeyHex,
    );
  }

  // ─── X25519 Reader Key ────────────────────────────────────

  Future<EncryptionReaderKey> getOrCreateEncryptionReaderKey(StoredWallet walletRecord) async {
    final secret = await _resolveProtocolSecret(walletRecord);
    final keyPair = await _x25519.newKeyPairFromSeed(secret);
    final pubKey = await keyPair.extractPublicKey();
    final publicKeyHex = bytesToHex(pubKey.bytes);
    final mlkemPublicKeyHex = await _readerMlkemPublicKeyHex(secret);

    return EncryptionReaderKey(
      did: 'did:key:x25519:$publicKeyHex',
      publicKeyHex: publicKeyHex,
      mlkemPublicKeyHex: mlkemPublicKeyHex,
    );
  }

  Future<String?> _readerMlkemPublicKeyHex(Uint8List secret) async {
    try {
      final seed = await _deriveReaderMlkemSeed(secret);
      final service = await _loadPqWrapService();
      return await service.mlkemPublicKeyHex(bytesToHex(seed));
    } catch (error) {
      debugPrint('reader ML-KEM public key unavailable: $error');
      return null;
    }
  }

  Future<ProtocolKeyMaterial> getKeyMaterial(StoredWallet wallet) async {
    final signer = await getOrCreateProtocolSigner(wallet);
    final reader = await getOrCreateEncryptionReaderKey(wallet);
    return ProtocolKeyMaterial(signer: signer, reader: reader);
  }

  // ─── Hybrid Decryption (X25519 + ChaCha20-Poly1305) ───────

  Future<String> decryptOwnedTransactionCiphertext({
    required StoredWallet wallet,
    required String authorPublicKeyHex,
    required String ciphertextHex,
    required String nonceHex,
    required String wrappedDekHex,
    String? wrapContext,
    String? readerDid,
    String? readerMlkemSeedHex,
    String? readerX25519SecretHex,
  }) async {
    final readerSecret = readerX25519SecretHex != null
        ? hexToBytes(readerX25519SecretHex)
        : await _resolveProtocolSecret(wallet);
    if (readerSecret.length != 32) {
      throw Exception('Reader key is invalid for X25519 decryption.');
    }

    final authorPubBytes = hexToBytes(authorPublicKeyHex);
    if (authorPubBytes.length != 32) {
      throw Exception('authorPublicKeyHex must be 32 bytes.');
    }

    final wrappedDek = hexToBytes(wrappedDekHex);
    final Uint8List dekBytes;
    if (wrappedDek.length == _hybridWrapBytes) {
      dekBytes = await _unwrapHybridDek(
        wrappedDekHex: wrappedDekHex,
        readerSecret: readerSecret,
        authorPubBytes: authorPubBytes,
        wrapContext: wrapContext,
        readerDid: readerDid,
        readerMlkemSeedHex: readerMlkemSeedHex,
      );
    } else if (wrappedDek.length == _legacyXchachaWrapBytes) {
      dekBytes = await _unwrapLegacyDek(
        wrappedDek: wrappedDek,
        readerSecret: readerSecret,
        authorPubBytes: authorPubBytes,
        nonceLength: 24,
      );
    } else if (wrappedDek.length == _legacyChachaWrapBytes) {
      dekBytes = await _unwrapLegacyDek(
        wrappedDek: wrappedDek,
        readerSecret: readerSecret,
        authorPubBytes: authorPubBytes,
        nonceLength: 12,
      );
    } else {
      throw Exception(
        'Unsupported wrapped DEK length: ${wrappedDek.length} bytes '
        '(expected $_hybridWrapBytes hybrid, $_legacyXchachaWrapBytes legacy XChaCha, '
        'or $_legacyChachaWrapBytes legacy ChaCha).',
      );
    }
    if (dekBytes.length != 32) throw Exception('Unwrapped DEK is not 32 bytes.');

    final payloadNonce = hexToBytes(nonceHex);
    final payloadCipher = hexToBytes(ciphertextHex);
    if (payloadNonce.length != 12 && payloadNonce.length != 24) {
      throw Exception('Payload nonce must be 12 or 24 bytes.');
    }
    try {
      final box = SecretBox(
        payloadCipher.sublist(0, payloadCipher.length - 16),
        nonce: payloadNonce,
        mac: Mac(payloadCipher.sublist(payloadCipher.length - 16)),
      );
      final cipher = payloadNonce.length == 24 ? _xchacha20 : _chacha20;
      final plaintext = await cipher.decrypt(box, secretKey: SecretKey(dekBytes));
      return utf8.decode(plaintext);
    } catch (e) {
      throw Exception('Payload decryption failed: $e');
    }
  }

  /// Encrypts a KYC payload for the civic admin reader.
  ///
  /// A fresh DEK encrypts the JSON fields with ChaCha20-Poly1305 (12-byte
  /// nonce), and the DEK is wrapped once for the admin reader with the hybrid
  /// `x25519-mlkem768-hkdfsha256-xchacha20poly1305` construction. The wrap
  /// context is `${entry_id}:${reader_did}`, matching the protocol wrap
  /// convention, so the admin side can rebuild the same derivation input.
  Future<KycEnvelope> encryptKycPayload({
    required StoredWallet wallet,
    required Map<String, dynamic> fields,
    required String adminX25519PublicKeyHex,
    required String adminMlkemPublicKeyHex,
    required String wrapContext,
  }) async {
    final readerSecret = await _resolveProtocolSecret(wallet);
    final keyPair = await _x25519.newKeyPairFromSeed(readerSecret);
    final authorPublic = await keyPair.extractPublicKey();

    final adminX25519 = hexToBytes(adminX25519PublicKeyHex);
    if (adminX25519.length != 32) {
      throw Exception('KYC admin X25519 key must be 32 bytes of hex.');
    }
    final adminReaderDid = 'did:key:x25519:${bytesToHex(adminX25519)}';

    final dek = nonceBytes(32);
    final payloadNonce = nonceBytes(12);
    final box = await _chacha20.encrypt(
      utf8.encode(jsonEncode(fields)),
      secretKey: SecretKey(dek),
      nonce: payloadNonce,
    );
    final cipherBytes = Uint8List.fromList([...box.cipherText, ...box.mac.bytes]);
    final commitment = await _sha256.hash(cipherBytes);

    final service = await _loadPqWrapService();
    final wrappedDekHex = await service.wrapDek(
      dekHex: bytesToHex(dek),
      authorX25519Secret: readerSecret,
      readerX25519Public: adminX25519,
      readerMlkemPublicKeyHex: adminMlkemPublicKeyHex.trim().toLowerCase(),
      wrapContext: wrapContext,
      readerDid: adminReaderDid,
      encapsulationRandomness: nonceBytes(32),
      wrapNonce: nonceBytes(24),
    );

    return KycEnvelope(
      ciphertextHex: bytesToHex(cipherBytes),
      nonceHex: bytesToHex(payloadNonce),
      payloadCommitment: 'sha256:${bytesToHex(commitment.bytes)}',
      authorX25519PublicKeyHex: bytesToHex(authorPublic.bytes),
      readerDid: adminReaderDid,
      wrappedDekHex: wrappedDekHex,
    );
  }

  Future<Uint8List> _deriveReaderMlkemSeed(Uint8List secret) async {
    final hkdf = Hkdf(hmac: Hmac.sha256(), outputLength: 64);
    final derived = await hkdf.deriveKey(
      secretKey: SecretKey(secret),
      info: utf8.encode(readerMlkemSeedInfo),
    );
    return Uint8List.fromList(await derived.extractBytes());
  }

  // ─── Post-Quantum Login Identity ──────────────────────────
  //
  // The login address stays derived from the Ed25519 key, so enrolling a
  // post-quantum key does not change the wallet identity. The ML-DSA-65 seed is
  // derived from the same mnemonic, so restoring the wallet restores the key.

  Future<Uint8List> _deriveLoginMldsaSeed(Uint8List secret) async {
    final hkdf = Hkdf(hmac: Hmac.sha256(), outputLength: 32);
    final derived = await hkdf.deriveKey(
      secretKey: SecretKey(secret),
      info: utf8.encode(loginMldsaSeedInfo),
    );
    return Uint8List.fromList(await derived.extractBytes());
  }

  /// HKDF output for the login ML-DSA-65 seed. Public so the derivation can be
  /// pinned against the browser extension in tests.
  Future<String> deriveLoginMldsaSeedHex(Uint8List secret) async {
    return bytesToHex(await _deriveLoginMldsaSeed(secret));
  }

  Future<({String ed25519SeedHex, String mldsaSeedHex})> _hybridLoginSeeds(
    StoredWallet wallet,
  ) async {
    final secret = await _resolveProtocolSecret(wallet);
    final mldsaSeed = await _deriveLoginMldsaSeed(secret);
    return (ed25519SeedHex: bytesToHex(secret), mldsaSeedHex: bytesToHex(mldsaSeed));
  }

  /// Hybrid login public key hex (Ed25519 then ML-DSA-65) for this wallet.
  Future<String> hybridLoginPublicKeyHex(StoredWallet wallet) async {
    final seeds = await _hybridLoginSeeds(wallet);
    final service = await _loadPqWrapService();
    return service.hybridPublicKeyHex(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
    );
  }

  /// Domain and format of a mesh admission binding. The signature is produced by
  /// the same login identity that signs a login challenge, so the `did:key` that
  /// admits a mesh node is the DID this wallet already shows.
  static const meshBindingDomain = 'citizen.mesh.binding.v1';
  static const meshApprovalDomain = 'citizen.mesh.approval.v1';
  static const meshRotationDomain = 'citizen.mesh.rotation.v1';
  static const meshApprovalFormat = 'citizen-mesh-approval/v1';
  static const meshRotationFormat = 'citizen-mesh-rotation-delegation/v1';
  static const meshBindingFormat = 'citizen-mesh-binding/v1';
  static const hybridDidPrefix = 'did:key:hybrid-ed25519-mldsa65:';

  /// Fills the wallet half of a binding request and signs it.
  ///
  /// [approvals] are signed admin approvals scanned separately from the binding
  /// request; they are embedded under the binding signature so a wallet-locked
  /// mesh can admit this join. Each one is validated first: an approval the
  /// coordinator would reject (wrong node, wrong nonce, expired, unsigned)
  /// fails here, in the wallet, with a message the operator can act on.
  Future<Map<String, dynamic>> signMeshBinding(
    StoredWallet wallet,
    Map<String, dynamic> request, {
    List<Map<String, dynamic>>? approvals,
  }) async {
    final seeds = await _hybridLoginSeeds(wallet);
    return signMeshBindingWithSeeds(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
      request: request,
      approvals: approvals,
    );
  }

  /// Signs an admin approval for a privileged join (mesh wallet lock).
  ///
  /// The approval is scoped to the binding's nonce, so it cannot be replayed
  /// against a re-issued request for the same node.
  Future<Map<String, dynamic>> signMeshApproval(
    StoredWallet wallet,
    Map<String, dynamic> request,
  ) async {
    final bindingNonce = request['binding_nonce'];
    if (bindingNonce is double) {
      throw StateError(
        'this approval request has an unsafe nonce; regenerate it on the node',
      );
    }
    final existing = request['signature'];
    if (existing is String && existing.isNotEmpty) {
      throw StateError(
        'approval is already signed; sign the request, not a signed approval',
      );
    }
    final seeds = await _hybridLoginSeeds(wallet);
    final service = await _loadPqWrapService();
    final publicKeyHex = await service.hybridPublicKeyHex(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
    );
    final filled = <String, dynamic>{
      ...request,
      'format': (request['format'] as String?)?.isNotEmpty == true
          ? request['format']
          : meshApprovalFormat,
      'admin_wallet_did': '$hybridDidPrefix$publicKeyHex',
      'admin_wallet_public_key': publicKeyHex,
    };
    final unsigned = Map<String, dynamic>.from(filled)..remove('signature');
    final signature = await service.hybridLoginSignature(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
      domain: meshApprovalDomain,
      message: canonicalJson(unsigned),
    );
    return <String, dynamic>{...filled, 'signature': signature};
  }

  /// Signs a delegation that lets one node rotate its own keys.
  ///
  /// The wallet signs once; the node then proves each rotation with the key it
  /// is retiring, so routine rotation never needs the phone.
  Future<Map<String, dynamic>> signMeshRotation(
    StoredWallet wallet,
    Map<String, dynamic> request,
  ) async {
    final nonce = request['nonce'];
    if (nonce is double) {
      throw StateError(
        'this delegation request has an unsafe nonce; regenerate it on the node',
      );
    }
    final existing = request['signature'];
    if (existing is String && existing.isNotEmpty) {
      throw StateError(
        'delegation is already signed; sign the request, not a signed delegation',
      );
    }
    final seeds = await _hybridLoginSeeds(wallet);
    final service = await _loadPqWrapService();
    final publicKeyHex = await service.hybridPublicKeyHex(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
    );
    final filled = <String, dynamic>{
      ...request,
      'format': (request['format'] as String?)?.isNotEmpty == true
          ? request['format']
          : meshRotationFormat,
      'wallet_did': '$hybridDidPrefix$publicKeyHex',
      'wallet_public_key': publicKeyHex,
    };
    final unsigned = Map<String, dynamic>.from(filled)..remove('signature');
    final signature = await service.hybridLoginSignature(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
      domain: meshRotationDomain,
      message: canonicalJson(unsigned),
    );
    return <String, dynamic>{...filled, 'signature': signature};
  }

  /// Signs whichever mesh artifact was scanned or pasted.
  ///
  /// One entry point for the three things a node operator can hand you: a join
  /// binding, an admin approval for a wallet-locked mesh, or a rotation
  /// delegation. An unknown format fails loudly instead of signing the wrong
  /// domain. [approvals] only applies to a binding: signed admin approvals to
  /// embed under the binding signature.
  Future<Map<String, dynamic>> signMeshArtifact(
    StoredWallet wallet,
    Map<String, dynamic> request, {
    List<Map<String, dynamic>>? approvals,
  }) async {
    final format = request['format'];
    if (format == meshApprovalFormat) {
      return signMeshApproval(wallet, request);
    }
    if (format == meshRotationFormat) {
      return signMeshRotation(wallet, request);
    }
    if (format == null || format == '' || format == meshBindingFormat) {
      return signMeshBinding(wallet, request, approvals: approvals);
    }
    throw FormatException('unknown mesh artifact format: $format');
  }

  /// Validates the admin approvals that will be embedded in a binding, the
  /// same way the coordinator validates them, so a bad approval fails at
  /// signing time instead of at join time. Merges approvals already riding on
  /// the request with separately scanned ones; the returned list is what gets
  /// embedded under the binding signature.
  static List<Map<String, dynamic>> validateMeshApprovals(
    Map<String, dynamic> request,
    List<Map<String, dynamic>>? approvals,
  ) {
    final merged = <Map<String, dynamic>>[];
    final embedded = request['approvals'];
    if (embedded is List) {
      for (final entry in embedded) {
        if (entry is Map<String, dynamic>) {
          merged.add(entry);
        }
      }
    }
    if (approvals != null) {
      merged.addAll(approvals);
    }
    if (merged.isEmpty) {
      return merged;
    }
    final nowMs = DateTime.now().millisecondsSinceEpoch;
    for (var index = 0; index < merged.length; index++) {
      final approval = merged[index];
      final label = 'admin approval ${index + 1}';
      if (approval['format'] != meshApprovalFormat) {
        throw StateError(
          '$label is not a $meshApprovalFormat document; scan the signed approval, not the approval request',
        );
      }
      final signature = approval['signature'];
      if (signature is! String || signature.isEmpty) {
        throw StateError(
          '$label is not signed; approvals must be signed by an admin wallet first',
        );
      }
      final adminKey = approval['admin_wallet_public_key'];
      if (adminKey is! String || adminKey.isEmpty) {
        throw StateError('$label has no admin wallet public key');
      }
      final adminDid = approval['admin_wallet_did'];
      if (adminDid != '$hybridDidPrefix$adminKey') {
        throw StateError(
          '$label has an admin wallet did that does not match its public key',
        );
      }
      final bindingNonce = approval['binding_nonce'];
      if (bindingNonce is double) {
        throw StateError(
          '$label has an unsafe nonce; ask the admin to regenerate the approval',
        );
      }
      final covered = <String, Object?>{
        'mesh': request['mesh'],
        'node_id': request['node_id'],
        'public_key': request['public_key'],
        'role': request['role'],
        'binding_nonce': request['nonce'],
      };
      covered.forEach((field, expected) {
        if (approval[field] != expected) {
          throw StateError(
            '$label does not cover this binding request ($field differs); ask the admin to re-approve the current request',
          );
        }
      });
      final notAfter = approval['not_after_ms'];
      if (notAfter is! num) {
        throw StateError('$label has no valid expiry');
      }
      if (notAfter <= nowMs) {
        throw StateError(
          '$label is expired; ask the admin for a fresh approval',
        );
      }
    }
    return merged;
  }

  /// Same signing step for callers that already hold the login seeds.
  Future<Map<String, dynamic>> signMeshBindingWithSeeds({
    required String ed25519SeedHex,
    required String mldsaSeedHex,
    required Map<String, dynamic> request,
    List<Map<String, dynamic>>? approvals,
  }) async {
    final nonce = request['nonce'];
    if (nonce is double) {
      // A u64 above 2^63 arrives as a double, and can never be read back as a
      // u64 by the coordinator. Refuse instead of signing a binding the mesh
      // will reject.
      throw StateError(
        'this binding request has an unsafe nonce; regenerate it on the desktop',
      );
    }
    final existing = request['signature'];
    if (existing is String && existing.isNotEmpty) {
      throw StateError(
        'binding is already signed; sign the request, not a signed binding',
      );
    }
    final validatedApprovals = validateMeshApprovals(request, approvals);
    final service = await _loadPqWrapService();
    final publicKeyHex = await service.hybridPublicKeyHex(
      ed25519SeedHex: ed25519SeedHex,
      mldsaSeedHex: mldsaSeedHex,
    );
    final filled = <String, dynamic>{
      ...request,
      'format': (request['format'] as String?)?.isNotEmpty == true
          ? request['format']
          : meshBindingFormat,
      'wallet_did': '$hybridDidPrefix$publicKeyHex',
      'wallet_public_key': publicKeyHex,
      if (validatedApprovals.isNotEmpty) 'approvals': validatedApprovals,
    };
    final unsigned = Map<String, dynamic>.from(filled)..remove('signature');
    final signature = await service.hybridLoginSignature(
      ed25519SeedHex: ed25519SeedHex,
      mldsaSeedHex: mldsaSeedHex,
      domain: meshBindingDomain,
      message: canonicalJson(unsigned),
    );
    return <String, dynamic>{...filled, 'signature': signature};
  }

  /// Signs a login challenge with Ed25519 and ML-DSA-65 together. The returned
  /// value carries the `hybrid-ed25519-mldsa65:` label the relay expects.
  Future<String> signAuthChallengeHybrid(
    StoredWallet wallet,
    String message, {
    String domain = hybridLoginDomain,
  }) async {
    final seeds = await _hybridLoginSeeds(wallet);
    final service = await _loadPqWrapService();
    return service.hybridLoginSignature(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
      domain: domain,
      message: message,
    );
  }

  /// The wallet's hybrid DID: the identity mesh bindings, approvals and
  /// desktop sign-ins are keyed on.
  Future<String> hybridDid(StoredWallet wallet) async {
    final seeds = await _hybridLoginSeeds(wallet);
    final service = await _loadPqWrapService();
    final publicKeyHex = await service.hybridPublicKeyHex(
      ed25519SeedHex: seeds.ed25519SeedHex,
      mldsaSeedHex: seeds.mldsaSeedHex,
    );
    return '$hybridDidPrefix$publicKeyHex';
  }

  Future<Uint8List> _unwrapHybridDek({
    required String wrappedDekHex,
    required Uint8List readerSecret,
    required Uint8List authorPubBytes,
    String? wrapContext,
    String? readerDid,
    String? readerMlkemSeedHex,
  }) async {
    if (wrapContext == null || wrapContext.trim().isEmpty) {
      throw Exception(
        'wrapContext (entry_id:reader_id from key_wrapped_secrets) is required to decrypt a hybrid wrapped DEK.',
      );
    }
    final keyPair = await _x25519.newKeyPairFromSeed(readerSecret);
    final publicKey = await keyPair.extractPublicKey();
    final resolvedReaderDid =
        readerDid?.trim().isNotEmpty == true ? readerDid!.trim() : 'did:key:x25519:${bytesToHex(publicKey.bytes)}';
    final seedHex = readerMlkemSeedHex != null && readerMlkemSeedHex.trim().isNotEmpty
        ? readerMlkemSeedHex.trim()
        : bytesToHex(await _deriveReaderMlkemSeed(readerSecret));
    final service = await _loadPqWrapService();
    final dekHex = await service.unwrapDek(
      wrappedDekHex: wrappedDekHex.trim(),
      readerX25519Secret: readerSecret,
      readerMlkemSeedHex: seedHex,
      authorX25519Public: authorPubBytes,
      wrapContext: wrapContext.trim(),
      readerDid: resolvedReaderDid,
    );
    return Uint8List.fromList(hexToBytes(dekHex));
  }

  Future<Uint8List> _unwrapLegacyDek({
    required Uint8List wrappedDek,
    required Uint8List readerSecret,
    required Uint8List authorPubBytes,
    required int nonceLength,
  }) async {
    final readerKeyPair = await _x25519.newKeyPairFromSeed(readerSecret);
    final authorPubKey = SimplePublicKey(authorPubBytes, type: KeyPairType.x25519);
    final sharedSecret = await _x25519.sharedSecretKey(
      keyPair: readerKeyPair,
      remotePublicKey: authorPubKey,
    );
    final sharedSecretBytes = await sharedSecret.extractBytes();
    final wrapKeyDigest = await _sha256.hash(sharedSecretBytes);
    final wrapKey = wrapKeyDigest.bytes;

    final dekNonce = wrappedDek.sublist(0, nonceLength);
    final dekCipher = wrappedDek.sublist(nonceLength);
    final box = SecretBox(
      dekCipher.sublist(0, dekCipher.length - 16),
      nonce: dekNonce,
      mac: Mac(dekCipher.sublist(dekCipher.length - 16)),
    );
    final cipher = nonceLength == 24 ? _xchacha20 : _chacha20;
    try {
      final unwrapped = await cipher.decrypt(box, secretKey: SecretKey(wrapKey));
      return Uint8List.fromList(unwrapped);
    } catch (e) {
      throw Exception('Unable to unwrap transaction DEK with provided reader key/material.');
    }
  }

  // ─── Auth Challenge Signing ───────────────────────────────

  Future<String> signAuthChallenge(StoredWallet wallet, String message) async {
    final secret = await _resolveProtocolSecret(wallet);
    final keyPair = await _ed25519.newKeyPairFromSeed(secret);
    final signature = await _ed25519.sign(utf8.encode(message), keyPair: keyPair);
    return bytesToBase64Url(signature.bytes);
  }

  // ─── Backup Vault Encryption ──────────────────────────────

  Future<String> encryptBackupPayload(String passphrase, String payloadJson) async {
    final pbkdf2 = Pbkdf2(
      macAlgorithm: Hmac.sha256(),
      iterations: 210000,
      bits: 256,
    );
    final salt = nonceBytes(16);
    final key = await pbkdf2.deriveKey(
      secretKey: SecretKey(utf8.encode(passphrase)),
      nonce: salt,
    );
    final iv = nonceBytes(12);
    final box = await _aesGcm.encrypt(
      utf8.encode(payloadJson),
      secretKey: key,
      nonce: iv,
    );

    final envelope = {
      'version': 1,
      'algorithm': 'aes-256-gcm',
      'kdf': {'name': 'pbkdf2-sha256', 'iterations': 210000},
      'salt': bytesToHex(salt),
      'iv': bytesToHex(iv),
      'ciphertext': bytesToHex(box.cipherText) + bytesToHex(box.mac.bytes),
    };
    return base64.encode(utf8.encode(jsonEncode(envelope)));
  }

  Future<String> decryptBackupPayload(String passphrase, String encoded) async {
    final json = jsonDecode(utf8.decode(base64.decode(encoded))) as Map<String, dynamic>;
    final saltHex = json['salt'] as String;
    final ivHex = json['iv'] as String;
    final cipherHex = json['ciphertext'] as String;
    final iterations = (json['kdf'] as Map<String, dynamic>)['iterations'] as int;

    final pbkdf2 = Pbkdf2(
      macAlgorithm: Hmac.sha256(),
      iterations: iterations,
      bits: 256,
    );
    final key = await pbkdf2.deriveKey(
      secretKey: SecretKey(utf8.encode(passphrase)),
      nonce: hexToBytes(saltHex),
    );

    final cipherBytes = hexToBytes(cipherHex);
    final box = SecretBox(
      cipherBytes.sublist(0, cipherBytes.length - 16),
      nonce: hexToBytes(ivHex),
      mac: Mac(cipherBytes.sublist(cipherBytes.length - 16)),
    );
    final plaintext = await _aesGcm.decrypt(box, secretKey: key);
    return utf8.decode(plaintext);
  }

  // ─── Helpers ──────────────────────────────────────────────

  Future<Uint8List> _resolveProtocolSecret(StoredWallet wallet) async {
    if (wallet.mnemonicPhrase != null && wallet.mnemonicPhrase!.isNotEmpty) {
      final path = wallet.derivationPath ?? _defaultDerivationPath;
      return deriveEd25519SecretFromMnemonic(wallet.mnemonicPhrase!, path);
    }
    return hexToBytes(wallet.privateKeyHex);
  }

  Future<String> derivePrivateKeyHex(String mnemonicPhrase, String derivationPath) async {
    final secret = await deriveEd25519SecretFromMnemonic(mnemonicPhrase, derivationPath);
    return bytesToHex(secret);
  }

  Uint8List nonceBytes(int length) {
    final random = Random.secure();
    return Uint8List.fromList(List<int>.generate(length, (_) => random.nextInt(256)));
  }

  String generateWalletId() {
    final ts = DateTime.now().millisecondsSinceEpoch;
    final rand = bytesToHex(nonceBytes(4));
    return 'wallet-$ts-$rand';
  }
}

/// Encrypted KYC submission material for a civic admin reader.
class KycEnvelope {
  const KycEnvelope({
    required this.ciphertextHex,
    required this.nonceHex,
    required this.payloadCommitment,
    required this.authorX25519PublicKeyHex,
    required this.readerDid,
    required this.wrappedDekHex,
  });

  final String ciphertextHex;
  final String nonceHex;
  final String payloadCommitment;
  final String authorX25519PublicKeyHex;
  final String readerDid;
  final String wrappedDekHex;
}
