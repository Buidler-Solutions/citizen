import 'dart:async';
import 'dart:convert';
import 'dart:io' show SocketException, ZLibDecoder;
import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;
import 'package:mobile_scanner/mobile_scanner.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../data/models/wallet_models.dart';
import '../../data/services/crypto_service.dart';
import '../../providers/wallet_provider.dart';

class VaultScreen extends ConsumerStatefulWidget {
  const VaultScreen({super.key});

  @override
  ConsumerState<VaultScreen> createState() => _VaultScreenState();
}

class _VaultScreenState extends ConsumerState<VaultScreen> {
  final _importController = TextEditingController();
  bool _showImport = false;

  @override
  void dispose() {
    _importController.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final walletState = ref.watch(walletProvider);

    return Scaffold(
      appBar: AppBar(title: const Text('Vault')),
      body: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(16, 16, 16, 150),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                Expanded(
                  child: FilledButton.tonalIcon(
                    onPressed: _showCreateDialog,
                    icon: const Icon(Icons.add_circle_outline),
                    label: const Text('New Wallet'),
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: FilledButton.tonalIcon(
                    onPressed: () => setState(() => _showImport = !_showImport),
                    icon: const Icon(Icons.download),
                    label: const Text('Import'),
                  ),
                ),
              ],
            ),
            if (_showImport) ...[
              const SizedBox(height: 12),
              TextField(
                controller: _importController,
                maxLines: 3,
                decoration: const InputDecoration(
                  labelText: 'Mnemonic phrase',
                  hintText: 'Enter 24 words',
                ),
              ),
              const SizedBox(height: 8),
              FilledButton(
                onPressed: () {
                  ref.read(walletProvider.notifier).importWallet(_importController.text);
                  _importController.clear();
                  setState(() => _showImport = false);
                },
                child: const Text('Import Wallet'),
              ),
            ],
            const SizedBox(height: 24),
            if (walletState.vault.isEmpty)
              Card(
                child: ListTile(
                  leading: const Icon(Icons.account_balance_wallet_outlined, color: Colors.grey),
                  title: const Text('No wallets'),
                  subtitle: const Text('Create or import a wallet to get started.'),
                ),
              )
            else
              ...walletState.vault.map((wallet) => _VaultWalletCard(
                    wallet: wallet,
                    isActive: wallet.id == walletState.activeWallet?.id,
                    ref: ref,
                  )),
          ],
        ),
      ),
    );
  }

  void _showCreateDialog() {
    showModalBottomSheet<void>(
      context: context,
      builder: (ctx) => SafeArea(
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text('Create New Wallet', style: Theme.of(context).textTheme.headlineSmall),
              const SizedBox(height: 8),
              Text(
                'Every Citizen wallet uses a 24-word recovery phrase and a post-quantum '
                'keypair: an Ed25519 key plus an ML-DSA-65 key derived from the same phrase.',
                style: Theme.of(context).textTheme.bodyMedium?.copyWith(
                      color: Theme.of(context).colorScheme.onSurface.withValues(alpha: 0.6),
                    ),
              ),
              const SizedBox(height: 20),
              FilledButton.icon(
                onPressed: () {
                  Navigator.pop(ctx);
                  _createWallet();
                },
                icon: const Icon(Icons.security),
                label: const Text('Create 24-word wallet'),
              ),
              const SizedBox(height: 8),
              TextButton(
                onPressed: () => Navigator.pop(ctx),
                child: const Text('Cancel'),
              ),
            ],
          ),
        ),
      ),
    );
  }

  void _createWallet() async {
    try {
      final wallet = await ref.read(walletProvider.notifier).generateWallet();
      if (mounted) _showBackupScreen(wallet);
    } catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Failed to create wallet: $e')),
        );
      }
    }
  }

  void _showBackupScreen(StoredWallet wallet) {
    Navigator.of(context).push(
      MaterialPageRoute(
        fullscreenDialog: true,
        builder: (ctx) => _BackupScreen(wallet: wallet),
      ),
    );
  }
}

class _BackupScreen extends StatefulWidget {
  final StoredWallet wallet;

  const _BackupScreen({required this.wallet});

  @override
  State<_BackupScreen> createState() => _BackupScreenState();
}

class _BackupScreenState extends State<_BackupScreen> {
  bool _hasAcknowledged = false;

