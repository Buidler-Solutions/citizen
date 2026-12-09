import 'dart:convert';

/// Fields extracted from a raw ledger entry JSON so the decrypt form can be
/// filled in one paste.
class EntryPrefill {
  const EntryPrefill({
    required this.authorPublicKeyHex,
    required this.wrappedDekHex,
    required this.wrapContext,
    required this.readerDid,
    required this.nonceHex,
    required this.ciphertextHex,
    this.readerDidForWallet,
  });

  final String authorPublicKeyHex;
  final String wrappedDekHex;
  final String wrapContext;
  final String readerDid;
  final String nonceHex;
  final String ciphertextHex;
  final String? readerDidForWallet;
}

class EntryPrefillError implements Exception {
  const EntryPrefillError(this.message);

  final String message;

  @override
  String toString() => message;
}

EntryPrefill parseEntryJson(String rawJson, {String? walletReaderDid}) {
  final Map<String, dynamic> root;
  try {
    final decoded = jsonDecode(rawJson);
    if (decoded is! Map<String, dynamic>) {
      throw const EntryPrefillError('Entry JSON must be an object.');
    }
    root = decoded;
  } catch (error) {
    if (error is EntryPrefillError) rethrow;
    throw EntryPrefillError('Entry JSON is not valid JSON: $error');
  }

  final payload = root['payload'] is Map<String, dynamic>
      ? root['payload'] as Map<String, dynamic>
      : const <String, dynamic>{};

  final wrappedSecrets = _wrappedSecrets(root, payload);
  if (wrappedSecrets.isEmpty) {
    throw const EntryPrefillError(
      'No key_wrapped_secrets found. This entry may not carry an encrypted payload.',
    );
  }

  Map<String, dynamic>? chosen;
  if (walletReaderDid != null && walletReaderDid.isNotEmpty) {
    for (final secret in wrappedSecrets) {
      if (secret['reader_id'] == walletReaderDid) {
        chosen = secret;
        break;
      }
    }
    if (chosen == null) {
      final otherReaders = wrappedSecrets
          .map((secret) => secret['reader_id'])
          .whereType<String>()
          .toList();
      throw EntryPrefillError(
        'This entry has no wrapped key for this wallet reader ($walletReaderDid). '
        'It was wrapped for: ${otherReaders.join(', ')}.',
      );
    }
  }
  chosen ??= wrappedSecrets.first;

  final authorPublicKeyHex = _firstString([
    payload['hybrid_author_x25519_public_key'],
    payload['author_public_key'],
    root['authorPublicKeyHex'],
    payload['authorPublicKeyHex'],
  ]);
  if (authorPublicKeyHex == null) {
    throw const EntryPrefillError('Entry has no author X25519 public key to decrypt with.');
  }

  final wrappedDekHex = _firstString([chosen['wrapped_dek'], chosen['wrappedDekHex']]);
  if (wrappedDekHex == null) {
    throw const EntryPrefillError('The matching key wrap has no wrapped_dek value.');
  }

  final nonceHex = _firstString([root['nonce_hex'], root['nonceHex'], payload['nonce_hex']]);
  if (nonceHex == null) {
    throw const EntryPrefillError('Entry has no nonce_hex.');
  }

  final ciphertextHex = _firstString([
    root['ciphertext_hex'],
    root['ciphertextHex'],
    payload['ciphertext_hex'],
  ]);
  if (ciphertextHex == null) {
    throw const EntryPrefillError('Entry has no ciphertext_hex.');
  }

  final entryId = _firstString([root['entry_id'], payload['entry_id']]) ?? '';
  final readerDid = _firstString([chosen['reader_id']]) ?? '';

  return EntryPrefill(
    authorPublicKeyHex: authorPublicKeyHex,
    wrappedDekHex: wrappedDekHex,
    wrapContext: '$entryId:$readerDid',
    readerDid: readerDid,
    nonceHex: nonceHex,
    ciphertextHex: ciphertextHex,
    readerDidForWallet: walletReaderDid,
  );
}

List<Map<String, dynamic>> _wrappedSecrets(
  Map<String, dynamic> root,
  Map<String, dynamic> payload,
) {
  final candidates = [
    root['key_wrapped_secrets'],
    payload['key_wrapped_secrets'],
  ];
  for (final candidate in candidates) {
    if (candidate is List) {
      return candidate.whereType<Map<String, dynamic>>().toList();
    }
  }
  return const [];
}

String? _firstString(List<dynamic> values) {
  for (final value in values) {
    if (value is String && value.trim().isNotEmpty) {
      return value.trim();
    }
  }
  return null;
}
