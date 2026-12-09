import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../data/models/wallet_models.dart';
import '../../data/services/entry_fetch_service.dart';
import '../../data/services/entry_prefill.dart';
import '../../providers/decrypt_provider.dart';
import '../../providers/wallet_provider.dart';

class DecryptScreen extends ConsumerStatefulWidget {
  const DecryptScreen({super.key});

  @override
  ConsumerState<DecryptScreen> createState() => _DecryptScreenState();
}

class _DecryptScreenState extends ConsumerState<DecryptScreen> {
  final _rawEntryController = TextEditingController();
  final _authorKeyController = TextEditingController();
  String? _prefillStatus;
  final _ciphertextController = TextEditingController();
  final _nonceController = TextEditingController();
  final _wrappedDekController = TextEditingController();
  final _wrapContextController = TextEditingController();
  final _readerDidController = TextEditingController();
  final _readerMlkemSeedController = TextEditingController();
  final _readerSecretController = TextEditingController();

  ProtocolKeyMaterial? _keyMaterial;
  bool _loadingKeys = false;

  @override
  void dispose() {
    _rawEntryController.dispose();
    _authorKeyController.dispose();
    _ciphertextController.dispose();
    _nonceController.dispose();
    _wrappedDekController.dispose();
    _wrapContextController.dispose();
    _readerDidController.dispose();
    _readerMlkemSeedController.dispose();
    _readerSecretController.dispose();
    super.dispose();
  }

  Future<void> _loadKeyMaterial() async {
    final walletState = ref.read(walletProvider);
    if (walletState.activeWallet == null) return;
    setState(() => _loadingKeys = true);
    final material = await ref.read(walletProvider.notifier).getKeyMaterial();
    if (mounted) setState(() { _keyMaterial = material; _loadingKeys = false; });
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    WidgetsBinding.instance.addPostFrameCallback((_) => _loadKeyMaterial());
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(decryptProvider);
    final walletState = ref.watch(walletProvider);

    return Scaffold(
      appBar: AppBar(title: const Text('Decrypt')),
      body: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(16, 16, 16, 150),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (walletState.activeWallet == null)
              Card(
                color: Colors.orange.withValues(alpha: 0.2),
                child: const Padding(
                  padding: EdgeInsets.all(12),
                  child: Text('Create or import a wallet first to decrypt transactions.'),
                ),
              )
            else ...[
              _buildCredentialsCard(),
              const SizedBox(height: 16),
              TextField(
                controller: _rawEntryController,
                maxLines: 6,
                decoration: const InputDecoration(
                  labelText: 'Raw entry JSON (optional prefill)',
                  hintText: 'Paste the entry from the explorer or node API',
                  alignLabelWithHint: true,
                ),
              ),
              const SizedBox(height: 8),
              Row(
                children: [
                  Expanded(
                    child: OutlinedButton.icon(
                      onPressed: _pasteFromClipboard,
                      icon: const Icon(Icons.content_paste),
                      label: const Text('Paste JSON'),
                    ),
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: FilledButton.tonalIcon(
                      onPressed: _loadFieldsFromEntryJson,
                      icon: const Icon(Icons.auto_fix_high),
                      label: const Text('Load fields'),
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 8),
              OutlinedButton.icon(
                onPressed: _fetchEntryFromChain,
                icon: const Icon(Icons.cloud_download),
                label: const Text('Fetch from chain by entry id'),
              ),
              if (_prefillStatus != null)
                Padding(
                  padding: const EdgeInsets.only(top: 8),
                  child: Text(_prefillStatus!, style: const TextStyle(fontSize: 12)),
                ),
              const SizedBox(height: 16),
              _buildField(_authorKeyController, 'Author Public Key (hex)'),
              const SizedBox(height: 12),
              _buildField(_wrappedDekController, 'Wrapped DEK (hex)'),
              const SizedBox(height: 12),
              _buildField(_nonceController, 'Nonce (hex)'),
              const SizedBox(height: 12),
              _buildField(_ciphertextController, 'Ciphertext (hex)', maxLines: 4),
              const SizedBox(height: 12),
              _buildField(_wrapContextController, 'Wrap Context (entry_id:reader_id, hybrid wraps)'),
              const SizedBox(height: 12),
              _buildField(_readerDidController, 'Reader DID (optional, defaults to this wallet)'),
              const SizedBox(height: 12),
              _buildField(_readerMlkemSeedController, 'Reader ML-KEM seed (hex, optional override)'),
              const SizedBox(height: 12),
              _buildField(_readerSecretController, 'Reader X25519 secret (hex, optional override)'),
              const SizedBox(height: 20),
              if (state.decrypting)
                const Center(child: CircularProgressIndicator())
              else
                FilledButton.icon(
                  onPressed: _decrypt,
                  icon: const Icon(Icons.lock_open),
                  label: const Text('Decrypt'),
                ),
              if (state.error != null) ...[
                const SizedBox(height: 16),
                Card(
                  color: Colors.red.withValues(alpha: 0.2),
                  child: Padding(
                    padding: const EdgeInsets.all(12),
                    child: Text(state.error!, style: const TextStyle(color: Colors.redAccent)),
                  ),
                ),
              ],
              if (state.plaintext != null) ...[
                const SizedBox(height: 16),
                Text('Decrypted Plaintext', style: Theme.of(context).textTheme.titleMedium),
                const SizedBox(height: 8),
                Container(
                  padding: const EdgeInsets.all(12),
                  decoration: BoxDecoration(
                    color: Theme.of(context).cardColor,
                    borderRadius: BorderRadius.circular(8),
                  ),
                  child: SelectableText(
                    state.plaintext!,
                    style: const TextStyle(fontFamily: 'monospace', fontSize: 13),
                  ),
                ),
              ],
            ],
          ],
        ),
      ),
    );
  }

