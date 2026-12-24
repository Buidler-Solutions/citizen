import 'dart:convert';

import 'package:http/http.dart' as http;

import 'entry_fetch_service.dart';

/// On-chain KYC status for one DID, as reported by the node API through the
/// explorer proxy.
class KycStatusResult {
  final String status;
  final List<String> jurisdictionPath;
  final String? verifiedBy;
  final DateTime? submittedAt;

  const KycStatusResult({
    required this.status,
    this.jurisdictionPath = const [],
    this.verifiedBy,
    this.submittedAt,
  });

  bool get isApproved => status == 'approved';
  bool get isSubmitted => status == 'submitted';
  bool get isRevoked => status == 'revoked';

  static KycStatusResult fromJson(Map<String, dynamic> json) {
    final jurisdiction = (json['jurisdiction_path'] as List<dynamic>? ?? const [])
        .whereType<String>()
        .toList();
    return KycStatusResult(
      status: json['kyc_status'] as String? ?? 'unknown',
      jurisdictionPath: jurisdiction,
      verifiedBy: json['verified_by'] as String?,
      submittedAt: DateTime.tryParse(json['submitted_at'] as String? ?? ''),
    );
  }
}

/// Admin-side encryption keys a citizen needs to submit an encrypted KYC
/// payload. The hybrid wrap also needs the admin's ML-KEM-768 public key.
class KycAdminKeys {
  final String x25519PublicKeyHex;
  final String? mlkemPublicKeyHex;

  const KycAdminKeys({required this.x25519PublicKeyHex, this.mlkemPublicKeyHex});
}

/// Client for the KYC surface: status reads, admin key discovery, and
/// signed entry submission. All calls go through the explorer backend, which
/// is the node route the phone can reach on a LAN.
class KycService {
  KycService({http.Client? client}) : _client = client ?? http.Client();

  final http.Client _client;

  Future<KycStatusResult> fetchStatus({
    required String did,
    String explorerBaseUrl = EntryFetchService.defaultExplorerBaseUrl,
  }) async {
    final base = explorerBaseUrl.replaceAll(RegExp(r'/+$'), '');
    final response = await _client
        .get(Uri.parse('$base/identity/kyc/${Uri.encodeComponent(did)}'))
        .timeout(const Duration(seconds: 10));
    if (response.statusCode != 200) {
      throw Exception('KYC status lookup failed (${response.statusCode}).');
    }
    final body = jsonDecode(response.body) as Map<String, dynamic>;
    return KycStatusResult.fromJson(_unwrap(body));
  }

  Future<KycAdminKeys> fetchAdminKeys({
    String explorerBaseUrl = EntryFetchService.defaultExplorerBaseUrl,
  }) async {
    final base = explorerBaseUrl.replaceAll(RegExp(r'/+$'), '');
    final response = await _client
        .get(Uri.parse('$base/civic/admin/kyc-public-key'))
        .timeout(const Duration(seconds: 10));
    if (response.statusCode == 404) {
      throw Exception('The civic administrator has not published a KYC encryption key yet.');
    }
    if (response.statusCode != 200) {
      throw Exception('KYC key lookup failed (${response.statusCode}).');
    }
    final body = _unwrap(jsonDecode(response.body) as Map<String, dynamic>);
    final x25519 = (body['public_key'] as String? ?? body['kyc_encryption_public_key'] as String? ?? '').trim();
    if (x25519.isEmpty) {
      throw Exception('The civic administrator has not published a KYC encryption key yet.');
    }
    final mlkem = (body['kyc_mlkem_public_key'] as String? ?? '').trim();
    return KycAdminKeys(
      x25519PublicKeyHex: x25519,
      mlkemPublicKeyHex: mlkem.isEmpty ? null : mlkem,
    );
  }

  /// The explorer wraps node responses as `{source, data}`; accept both that
  /// shape and a bare node response.
  Map<String, dynamic> _unwrap(Map<String, dynamic> body) {
    final data = body['data'];
    if (data is Map<String, dynamic>) return data;
    return body;
  }

  /// Submits a signed ledger entry through the explorer proxy.
  Future<Map<String, dynamic>> submitEntry({
    required Map<String, dynamic> entry,
    String explorerBaseUrl = EntryFetchService.defaultExplorerBaseUrl,
  }) async {
    final base = explorerBaseUrl.replaceAll(RegExp(r'/+$'), '');
    final response = await _client.post(
      Uri.parse('$base/entries/submit'),
      headers: {'content-type': 'application/json'},
      body: jsonEncode(entry),
    );
    if (response.statusCode != 200 && response.statusCode != 201) {
      throw Exception('KYC entry submission failed (${response.statusCode}): ${response.body}');
    }
    return (jsonDecode(response.body) as Map<String, dynamic>?) ?? const {};
  }
}
