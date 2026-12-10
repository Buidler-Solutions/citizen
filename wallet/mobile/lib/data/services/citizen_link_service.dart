import 'dart:convert';

import 'package:cryptography/cryptography.dart';
import 'package:http/http.dart' as http;

import '../models/wallet_models.dart';
import 'crypto_service.dart';

class LinkSessionMeta {
  final String sessionId;
  final String relayBaseUrl;
  final String status;
  final String dappName;
  final String dappUrl;
  final String dappIcon;
  final List<String> methods;
  final DateTime expiresAt;

  const LinkSessionMeta({
    required this.sessionId,
    required this.relayBaseUrl,
    required this.status,
    required this.dappName,
    required this.dappUrl,
    required this.dappIcon,
    required this.methods,
    required this.expiresAt,
  });

  bool get isActive => status == 'active';
}

class LinkPendingRequest {
  final String sessionId;
  final String requestId;
  final String method;
  final dynamic params;

  const LinkPendingRequest({
    required this.sessionId,
    required this.requestId,
    required this.method,
    required this.params,
  });

  String get actionLabel => switch (method) {
        'ctzn_signAuthChallenge' => 'Sign login challenge',
        'ctzn_signCitizenTx' => 'Sign transaction',
        'ctzn_decryptTransaction' => 'Decrypt transaction',
        'ctzn_getCitizenSigner' => 'Share signer identity',
        'ctzn_getKeyMaterial' => 'Share key material',
        'ctzn_getEncryptionPublicKey' => 'Share encryption key',
        _ => method,
      };
}

class LinkActiveSession {
  final String sessionId;
  final String relayBaseUrl;
  final String walletToken;
  final String dappName;
  final String dappUrl;
  final DateTime? expiresAt;
  /// Non-null when this wallet could not prepare its post-quantum login key,
  /// so the dApp will be told the login is classical and why.
  final String? loginPublicKeyUnavailable;

  const LinkActiveSession({
    required this.sessionId,
    required this.relayBaseUrl,
    required this.walletToken,
    required this.dappName,
    required this.dappUrl,
    this.expiresAt,
    this.loginPublicKeyUnavailable,
  });
}

/// One wallet-side poll of a link session: the relay's current session
/// status plus any requests still awaiting a wallet decision.
class LinkPollResult {
  final String status;
  final String dappName;
  final String dappUrl;
  final DateTime? expiresAt;
  final List<LinkPendingRequest> requests;

  const LinkPollResult({
    required this.status,
    required this.dappName,
    required this.dappUrl,
    required this.expiresAt,
    required this.requests,
  });
}

/// Thrown when the relay no longer knows the session or rejects its wallet
/// token, so the wallet should retire the session as logged out.
class LinkSessionGoneException implements Exception {
  final int statusCode;

  const LinkSessionGoneException(this.statusCode);

  @override
  String toString() => 'Link session is gone ($statusCode).';
}

/// Citizen Link relay client for the wallet side of the pairing protocol.
///
/// The dApp creates the session and renders `<relay>/pair/<sessionId>` as a
/// QR code. The wallet fetches the session metadata, approves it, then polls
/// for pending requests and posts results.
class CitizenLinkService {
  CitizenLinkService({http.Client? client, CryptoService? crypto})
      : _client = client ?? http.Client(),
        _crypto = crypto ?? CryptoService();

  final http.Client _client;
  final CryptoService _crypto;

  static final _pairingUriPattern = RegExp(
    r'^(https?://.+)/pair/([0-9a-fA-F-]{36})$',
    caseSensitive: false,
  );

  static bool isPairingUrl(String value) => _pairingUriPattern.hasMatch(value.trim());

