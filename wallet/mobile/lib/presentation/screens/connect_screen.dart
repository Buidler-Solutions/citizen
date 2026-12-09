import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

import '../../data/services/citizen_link_service.dart';
import '../../providers/citizen_link_provider.dart';
import '../../providers/wallet_provider.dart';

class ConnectScreen extends ConsumerStatefulWidget {
  const ConnectScreen({super.key});

  @override
  ConsumerState<ConnectScreen> createState() => _ConnectScreenState();
}

class _ConnectScreenState extends ConsumerState<ConnectScreen> {
  final _uriController = TextEditingController();
  bool _showScanner = false;
  String? _inputError;

  @override
  void dispose() {
    _uriController.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('Connect to dApp')),
      body: _showScanner ? _buildScanner() : _buildBody(context),
    );
  }

  Widget _buildBody(BuildContext context) {
    final linkState = ref.watch(citizenLinkProvider);
    final wallet = ref.watch(walletProvider).activeWallet;

    return SingleChildScrollView(
      padding: const EdgeInsets.fromLTRB(24, 24, 24, 150),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Icon(Icons.link, size: 64, color: Theme.of(context).colorScheme.primary),
          const SizedBox(height: 16),
          Text(
            'Connect to a dApp',
            textAlign: TextAlign.center,
            style: Theme.of(context).textTheme.headlineSmall,
          ),
          const SizedBox(height: 8),
          Text(
            'Scan the Citizen Link QR code from the dApp, or paste its pairing URL '
            '(http://relay/pair/<session>). No third-party relay is involved.',
            textAlign: TextAlign.center,
            style: TextStyle(
              color: Theme.of(context).colorScheme.onSurface.withValues(alpha: 0.5),
              fontSize: 14,
            ),
          ),
          const SizedBox(height: 24),
          if (linkState.error != null)
            Card(
              color: Colors.red.withValues(alpha: 0.15),
              child: Padding(
                padding: const EdgeInsets.all(12),
                child: Text(linkState.error!, style: const TextStyle(color: Colors.redAccent, fontSize: 13)),
              ),
            ),
          if (linkState.error != null) const SizedBox(height: 16),
          if (linkState.pendingMeta != null)
            _buildApprovalCard(context, linkState.pendingMeta!, wallet)
          else if (linkState.activeSession != null)
            _buildActiveCard(context, linkState.activeSession!)
          else ...[
            TextField(
              controller: _uriController,
              maxLines: 3,
              keyboardType: TextInputType.url,
              textCapitalization: TextCapitalization.none,
              autocorrect: false,
              enableSuggestions: false,
              decoration: const InputDecoration(
                labelText: 'Pairing URL',
                hintText: 'http://192.168.1.20:4499/pair/<session-id>',
                prefixIcon: Icon(Icons.paste),
              ),
            ),
            if (_inputError != null)
              Padding(
                padding: const EdgeInsets.only(top: 8),
                child: Text(
                  _inputError!,
                  style: const TextStyle(color: Colors.redAccent, fontSize: 12),
                ),
              ),
            const SizedBox(height: 16),
            if (linkState.busy)
              const Center(child: CircularProgressIndicator())
            else ...[
              FilledButton.icon(
                onPressed: _connectWithUrl,
                icon: const Icon(Icons.link),
                label: const Text('Connect'),
              ),
              const SizedBox(height: 12),
              OutlinedButton.icon(
                onPressed: () => setState(() => _showScanner = true),
                icon: const Icon(Icons.qr_code_scanner),
                label: const Text('Scan QR Code'),
              ),
            ],
          ],
        ],
      ),
    );
  }

  Widget _buildApprovalCard(BuildContext context, LinkSessionMeta meta, dynamic wallet) {
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text('Pairing request', style: Theme.of(context).textTheme.titleMedium),
            const SizedBox(height: 8),
            Text(meta.dappName, style: const TextStyle(fontWeight: FontWeight.w600)),
            if (meta.dappUrl.isNotEmpty)
              Text(meta.dappUrl, style: const TextStyle(fontSize: 12, color: Colors.grey)),
            const SizedBox(height: 12),
            Text('Requested permissions:', style: Theme.of(context).textTheme.bodySmall),
            const SizedBox(height: 4),
            ...meta.methods.map(
              (method) => Padding(
                padding: const EdgeInsets.symmetric(vertical: 1),
                child: Row(
                  children: [
                    const Icon(Icons.check, size: 14, color: Colors.greenAccent),
                    const SizedBox(width: 6),
                    Expanded(child: Text(method, style: const TextStyle(fontSize: 12))),
                  ],
                ),
              ),
            ),
            if (wallet == null)
              const Padding(
                padding: EdgeInsets.only(bottom: 8),
                child: Text(
                  'Create or import a wallet in the Vault screen before approving a pairing.',
                  style: TextStyle(color: Colors.orangeAccent, fontSize: 12),
                ),
              ),
            const SizedBox(height: 16),
            Row(
              mainAxisAlignment: MainAxisAlignment.end,
              children: [
                TextButton(
                  onPressed: () => ref.read(citizenLinkProvider.notifier).cancelPairing(),
                  child: const Text('Cancel'),
                ),
                const SizedBox(width: 8),
                FilledButton(
                  onPressed: wallet == null
                      ? null
                      : () => ref.read(citizenLinkProvider.notifier).approvePending(wallet),
                  child: const Text('Approve'),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildActiveCard(BuildContext context, LinkActiveSession session) {
    return Card(
      child: ListTile(
        leading: const CircleAvatar(child: Icon(Icons.apps)),
        title: Text(session.dappName),
        subtitle: Text(
          'Linked · ${session.dappUrl.isEmpty ? session.sessionId.substring(0, 8) : session.dappUrl}',
          style: const TextStyle(fontSize: 12),
        ),
        trailing: IconButton(
          icon: const Icon(Icons.close, color: Colors.red),
          onPressed: () => ref.read(citizenLinkProvider.notifier).disconnect(),
        ),
      ),
    );
  }

  Widget _buildScanner() {
    return Stack(
      children: [
        MobileScanner(
          onDetect: (capture) {
            for (final barcode in capture.barcodes) {
              final value = barcode.rawValue;
              if (value != null && CitizenLinkService.isPairingUrl(value)) {
                _handlePairingUrl(value);
                return;
              }
            }
          },
        ),
        Positioned(
          top: 16,
          left: 16,
          child: SafeArea(
            child: FloatingActionButton.small(
              heroTag: 'close_scanner',
              onPressed: () => setState(() => _showScanner = false),
              child: const Icon(Icons.close),
            ),
          ),
        ),
        Positioned(
          bottom: 0,
          left: 0,
          right: 0,
          child: Container(
            padding: const EdgeInsets.fromLTRB(24, 24, 24, 150),
            color: Colors.black54,
            child: const Text(
              'Point your camera at the Citizen Link QR code shown by the dApp',
              textAlign: TextAlign.center,
              style: TextStyle(color: Colors.white70, fontSize: 14),
            ),
          ),
        ),
      ],
    );
  }

  void _connectWithUrl() {
    final url = _uriController.text.trim();
    if (url.isEmpty) return;
    if (!CitizenLinkService.isPairingUrl(url)) {
      setState(() {
        _inputError = 'That is not a Citizen Link pairing URL. Expected <relay>/pair/<session-id>.';
      });
      return;
    }
    setState(() => _inputError = null);
    ref.read(citizenLinkProvider.notifier).loadPairing(url);
    _uriController.clear();
  }

  void _handlePairingUrl(String value) {
    setState(() => _showScanner = false);
    ref.read(citizenLinkProvider.notifier).loadPairing(value);
  }
}
