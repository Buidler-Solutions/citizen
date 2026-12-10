import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../data/models/linked_dapp.dart';
import '../data/models/link_notification.dart';
import '../data/models/wallet_models.dart';
import '../data/services/citizen_link_service.dart';
import '../data/services/citizen_request_processor.dart';
import '../data/services/notification_service.dart';

class CitizenLinkState {
  final bool busy;
  final LinkSessionMeta? pendingMeta;
  final List<LinkedDapp> sessions;
  final LinkPendingRequest? pendingRequest;
  final List<LinkNotification> notifications;
  final String? error;
  final String? notice;

  const CitizenLinkState({
    this.busy = false,
    this.pendingMeta,
    this.sessions = const [],
    this.pendingRequest,
    this.notifications = const [],
    this.error,
    this.notice,
  });

  LinkedDapp? sessionById(String sessionId) {
    for (final session in sessions) {
      if (session.sessionId == sessionId) return session;
    }
    return null;
  }

  CitizenLinkState copyWith({
    bool? busy,
    LinkSessionMeta? pendingMeta,
    bool clearPendingMeta = false,
    List<LinkedDapp>? sessions,
    LinkPendingRequest? pendingRequest,
    bool clearPendingRequest = false,
    List<LinkNotification>? notifications,
    String? error,
    bool clearError = false,
    String? notice,
    bool clearNotice = false,
  }) {
    return CitizenLinkState(
      busy: busy ?? this.busy,
      pendingMeta: clearPendingMeta ? null : (pendingMeta ?? this.pendingMeta),
      sessions: sessions ?? this.sessions,
      pendingRequest: clearPendingRequest ? null : (pendingRequest ?? this.pendingRequest),
      notifications: notifications ?? this.notifications,
      error: clearError ? null : (error ?? this.error),
      notice: clearNotice ? null : (notice ?? this.notice),
    );
  }
}

class CitizenLinkNotifier extends StateNotifier<CitizenLinkState> {
  CitizenLinkNotifier(this._service, this._processor) : super(const CitizenLinkState());

  static const _notificationsKey = 'citizen.link.notifications.v1';
  static const _sessionsKey = 'citizen.link.sessions.v1';
  static const _maxNotifications = 50;

  final CitizenLinkService _service;
  final CitizenRequestProcessor _processor;
  Timer? _pollTimer;

  Future<void> initialize() async {
    final prefs = await SharedPreferences.getInstance();
    final stored = LinkNotification.decodeList(prefs.getString(_notificationsKey));
    if (stored.isNotEmpty) {
      state = state.copyWith(notifications: stored);
    }
    final storedSessions = LinkedDapp.decodeList(prefs.getString(_sessionsKey));
    if (storedSessions.isNotEmpty) {
      var sessions = storedSessions;
      var changed = false;
      sessions = [
        for (final session in storedSessions)
          if (session.isLive && session.isExpired)
            (() {
              changed = true;
              return session.copyWith(status: LinkedDappStatus.loggedOut, loggedOutAt: DateTime.now());
            })()
          else
            session,
      ];
      state = state.copyWith(sessions: sessions);
      if (changed) {
        await _persistSessions(sessions);
      }
    }
    await _tryInitializeNotifications();
    if (state.sessions.any((session) => session.isLive)) {
      _startPolling();
    }
  }

  Future<void> _tryInitializeNotifications() async {
    try {
      await NotificationService.instance.initialize();
    } catch (_) {
      // Notifications are best effort; permission denial must not break pairing.
    }
  }

  Future<void> _persistSessions(List<LinkedDapp> sessions) async {
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(_sessionsKey, LinkedDapp.encodeList(sessions));
  }

  Future<void> _persistNotifications(List<LinkNotification> notifications) async {
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(_notificationsKey, LinkNotification.encodeList(notifications));
  }

  Future<void> _notify({
    required String dappName,
    required String title,
    required String body,
    required int notificationId,
  }) async {
    try {
      await NotificationService.instance.showRequestNotification(
        dappName: dappName.isEmpty ? 'Citizen dApp' : dappName,
        title: title,
        body: body,
        notificationId: notificationId,
      );
    } catch (_) {
      // Best effort; the in-app request dialog still appears.
    }
  }