  Future<LinkSessionMeta> fetchSession(String pairingUrl) async {
    final match = _pairingUriPattern.firstMatch(pairingUrl.trim());
    if (match == null) {
      throw Exception('Not a Citizen Link pairing URL.');
    }
    final baseUrl = match.group(1)!;
    final sessionId = match.group(2)!;
    final host = Uri.parse(baseUrl).host;
    if (host == '127.0.0.1' || host == 'localhost' || host == '::1') {
      throw Exception(
        'This pairing URL points at the phone itself ($host). '
        'Set AUTH_PUBLIC_BASE_URL on the relay to a host the phone can reach, '
        'for example http://<your-computer-ip>:4499.',
      );
    }
    final response = await _client.get(Uri.parse('$baseUrl/pair/$sessionId'));
    if (response.statusCode != 200) {
      throw Exception('Pairing session lookup failed (${response.statusCode}).');
    }
    final body = jsonDecode(response.body) as Map<String, dynamic>;
    final dapp = (body['dapp'] as Map<String, dynamic>?) ?? const {};
    return LinkSessionMeta(
      sessionId: sessionId,
      relayBaseUrl: baseUrl,
      status: body['status'] as String? ?? 'waiting',
      dappName: dapp['name'] as String? ?? 'Citizen dApp',
      dappUrl: dapp['url'] as String? ?? '',
      dappIcon: dapp['icon'] as String? ?? '',
      methods: (body['methods'] as List<dynamic>? ?? const [])
          .whereType<String>()
          .toList(),
      expiresAt: DateTime.tryParse(body['expiresAt'] as String? ?? '') ?? DateTime.now(),
    );
  }

  /// Fails loudly when the pairing relay cannot be reached from this device,
  /// which is usually the LAN address in the QR code pointing at a network the
  /// phone is not on.
  Future<void> assertRelayReachable(String relayBaseUrl) async {
    final base = relayBaseUrl.replaceAll(RegExp(r'/+$'), '');
    try {
      final response = await _client
          .get(Uri.parse('$base/health'))
          .timeout(const Duration(seconds: 8));
      if (response.statusCode != 200) {
        throw Exception('health returned ${response.statusCode}');
      }
    } on Exception catch (error) {
      throw Exception(
        'Wallet auth relay at $base is not reachable from this device '
        '($error). Check that the phone is on the same network and that the '
        'QR code points at an address it can open.',
      );
    }
  }

  Future<LinkActiveSession> approveSession({
    required LinkSessionMeta meta,
    required StoredWallet wallet,
  }) async {
    await assertRelayReachable(meta.relayBaseUrl);
    final signer = await _crypto.getOrCreateProtocolSigner(wallet);
    final reader = await _crypto.getOrCreateEncryptionReaderKey(wallet);
    final address = await citizenAddressForVerifyingKey(signer.verifyingKeyHex);
    // Publish the hybrid login key so a dApp can request a post-quantum login
    // challenge. When the key cannot be prepared the reason travels with the
    // approval, so the dApp can say why the login is classical instead of
    // silently degrading.
    String? loginPublicKeyHex;
    String? loginPublicKeyUnavailable;
    try {
      loginPublicKeyHex = await _crypto.hybridLoginPublicKeyHex(wallet);
    } catch (error) {
      loginPublicKeyUnavailable = error.toString();
    }
    final response = await _client.post(
      Uri.parse('${meta.relayBaseUrl}/link/sessions/${meta.sessionId}/approve'),
      headers: {'content-type': 'application/json'},
      body: jsonEncode({
        'account': {
          'address': address,
          'did': signer.did,
          'publicKey': signer.verifyingKeyHex,
          if (loginPublicKeyHex != null) 'loginPublicKeyHex': loginPublicKeyHex,
          if (loginPublicKeyUnavailable != null)
            'loginPublicKeyUnavailable': loginPublicKeyUnavailable,
        },
        'reader': {
          'did': reader.did,
          'x25519PublicKeyHex': reader.publicKeyHex,
          'mlkemPublicKeyHex': reader.mlkemPublicKeyHex,
        },
      }),
    );
    if (response.statusCode != 200) {
      throw Exception('Pairing approval failed (${response.statusCode}): ${response.body}');
    }
    final body = jsonDecode(response.body) as Map<String, dynamic>;
    final walletToken = body['walletToken'] as String? ?? '';
    if (walletToken.isEmpty) {
      throw Exception('Pairing approval returned no wallet token.');
    }
    return LinkActiveSession(
      sessionId: meta.sessionId,
      relayBaseUrl: meta.relayBaseUrl,
      walletToken: walletToken,
      dappName: meta.dappName,
      dappUrl: meta.dappUrl,
      expiresAt: DateTime.tryParse(body['expiresAt'] as String? ?? ''),
      loginPublicKeyUnavailable: loginPublicKeyUnavailable,
    );
  }

