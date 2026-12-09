import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';

import 'package:citizen_wallet_mobile/data/services/entry_prefill.dart';

const _readerDid =
    'did:key:x25519:1cf579aba45a10ba1d1ef06d91fca2aa9ed0a1150515653155405d0b18cb9a67';
const _otherReaderDid =
    'did:key:ed25519:cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd';
const _entryId = '3df70463-b718-4015-9d4a-5e22714af072';
const _authorKey = '11ecc055f1e664cb040d004b7bd936297084754e614628db0a0829e5cf6a4d7d';
const _wrappedDek =
    '0266666666666666666666666666666666666666666666666666666666666666666666666666';
const _nonce = 'efba00882d338389522b60f2d340b44b0aa4cdc8cb3fcdf9';
const _ciphertext = 'ce637d86be4a15358821c940d4a61cc85d7f5670b5f5b72add121b30b3217f00';

String _entryJson({bool includeWalletReader = true}) => jsonEncode({
      'entry_id': _entryId,
      'nonce_hex': _nonce,
      'ciphertext_hex': _ciphertext,
      'key_wrapped_secrets': [
        {'reader_id': _otherReaderDid, 'wrapped_dek': 'aa' * 1161},
        if (includeWalletReader) {'reader_id': _readerDid, 'wrapped_dek': _wrappedDek},
      ],
      'payload': {
        'hybrid_author_x25519_public_key': _authorKey,
        'author_public_key': 'ab' * 32,
      },
    });

void main() {
  test('fills every decrypt field from a raw entry json', () {
    final prefill = parseEntryJson(_entryJson(), walletReaderDid: _readerDid);
    expect(prefill.readerDid, _readerDid);
    expect(prefill.wrapContext, '$_entryId:$_readerDid');
    expect(prefill.authorPublicKeyHex, _authorKey);
    expect(prefill.wrappedDekHex, _wrappedDek);
    expect(prefill.nonceHex, _nonce);
    expect(prefill.ciphertextHex, _ciphertext);
  });

  test('rejects entries with no wrap for this wallet reader', () {
    expect(
      () => parseEntryJson(_entryJson(includeWalletReader: false), walletReaderDid: _readerDid),
      throwsA(isA<EntryPrefillError>()),
    );
  });

  test('falls back to the first wrap when no reader is known', () {
    final prefill = parseEntryJson(_entryJson(includeWalletReader: false));
    expect(prefill.readerDid, _otherReaderDid);
  });

  test('rejects entries without wrap secrets and invalid json', () {
    expect(
      () => parseEntryJson(jsonEncode({'entry_id': _entryId})),
      throwsA(isA<EntryPrefillError>()),
    );
    expect(() => parseEntryJson('not json'), throwsA(isA<EntryPrefillError>()));
  });
}