  Future<void> _recordNotification(LinkPendingRequest request, LinkedDapp session) async {
    if (state.notifications.any((entry) => entry.requestId == request.requestId)) {
      return;
    }
    final notification = LinkNotification(
      requestId: request.requestId,
      sessionId: session.sessionId,
      dappName: session.dappName,
      method: request.method,
      receivedAt: DateTime.now(),
    );
    final next = [notification, ...state.notifications].take(_maxNotifications).toList();
    state = state.copyWith(notifications: next);
    await _persistNotifications(next);
    await _notify(
      dappName: session.dappName,
      title: notification.title,
      body: 'Approve or reject in the Citizen wallet',
      notificationId: notification.requestId.hashCode & 0x7fffffff,
    );
  }

  Future<void> _updateNotificationStatus(
    String requestId,
    LinkNotificationStatus status,
  ) async {
    final next = [
      for (final entry in state.notifications)
        if (entry.requestId == requestId)
          entry.copyWith(status: status, resolvedAt: DateTime.now())
        else
          entry,
    ];
    state = state.copyWith(notifications: next);
    await _persistNotifications(next);
  }

  Future<void> clearNotifications() async {
    state = state.copyWith(notifications: const []);
    await _persistNotifications(const []);
  }

  Future<void> loadPairing(String pairingUrl) async {
    state = state.copyWith(busy: true, clearError: true, clearNotice: true);
    try {
      final meta = await _service.fetchSession(pairingUrl);
      final existing = state.sessionById(meta.sessionId);
      if (existing != null) {
        if (existing.isLive) {
          state = state.copyWith(
            busy: false,
            notice:
                '${existing.dappName} is already connected on this wallet. No new approval is needed.',
          );
          return;
        }
        state = state.copyWith(
          busy: false,
          notice:
              'This pairing link was already used by this wallet and has ended. '
              'Ask ${existing.dappName} for a fresh pairing link.',
        );
        return;
      }
      if (meta.status != 'waiting') {
        state = state.copyWith(
          busy: false,
          error:
              'This pairing session is ${meta.status == 'active' ? 'already active with a wallet' : meta.status}. '
              'Ask the dApp for a fresh pairing link.',
        );
        return;
      }
      state = state.copyWith(busy: false, pendingMeta: meta);
    } catch (error) {
      state = state.copyWith(busy: false, error: error.toString());
    }
  }

  Future<void> approvePending(StoredWallet wallet) async {
    final meta = state.pendingMeta;
    if (meta == null) return;
    state = state.copyWith(busy: true, clearError: true);
    try {
      final session = await _service.approveSession(meta: meta, wallet: wallet);
      final dapp = LinkedDapp(
        sessionId: session.sessionId,
        relayBaseUrl: session.relayBaseUrl,
        walletToken: session.walletToken,
        dappName: session.dappName,
        dappUrl: session.dappUrl,
        linkedAt: DateTime.now(),
        expiresAt: session.expiresAt,
      );
      final next = [...state.sessions, dapp];
      state = state.copyWith(
        busy: false,
        sessions: next,
        clearPendingMeta: true,
        clearNotice: true,
        notice: session.loginPublicKeyUnavailable == null
            ? null
            : 'Paired. Post-quantum login is unavailable on this device, so '
                'the dApp will receive a classical signature: '
                '${session.loginPublicKeyUnavailable}',
      );
      await _persistSessions(next);
      _startPolling();
    } catch (error) {
      state = state.copyWith(busy: false, error: error.toString());
    }
  }

  void cancelPairing() {
    state = state.copyWith(clearPendingMeta: true, clearError: true, clearNotice: true);
  }

  void _startPolling() {
    _pollTimer?.cancel();
    _pollTimer = Timer.periodic(const Duration(milliseconds: 2500), (_) {
      unawaited(_pollOnce());
    });
    unawaited(_pollOnce());
  }