  @override
  Widget build(BuildContext context) {
    final words = widget.wallet.mnemonicPhrase?.split(RegExp(r'\s+')) ?? [];

    return Scaffold(
      appBar: AppBar(
        title: const Text('Back Up Your Wallet'),
        automaticallyImplyLeading: false,
      ),
      body: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(16, 16, 16, 150),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Container(
              padding: const EdgeInsets.fromLTRB(16, 16, 16, 150),
              decoration: BoxDecoration(
                color: Colors.orange.withValues(alpha: 0.15),
                borderRadius: BorderRadius.circular(12),
                border: Border.all(color: Colors.orange.withValues(alpha: 0.3)),
              ),
              child: Row(
                children: [
                  const Icon(Icons.warning_amber_rounded, color: Colors.orange, size: 28),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Text(
                      'Write down your recovery phrase and secret key. '
                      'Anyone with these can access your wallet. '
                      'We cannot recover them for you.',
                      style: TextStyle(
                        fontSize: 13,
                        color: Colors.orange.shade300,
                      ),
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 24),

            Text('Recovery Phrase (${words.length} words)', style: Theme.of(context).textTheme.titleMedium),
            const SizedBox(height: 4),
            Text(
              'Use these words to restore your wallet on any device.',
              style: TextStyle(fontSize: 12, color: Theme.of(context).colorScheme.onSurface.withValues(alpha: 0.5)),
            ),
            const SizedBox(height: 12),
            Container(
              padding: const EdgeInsets.fromLTRB(16, 16, 16, 150),
              decoration: BoxDecoration(
                color: Theme.of(context).cardColor,
                borderRadius: BorderRadius.circular(12),
              ),
              child: GridView.builder(
                shrinkWrap: true,
                physics: const NeverScrollableScrollPhysics(),
                gridDelegate: SliverGridDelegateWithFixedCrossAxisCount(
                  crossAxisCount: 4,
                  childAspectRatio: 2.5,
                  crossAxisSpacing: 8,
                  mainAxisSpacing: 8,
                ),
                itemCount: words.length,
                itemBuilder: (ctx, i) => Container(
                  padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
                  decoration: BoxDecoration(
                    color: Theme.of(context).colorScheme.surface,
                    borderRadius: BorderRadius.circular(8),
                  ),
                  child: Row(
                    children: [
                      Text('${i + 1}', style: TextStyle(fontSize: 10, color: Theme.of(context).colorScheme.onSurface.withValues(alpha: 0.4))),
                      const SizedBox(width: 6),
                      Expanded(
                        child: SelectableText(
                          words[i],
                          style: const TextStyle(fontSize: 13, fontFamily: 'monospace'),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
            const SizedBox(height: 8),
            Align(
              alignment: Alignment.centerRight,
              child: TextButton.icon(
                onPressed: () => Clipboard.setData(ClipboardData(text: widget.wallet.mnemonicPhrase ?? '')),
                icon: const Icon(Icons.copy, size: 16),
                label: const Text('Copy phrase'),
              ),
            ),

            const SizedBox(height: 24),
            Text(
              'Post-Quantum Login Key (Ed25519 + ML-DSA-65)',
              style: Theme.of(context).textTheme.titleMedium,
            ),
            const SizedBox(height: 4),
            Text(
              'Derived from your recovery phrase, so it is restored on any device. '
              'Share this when a service asks you to enrol the wallet as post-quantum.',
              style: TextStyle(fontSize: 12, color: Theme.of(context).colorScheme.onSurface.withValues(alpha: 0.5)),
            ),
            const SizedBox(height: 12),
            FutureBuilder<String>(
              future: CryptoService().hybridLoginPublicKeyHex(widget.wallet),
              builder: (context, snapshot) {
                if (snapshot.hasError) {
                  return Text(
                    'Not available on this build: ${snapshot.error}',
                    style: const TextStyle(fontSize: 12, color: Colors.orange),
                  );
                }
                final key = snapshot.data;
                if (key == null) {
                  return const Padding(
                    padding: EdgeInsets.symmetric(vertical: 8),
                    child: SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    ),
                  );
                }
                return Container(
                  padding: const EdgeInsets.all(16),
                  decoration: BoxDecoration(
                    color: Theme.of(context).cardColor,
                    borderRadius: BorderRadius.circular(12),
                  ),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      SelectableText(
                        key,
                        style: const TextStyle(fontSize: 10, fontFamily: 'monospace'),
                      ),
                      const SizedBox(height: 8),
                      Align(
                        alignment: Alignment.centerRight,
                        child: TextButton.icon(
                          onPressed: () {
                            Clipboard.setData(ClipboardData(text: key));
                            ScaffoldMessenger.of(context).showSnackBar(
                              const SnackBar(content: Text('Post-quantum login key copied')),
                            );
                          },
                          icon: const Icon(Icons.copy, size: 16),
                          label: const Text('Copy hybrid key'),
                        ),
                      ),
                    ],
                  ),
                );
              },
            ),

            const SizedBox(height: 24),
            Text('Secret Key (Ed25519)', style: Theme.of(context).textTheme.titleMedium),
            const SizedBox(height: 4),
            Text(
              'Your derived private key. Store this securely — it controls signing and decryption.',
              style: TextStyle(fontSize: 12, color: Theme.of(context).colorScheme.onSurface.withValues(alpha: 0.5)),
            ),
            const SizedBox(height: 12),
            Container(
              padding: const EdgeInsets.fromLTRB(16, 16, 16, 150),
              decoration: BoxDecoration(
                color: Theme.of(context).cardColor,
                borderRadius: BorderRadius.circular(12),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  SelectableText(
                    widget.wallet.privateKeyHex,
                    style: const TextStyle(fontSize: 12, fontFamily: 'monospace'),
                  ),
                  const SizedBox(height: 8),
                  Align(
                    alignment: Alignment.centerRight,
                    child: TextButton.icon(
                      onPressed: () => Clipboard.setData(ClipboardData(text: widget.wallet.privateKeyHex)),
                      icon: const Icon(Icons.copy, size: 16),
                      label: const Text('Copy key'),
                    ),
                  ),
                ],
              ),
            ),

            const SizedBox(height: 24),
            CheckboxListTile(
              value: _hasAcknowledged,
              onChanged: (v) => setState(() => _hasAcknowledged = v ?? false),
              title: const Text('I have safely stored my recovery phrase and secret key'),
              contentPadding: EdgeInsets.zero,
            ),
            const SizedBox(height: 16),
            FilledButton(
              onPressed: _hasAcknowledged
                  ? () => Navigator.of(context).pop()
                  : null,
              child: const Text('Done'),
            ),
            const SizedBox(height: 24),
          ],
        ),
      ),
    );
  }
}

class _VaultWalletCard extends ConsumerStatefulWidget {
  final StoredWallet wallet;
  final bool isActive;
  final WidgetRef ref;

  const _VaultWalletCard({
    required this.wallet,
    required this.isActive,
    required this.ref,
  });

  @override
  ConsumerState<_VaultWalletCard> createState() => _VaultWalletCardState();
}

class _VaultWalletCardState extends ConsumerState<_VaultWalletCard> {
  bool _showMnemonic = false;
  bool _showSecretKey = false;
  bool _meshBindingBusy = false;
  bool _expanded = false;
  Route<void>? _progressRoute;

  Future<_ScanOutcome> _readBindingRequest() async {
    final outcome = await Navigator.of(context).push<_ScanOutcome>(
      MaterialPageRoute(
        builder: (_) => const _MeshBindingScanScreen(step: _MeshScanStep.bindingRequest),
      ),
    );
    if (!mounted || outcome == null) throw const _MeshFlowCancelled();
    if (!outcome.manual) return outcome;
    final typed = await _askManualCode(
      title: 'Binding request',
      helper: 'Paste the request printed by "citizen-meshd binding-request", or the text the desktop window prints beside the QR.',
      hint: '{ "format": "citizen-mesh-binding/v1", ... }',
      lines: 6,
    );
    if (!mounted || typed == null) throw const _MeshFlowCancelled();
    return _ScanOutcome.scanned(typed);
  }

  /// Signs whichever mesh artifact was scanned: a join binding, an admin
  /// approval for a wallet-locked mesh, or a rotation delegation for a node key.
  /// [approvals] are signed admin approvals to embed under a binding signature.
  Future<({String json, String format})> _signBinding(
    String raw, {
    List<Map<String, dynamic>>? approvals,
  }) async {
    _showBlockingProgress('Signing with this wallet...');
    try {
      final decoded = jsonDecode(raw.trim());
      if (decoded is! Map) {
        throw const FormatException('mesh request must be a JSON object');
      }
      final request = Map<String, dynamic>.from(decoded);
      final signed = await CryptoService().signMeshArtifact(
        widget.wallet,
        request,
        approvals: approvals,
      );
      final format = (signed['format'] as String?) ?? '';
      return (
        json: const JsonEncoder.withIndent('  ').convert(signed),
        format: format,
      );
    } finally {
      _hideBlockingProgress();
    }
  }

  /// Posts the signed binding to the desktop listener. Returns an error string,
  /// or null when the desktop accepted it.
  Future<String?> _postSignedBindingTo(String url, String signedJson) async {
    final host = Uri.tryParse(url)?.host ?? '';
    final loopback = host == '127.0.0.1' || host == '::1' || host == 'localhost';
    try {
      final response = await http
          .post(
            Uri.parse(url),
            headers: {'content-type': 'application/json'},
            body: signedJson,
          )
          .timeout(const Duration(seconds: 20));
      if (response.statusCode != 200) {
        return 'the desktop answered ${response.statusCode}. Start the desktop receiver again and rescan the code.';
      }
      return null;
    } catch (err) {
      final hint = loopback
          ? 'That is the small USB (loopback) code. Scan the large Wi-Fi handover code instead, '
              'or forward the port first with `adb reverse tcp:<port> tcp:<port>`.'
          : 'Check that the phone and the desktop are on the same network.';
      return 'send failed: $err\n$hint';
    }
  }

  Future<String?> _askManualCode({
    required String title,
    required String helper,
    required String hint,
    int lines = 1,
  }) async {
    final controller = TextEditingController();
    final typed = await showDialog<String>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: Text(title),
        content: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(helper, style: Theme.of(dialogContext).textTheme.bodySmall),
              const SizedBox(height: 8),
              TextField(
                controller: controller,
                minLines: lines,
                maxLines: lines == 1 ? 3 : 12,
                autocorrect: false,
                style: lines == 1
                    ? null
                    : const TextStyle(fontFamily: 'monospace', fontSize: 11),
                decoration: InputDecoration(
                  border: const OutlineInputBorder(),
                  hintText: hint,
                ),
              ),
            ],
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () {
              final text = controller.text.trim();
              if (text.isEmpty) return;
              Navigator.of(dialogContext).pop(text);
            },
            child: const Text('Use it'),
          ),
        ],
      ),
    );
    controller.dispose();
    return typed;
  }

  void _showBlockingProgress(String message) {
    final route = DialogRoute<void>(
      context: context,
      barrierDismissible: false,
      barrierColor: Colors.black54,
      builder: (_) => PopScope(
        canPop: false,
        child: AlertDialog(
          content: Row(
            children: [
              const SizedBox(
                width: 18,
                height: 18,
                child: CircularProgressIndicator(strokeWidth: 2),
              ),
              const SizedBox(width: 16),
              Expanded(child: Text(message)),
            ],
          ),
        ),
      ),
    );
    _progressRoute = route;
    Navigator.of(context, rootNavigator: true).push(route);
  }

  void _hideBlockingProgress() {
    final route = _progressRoute;
    _progressRoute = null;
    if (route != null && route.isActive && mounted) {
      Navigator.of(context, rootNavigator: true).removeRoute(route);
    }
  }

  /// Camera-first flow: scan the request, optionally scan admin approvals when
  /// the mesh is wallet-locked, sign, then scan the handover code so the
  /// desktop can finish joining the mesh.
  Future<void> _startMeshBindingFlow() async {
    if (_meshBindingBusy) return;
    setState(() => _meshBindingBusy = true);
    try {
      final scanned = await _readBindingRequest();
      final request = scanned.value!;
      final autoHandover = scanned.handoverUrl;
      final approvalPolicy = scanned.requiresApproval;
      var approvals = <Map<String, dynamic>>[];
      var approvalCount = 0;
      if (_isBindingRequest(request)) {
        if (mounted) {
          ScaffoldMessenger.of(context).showSnackBar(
            const SnackBar(content: Text('Binding request captured')),
          );
        }
        // The desktop repeats the coordinator's policy between the frames, so
        // an open mesh does not ask a question the operator can only answer one
        // way. Missing policy (old desktop) still asks.
        if (approvalPolicy == false) {
          if (mounted) {
            ScaffoldMessenger.of(context).showSnackBar(
              const SnackBar(content: Text('No admin approval needed for this mesh')),
            );
          }
        } else {
          final collected = await _collectAdminApprovals();
          if (!mounted) return;
          if (collected == null) return;
          approvals = collected;
          approvalCount = collected.length;
        }
      }
      final signed = await _signBinding(request, approvals: approvals);
      if (!mounted) return;
      setState(() => _meshBindingBusy = false);
      if (signed.format == CryptoService.meshBindingFormat) {
        if (autoHandover != null) {
          final failure = await _postSignedBindingTo(autoHandover, signed.json);
          if (!mounted) return;
          if (failure == null) {
            await _showMeshBindingResult(
              signedJson: signed.json,
              approvalCount: approvalCount,
            );
            return;
          }
          // The request carried an address but the desktop did not answer:
          // fall back to scanning its handover code, keeping the reason.
          await _handoverSignedBinding(
            signed.json,
            approvalCount: approvalCount,
            initialFailure: failure,
          );
          return;
        }
        // A binding still needs the handover code so the desktop can join.
        await _handoverSignedBinding(signed.json, approvalCount: approvalCount);
      } else {
        // Approvals and rotation delegations go back by copy or QR: the operator
        // pastes them into the admin/rotation step on the node that asked.
        await _showMeshBindingResult(signedJson: signed.json);
      }
    } on _MeshFlowCancelled {
      return;
    } catch (err) {
      if (!mounted) return;
      await _showMeshBindingResult(failure: err.toString().replaceFirst('Exception: ', ''));
    } finally {
      if (mounted) setState(() => _meshBindingBusy = false);
    }
  }

  /// Signs a desktop sign-in challenge with this wallet's hybrid key. The
  /// desktop verifies it against the wallet that signed its node binding, so a
  /// different wallet cannot unlock it and the challenge is single use.
  Future<void> _startDesktopLoginFlow() async {
    if (_meshBindingBusy) return;
    setState(() => _meshBindingBusy = true);
    try {
      final outcome = await Navigator.of(context).push<_ScanOutcome>(
        MaterialPageRoute(
          builder: (_) => const _MeshBindingScanScreen(step: _MeshScanStep.bindingRequest),
        ),
      );
      if (!mounted) return;
      final raw = outcome?.value;
      if (outcome == null || raw == null) return;
      debugPrint('[mesh-login] scanned ${raw.length} chars');
      final decoded = jsonDecode(raw.trim());
      if (decoded is! Map || decoded['format'] != 'citizen-mesh-login/v1') {
        throw Exception('That is not a desktop sign-in code.');
      }
      final challenge = decoded['challenge'];
      final url = decoded['url'];
      if (challenge is! String ||
          challenge.isEmpty ||
          url is! String ||
          !url.startsWith('http')) {
        throw Exception('The sign-in code is missing its challenge or address.');
      }
      debugPrint('[mesh-login] challenge ${challenge.length} chars, url $url');
      final service = CryptoService();
      final did = await service.hybridDid(widget.wallet);
      debugPrint('[mesh-login] wallet did ...${did.substring(did.length - 12)}');
      // The QR names the wallet this desktop is paired with. Refusing before
      // signing keeps the desktop's refusal line and the phone's snackbar
      // from disagreeing about which wallet is the right signer.
      final hint = decoded['wallet_hint'];
      if (hint is String && hint.isNotEmpty && !did.endsWith(hint)) {
        debugPrint('[mesh-login] wrong vault for this desktop');
        throw Exception(
          'This desktop is paired with wallet \u2026$hint, but this wallet is '
          '\u2026${did.substring(did.length - 12)}. Sign in from the paired wallet.',
        );
      }
      final signature = await service.signAuthChallengeHybrid(
        widget.wallet,
        challenge,
        domain: 'citizen.mesh.login.v1',
      );
      debugPrint('[mesh-login] signed ${signature.length} chars');
      final body = jsonEncode({
        'format': 'citizen-mesh-login/v1',
        'wallet_did': did,
        'challenge': challenge,
        'signature': signature,
      });
      // Fallback chain: Wi-Fi first (fast when it works), then the mesh
      // relay through the coordinator (works anywhere the phone has
      // internet). Only network-level failures fall through; an HTTP
      // answer, even a refusal, is the desktop speaking and is final.
      var sentOverMesh = false;
      http.Response? response;
      Object? lanFailure;
      try {
        response = await http
            .post(
              Uri.parse(url),
              headers: {'content-type': 'application/json'},
              body: body,
            )
            .timeout(const Duration(seconds: 3));
      } on TimeoutException {
        lanFailure = 'Wi-Fi leg timed out';
      } on SocketException catch (err) {
        lanFailure = 'Wi-Fi leg unreachable ($err)';
      }
      final meshUrl = decoded['mesh_url'];
      if (response == null && lanFailure != null) {
        debugPrint('[mesh-login] $lanFailure, trying mesh leg');
        if (meshUrl is String && meshUrl.startsWith('http')) {
          try {
            response = await http
                .post(
                  Uri.parse(meshUrl),
                  headers: {'content-type': 'application/json'},
                  body: body,
                )
                .timeout(const Duration(seconds: 12));
            sentOverMesh = true;
          } catch (err) {
            debugPrint('[mesh-login] mesh leg failed: $err');
          }
        }
      }
      if (response == null) {
        throw Exception(
          'Could not reach the desktop over Wi-Fi or the mesh relay. '
          'Put the phone on the same Wi-Fi, or scan the USB sign-in code.',
        );
      }
      final leg = sentOverMesh ? meshUrl : url;
      debugPrint('[mesh-login] POST $leg -> ${response.statusCode}');
      if (!mounted) return;
      final ok = response.statusCode == 200;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            ok
                ? sentOverMesh
                    ? 'Sent through the mesh relay. The desktop confirms the wallet before it unlocks.'
                    : 'Sent over Wi-Fi. The desktop confirms the wallet before it unlocks.'
                : 'Desktop refused the sign-in (${response.statusCode})',
          ),
        ),
      );
    } catch (err) {
      debugPrint('[mesh-login] failed: $err');
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            'Sign-in failed: ${err.toString().replaceFirst('Exception: ', '')}',
          ),
        ),
      );
    } finally {
      if (mounted) setState(() => _meshBindingBusy = false);
    }
  }

  /// True when the scanned artifact is a join binding (rather than an approval
  /// request or a rotation delegation): only bindings can carry approvals.
  bool _isBindingRequest(String raw) {
    try {
      final decoded = jsonDecode(raw.trim());
      if (decoded is! Map) return false;
      final format = decoded['format'];
      return format == null || format == '' || format == CryptoService.meshBindingFormat;
    } catch (_) {
      return false;
    }
  }

  Future<String> _readAdminApproval() async {
    final outcome = await Navigator.of(context).push<_ScanOutcome>(
      MaterialPageRoute(
        builder: (_) => const _MeshBindingScanScreen(step: _MeshScanStep.adminApproval),
      ),
    );
    if (!mounted || outcome == null) throw const _MeshFlowCancelled();
    if (!outcome.manual) return outcome.value!;
    final typed = await _askManualCode(
      title: 'Admin approval',
      helper: 'Paste the signed approval JSON the admin wallet produced for this binding.',
      hint: '{ "format": "citizen-mesh-approval/v1", ... }',
      lines: 6,
    );
    if (!mounted || typed == null) throw const _MeshFlowCancelled();
    return typed;
  }

  /// Asks whether to embed admin approvals, then collects however many the
  /// operator has. Returns null when the operator backed out of the whole
  /// flow, and an empty list when they skip (the mesh is not wallet-locked, or
  /// the approvals were already handled).
  Future<List<Map<String, dynamic>>?> _collectAdminApprovals() async {
    final wants = await showDialog<String>(
      context: context,
      // Tapping outside must not silently drop the signed request: the only
      // ways out are the two buttons.
      barrierDismissible: false,
      builder: (dialogContext) => AlertDialog(
        title: const Text('Add admin approval?'),
        content: const Text(
          'Wallet-locked meshes only admit a node when an admin wallet has signed '
          'an approval for it. Scan the signed approval if the admin wallet '
          'produced one; skip if this mesh admits nodes on the owner binding alone.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop('skip'),
            child: const Text('Skip'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(dialogContext).pop('scan'),
            child: const Text('Scan'),
          ),
        ],
      ),
    );
    if (!mounted || wants == null) return null;
    if (wants == 'skip') return <Map<String, dynamic>>[];
    final approvals = <Map<String, dynamic>>[];
    while (true) {
      String raw;
      try {
        raw = await _readAdminApproval();
      } on _MeshFlowCancelled {
        // Cancelling the first scan abandons the flow; cancelling a later one
        // keeps the approvals already scanned.
        return approvals.isEmpty ? null : approvals;
      }
      final decoded = jsonDecode(raw.trim());
      if (decoded is! Map) {
        throw const FormatException('admin approval must be a JSON object');
      }
      approvals.add(Map<String, dynamic>.from(decoded));
      if (!mounted) return approvals;
      final another = await showDialog<String>(
        context: context,
        builder: (dialogContext) => AlertDialog(
          title: Text('Add another approval?'),
          content: Text(
            '${approvals.length} approval${approvals.length == 1 ? '' : 's'} '
            'collected. Meshes with several admin wallets accept any one of them.',
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.of(dialogContext).pop('scan'),
              child: const Text('Scan another'),
            ),
            FilledButton(
              onPressed: () => Navigator.of(dialogContext).pop('done'),
              child: const Text('Done'),
            ),
          ],
        ),
      );
      if (!mounted || another == null || another == 'done') return approvals;
    }
  }

  Future<void> _handoverSignedBinding(
    String signedJson, {
    int approvalCount = 0,
    String? initialFailure,
  }) async {
    if (_meshBindingBusy) return;
    setState(() => _meshBindingBusy = true);
    var cancelledHandover = false;
    String? failure = initialFailure;
    try {
      final outcome = await Navigator.of(context).push<_ScanOutcome>(
        MaterialPageRoute(
          builder: (_) => const _MeshBindingScanScreen(step: _MeshScanStep.handover),
        ),
      );
      if (!mounted) return;
      if (outcome == null) {
        // An automatic send already failed once; keep that reason visible.
        cancelledHandover = initialFailure == null;
      } else {
        String? url = outcome.value;
        if (outcome.manual) {
          url = await _askManualCode(
            title: 'Desktop address',
            helper: 'Type the handover address shown under the QR codes in the desktop window.',
            hint: 'http://192.168.1.20:9788/<token>',
          );
          if (!mounted) return;
        }
        if (url == null || url.trim().isEmpty) {
          cancelledHandover = initialFailure == null;
        } else {
          failure = await _postSignedBindingTo(url.trim(), signedJson);
          if (!mounted) return;
        }
      }
    } finally {
      if (mounted) setState(() => _meshBindingBusy = false);
    }
    // Show the result only after the busy flag is released: the sheet's "Scan
    // handover code again" button calls straight back into this method, and a
    // flag still held while the sheet is open would make that button do nothing.
    await _showMeshBindingResult(
      signedJson: signedJson,
      failure: failure,
      cancelledHandover: cancelledHandover,
      approvalCount: approvalCount,
    );
  }

  Future<void> _pasteHandoverAddress(String signedJson) async {
    final url = await _askManualCode(
      title: 'Desktop address',
      helper: 'Type the handover address shown under the QR codes in the desktop window.',
      hint: 'http://192.168.1.20:9788/<token>',
    );
    if (!mounted || url == null) return;
    setState(() => _meshBindingBusy = true);
    try {
      final failure = await _postSignedBindingTo(url.trim(), signedJson);
      if (!mounted) return;
      await _showMeshBindingResult(signedJson: signedJson, failure: failure);
    } finally {
      if (mounted) setState(() => _meshBindingBusy = false);
    }
  }

  Future<void> _showMeshBindingResult({
    String? signedJson,
    String? failure,
    bool cancelledHandover = false,
    int approvalCount = 0,
  }) async {
    final delivered = signedJson != null && failure == null && !cancelledHandover;
    final theme = Theme.of(context);
    final (icon, color, title, body) = delivered
        ? (
            Icons.verified_user,
            Colors.green,
            'Wallet signed and sent',
            approvalCount > 0
                ? 'The desktop verifies the signature and adds this wallet to the mesh, with $approvalCount admin approval${approvalCount == 1 ? '' : 's'} embedded under the binding signature.'
                : 'The desktop verifies the signature and adds this wallet to the mesh.',
          )
        : failure != null && signedJson == null
            ? (Icons.error_outline, theme.colorScheme.error, 'Could not sign the binding', failure)
            : cancelledHandover
                ? (
                    Icons.info_outline,
                    theme.colorScheme.primary,
                    'Signed, not sent yet',
                    'Scan or paste the handover code from the desktop window to finish joining the mesh.',
                  )
                : (Icons.error_outline, theme.colorScheme.error, 'Signed, but the desktop did not confirm', failure ?? '');

    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      showDragHandle: true,
      builder: (sheetContext) => SafeArea(
        child: Padding(
          padding: const EdgeInsets.fromLTRB(20, 0, 20, 20),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  Icon(icon, color: color),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Text(title, style: Theme.of(sheetContext).textTheme.titleMedium),
                  ),
                ],
              ),
              const SizedBox(height: 8),
              Text(body, style: Theme.of(sheetContext).textTheme.bodySmall),
              if (signedJson != null) ...[
                const SizedBox(height: 12),
                ExpansionTile(
                  tilePadding: EdgeInsets.zero,
                  childrenPadding: EdgeInsets.zero,
                  title: Text(
                    'Signed binding',
                    style: Theme.of(sheetContext).textTheme.titleSmall,
                  ),
                  children: [
                    Container(
                      width: double.infinity,
                      padding: const EdgeInsets.all(12),
                      decoration: BoxDecoration(
                        color: Theme.of(sheetContext).colorScheme.surfaceContainerHighest,
                        borderRadius: BorderRadius.circular(8),
                      ),
                      child: SelectableText(
                        signedJson,
                        style: const TextStyle(fontFamily: 'monospace', fontSize: 10),
                      ),
                    ),
                  ],
                ),
              ],
              const SizedBox(height: 12),
              if (signedJson != null && !delivered) ...[
                FilledButton.icon(
                  onPressed: () {
                    Navigator.of(sheetContext).pop();
                    _handoverSignedBinding(signedJson);
                  },
                  icon: const Icon(Icons.qr_code_scanner, size: 18),
                  label: const Text('Scan handover code again'),
                ),
                const SizedBox(height: 8),
                TextButton.icon(
                  onPressed: () {
                    Navigator.of(sheetContext).pop();
                    _pasteHandoverAddress(signedJson);
                  },
                  icon: const Icon(Icons.keyboard, size: 16),
                  label: const Text('Paste the desktop address'),
                ),
              ],
              if (signedJson != null)
                TextButton.icon(
                  onPressed: () {
                    Clipboard.setData(ClipboardData(text: signedJson));
                    ScaffoldMessenger.of(context).showSnackBar(
                      const SnackBar(content: Text('Signed binding copied')),
                    );
                  },
                  icon: const Icon(Icons.copy, size: 16),
                  label: const Text('Copy signed JSON'),
                ),
              TextButton(
                onPressed: () => Navigator.of(sheetContext).pop(),
                child: const Text('Done'),
              ),
            ],
          ),
        ),
      ),
    );
  }


  @override
  Widget build(BuildContext context) {
    return Card(
      color: widget.isActive ? Theme.of(context).colorScheme.primary.withValues(alpha: 0.1) : null,
      child: ExpansionTile(
        leading: Icon(
          widget.isActive ? Icons.star : Icons.account_balance_wallet_outlined,
          color: widget.isActive ? Theme.of(context).colorScheme.primary : Colors.grey,
        ),
        title: Text(widget.wallet.name, style: const TextStyle(fontSize: 14)),
        subtitle: Text(
          'Created ${widget.wallet.createdAt.substring(0, 10)}',
          style: const TextStyle(fontSize: 12),
        ),
        onExpansionChanged: (value) => setState(() => _expanded = value),
        trailing: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            IconButton(
              onPressed: _meshBindingBusy ? null : _startMeshBindingFlow,
              icon: _meshBindingBusy
                  ? const SizedBox(
                      width: 18,
                      height: 18,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.link),
              tooltip: 'Join the mesh network',
              visualDensity: VisualDensity.compact,
            ),
            Icon(_expanded ? Icons.expand_less : Icons.expand_more),
          ],
        ),
        children: [
          FutureBuilder<ProtocolKeyMaterial?>(
            future: widget.ref.read(walletProvider.notifier).getKeyMaterialForWallet(widget.wallet),
            builder: (context, snapshot) {
              if (snapshot.connectionState == ConnectionState.waiting) {
                return const Padding(
                  padding: EdgeInsets.all(16),
                  child: Center(child: SizedBox(width: 16, height: 16, child: CircularProgressIndicator(strokeWidth: 2))),
                );
              }
              final km = snapshot.data;
              return Padding(
                padding: const EdgeInsets.fromLTRB(16, 16, 16, 150),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    FilledButton.tonalIcon(
                      onPressed: _meshBindingBusy ? null : _startMeshBindingFlow,
                      icon: const Icon(Icons.link, size: 18),
                      label: Text(_meshBindingBusy ? 'Joining the mesh...' : 'Sign to join the mesh network'),
                    ),
                    const SizedBox(height: 8),
                    OutlinedButton.icon(
                      onPressed: _meshBindingBusy ? null : _startDesktopLoginFlow,
                      icon: const Icon(Icons.login, size: 18),
                      label: const Text('Sign to unlock the desktop app'),
                    ),
                    const SizedBox(height: 12),
                    if (km != null) ...[
                      _detailRow('Signer DID', km.signer.did),
                      _detailRow('Signer PubKey', km.signer.verifyingKeyHex),
                      FutureBuilder<String>(
                        future: CryptoService().citizenLoginAddress(km.signer.verifyingKeyHex),
                        builder: (context, snapshot) => _detailRow(
                          'Login address (derived)',
                          snapshot.data ?? 'computing...',
                        ),
                      ),
                      // Post-quantum login key: derived from the mnemonic, used
                      // beside the Ed25519 key so a quantum computer cannot
                      // forge a login for this identity.
                      FutureBuilder<String>(
                        future: CryptoService().hybridLoginPublicKeyHex(widget.wallet),
                        builder: (context, snapshot) {
                          if (snapshot.hasError) {
                            return _detailRow(
                              'Hybrid login key',
                              'unavailable: ${snapshot.error}',
                            );
                          }
                          final key = snapshot.data;
                          if (key == null) {
                            return _detailRow('Hybrid login key', 'computing...');
                          }
                          return Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              _detailRow('Hybrid login key (Ed25519 + ML-DSA-65)', key),
                              Align(
                                alignment: Alignment.centerRight,
                                child: TextButton.icon(
                                  onPressed: () {
                                    Clipboard.setData(ClipboardData(text: key));
                                    ScaffoldMessenger.of(context).showSnackBar(
                                      const SnackBar(content: Text('Hybrid login key copied')),
                                    );
                                  },
                                  icon: const Icon(Icons.copy, size: 16),
                                  label: const Text('Copy hybrid key'),
                                ),
                              ),
                            ],
                          );
                        },
                      ),
                      _detailRow('Reader DID', km.reader.did),
                      _detailRow('Reader PubKey', km.reader.publicKeyHex),
                      const Divider(height: 24),
                    ],
                    _detailRow('Wallet ID', widget.wallet.id),
                    _detailRow('Created', widget.wallet.createdAt.substring(0, 19)),
                    _detailRow('Mnemonic', widget.wallet.hasMnemonic
                        ? 'Yes (${widget.wallet.mnemonicWordCount} words)'
                        : 'No'),

                    // Secret Key reveal
                    const SizedBox(height: 12),
                    Row(
                      children: [
                        const Icon(Icons.key, size: 16, color: Colors.orange),
                        const SizedBox(width: 8),
                        Text('Secret Key', style: Theme.of(context).textTheme.titleSmall),
                      ],
                    ),
                    const SizedBox(height: 8),
                    if (_showSecretKey)
                      _SecureBox(
                        text: widget.wallet.privateKeyHex,
                        color: Colors.orange,
                        onCopy: () => Clipboard.setData(ClipboardData(text: widget.wallet.privateKeyHex)),
                      )
                    else
                      FilledButton.tonal(
                        onPressed: () => setState(() => _showSecretKey = true),
                        style: FilledButton.styleFrom(
                          foregroundColor: Colors.orange,
                        ),
                        child: const Text('Reveal Secret Key'),
                      ),

                    // Mnemonic reveal
                    if (widget.wallet.hasMnemonic) ...[
                      const SizedBox(height: 12),
                      Row(
                        children: [
                          const Icon(Icons.refresh, size: 16, color: Colors.blue),
                          const SizedBox(width: 8),
                          Text('Recovery Phrase', style: Theme.of(context).textTheme.titleSmall),
                        ],
                      ),
                      const SizedBox(height: 8),
                      if (_showMnemonic)
                        _SecureBox(
                          text: widget.wallet.mnemonicPhrase!,
                          color: Colors.blue,
                          onCopy: () => Clipboard.setData(ClipboardData(text: widget.wallet.mnemonicPhrase!)),
                        )
                      else
                        FilledButton.tonal(
                          onPressed: () => setState(() => _showMnemonic = true),
                          child: const Text('Reveal Recovery Phrase'),
                        ),
                    ],

                    const SizedBox(height: 16),
                    if (!widget.isActive)
                      FilledButton.tonal(
                        onPressed: () => widget.ref.read(walletProvider.notifier).setActiveWallet(widget.wallet.id),
                        child: const Text('Set Active'),
                      ),
                    const SizedBox(height: 8),
                    TextButton(
                      onPressed: () => _confirmDelete(widget.wallet.id),
                      child: const Text('Delete', style: TextStyle(color: Colors.red)),
                    ),
                  ],
                ),
              );
            },
          ),
        ],
      ),
    );
  }

  Widget _detailRow(String label, String value) {
    return Padding(
      padding: const EdgeInsets.only(bottom: 4),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          SizedBox(
            width: 110,
            child: Text(label, style: const TextStyle(color: Colors.grey, fontSize: 13)),
          ),
          Expanded(child: SelectableText(value, style: const TextStyle(fontSize: 12))),
        ],
      ),
    );
  }

  void _confirmDelete(String walletId) {
    showDialog<void>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Delete Wallet'),
        content: const Text('Are you sure? This cannot be undone. Make sure you have backed up your recovery phrase and secret key.'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
          TextButton(
            onPressed: () {
              widget.ref.read(walletProvider.notifier).deleteWallet(walletId);
              Navigator.pop(ctx);
            },
            style: TextButton.styleFrom(foregroundColor: Colors.red),
            child: const Text('Delete'),
          ),
        ],
      ),
    );
  }
}

