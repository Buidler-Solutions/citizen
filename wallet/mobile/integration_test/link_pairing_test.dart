import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:integration_test/integration_test.dart';

import 'package:citizen_wallet_mobile/data/services/citizen_link_service.dart';

/// Device validation for the Citizen Link transport.
///
/// Run on a physical device against a reachable relay:
///
/// ```bash
/// flutter test integration_test/link_pairing_test.dart -d <device-id> \
///   --dart-define=LINK_RELAY_URL=http://<relay-host>:4499
/// ```
///
/// This proves the device can create and fetch a pairing session over
/// plain HTTP, which is the transport the QR scan path uses.
void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  const relay = String.fromEnvironment(
    'LINK_RELAY_URL',
    defaultValue: 'http://192.168.254.101:4499',
  );

  testWidgets('creates and fetches a Citizen Link pairing session', (tester) async {
    final client = http.Client();

    final createResponse = await client.post(
      Uri.parse('$relay/link/sessions'),
      headers: {'content-type': 'application/json'},
      body: jsonEncode({
        'dapp': {
          'name': 'Device pairing test',
          'url': 'http://localhost:3200/onboarding',
        },
        'methods': ['ctzn_getCitizenSigner', 'ctzn_signAuthChallenge'],
      }),
    );
    expect(createResponse.statusCode, 200);
    final created = jsonDecode(createResponse.body) as Map<String, dynamic>;
    final pairingUrl = created['pairingUrl'] as String;
    expect(CitizenLinkService.isPairingUrl(pairingUrl), true);

    final service = CitizenLinkService(client: client);
    final meta = await service.fetchSession(pairingUrl);
    expect(meta.status, 'waiting');
    expect(meta.dappName, 'Device pairing test');
    expect(meta.methods, contains('ctzn_signAuthChallenge'));
    expect(meta.sessionId.isNotEmpty, true);
  });
}
