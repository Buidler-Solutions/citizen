import 'dart:convert';

enum LinkedDappStatus { connected, loggedIn, loggedOut }

/// One paired dApp in the wallet's Citizen Link session list.
///
/// The wallet keeps one record per pairing: the relay session credentials,
/// the dApp identity, and the observed lifecycle. `walletToken` is a scoped,
/// short-lived relay credential (it expires with the link session and grants
/// nothing beyond that session), so it persists in shared preferences the
/// same way the request history does.
class LinkedDapp {
  const LinkedDapp({
    required this.sessionId,
    required this.relayBaseUrl,
    required this.walletToken,
    required this.dappName,
    required this.dappUrl,
    required this.linkedAt,
    this.status = LinkedDappStatus.connected,
    this.loggedInAt,
    this.loggedOutAt,
    this.expiresAt,
  });

  final String sessionId;
  final String relayBaseUrl;
  final String walletToken;
  final String dappName;
  final String dappUrl;
  final DateTime linkedAt;
  final LinkedDappStatus status;
  final DateTime? loggedInAt;
  final DateTime? loggedOutAt;
  final DateTime? expiresAt;

  bool get isLive => status != LinkedDappStatus.loggedOut;

  bool get isExpired {
    final expiry = expiresAt;
    return expiry != null && DateTime.now().isAfter(expiry);
  }

  LinkedDapp copyWith({
    LinkedDappStatus? status,
    DateTime? loggedInAt,
    DateTime? loggedOutAt,
    String? dappName,
    String? dappUrl,
  }) {
    return LinkedDapp(
      sessionId: sessionId,
      relayBaseUrl: relayBaseUrl,
      walletToken: walletToken,
      dappName: dappName ?? this.dappName,
      dappUrl: dappUrl ?? this.dappUrl,
      linkedAt: linkedAt,
      status: status ?? this.status,
      loggedInAt: loggedInAt ?? this.loggedInAt,
      loggedOutAt: loggedOutAt ?? this.loggedOutAt,
      expiresAt: expiresAt,
    );
  }

  Map<String, dynamic> toJson() => {
        'sessionId': sessionId,
        'relayBaseUrl': relayBaseUrl,
        'walletToken': walletToken,
        'dappName': dappName,
        'dappUrl': dappUrl,
        'linkedAt': linkedAt.toIso8601String(),
        'status': status.name,
        'loggedInAt': loggedInAt?.toIso8601String(),
        'loggedOutAt': loggedOutAt?.toIso8601String(),
        'expiresAt': expiresAt?.toIso8601String(),
      };

  static LinkedDapp? fromJson(Map<String, dynamic> json) {
    final sessionId = json['sessionId'] as String?;
    final relayBaseUrl = json['relayBaseUrl'] as String?;
    final walletToken = json['walletToken'] as String?;
    if (sessionId == null ||
        sessionId.isEmpty ||
        relayBaseUrl == null ||
        relayBaseUrl.isEmpty ||
        walletToken == null ||
        walletToken.isEmpty) {
      return null;
    }
    final linkedAt = DateTime.tryParse(json['linkedAt'] as String? ?? '');
    if (linkedAt == null) return null;
    final statusName = json['status'] as String? ?? 'connected';
    final status = LinkedDappStatus.values.firstWhere(
      (value) => value.name == statusName,
      orElse: () => LinkedDappStatus.connected,
    );
    return LinkedDapp(
      sessionId: sessionId,
      relayBaseUrl: relayBaseUrl,
      walletToken: walletToken,
      dappName: json['dappName'] as String? ?? 'Citizen dApp',
      dappUrl: json['dappUrl'] as String? ?? '',
      linkedAt: linkedAt,
      status: status,
      loggedInAt: DateTime.tryParse(json['loggedInAt'] as String? ?? ''),
      loggedOutAt: DateTime.tryParse(json['loggedOutAt'] as String? ?? ''),
      expiresAt: DateTime.tryParse(json['expiresAt'] as String? ?? ''),
    );
  }

  static String encodeList(List<LinkedDapp> sessions) {
    return jsonEncode(sessions.map((entry) => entry.toJson()).toList());
  }

  static List<LinkedDapp> decodeList(String? raw) {
    if (raw == null || raw.isEmpty) return const [];
    try {
      final decoded = jsonDecode(raw) as List<dynamic>;
      return decoded
          .whereType<Map<String, dynamic>>()
          .map(LinkedDapp.fromJson)
          .whereType<LinkedDapp>()
          .toList();
    } catch (_) {
      return const [];
    }
  }
}