class _SecureBox extends StatelessWidget {
  final String text;
  final Color color;
  final VoidCallback onCopy;

  const _SecureBox({required this.text, required this.color, required this.onCopy});

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.08),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: color.withValues(alpha: 0.2)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          SelectableText(
            text,
            style: TextStyle(fontFamily: 'monospace', fontSize: 12, color: color.withValues(alpha: 0.9)),
          ),
          const SizedBox(height: 8),
          Align(
            alignment: Alignment.centerRight,
            child: TextButton.icon(
              onPressed: onCopy,
              icon: const Icon(Icons.copy, size: 14),
              label: const Text('Copy', style: TextStyle(fontSize: 12)),
            ),
          ),
        ],
      ),
    );
  }
}

class _MeshFlowCancelled implements Exception {
  const _MeshFlowCancelled();
}

enum _MeshScanStep { bindingRequest, adminApproval, handover }

class _ScanOutcome {
  const _ScanOutcome.scanned(
    this.value, {
    this.handoverUrl,
    this.requiresApproval,
  }) : manual = false;

  const _ScanOutcome.manual()
      : value = null,
        manual = true,
        handoverUrl = null,
        requiresApproval = null;

  final String? value;
  final bool manual;

  /// Advisory data the desktop repeats between the binding frames: where to
  /// POST the signed binding, and whether the mesh uses admin approvals.
  final String? handoverUrl;
  final bool? requiresApproval;
}