  Future<void> _pollOnce() async {
    if (state.pendingRequest != null) return;
    for (final session in state.sessions.where((session) => session.isLive).toList()) {
      if (state.pendingRequest != null) return;
      await _pollSession(session);
    }
  }

  @visibleForTesting
  Future<void> pollForTest() => _pollOnce();

  Future<void> _pollSession(LinkedDapp session) async {
    LinkPollResult result;
    try {
      result = await _service.pollSession(
        LinkActiveSession(
          sessionId: session.sessionId,
          relayBaseUrl: session.relayBaseUrl,
          walletToken: session.walletToken,
          dappName: session.dappName,
          dappUrl: session.dappUrl,
        ),
      );
    } on LinkSessionGoneException {
      await _markLoggedOut(session.sessionId);
      return;
    } catch (error) {
      // Transient network failure; keep the session and surface the error.
      state = state.copyWith(error: error.toString());
      return;
    }

    if (result.status == 'disconnected') {
      await _markLoggedOut(session.sessionId);
      return;
    }

    if (result.requests.isEmpty) return;

    var firstProcessed = false;
    for (final request in result.requests) {
      if (request.method == 'ctzn_confirmCitizenTxSubmission') {
        await _recordSubmissionReceipt(request);
        try {
          await _service.resolveRequest(
            relayBaseUrl: session.relayBaseUrl,
            sessionId: session.sessionId,
            walletToken: session.walletToken,
            request: request,
            result: const {'status': 'recorded'},
          );
        } catch (error) {
          state = state.copyWith(error: error.toString());
        }
        continue;
      }
      await _recordNotification(request, session);
      if (!firstProcessed) {
        state = state.copyWith(pendingRequest: request, clearError: true);
        firstProcessed = true;
      }
    }
  }

  Future<void> _markLoggedOut(String sessionId) async {
    final session = state.sessionById(sessionId);
    if (session == null || !session.isLive) return;
    final next = [
      for (final entry in state.sessions)
        if (entry.sessionId == sessionId)
          entry.copyWith(status: LinkedDappStatus.loggedOut, loggedOutAt: DateTime.now())
        else
          entry,
    ];
    state = state.copyWith(sessions: next);
    await _persistSessions(next);
    await _notify(
      dappName: session.dappName,
      title: 'dApp logged out',
      body: '${session.dappName} ended its link session with this wallet.',
      notificationId: session.sessionId.hashCode & 0x7fffffff,
    );
    if (!next.any((entry) => entry.isLive)) {
      _pollTimer?.cancel();
    }
  }

  Future<void> _markLoggedIn(String sessionId) async {
    final session = state.sessionById(sessionId);
    if (session == null || session.status != LinkedDappStatus.connected) return;
    final next = [
      for (final entry in state.sessions)
        if (entry.sessionId == sessionId)
          entry.copyWith(status: LinkedDappStatus.loggedIn, loggedInAt: DateTime.now())
        else
          entry,
    ];
    state = state.copyWith(sessions: next);
    await _persistSessions(next);
  }

  Future<void> approveRequest(StoredWallet wallet) async {
    await _resolveRequest(wallet: wallet);
  }

  Future<void> rejectRequest() async {
    final request = state.pendingRequest;
    if (request == null) return;
    final session = state.sessionById(request.sessionId);
    if (session != null) {
      try {
        await _service.resolveRequest(
          relayBaseUrl: session.relayBaseUrl,
          sessionId: session.sessionId,
          walletToken: session.walletToken,
          request: request,
          error: 'User rejected request',
        );
      } catch (error) {
        state = state.copyWith(error: error.toString());
      }
    }
    await _updateNotificationStatus(request.requestId, LinkNotificationStatus.rejected);
    state = state.copyWith(clearPendingRequest: true);
  }

