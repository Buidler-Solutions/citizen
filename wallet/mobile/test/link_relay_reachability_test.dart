import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import 'package:citizen_wallet_mobile/data/services/citizen_link_service.dart';

void main() {
  test('health check succeeds when the relay answers', () async {
    final service = CitizenLinkService(
      client: MockClient((request) async {
        expect(request.url.toString(), 'http://relay.test:4499/health');
        return http.Response('{"status":"ok"}', 200);
      }),
    );

    await service.assertRelayReachable('http://relay.test:4499/');
  });

  test('health check explains an unreachable relay', () async {
    final service = CitizenLinkService(
      client: MockClient((_) async => throw http.ClientException('no route to host')),
    );

    await expectLater(
      service.assertRelayReachable('http://192.0.2.10:4499'),
      throwsA(
        isA<Exception>().having(
          (error) => error.toString(),
          'message',
          allOf(
            contains('is not reachable from this device'),
            contains('same network'),
          ),
        ),
      ),
    );
  });

  test('health check rejects a relay that is up but unhealthy', () async {
    final service = CitizenLinkService(
      client: MockClient((_) async => http.Response('{"status":"starting"}', 503)),
    );

    await expectLater(
      service.assertRelayReachable('http://relay.test:4499'),
      throwsA(isA<Exception>()),
    );
  });
}
