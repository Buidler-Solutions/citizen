import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

import 'package:citizen_wallet_mobile/data/services/entry_fetch_service.dart';
import 'package:citizen_wallet_mobile/data/services/entry_prefill.dart';

/// Device validation for fetching an entry directly from the chain.
///
/// ```bash
/// flutter test integration_test/entry_fetch_test.dart -d <device-id> \
///   --dart-define=EXPLORER_BACKEND_URL=http://<host>:4444
/// ```
///
/// The node API binds to loopback, so the phone reads blocks through the
/// explorer backend, which is reachable over the LAN.
void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  const explorerBaseUrl = String.fromEnvironment(
    'EXPLORER_BACKEND_URL',
    defaultValue: 'http://192.168.254.101:4444',
  );
  const entryId = String.fromEnvironment(
    'ENTRY_ID',
    defaultValue: '3df70463-b718-4015-9d4a-5e22714af072',
  );

  testWidgets('fetches an entry json from the chain', (tester) async {
    final service = EntryFetchService();
    final json = await service.fetchEntryJson(
      entryId: entryId,
      explorerBaseUrl: explorerBaseUrl,
    );

    final entry = jsonDecode(json) as Map<String, dynamic>;
    expect(entry['entry_id'], entryId);
    expect(entry['key_wrapped_secrets'] is List, true);
    expect((entry['key_wrapped_secrets'] as List).isNotEmpty, true);

    final prefill = parseEntryJson(json);
    expect(prefill.wrappedDekHex.isNotEmpty, true);
    expect(prefill.nonceHex.isNotEmpty, true);
    expect(prefill.ciphertextHex.isNotEmpty, true);
    expect(prefill.wrapContext.contains(entryId), true);
  });
}