class _MeshBindingScanScreen extends StatefulWidget {
  const _MeshBindingScanScreen({required this.step});

  /// The binding request arrives as a CMB1 frame sequence; the handover code is
  /// a plain http(s) address for the desktop receiver.
  final _MeshScanStep step;

  @override
  State<_MeshBindingScanScreen> createState() => _MeshBindingScanScreenState();
}

class _MeshBindingScanScreenState extends State<_MeshBindingScanScreen> {
  bool _handled = false;
  final Map<int, String> _frames = {};
  int _frameTotal = 0;
  String _telemetry = '';
  String? _advisoryHandoverUrl;
  bool? _advisoryRequiresApproval;

  /// Separator codes shown between binding frames: `CMBX:<policy>:<url>`. They
  /// carry where to POST the signed binding and whether the mesh uses admin
  /// approvals. They are advisory, count as no frame, and never enter the
  /// signed document.
  void _recordAdvisory(String value) {
    final rest = value.substring(5);
    final separator = rest.indexOf(':');
    if (separator <= 0) return;
    final policy = rest.substring(0, separator).trim();
    final url = rest.substring(separator + 1).trim();
    var changed = false;
    final nextPolicy = policy == 'approval' ? true : policy == 'open' ? false : null;
    if (nextPolicy != null && _advisoryRequiresApproval != nextPolicy) {
      _advisoryRequiresApproval = nextPolicy;
      changed = true;
    }
    if ((url.startsWith('http://') || url.startsWith('https://')) &&
        _advisoryHandoverUrl != url) {
      _advisoryHandoverUrl = url;
      changed = true;
    }
    if (changed && mounted) {
      setState(() => _telemetry = 'handover address received');
    }
  }

