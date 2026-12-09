import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:citizen_wallet_mobile/data/models/linked_dapp.dart';
import 'package:citizen_wallet_mobile/data/models/wallet_models.dart';
import 'package:citizen_wallet_mobile/data/services/citizen_link_service.dart';
import 'package:citizen_wallet_mobile/data/services/citizen_request_processor.dart';
import 'package:citizen_wallet_mobile/providers/citizen_link_provider.dart';

class _FakeLinkService extends CitizenLinkService {
  _FakeLinkService({Map<String, LinkPollResult>? pollResults, this.goneSessionIds = const {}})
      : pollResults = pollResults ?? {};

  final Map<String, LinkPollResult> pollResults;
  final Set<String> goneSessionIds;
  final List<String> approvedSessionIds = [];
  final List<String> disconnectedSessionIds = [];
  LinkSessionMeta? nextMeta;

  @override
  Future<LinkSessionMeta> fetchSession(String pairingUrl) async {
    final meta = nextMeta;
    if (meta == null) {
      throw Exception('No session configured for this test.');
    }
    return meta;
  }

  @override
  Future<LinkActiveSession> approveSession({
    required LinkSessionMeta meta,
    required StoredWallet wallet,
  }) async {
    approvedSessionIds.add(meta.sessionId);
    return LinkActiveSession(
      sessionId: meta.sessionId,
      relayBaseUrl: meta.relayBaseUrl,
      walletToken: 'token-${meta.sessionId}',
      dappName: meta.dappName,
      dappUrl: meta.dappUrl,
    );
  }

  @override
  Future<LinkPollResult> pollSession(LinkActiveSession session) async {
    if (goneSessionIds.contains(session.sessionId)) {
      throw LinkSessionGoneException(404);
    }
    final result = pollResults[session.sessionId];
    if (result != null) return result;
    return LinkPollResult(
      status: 'active',
      dappName: session.dappName,
      dappUrl: session.dappUrl,
      expiresAt: null,
      requests: const [],
    );
  }

  @override
  Future<void> disconnectSession({
    required String relayBaseUrl,
    required String sessionId,
    required String walletToken,
  }) async {
    disconnectedSessionIds.add(sessionId);
  }

  @override
  Future<void> resolveRequest({
    required String relayBaseUrl,
    required String sessionId,
    required String walletToken,
    required LinkPendingRequest request,
    Map<String, dynamic>? result,
    String? error,
  }) async {}
}

class _RecordingProcessor extends CitizenRequestProcessor {
  final List<String> processedMethods = [];

  @override
  Future<Map<String, dynamic>> process({
    required String method,
    dynamic params,
    required StoredWallet wallet,
  }) async {
    processedMethods.add(method);
    return {'ok': true};
  }
}

StoredWallet _wallet() {
  return StoredWallet(
    id: 'w1',
    name: 'Test wallet',
    createdAt: '2026-01-01T00:00:00Z',
    privateKeyHex: '11' * 32,
  );
}

