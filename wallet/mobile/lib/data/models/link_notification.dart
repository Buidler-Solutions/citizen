import 'dart:convert';

enum LinkNotificationStatus { pending, approved, rejected, submitted }

class LinkNotification {
  const LinkNotification({
    required this.requestId,
    required this.sessionId,
    required this.dappName,
    required this.method,
    required this.receivedAt,
    this.status = LinkNotificationStatus.pending,
    this.resolvedAt,
    this.entryId,
    this.ledgerReceiptId,
    this.blockHeight,
    this.explorerUrl,
  });

  final String requestId;
  final String sessionId;
  final String dappName;
  final String method;
  final DateTime receivedAt;
  final LinkNotificationStatus status;
  final DateTime? resolvedAt;
  final String? entryId;
  final String? ledgerReceiptId;
  final int? blockHeight;
  final String? explorerUrl;

  LinkNotification copyWith({
    LinkNotificationStatus? status,
    DateTime? resolvedAt,
    String? entryId,
    String? ledgerReceiptId,
    int? blockHeight,
    String? explorerUrl,
  }) {
    return LinkNotification(
      requestId: requestId,
      sessionId: sessionId,
      dappName: dappName,
      method: method,
      receivedAt: receivedAt,
      status: status ?? this.status,
      resolvedAt: resolvedAt ?? this.resolvedAt,
      entryId: entryId ?? this.entryId,
      ledgerReceiptId: ledgerReceiptId ?? this.ledgerReceiptId,
      blockHeight: blockHeight ?? this.blockHeight,
      explorerUrl: explorerUrl ?? this.explorerUrl,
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
        'entryId': entryId,
        'ledgerReceiptId': ledgerReceiptId,
        'blockHeight': blockHeight,
        'explorerUrl': explorerUrl,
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
      entryId: json['entryId'] as String?,
      ledgerReceiptId: json['ledgerReceiptId'] as String?,
      blockHeight: json['blockHeight'] as int?,
      explorerUrl: json['explorerUrl'] as String?,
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