  static const _base32Alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';

  /// RFC 4648 base32, no padding. The desktop window encodes the deflated
  /// binding this way so the QR stays in alphanumeric mode.
  Uint8List? _base32Decode(String input) {
    final cleaned = input.replaceAll('=', '').toUpperCase();
    var buffer = 0;
    var bits = 0;
    final out = <int>[];
    for (final rune in cleaned.codeUnits) {
      final value = _base32Alphabet.indexOf(String.fromCharCode(rune));
      if (value < 0) return null;
      buffer = (buffer << 5) | value;
      bits += 5;
      if (bits >= 8) {
        bits -= 8;
        out.add((buffer >> bits) & 0xff);
      }
    }
    return Uint8List.fromList(out);
  }

  /// Accepts only a JSON object, tolerating text around it. Older desktop
  /// builds encoded the CLI's trailing hint line along with the request.
  String? _jsonObject(String text) {
    final start = text.indexOf('{');
    final end = text.lastIndexOf('}');
    if (start < 0 || end <= start) return null;
    final candidate = text.substring(start, end + 1);
    try {
      jsonDecode(candidate);
      return candidate;
    } catch (_) {
      return null;
    }
  }

  String? _decode(String raw) {
    final trimmed = raw.trim();
    if (trimmed.isEmpty) return null;
    // Plain JSON scanned from a terminal or a QR that skipped compression.
    if (trimmed.startsWith('{')) {
      return _jsonObject(trimmed);
    }
    try {
      final compressed = _base32Decode(trimmed);
      if (compressed == null) return null;
      return _jsonObject(utf8.decode(ZLibDecoder(raw: true).convert(compressed)));
    } catch (_) {
      return null;
    }
  }

