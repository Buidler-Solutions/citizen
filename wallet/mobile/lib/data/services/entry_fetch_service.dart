import 'dart:convert';

import 'package:http/http.dart' as http;

class EntryFetchError implements Exception {
  const EntryFetchError(this.message);

  final String message;

  @override
  String toString() => message;
}

class EntryFetchService {
  EntryFetchService({http.Client? client}) : _client = client ?? http.Client();

  static const defaultExplorerBaseUrl = 'http://192.168.254.101:4444';

  final http.Client _client;

  /// Resolves an entry id to its full ledger JSON using the explorer backend,
  /// which is reachable from the phone and proxies the node block routes.
  Future<String> fetchEntryJson({
    required String entryId,
    String explorerBaseUrl = defaultExplorerBaseUrl,
  }) async {
    final trimmedId = entryId.trim();
    if (trimmedId.isEmpty) {
      throw const EntryFetchError('Enter the entry id first.');
    }

    final lookupResponse = await _client
        .get(Uri.parse('${_normalize(explorerBaseUrl)}/entries/lookup/$trimmedId'))
        .timeout(const Duration(seconds: 10));
    if (lookupResponse.statusCode != 200) {
      throw EntryFetchError('Entry lookup failed (${lookupResponse.statusCode}).');
    }
    final lookup = jsonDecode(lookupResponse.body) as Map<String, dynamic>;
    final lookupData = (lookup['data'] ?? lookup) as Map<String, dynamic>;
    final blockHeight = lookupData['block_height'];
    if (blockHeight is! num) {
      throw const EntryFetchError('Entry lookup did not return a block height.');
    }

    final blockResponse = await _client
        .get(Uri.parse('${_normalize(explorerBaseUrl)}/blocks/${blockHeight.toInt()}'))
        .timeout(const Duration(seconds: 10));
    if (blockResponse.statusCode != 200) {
      throw EntryFetchError('Block fetch failed (${blockResponse.statusCode}).');
    }
    final blockBody = jsonDecode(blockResponse.body) as Map<String, dynamic>;
    final payload = (blockBody['data'] ?? blockBody) as Map<String, dynamic>;
    final block = (payload['block'] ?? payload) as Map<String, dynamic>;
    final entries = block['entries'];
    if (entries is! List) {
      throw const EntryFetchError('Block response has no entries.');
    }
    for (final candidate in entries) {
      if (candidate is Map<String, dynamic> && candidate['entry_id'] == trimmedId) {
        return const JsonEncoder.withIndent('  ').convert(candidate);
      }
    }
    throw const EntryFetchError('Entry was not found in its reported block.');
  }

  String _normalize(String baseUrl) {
    final trimmed = baseUrl.trim();
    if (trimmed.isEmpty) {
      throw const EntryFetchError('Backend URLs cannot be empty.');
    }
    return trimmed.endsWith('/') ? trimmed.substring(0, trimmed.length - 1) : trimmed;
  }
}