  Widget _buildCredentialsCard() {
    if (_loadingKeys) {
      return const Card(child: ListTile(title: Text('Loading credentials...')));
    }
    final km = _keyMaterial;
    if (km == null) {
      return Card(
        child: ListTile(
          leading: const Icon(Icons.error_outline, color: Colors.orange),
          title: const Text('Unable to derive credentials'),
        ),
      );
    }
    return Card(
      child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 16, 16, 150),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                const Icon(Icons.vpn_key, size: 18, color: Colors.blue),
                const SizedBox(width: 8),
                Text('Reader Key (X25519)', style: Theme.of(context).textTheme.titleSmall),
              ],
            ),
            const SizedBox(height: 4),
            _copyableText(context, km.reader.did),
            const SizedBox(height: 4),
            _copyableText(context, 'Public: ${km.reader.publicKeyHex}', muted: true),
            const SizedBox(height: 12),
            Row(
              children: [
                const Icon(Icons.draw, size: 18, color: Colors.teal),
                const SizedBox(width: 8),
                Text('Signer Key (Ed25519)', style: Theme.of(context).textTheme.titleSmall),
              ],
            ),
            const SizedBox(height: 4),
            _copyableText(context, km.signer.did),
            const SizedBox(height: 4),
            _copyableText(context, 'Public: ${km.signer.verifyingKeyHex}', muted: true),
          ],
        ),
      ),
    );
  }

  Widget _copyableText(BuildContext context, String text, {bool muted = false}) {
    return Row(
      children: [
        Expanded(
          child: SelectableText(
            text,
            style: TextStyle(
              fontFamily: 'monospace',
              fontSize: 12,
              color: muted ? Theme.of(context).colorScheme.onSurface.withValues(alpha: 0.5) : null,
            ),
          ),
        ),
        IconButton(
          icon: const Icon(Icons.copy, size: 16),
          visualDensity: VisualDensity.compact,
          onPressed: () {
            // copy to clipboard via SelectionRegister is handled by SelectableText
          },
        ),
      ],
    );
  }

  Widget _buildField(TextEditingController controller, String label, {int maxLines = 1}) {
    return TextField(
      controller: controller,
      maxLines: maxLines,
      decoration: InputDecoration(labelText: label),
    );
  }

  Future<void> _fetchEntryFromChain() async {
    final entryIdController = TextEditingController(text: '');
    final explorerController = TextEditingController(text: EntryFetchService.defaultExplorerBaseUrl);
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: const Text('Fetch entry from chain'),
        content: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              TextField(
                controller: entryIdController,
                decoration: const InputDecoration(labelText: 'Entry ID'),
              ),
              const SizedBox(height: 8),
              TextField(
                controller: explorerController,
                decoration: const InputDecoration(labelText: 'Explorer backend URL'),
              ),
            ],
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialogContext, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(dialogContext, true),
            child: const Text('Fetch'),
          ),
        ],
      ),
    );
    if (confirmed != true) return;

    setState(() => _prefillStatus = 'Fetching entry from the chain...');
    try {
      final json = await EntryFetchService().fetchEntryJson(
        entryId: entryIdController.text,
        explorerBaseUrl: explorerController.text,
      );
      _rawEntryController.text = json;
      setState(() => _prefillStatus = 'Entry JSON fetched from the chain.');
      _loadFieldsFromEntryJson();
    } on EntryFetchError catch (error) {
      setState(() => _prefillStatus = error.message);
    } catch (error) {
      setState(() => _prefillStatus = 'Fetch failed: $error');
    } finally {
      entryIdController.dispose();
      explorerController.dispose();
    }
  }

  Future<void> _pasteFromClipboard() async {
    try {
      final data = await Clipboard.getData(Clipboard.kTextPlain);
      final text = data?.text?.trim() ?? '';
      if (text.isEmpty) {
        setState(() => _prefillStatus = 'The clipboard is empty. Copy the entry JSON first.');
        return;
      }
      _rawEntryController.text = text;
      setState(() => _prefillStatus = 'Entry JSON pasted from the clipboard.');
    } catch (error) {
      setState(() => _prefillStatus = 'Could not read the clipboard: $error');
    }
  }

  void _loadFieldsFromEntryJson() {
    final raw = _rawEntryController.text.trim();
    if (raw.isEmpty) {
      setState(() => _prefillStatus = 'Paste the entry JSON first.');
      return;
    }
    try {
      final prefill = parseEntryJson(
        raw,
        walletReaderDid: _keyMaterial?.reader.did,
      );
      _authorKeyController.text = prefill.authorPublicKeyHex;
      _wrappedDekController.text = prefill.wrappedDekHex;
      _nonceController.text = prefill.nonceHex;
      _ciphertextController.text = prefill.ciphertextHex;
      _wrapContextController.text = prefill.wrapContext;
      _readerDidController.text = prefill.readerDid;
      setState(() => _prefillStatus = 'Decrypt fields loaded from the entry JSON.');
    } catch (error) {
      setState(() => _prefillStatus = error.toString());
    }
  }

  void _decrypt() {
    String? optional(TextEditingController controller) {
      final value = controller.text.trim();
      return value.isEmpty ? null : value;
    }

    ref.read(decryptProvider.notifier).decrypt(
          authorPublicKeyHex: _authorKeyController.text,
          ciphertextHex: _ciphertextController.text,
          nonceHex: _nonceController.text,
          wrappedDekHex: _wrappedDekController.text,
          wrapContext: optional(_wrapContextController),
          readerDid: optional(_readerDidController),
          readerMlkemSeedHex: optional(_readerMlkemSeedController),
          readerX25519SecretHex: optional(_readerSecretController),
        );
  }
}
