import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../data/models/wallet_models.dart';
import '../../data/services/citizen_link_service.dart';
import '../../providers/citizen_link_provider.dart';
import '../../providers/wallet_provider.dart';

class LinkRequestDialog extends ConsumerWidget {
  const LinkRequestDialog({super.key});

  static void show(BuildContext context) {
    showDialog<void>(
      context: context,
      barrierDismissible: false,
      builder: (_) => const LinkRequestDialog(),
    );
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final linkState = ref.watch(citizenLinkProvider);
    final walletState = ref.watch(walletProvider);
    final request = linkState.pendingRequest;
    if (request == null) {
      return const SizedBox.shrink();
    }

    final wallet = walletState.activeWallet;
    return _RequestDialog(
      request: request,
      dappName: linkState.sessionById(request.sessionId)?.dappName ?? '',
      wallet: wallet,
      onApprove: () => ref.read(citizenLinkProvider.notifier).approveRequest(wallet!),
      onReject: () => ref.read(citizenLinkProvider.notifier).rejectRequest(),
    );
  }
}

class _RequestDialog extends StatelessWidget {
  const _RequestDialog({
    required this.request,
    required this.dappName,
    required this.wallet,
    required this.onApprove,
    required this.onReject,
  });

  final LinkPendingRequest request;
  final String dappName;
  final StoredWallet? wallet;
  final VoidCallback onApprove;
  final VoidCallback onReject;

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: Row(
        children: [
          Icon(_iconForMethod(request.method), color: _colorForMethod(request.method)),
          const SizedBox(width: 8),
          Expanded(child: Text(request.actionLabel)),
        ],
      ),
      content: SizedBox(
        width: double.maxFinite,
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              if (dappName.isNotEmpty)
                Padding(
                  padding: const EdgeInsets.only(bottom: 8),
                  child: Text('From: $dappName', style: const TextStyle(fontWeight: FontWeight.w600)),
                ),
              _buildRequestDetails(context),
              const SizedBox(height: 16),
              if (wallet == null)
                const Text('No active wallet. Set one in the Vault tab first.',
                    style: TextStyle(color: Colors.redAccent)),
            ],
          ),
        ),
      ),
      actions: [
        TextButton(onPressed: onReject, child: const Text('Reject')),
        FilledButton(onPressed: wallet != null ? onApprove : null, child: const Text('Approve')),
      ],
    );
  }

  Widget _buildRequestDetails(BuildContext context) {
    switch (request.method) {
      case 'ctzn_signAuthChallenge':
        final message = _firstParam()?.toString() ?? '';
        return _detailCard(context, 'Message to sign', message);

      case 'ctzn_signCitizenTx':
        final payload = _firstParam();
        final formatted = payload is String
            ? payload
            : const JsonEncoder.withIndent('  ').convert(payload);
        return _detailCard(context, 'Transaction payload', formatted);

      case 'ctzn_decryptTransaction':
        final params = _firstParam();
        final map = params is Map ? params : const <dynamic, dynamic>{};
        return Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            _detailCard(context, 'Author Public Key', map['authorPublicKeyHex']?.toString() ?? 'N/A'),
            const SizedBox(height: 8),
            _detailCard(
              context,
              'Ciphertext (truncated)',
              _truncate(map['ciphertextHex']?.toString() ?? 'N/A', 100),
            ),
          ],
        );

      case 'ctzn_getCitizenSigner':
      case 'ctzn_getKeyMaterial':
      case 'ctzn_getEncryptionPublicKey':
        return const Text('dApp is requesting your public key material.');

      default:
        return Text('Unknown method: ${request.method}');
    }
  }

  dynamic _firstParam() {
    final params = request.params;
    if (params is List && params.isNotEmpty) return params.first;
    return params;
  }

  Widget _detailCard(BuildContext context, String label, String value) {
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: Theme.of(context).cardColor,
        borderRadius: BorderRadius.circular(8),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(label, style: const TextStyle(color: Colors.grey, fontSize: 12)),
          const SizedBox(height: 4),
          SelectableText(value, style: const TextStyle(fontFamily: 'monospace', fontSize: 13)),
        ],
      ),
    );
  }

  String _truncate(String input, int max) {
    if (input.length <= max) return input;
    return '${input.substring(0, max)}... (${input.length} chars)';
  }

  IconData _iconForMethod(String method) {
    switch (method) {
      case 'ctzn_signAuthChallenge':
        return Icons.login;
      case 'ctzn_signCitizenTx':
        return Icons.draw;
      case 'ctzn_decryptTransaction':
        return Icons.lock_open;
      default:
        return Icons.vpn_key;
    }
  }

  Color _colorForMethod(String method) {
    switch (method) {
      case 'ctzn_signAuthChallenge':
        return Colors.blue;
      case 'ctzn_signCitizenTx':
        return Colors.teal;
      case 'ctzn_decryptTransaction':
        return Colors.orange;
      default:
        return Colors.grey;
    }
  }
}