  /// A frame is `CMB1:<index>/<total>:<chunk>`. Frames arrive in any order as the
  /// desktop cycles them, so collect until every index is present, then join and
  /// decode once.
  bool _acceptFrame(String value) {
    final rest = value.substring(5);
    final separator = rest.indexOf(':');
    if (separator <= 0) return false;
    final counter = rest.substring(0, separator).split('/');
    if (counter.length != 2) return false;
    final index = int.tryParse(counter[0]);
    final total = int.tryParse(counter[1]);
    if (index == null || total == null || total <= 0 || index < 0 || index >= total) {
      return false;
    }
    final chunk = rest.substring(separator + 1);
    if (_frameTotal != total) {
      _frames.clear();
      _frameTotal = total;
    }
    final added = _frames[index] != chunk;
    _frames[index] = chunk;
    if (added) {
      setState(() {});
    }
    if (_frames.length != total) return false;

    final joined = [for (var i = 0; i < total; i += 1) _frames[i] ?? ''].join();
    final decoded = _decode(joined);
    if (decoded == null) {
      // A set that does not decode means frames from two different requests
      // were mixed (the desktop rebuilt the request while scanning) or a frame
      // was misread. Say so and start over instead of silently resetting.
      _frames.clear();
      _frameTotal = 0;
      if (mounted) {
        setState(() => _telemetry = 'that set did not decode; scan frame 1 again');
      }
      return false;
    }
    _handled = true;
    Navigator.of(context).pop(_ScanOutcome.scanned(
      decoded,
      handoverUrl: _advisoryHandoverUrl,
      requiresApproval: _advisoryRequiresApproval,
    ));
    return true;
  }

