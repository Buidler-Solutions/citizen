import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../data/models/link_notification.dart';
import '../data/models/wallet_models.dart';
import '../data/services/citizen_link_service.dart';
import '../data/services/citizen_request_processor.dart';
import '../data/services/notification_service.dart';

class CitizenLinkState {
  final bool busy;
  final LinkSessionMeta? pendingMeta;
  final LinkActiveSession? activeSession;
  final LinkPendingRequest? pendingRequest;
  final List<LinkNotification> notifications;
  final String? error;

  const CitizenLinkState({
    this.busy = false,
    this.pendingMeta,
    this.activeSession,
    this.pendingRequest,
    this.notifications = const [],
    this.error,
  });

  CitizenLinkState copyWith({
    bool? busy,
    LinkSessionMeta? pendingMeta,
    LinkActiveSession? activeSession,
    LinkPendingRequest? pendingRequest,
    bool clearPendingRequest = false,
    List<LinkNotification>? notifications,
    String? error,
    bool clearError = false,
  }) {
    return CitizenLinkState(
      busy: busy ?? this.busy,
      pendingMeta: pendingMeta ?? this.pendingMeta,
      activeSession: activeSession ?? this.activeSession,
      pendingRequest: clearPendingRequest ? null : (pendingRequest ?? this.pendingRequest),
      notifications: notifications ?? this.notifications,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

class CitizenLinkNotifier extends StateNotifier<CitizenLinkState> {
  CitizenLinkNotifier(this._service, this._processor) : super(const CitizenLinkState());

  static const _notificationsKey = 'citizen.link.notifications.v1';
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
    await NotificationService.instance.initialize();
  }

  Future<void> _persistNotifications(List<LinkNotification> notifications) async {
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(_notificationsKey, LinkNotification.encodeList(notifications));
  }

  Future<void> _recordNotification(LinkPendingRequest request, LinkActiveSession session) async {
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
    await NotificationService.instance.showRequestNotification(
      dappName: session.dappName.isEmpty ? 'Citizen dApp' : session.dappName,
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
    state = state.copyWith(busy: true, clearError: true);
    try {
      final meta = await _service.fetchSession(pairingUrl);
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
      state = state.copyWith(
        busy: false,
        activeSession: session,
        pendingMeta: null,
      );
      _startPolling();
    } catch (error) {
      state = state.copyWith(busy: false, error: error.toString());
    }
  }

  void cancelPairing() {
    state = state.copyWith(pendingMeta: null, clearError: true);
  }

  void _startPolling() {
    _pollTimer?.cancel();
    _pollTimer = Timer.periodic(const Duration(milliseconds: 2500), (_) {
      unawaited(_pollOnce());
    });
    unawaited(_pollOnce());
  }

  Future<void> _pollOnce() async {
    final session = state.activeSession;
    if (session == null || state.pendingRequest != null) return;
    try {
      final requests = await _service.pollPending(session);
      if (requests.isNotEmpty) {
        var firstProcessed = false;
        for (final request in requests) {
          if (request.method == 'ctzn_confirmCitizenTxSubmission') {
            await _recordSubmissionReceipt(request);
            try {
              await _service.resolveRequest(
                session: session,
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
    } catch (error) {
      state = state.copyWith(error: error.toString());
    }
  }

  Future<void> approveRequest(StoredWallet wallet) async {
    await _resolveRequest(wallet: wallet);
  }

  Future<void> rejectRequest() async {
    final request = state.pendingRequest;
    final session = state.activeSession;
    if (request == null || session == null) return;
    try {
      await _service.resolveRequest(
        session: session,
        request: request,
        error: 'User rejected request',
      );
    } catch (error) {
      state = state.copyWith(error: error.toString());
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
    await NotificationService.instance.showRequestNotification(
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
    final session = state.activeSession;
    if (request == null || session == null) return;
    if (request.method == 'ctzn_confirmCitizenTxSubmission') {
      await _recordSubmissionReceipt(request);
      try {
        await _service.resolveRequest(
          session: session,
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
      await _service.resolveRequest(session: session, request: request, result: result);
    } catch (error) {
      await _service.resolveRequest(
        session: session,
        request: request,
        error: error.toString(),
      );
    }
    await _updateNotificationStatus(request.requestId, LinkNotificationStatus.approved);
    state = state.copyWith(clearPendingRequest: true);
  }

  Future<void> disconnect() async {
    final session = state.activeSession;
    _pollTimer?.cancel();
    if (session != null) {
      await _service.disconnect(session);
    }
    state = const CitizenLinkState();
  }

  void clearError() {
    state = state.copyWith(clearError: true);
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