  Future<void> _recordSubmissionReceipt(LinkPendingRequest request) async {
    final params = request.params;
    final map = (params is List && params.isNotEmpty ? params.first : params) as Map? ?? const {};
    final signRequestId = map['requestId']?.toString() ?? '';
    final explorerUrl = map['explorerUrl']?.toString();
    final entryId = map['entryId']?.toString();
    final ledgerReceiptId = map['ledgerReceiptId']?.toString();
    final blockHeight = map['blockHeight'] is num ? (map['blockHeight'] as num).toInt() : null;
    final next = [
      for (final entry in state.notifications)
        if (entry.requestId == signRequestId)
          entry.copyWith(
            status: LinkNotificationStatus.submitted,
            resolvedAt: DateTime.now(),
            entryId: entryId,
            ledgerReceiptId: ledgerReceiptId,
            blockHeight: blockHeight,
            explorerUrl: explorerUrl,
          )
        else
          entry,
    ];
    state = state.copyWith(notifications: next);
    await _persistNotifications(next);
    await _notify(
      dappName: 'Citizen network',
      title: 'Transaction submitted',
      body: blockHeight != null
          ? 'Finalized in block $blockHeight. Tap to review the explorer.'
          : 'Submission receipt received from the dApp.',
      notificationId: signRequestId.hashCode & 0x7fffffff,
    );
  }

  Future<void> _resolveRequest({required StoredWallet wallet}) async {
    final request = state.pendingRequest;
    if (request == null) return;
    final session = state.sessionById(request.sessionId);
    if (session == null) {
      state = state.copyWith(clearPendingRequest: true);
      return;
    }
    if (request.method == 'ctzn_confirmCitizenTxSubmission') {
      await _recordSubmissionReceipt(request);
      try {
        await _service.resolveRequest(
          relayBaseUrl: session.relayBaseUrl,
          sessionId: session.sessionId,
          walletToken: session.walletToken,
          request: request,
          result: const {'status': 'recorded'},
        );
      } catch (error) {
        state = state.copyWith(error: error.toString());
      }
      state = state.copyWith(clearPendingRequest: true);
      return;
    }
    try {
      final result = await _processor.process(
        method: request.method,
        params: request.params,
        wallet: wallet,
      );
      result['requestId'] ??= request.requestId;
      await _service.resolveRequest(
        relayBaseUrl: session.relayBaseUrl,
        sessionId: session.sessionId,
        walletToken: session.walletToken,
        request: request,
        result: result,
      );
      if (request.method == 'ctzn_signAuthChallenge') {
        await _markLoggedIn(session.sessionId);
      }
    } catch (error) {
      await _service.resolveRequest(
        relayBaseUrl: session.relayBaseUrl,
        sessionId: session.sessionId,
        walletToken: session.walletToken,
        request: request,
        error: error.toString(),
      );
    }
    await _updateNotificationStatus(request.requestId, LinkNotificationStatus.approved);
    state = state.copyWith(clearPendingRequest: true);
  }

  Future<void> disconnect(String sessionId) async {
    final session = state.sessionById(sessionId);
    if (session == null) return;
    if (session.isLive) {
      await _service.disconnectSession(
        relayBaseUrl: session.relayBaseUrl,
        sessionId: session.sessionId,
        walletToken: session.walletToken,
      );
      await _markLoggedOut(sessionId);
      return;
    }
    await removeSession(sessionId);
  }

  Future<void> removeSession(String sessionId) async {
    final next = [
      for (final entry in state.sessions)
        if (entry.sessionId != sessionId) entry,
    ];
    state = state.copyWith(sessions: next);
    await _persistSessions(next);
  }

  void clearError() {
    state = state.copyWith(clearError: true);
  }

  void clearNotice() {
    state = state.copyWith(clearNotice: true);
  }

  @override
  void dispose() {
    _pollTimer?.cancel();
    super.dispose();
  }
}

final citizenLinkServiceProvider = Provider<CitizenLinkService>((ref) {
  return CitizenLinkService();
});

final citizenRequestProcessorProvider = Provider<CitizenRequestProcessor>((ref) {
  return CitizenRequestProcessor();
});

final citizenLinkProvider =
    StateNotifierProvider<CitizenLinkNotifier, CitizenLinkState>((ref) {
  return CitizenLinkNotifier(
    ref.read(citizenLinkServiceProvider),
    ref.read(citizenRequestProcessorProvider),
  );
});