  void _onDetect(BarcodeCapture capture) {
    if (_handled) return;
    for (final barcode in capture.barcodes) {
      final value = barcode.rawValue?.trim();
      if (value == null) continue;
      // Visible and logged telemetry: "nothing happens" becomes "saw N chars".
      final preview = value.length > 16 ? '${value.substring(0, 16)}...' : value;
      final next = 'saw ${value.length} chars: $preview';
      if (next != _telemetry) {
        debugPrint('[mesh-binding] $next');
        if (mounted) setState(() => _telemetry = next);
      }
      if (value.startsWith('CMBX:')) {
        _recordAdvisory(value);
        continue;
      }
      if (widget.step == _MeshScanStep.handover) {
        if (value.startsWith('http://') || value.startsWith('https://')) {
          _handled = true;
          Navigator.of(context).pop(_ScanOutcome.scanned(value));
          return;
        }
        continue;
      }
      if (value.startsWith('CMB1:')) {
        if (_acceptFrame(value)) return;
        continue;
      }
      if (mounted) setState(() => _telemetry = 'not a mesh frame: $preview');
      final decoded = _decode(value);
      if (decoded != null) {
        _handled = true;
        Navigator.of(context).pop(_ScanOutcome.scanned(
          decoded,
          handoverUrl: _advisoryHandoverUrl,
          requiresApproval: _advisoryRequiresApproval,
        ));
        return;
      }
    }
  }