  Future<LinkPollResult> pollSession(LinkActiveSession session) async {
    final response = await _client.get(
      Uri.parse('${session.relayBaseUrl}/link/sessions/${session.sessionId}/pending'),
      headers: {'authorization': 'Bearer ${session.walletToken}'},
    );
    if (response.statusCode == 401 || response.statusCode == 404) {
      throw LinkSessionGoneException(response.statusCode);
    }
    if (response.statusCode != 200) {
      throw Exception('Pending poll failed (${response.statusCode}).');
    }
    final body = jsonDecode(response.body) as Map<String, dynamic>;
    final dapp = (body['dapp'] as Map<String, dynamic>?) ?? const {};
    final requests = (body['requests'] as List<dynamic>? ?? const []);
    return LinkPollResult(
      status: body['status'] as String? ?? 'active',
      dappName: dapp['name'] as String? ?? session.dappName,
      dappUrl: dapp['url'] as String? ?? session.dappUrl,
      expiresAt: DateTime.tryParse(body['expiresAt'] as String? ?? ''),
      requests: requests.whereType<Map<String, dynamic>>().map((entry) {
        return LinkPendingRequest(
          sessionId: session.sessionId,
          requestId: entry['requestId'] as String? ?? '',
          method: entry['method'] as String? ?? '',
          params: entry['params'],
        );
      }).where((request) => request.requestId.isNotEmpty).toList(),
    );
  }

  Future<void> resolveRequest({
    required String relayBaseUrl,
    required String sessionId,
    required String walletToken,
    required LinkPendingRequest request,
    Map<String, dynamic>? result,
    String? error,
  }) async {
    final response = await _client.post(
      Uri.parse('$relayBaseUrl/link/sessions/$sessionId/requests/${request.requestId}/result'),
      headers: {
        'content-type': 'application/json',
        'authorization': 'Bearer $walletToken',
      },
      body: jsonEncode(
        error != null
            ? {'error': error}
            : {'result': result ?? const <String, dynamic>{}},
      ),
    );
    if (response.statusCode != 200) {
      throw Exception('Result submission failed (${response.statusCode}).');
    }
  }

  Future<void> disconnectSession({
    required String relayBaseUrl,
    required String sessionId,
    required String walletToken,
  }) async {
    try {
      await _client.post(
        Uri.parse('$relayBaseUrl/link/sessions/$sessionId/disconnect'),
        headers: {'authorization': 'Bearer $walletToken'},
      );
    } catch (_) {
      // Best effort; the relay expires abandoned sessions anyway.
    }
  }

  Future<String> citizenAddressForVerifyingKey(String verifyingKeyHex) async {
    final normalized = verifyingKeyHex.trim().toLowerCase();
    if (!RegExp(r'^[0-9a-f]{64}$').hasMatch(normalized)) {
      throw Exception('Signer verifying key must be 32 bytes of hex.');
    }
    final bytes = <int>[
      for (var index = 0; index < normalized.length; index += 2)
        int.parse(normalized.substring(index, index + 2), radix: 16),
    ];
    final digest = await Sha256().hash(bytes);
    final hex = digest.bytes.map((byte) => byte.toRadixString(16).padLeft(2, '0')).join();
    return 'ctzn:${hex.substring(0, 40)}';
  }
}
