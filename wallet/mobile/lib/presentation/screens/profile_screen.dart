import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../data/models/profile_details.dart';
import '../../data/models/wallet_models.dart';
import '../../providers/kyc_provider.dart';
import '../../providers/profile_provider.dart';
import '../../providers/wallet_provider.dart';

class ProfileScreen extends ConsumerStatefulWidget {
  const ProfileScreen({super.key});

  @override
  ConsumerState<ProfileScreen> createState() => _ProfileScreenState();
}

class _ProfileScreenState extends ConsumerState<ProfileScreen> {
  final _nameController = TextEditingController();
  final _emailController = TextEditingController();
  final _addressController = TextEditingController();
  final _professionController = TextEditingController();
  bool _initialized = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) => _refreshKyc());
  }

  @override
  void dispose() {
    _nameController.dispose();
    _emailController.dispose();
    _addressController.dispose();
    _professionController.dispose();
    super.dispose();
  }

  void _refreshKyc() {
    final wallet = ref.read(walletProvider).activeWallet;
    if (wallet != null) {
      ref.read(kycProvider.notifier).refresh(wallet);
    }
  }

  @override
  Widget build(BuildContext context) {
    final profile = ref.watch(profileProvider);
    final kyc = ref.watch(kycProvider);
    final wallet = ref.watch(walletProvider).activeWallet;

    if (!_initialized) {
      _nameController.text = profile.details.fullName;
      _emailController.text = profile.details.email;
      _addressController.text = profile.details.address;
      _professionController.text = profile.details.profession;
      _initialized = true;
    }

    return Scaffold(
      appBar: AppBar(
        title: const Text('Profile'),
        actions: [
          IconButton(
            onPressed: _refreshKyc,
            icon: const Icon(Icons.refresh),
            tooltip: 'Refresh KYC status',
          ),
          IconButton(
            onPressed: _save,
            icon: const Icon(Icons.save),
          ),
        ],
      ),
      body: SingleChildScrollView(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            CircleAvatar(
              radius: 48,
              backgroundColor: Theme.of(context).colorScheme.primary,
              child: Text(
                profile.details.fullName.isNotEmpty
                    ? profile.details.fullName.substring(0, 1).toUpperCase()
                    : '?',
                style: const TextStyle(fontSize: 32, color: Colors.white),
              ),
            ),
            const SizedBox(height: 24),
            _buildKycCard(context, kyc, wallet),
            const SizedBox(height: 24),
            TextField(
              controller: _nameController,
              decoration: const InputDecoration(labelText: 'Full Name'),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: _emailController,
              decoration: const InputDecoration(labelText: 'Email'),
              keyboardType: TextInputType.emailAddress,
            ),
            const SizedBox(height: 12),
            TextField(
              controller: _addressController,
              decoration: const InputDecoration(labelText: 'Address'),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: _professionController,
              decoration: const InputDecoration(labelText: 'Profession'),
            ),
            const SizedBox(height: 24),
            FilledButton(
              onPressed: _save,
              child: const Text('Save Profile'),
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildKycCard(BuildContext context, KycState kyc, StoredWallet? wallet) {
    final (icon, color, label) = switch (kyc.phase) {
      KycPhase.approved => (Icons.verified, Colors.greenAccent, 'Identity verified'),
      KycPhase.submitted => (Icons.hourglass_top, Colors.amberAccent, 'Submitted for review'),
      KycPhase.revoked => (Icons.gpp_bad, Colors.redAccent, 'Verification revoked'),
      KycPhase.notSubmitted => (Icons.pending_outlined, Colors.orangeAccent, 'Identity not verified'),
      KycPhase.unknown => (Icons.help_outline, Colors.grey, 'KYC status unavailable'),
    };

    final canSubmit = kyc.phase == KycPhase.notSubmitted || kyc.phase == KycPhase.revoked;

    return Card(
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                Icon(icon, color: color, size: 22),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(label, style: Theme.of(context).textTheme.titleMedium),
                ),
                if (kyc.loading)
                  const SizedBox(
                    width: 16,
                    height: 16,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  ),
              ],
            ),
            if (kyc.phase == KycPhase.approved) ...[
              const SizedBox(height: 8),
              Text(
                kyc.jurisdictionPath.isEmpty
                    ? 'Jurisdiction not recorded on the approval.'
                    : 'Jurisdiction: ${kyc.jurisdictionPath.join(' / ')}',
                style: const TextStyle(fontSize: 12),
              ),
              if (kyc.verifiedBy != null) ...[
                const SizedBox(height: 4),
                Text(
                  'Verified by ${_shortDid(kyc.verifiedBy!)}',
                  style: TextStyle(
                    fontSize: 12,
                    color: Theme.of(context).colorScheme.onSurface.withValues(alpha: 0.6),
                  ),
                ),
              ],
            ],
            if (kyc.phase == KycPhase.submitted) ...[
              const SizedBox(height: 8),
              Text(
                'The civic administrator reviews the encrypted submission. '
                'Your identity fields stay encrypted on-chain until they do.',
                style: TextStyle(
                  fontSize: 12,
                  color: Theme.of(context).colorScheme.onSurface.withValues(alpha: 0.6),
                ),
              ),
            ],
            if (kyc.phase == KycPhase.revoked) ...[
              const SizedBox(height: 8),
              const Text(
                'A previous verification was revoked. You can submit a fresh encrypted KYC payload.',
                style: TextStyle(fontSize: 12),
              ),
            ],
            if (kyc.error != null) ...[
              const SizedBox(height: 8),
              Text(kyc.error!, style: const TextStyle(color: Colors.redAccent, fontSize: 12)),
            ],
            if (kyc.notice != null) ...[
              const SizedBox(height: 8),
              Text(kyc.notice!, style: const TextStyle(color: Colors.lightGreenAccent, fontSize: 12)),
            ],
            if (canSubmit) ...[
              const SizedBox(height: 12),
              FilledButton.tonalIcon(
                onPressed: wallet == null || kyc.submitting
                    ? null
                    : () => _openVerifyDialog(wallet),
                icon: kyc.submitting
                    ? const SizedBox(
                        width: 16,
                        height: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.badge),
                label: Text(kyc.phase == KycPhase.revoked ? 'Resubmit KYC' : 'Verify identity'),
              ),
              if (wallet == null)
                const Padding(
                  padding: EdgeInsets.only(top: 8),
                  child: Text(
                    'Create a wallet in the Vault screen first.',
                    style: TextStyle(fontSize: 12, color: Colors.orangeAccent),
                  ),
                ),
            ],
          ],
        ),
      ),
    );
  }

  String _shortDid(String did) {
    if (did.length <= 26) return did;
    return '${did.substring(0, 16)}...${did.substring(did.length - 7)}';
  }

  Future<void> _openVerifyDialog(StoredWallet wallet) async {
    final submitted = await showDialog<bool>(
      context: context,
      barrierDismissible: false,
      builder: (_) => _KycVerifyDialog(wallet: wallet),
    );
    if (submitted == true && mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('KYC submitted for review')),
      );
    }
  }

  void _save() {
    final details = ProfileDetails(
      fullName: _nameController.text.trim(),
      email: _emailController.text.trim(),
      address: _addressController.text.trim(),
      profession: _professionController.text.trim(),
    );
    ref.read(profileProvider.notifier).save(details);
    ScaffoldMessenger.of(context).showSnackBar(
      const SnackBar(content: Text('Profile saved')),
    );
  }
}

