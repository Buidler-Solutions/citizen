import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../data/models/wallet_models.dart';
import '../data/services/citizen_link_service.dart';
import '../data/services/citizen_request_processor.dart';

class CitizenLinkState {
  final bool busy;
  final LinkSessionMeta? pendingMeta;
  final LinkActiveSession? activeSession;
  final LinkPendingRequest? pendingRequest;
  final String? error;

  const CitizenLinkState({
    this.busy = false,
    this.pendingMeta,
    this.activeSession,
    this.pendingRequest,
    this.error,
  });

  CitizenLinkState copyWith({
    bool? busy,
    LinkSessionMeta? pendingMeta,
    LinkActiveSession? activeSession,
    LinkPendingRequest? pendingRequest,
    bool clearPendingRequest = false,
    String? error,
    bool clearError = false,
  }) {
    return CitizenLinkState(
      busy: busy ?? this.busy,
      pendingMeta: pendingMeta ?? this.pendingMeta,
      activeSession: activeSession ?? this.activeSession,
      pendingRequest: clearPendingRequest ? null : (pendingRequest ?? this.pendingRequest),
      error: clearError ? null : (error ?? this.error),
    );
  }
}

class CitizenLinkNotifier extends StateNotifier<CitizenLinkState> {
  CitizenLinkNotifier(this._service, this._processor) : super(const CitizenLinkState());

  final CitizenLinkService _service;
  final CitizenRequestProcessor _processor;
  Timer? _pollTimer;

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
        state = state.copyWith(pendingRequest: requests.first, clearError: true);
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
    state = state.copyWith(clearPendingRequest: true);
  }

  Future<void> _resolveRequest({required StoredWallet wallet}) async {
    final request = state.pendingRequest;
    final session = state.activeSession;
    if (request == null || session == null) return;
    try {
      final result = await _processor.process(
        method: request.method,
        params: request.params,
        wallet: wallet,
      );
      await _service.resolveRequest(session: session, request: request, result: result);
    } catch (error) {
      await _service.resolveRequest(
        session: session,
        request: request,
        error: error.toString(),
      );
    }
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
