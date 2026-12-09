import 'dart:convert';

enum LinkNotificationStatus { pending, approved, rejected }

class LinkNotification {
  const LinkNotification({
    required this.requestId,
    required this.sessionId,
    required this.dappName,
    required this.method,
    required this.receivedAt,
    this.status = LinkNotificationStatus.pending,
    this.resolvedAt,
  });

  final String requestId;
  final String sessionId;
  final String dappName;
  final String method;
  final DateTime receivedAt;
  final LinkNotificationStatus status;
  final DateTime? resolvedAt;

  LinkNotification copyWith({
    LinkNotificationStatus? status,
    DateTime? resolvedAt,
  }) {
    return LinkNotification(
      requestId: requestId,
      sessionId: sessionId,
      dappName: dappName,
      method: method,
      receivedAt: receivedAt,
      status: status ?? this.status,
      resolvedAt: resolvedAt ?? this.resolvedAt,
    );
  }

  String get title => switch (method) {
        'ctzn_signAuthChallenge' => 'Sign-in request',
        'ctzn_signCitizenTx' => 'Sign transaction request',
        'ctzn_decryptTransaction' => 'Decrypt request',
        'ctzn_getCitizenSigner' => 'Signer identity request',
        'ctzn_getKeyMaterial' => 'Key material request',
        'ctzn_getEncryptionPublicKey' => 'Encryption key request',
        _ => 'dApp request',
      };

  Map<String, dynamic> toJson() => {
        'requestId': requestId,
        'sessionId': sessionId,
        'dappName': dappName,
        'method': method,
        'receivedAt': receivedAt.toIso8601String(),
        'status': status.name,
        'resolvedAt': resolvedAt?.toIso8601String(),
      };

  static LinkNotification? fromJson(Map<String, dynamic> json) {
    final requestId = json['requestId'] as String?;
    if (requestId == null || requestId.isEmpty) return null;
    final receivedAt = DateTime.tryParse(json['receivedAt'] as String? ?? '');
    if (receivedAt == null) return null;
    final statusName = json['status'] as String? ?? 'pending';
    final status = LinkNotificationStatus.values.firstWhere(
      (value) => value.name == statusName,
      orElse: () => LinkNotificationStatus.pending,
    );
    return LinkNotification(
      requestId: requestId,
      sessionId: json['sessionId'] as String? ?? '',
      dappName: json['dappName'] as String? ?? 'dApp',
      method: json['method'] as String? ?? '',
      receivedAt: receivedAt,
      status: status,
      resolvedAt: DateTime.tryParse(json['resolvedAt'] as String? ?? ''),
    );
  }

  static String encodeList(List<LinkNotification> notifications) {
    return jsonEncode(notifications.map((entry) => entry.toJson()).toList());
  }

  static List<LinkNotification> decodeList(String? raw) {
    if (raw == null || raw.isEmpty) return const [];
    try {
      final decoded = jsonDecode(raw) as List<dynamic>;
      return decoded
          .whereType<Map<String, dynamic>>()
          .map(LinkNotification.fromJson)
          .whereType<LinkNotification>()
          .toList();
    } catch (_) {
      return const [];
    }
  }
}