class _KycVerifyDialog extends ConsumerStatefulWidget {
  const _KycVerifyDialog({required this.wallet});

  final StoredWallet wallet;

  @override
  ConsumerState<_KycVerifyDialog> createState() => _KycVerifyDialogState();
}

class _KycVerifyDialogState extends ConsumerState<_KycVerifyDialog> {
  final _nameController = TextEditingController();
  final _addressController = TextEditingController();
  final _dobController = TextEditingController();
  bool _busy = false;
  String? _error;

  @override
  void dispose() {
    _nameController.dispose();
    _addressController.dispose();
    _dobController.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('Verify identity'),
      content: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            const Text(
              'Your details are encrypted on this device and wrapped for the civic '
              'administrator before submission. Only the ciphertext and a commitment '
              'are written on-chain.',
              style: TextStyle(fontSize: 12),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: _nameController,
              decoration: const InputDecoration(labelText: 'Legal full name'),
            ),
            const SizedBox(height: 8),
            TextField(
              controller: _addressController,
              decoration: const InputDecoration(labelText: 'Residential address'),
              maxLines: 2,
            ),
            const SizedBox(height: 8),
            TextField(
              controller: _dobController,
              decoration: const InputDecoration(labelText: 'Date of birth (optional)'),
            ),
            if (_error != null) ...[
              const SizedBox(height: 8),
              Text(_error!, style: const TextStyle(color: Colors.redAccent, fontSize: 12)),
            ],
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: _busy ? null : () => Navigator.pop(context, false),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: _busy
              ? null
              : () async {
                  setState(() {
                    _busy = true;
                    _error = null;
                  });
                  final ok = await ref.read(kycProvider.notifier).submit(
                        wallet: widget.wallet,
                        fullName: _nameController.text,
                        address: _addressController.text,
                        dateOfBirth: _dobController.text,
                      );
                  if (!mounted) return;
                  if (ok) {
                    _nameController.clear();
                    _addressController.clear();
                    _dobController.clear();
                    Navigator.pop(context, true);
                  } else {
                    setState(() {
                      _busy = false;
                      _error = ref.read(kycProvider).error ?? 'Submission failed.';
                    });
                  }
                },
          child: _busy
              ? const SizedBox(
                  width: 16,
                  height: 16,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              : const Text('Submit encrypted'),
        ),
      ],
    );
  }
}