LinkSessionMeta _meta(String sessionId, {String status = 'waiting'}) {
  return LinkSessionMeta(
    sessionId: sessionId,
    relayBaseUrl: 'http://relay.test:4499',
    status: status,
    dappName: 'dApp $sessionId',
    dappUrl: 'http://dapp-$sessionId.test',
    dappIcon: '',
    methods: const ['ctzn_signAuthChallenge'],
    expiresAt: DateTime.now().add(const Duration(minutes: 30)),
  );
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUp(() {
    SharedPreferences.setMockInitialValues({});
  });

  test('LinkedDapp list roundtrips through persistence', () {
    final sessions = [
      LinkedDapp(
        sessionId: 'session-a',
        relayBaseUrl: 'http://relay.test:4499',
        walletToken: 'token-a',
        dappName: 'dApp A',
        dappUrl: 'http://a.test',
        linkedAt: DateTime.parse('2026-12-09T16:00:00Z'),
        status: LinkedDappStatus.loggedIn,
        loggedInAt: DateTime.parse('2026-12-09T16:05:00Z'),
      ),
      LinkedDapp(
        sessionId: 'session-b',
        relayBaseUrl: 'http://relay.test:4499',
        walletToken: 'token-b',
        dappName: 'dApp B',
        dappUrl: 'http://b.test',
        linkedAt: DateTime.parse('2026-12-09T15:00:00Z'),
        status: LinkedDappStatus.loggedOut,
        loggedOutAt: DateTime.parse('2026-12-09T15:30:00Z'),
      ),
    ];
    final decoded = LinkedDapp.decodeList(LinkedDapp.encodeList(sessions));
    expect(decoded.length, 2);
    expect(decoded[0].sessionId, 'session-a');
    expect(decoded[0].status, LinkedDappStatus.loggedIn);
    expect(decoded[0].loggedInAt, sessions[0].loggedInAt);
    expect(decoded[1].status, LinkedDappStatus.loggedOut);
    expect(decoded[1].walletToken, 'token-b');
  });

  test('approving pairings appends dApps to the session list', () async {
    final service = _FakeLinkService();
    final notifier = CitizenLinkNotifier(service, _RecordingProcessor());
    addTearDown(notifier.dispose);

    service.nextMeta = _meta('session-a');
    await notifier.loadPairing('http://relay.test:4499/pair/session-a');
    expect(notifier.state.pendingMeta, isNotNull);
    await notifier.approvePending(_wallet());

    service.nextMeta = _meta('session-b');
    await notifier.loadPairing('http://relay.test:4499/pair/session-b');
    await notifier.approvePending(_wallet());

    expect(notifier.state.sessions.length, 2);
    expect(notifier.state.sessions.first.status, LinkedDappStatus.connected);
    expect(notifier.state.sessions.last.dappName, 'dApp session-b');
    expect(service.approvedSessionIds, ['session-a', 'session-b']);

    final prefs = await SharedPreferences.getInstance();
    final persisted = LinkedDapp.decodeList(prefs.getString('citizen.link.sessions.v1'));
    expect(persisted.length, 2);
  });

  test('an already connected pairing URL shows a notice instead of an approval card', () async {
    final service = _FakeLinkService();
    final notifier = CitizenLinkNotifier(service, _RecordingProcessor());
    addTearDown(notifier.dispose);

    service.nextMeta = _meta('session-a');
    await notifier.loadPairing('http://relay.test:4499/pair/session-a');
    await notifier.approvePending(_wallet());

    service.nextMeta = _meta('session-a');
    await notifier.loadPairing('http://relay.test:4499/pair/session-a');

    expect(notifier.state.pendingMeta, isNull);
    expect(notifier.state.notice, contains('already connected'));
    expect(notifier.state.error, isNull);
  });

  test('a pairing URL for a session active with another wallet fails loudly', () async {
    final service = _FakeLinkService();
    final notifier = CitizenLinkNotifier(service, _RecordingProcessor());
    addTearDown(notifier.dispose);

    service.nextMeta = _meta('session-x', status: 'active');
    await notifier.loadPairing('http://relay.test:4499/pair/session-x');

    expect(notifier.state.pendingMeta, isNull);
    expect(notifier.state.error, contains('already active'));
  });

  test('a relay disconnect marks the dApp logged out and keeps the row', () async {
    final service = _FakeLinkService();
    final notifier = CitizenLinkNotifier(service, _RecordingProcessor());
    addTearDown(notifier.dispose);

    service.nextMeta = _meta('session-a');
    await notifier.loadPairing('http://relay.test:4499/pair/session-a');
    await notifier.approvePending(_wallet());
    expect(notifier.state.sessions.single.status, LinkedDappStatus.connected);

    await notifier.pollForTest();

    service.pollResults['session-a'] = LinkPollResult(
      status: 'disconnected',
      dappName: 'dApp session-a',
      dappUrl: 'http://dapp-session-a.test',
      expiresAt: null,
      requests: const [],
    );
    await notifier.pollForTest();

    final session = notifier.state.sessions.single;
    expect(session.status, LinkedDappStatus.loggedOut);
    expect(session.loggedOutAt, isNotNull);

    final prefs = await SharedPreferences.getInstance();
    final persisted = LinkedDapp.decodeList(prefs.getString('citizen.link.sessions.v1'));
    expect(persisted.single.status, LinkedDappStatus.loggedOut);
  });

  test('an unknown session on the relay retires the dApp as logged out', () async {
    final service = _FakeLinkService(goneSessionIds: {'session-a'});
    final notifier = CitizenLinkNotifier(service, _RecordingProcessor());
    addTearDown(notifier.dispose);

    service.nextMeta = _meta('session-a');
    await notifier.loadPairing('http://relay.test:4499/pair/session-a');
    await notifier.approvePending(_wallet());
    expect(notifier.state.sessions.single.status, LinkedDappStatus.connected);

    await notifier.pollForTest();

    expect(notifier.state.sessions.single.status, LinkedDappStatus.loggedOut);

    final prefs = await SharedPreferences.getInstance();
    final persisted = LinkedDapp.decodeList(prefs.getString('citizen.link.sessions.v1'));
    expect(persisted.single.status, LinkedDappStatus.loggedOut);
  });

  test('approving an auth challenge marks the dApp logged in', () async {
    final service = _FakeLinkService();
    final processor = _RecordingProcessor();
    final notifier = CitizenLinkNotifier(service, processor);
    addTearDown(notifier.dispose);

    service.nextMeta = _meta('session-a');
    await notifier.loadPairing('http://relay.test:4499/pair/session-a');
    await notifier.approvePending(_wallet());

    service.pollResults['session-a'] = LinkPollResult(
      status: 'active',
      dappName: 'dApp session-a',
      dappUrl: 'http://dapp-session-a.test',
      expiresAt: null,
      requests: [
        LinkPendingRequest(
          sessionId: 'session-a',
          requestId: 'req-login',
          method: 'ctzn_signAuthChallenge',
          params: const ['challenge-message'],
        ),
      ],
    );
    await notifier.pollForTest();

    expect(notifier.state.pendingRequest?.requestId, 'req-login');
    await notifier.approveRequest(_wallet());

    final session = notifier.state.sessions.single;
    expect(session.status, LinkedDappStatus.loggedIn);
    expect(session.loggedInAt, isNotNull);
    expect(processor.processedMethods, contains('ctzn_signAuthChallenge'));
    expect(notifier.state.pendingRequest, isNull);
  });

  test('disconnecting a live dApp marks it logged out through the relay', () async {
    final service = _FakeLinkService();
    final notifier = CitizenLinkNotifier(service, _RecordingProcessor());
    addTearDown(notifier.dispose);

    service.nextMeta = _meta('session-a');
    await notifier.loadPairing('http://relay.test:4499/pair/session-a');
    await notifier.approvePending(_wallet());

    await notifier.disconnect('session-a');

    expect(service.disconnectedSessionIds, ['session-a']);
    expect(notifier.state.sessions.single.status, LinkedDappStatus.loggedOut);
  });

  test('removing a logged out dApp drops it from the list', () async {
    final service = _FakeLinkService();
    final notifier = CitizenLinkNotifier(service, _RecordingProcessor());
    addTearDown(notifier.dispose);

    service.nextMeta = _meta('session-a');
    await notifier.loadPairing('http://relay.test:4499/pair/session-a');
    await notifier.approvePending(_wallet());
    await notifier.disconnect('session-a');

    await notifier.removeSession('session-a');
    expect(notifier.state.sessions, isEmpty);

    final prefs = await SharedPreferences.getInstance();
    expect(LinkedDapp.decodeList(prefs.getString('citizen.link.sessions.v1')), isEmpty);
  });
}