  String get _instruction {
    if (widget.step == _MeshScanStep.handover) {
      return 'Scan the large Wi-Fi handover code. The small USB code only works after adb reverse.';
    }
    if (widget.step == _MeshScanStep.adminApproval) {
      return 'Point the camera at the signed approval QR in the Citizen Mesh desktop window';
    }
    if (_frameTotal > 1) {
      return 'Capturing frames ${_frames.length} of $_frameTotal, keep the camera steady';
    }
    if (_telemetry.isNotEmpty) {
      return '$_telemetry\n(frames need the CMB1 prefix)';
    }
    return 'Point the camera at the QR in the Citizen Mesh desktop window';
  }

  @override
  Widget build(BuildContext context) {
    final isHandover = widget.step == _MeshScanStep.handover;
    final title = switch (widget.step) {
      _MeshScanStep.handover => 'Scan handover code',
      _MeshScanStep.adminApproval => 'Scan admin approval',
      _MeshScanStep.bindingRequest => 'Scan binding code',
    };
    return Scaffold(
      appBar: AppBar(title: Text(title)),
      body: Stack(
        children: [
          MobileScanner(
            onDetect: _onDetect,
            errorBuilder: (context, error) => DecoratedBox(
              decoration: const BoxDecoration(color: Colors.black),
              child: Center(
                child: Padding(
                  padding: const EdgeInsets.all(24),
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      const Icon(Icons.no_photography_outlined, size: 40, color: Colors.white70),
                      const SizedBox(height: 12),
                      Text(
                        'Camera unavailable (${error.errorCode.name}). '
                        'Allow camera access in Settings, or type the code instead.',
                        textAlign: TextAlign.center,
                        style: const TextStyle(color: Colors.white, fontSize: 13),
                      ),
                      const SizedBox(height: 16),
                      FilledButton.tonal(
                        onPressed: () => Navigator.of(context).pop(const _ScanOutcome.manual()),
                        child: const Text('Type the code instead'),
                      ),
                    ],
                  ),
                ),
              ),
            ),
          ),
          Align(
            alignment: Alignment.topCenter,
            child: SafeArea(
              child: Container(
                margin: const EdgeInsets.all(12),
                padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
                decoration: BoxDecoration(
                  color: Colors.black.withValues(alpha: 0.55),
                  borderRadius: BorderRadius.circular(12),
                ),
                child: Row(
                  children: [
                    Icon(
                      isHandover
                          ? Icons.send
                          : widget.step == _MeshScanStep.adminApproval
                              ? Icons.verified
                              : Icons.qr_code_scanner,
                      color: Colors.white,
                      size: 18,
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        switch (widget.step) {
                          _MeshScanStep.handover => 'Step 2 of 2 · Send the signed binding back',
                          _MeshScanStep.adminApproval =>
                            'Admin approval · Read a signed approval from the admin wallet',
                          _MeshScanStep.bindingRequest =>
                            'Step 1 of 2 · Read the request from the node operator',
                        },
                        style: const TextStyle(color: Colors.white, fontSize: 12),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
          Align(
            alignment: Alignment.bottomCenter,
            child: SafeArea(
              child: Padding(
                padding: const EdgeInsets.fromLTRB(16, 0, 16, 16),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Container(
                      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
                      decoration: BoxDecoration(
                        color: Colors.black.withValues(alpha: 0.55),
                        borderRadius: BorderRadius.circular(12),
                      ),
                      child: Text(
                        _instruction,
                        textAlign: TextAlign.center,
                        style: const TextStyle(color: Colors.white, fontSize: 12),
                      ),
                    ),
                    const SizedBox(height: 8),
                    TextButton.icon(
                      onPressed: () => Navigator.of(context).pop(const _ScanOutcome.manual()),
                      icon: const Icon(Icons.keyboard, size: 16, color: Colors.white),
                      label: const Text('Type the code instead', style: TextStyle(color: Colors.white)),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}
