import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

import 'package:citizen_wallet_mobile/data/models/wallet_models.dart';
import 'package:citizen_wallet_mobile/data/services/crypto_service.dart';

/// Device validation for hybrid transaction decryption.
///
/// Run on a physical device with:
///
/// ```bash
/// flutter test integration_test/decrypt_owned_tx_test.dart -d <device-id>
/// ```
///
/// The fixture is a real onboarding entry relayed to the localnet by the
/// browser wallet, wrapped for the reader derived from this mnemonic. The
/// test proves the SLIP-0010 secret, the ML-KEM reader seed derivation, the
/// hybrid DEK unwrap through the WASM module, and the XChaCha payload
/// decryption all match across surfaces.
void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  const mnemonic = 'dinner rug height napkin almost genre wall math effort mansion planet left';
  const entryId = '8d43242c-740e-47c9-acfe-05f765ae40c7';
  const authorPublicKeyHex = '11ecc055f1e664cb040d004b7bd936297084754e614628db0a0829e5cf6a4d7d';
  const wrappedDekHex = '023b5545777675b19b8c8e4d9b7a79df1a1821aafe79552d2a0b294fc7ee0a0a7054ac733204ac310fe9164a6c2e270927c7f5641da80257db77e78f41f6b6ee1ba35ada1491bad9021550c8c641a023f1fe90a5ecd2ff93bd4faeda9206836af7248f4d6fda4bf982dc426293fec75a985e96ebb136087113ed7a3d40f0002d10e3a7043672d26adea628ea0d49144cd490a7ba1587114d0211ff571080a553db8e32880af0e93aa7ae4e2ee1994a7bb29f4a57ca71c26e7fc226fdbacaf1ff41ac02a9c1ea9d303389bfc810cc3fd4fba3646f4a3d41df550c3c9a175c6d8e562fd4642f4b99bbddbf14ee0a9934cda2384945ad70ea362bab03e726e4b04211b03cba89032c4afdd8b9da79b310c2cdc91749c3df519f28087703af59f7a2fdd7b26b4213735b54f2ae1c263ce418bdd93a41552b2f7a45cf917d144952ba93ac35c5d4f15676f53fcadbb9386365cab9ebc8967bc11dbb5006b6a63212b19b2cd128fecb372ce6248350bdb1ad4064b32c494d326ea49118c55ea0adceecfe5d0c7657b90a893c84065a53b2dd013aac860a7a9f70c91eff77841f989ac944350e4964398b91aea953d0adc1d6773c5b8a012be1492fc267c35dab0c08c98894455148c6ae05d1068b1099792fe7ced317534a2f6613576e774621954fb370b1b889a1059e2927f3b34bd1df4f76c0fc1062ad22c521ba4c9652cfb3c02fadf4d7a6d58505631b2542f1df79bca400198fdf11ed27e60dbe801ff10569a4b115614f6924a25fe18993012a9de02a570c7df7a3eb1c502e87154f2d002e4dfaa7c1a8e86d0b1cb457a84689f416455723292ba0ed0f1dfd7f33787d4fbb7ecc3043055988a18d6e5a91c3ddebcf19dcd034c567ebc1933d9476499d7330fce614322e89f140d7fba18a5ce9e9345588c59d125b05026a7f304ef063deabb5d3546cf5023806b840d3455c1cb343c4464dbdd808bdbd6a0efe50bbe5fb7d5dd04196262f0bc85f0fffc75cc586abf7b02332304d8192f17f251462632f73278d700b5e5df3bb779f7cf0996c72ce09b4c6a23d806f13d82592f42d64534e8bbce24ce73bc4e5c1bfadb43a9e5ea7596a7f2974444db895534022d28d97e34a53d7e98099de27607915bb9d2c7a5c4628d5ffd01a3e436182a93cd4cb01d835c42e192f69a33a8609524019698b967834e440509acc8ba24646e9a0275e9b8379a41e921eda00e6301eaa95e6c034085a66ee0afca48c319be235a27e227f28a73f7238e350283f4610e2677ac90fc2a1418a5ac0d797df73bb5d97bae59cf814b868c757fda7e4daa71b4d1039e53255825a23ed019d5d44074a4f072d9911d9dc9fa2a0017c888e85bb5706be60ddf83e717a41be81da83e3163e67e7971a491f8c8e107d630a463ea78bb74003ea31ec52845b1d7c17fefbb7b09b31850703ef70cc91ef81d1a0fbccf412d1b007143737dadea19682cd8f9a60d91d93de08c459dd0e6bfa98720e70b30fd420a579d6f7cc5fbcbf6d30e09980f656f7e73d74111186ae87f8c6f1c83d2c4f1cf095d2bb5a2dcfae82326424458026223d4cc6e5dabb275d2c097d384d7bf63ec8164b4157b4193ef8812136bca8afbdfc1abb6a14c4ad51c2c9';
  const nonceHex = 'dcb4cc9d7c10a2df524079a68126291a5be0623d0fe13607';
  const ciphertextHex = 'e3903f79e8baba358cba5629a6eed3226f1eb3cc62d735f597da2614af7da3997f0d4663e3ce9578da6e26da208c463d3cf3c5cefdfb63c8e08e2a97373c2bd9c7b8920e4444a5442dd85474696cf0b4e4c175aca613505a6458877bc68cb7ec7822f78ec47565c60a9cf234dff4f36c4f1348469152a63235fef7093480ac4e264c572fd078788f7ad97da62355fc8d6b52db9e0e06bf988f54a015c5f3c25d158c1a683e3f4b0b588a67bfeb02887fee167a8103afe8b6ead97c4b9dd1f9f445cd300b3b37d8d24b7ee82fcee79eecec503bf60f03bde5a0c12f8af2756aebae98e8a3855f2e1108392eeca243e6dfe2864bb2043517313dd8b84fceb9be8d33a0e33f89b9feb50de3da60ba1fe1b570b2dd94f99944147029fb7cb901728458f7bf0b4208b300659f8e1a347becaf78ac1a8c1a9d30393b0a1cae26e5c69fa96fad9a91f641ba9d53581d12181215aaee1ab9c4bae8af02a501b88a31f162eb00e4d4db5f5624e25fc780f0fc3359e9d35558130b0aa63c70bcc0ad51aef501c886865daed10877c38e74443c500257566c78554ad7004d8dd1495b';
  const wrapContext = '8d43242c-740e-47c9-acfe-05f765ae40c7:did:key:x25519:bdedbf88ad2f0fd21694e17b5777d05897f983905b848ac064adbfca8456312a';
  const readerDid = 'did:key:x25519:bdedbf88ad2f0fd21694e17b5777d05897f983905b848ac064adbfca8456312a';
  const expectedEmail = 'mobile.1796808974888@example.org';

  testWidgets('decrypts a hybrid transaction wrapped for this wallet reader', (tester) async {
    final crypto = CryptoService();
    final privateKeyHex = await crypto.derivePrivateKeyHex(
      mnemonic,
      "m/44'/930'/0'/0'/0'",
    );
    final wallet = StoredWallet(
      id: 'device-decrypt-test',
      name: 'Device decrypt test',
      createdAt: DateTime.now().toIso8601String(),
      privateKeyHex: privateKeyHex,
      mnemonicPhrase: mnemonic,
      derivationPath: "m/44'/930'/0'/0'/0'",
    );

    final readerKey = await crypto.getOrCreateEncryptionReaderKey(wallet);
    expect(readerKey.did, readerDid);

    final plaintext = await crypto.decryptOwnedTransactionCiphertext(
      wallet: wallet,
      authorPublicKeyHex: authorPublicKeyHex,
      ciphertextHex: ciphertextHex,
      nonceHex: nonceHex,
      wrappedDekHex: wrappedDekHex,
      wrapContext: wrapContext,
      readerDid: readerDid,
    );

    final decoded = jsonDecode(plaintext) as Map<String, dynamic>;
    final payload = decoded['payload'] as Map<String, dynamic>;
    expect(payload['email'], expectedEmail);
    expect(entryId.isNotEmpty, true);
  });
}
