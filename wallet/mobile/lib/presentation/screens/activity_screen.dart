import 'package:flutter/material.dart';
import 'package:url_launcher/url_launcher.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../data/models/link_notification.dart';
import '../../data/models/network_config.dart';
import '../../providers/activity_provider.dart';
import '../../providers/citizen_link_provider.dart';
import '../../providers/wallet_provider.dart';
import '../../providers/network_provider.dart';

class ActivityScreen extends ConsumerWidget {
  const ActivityScreen({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final activity = ref.watch(activityProvider);
    final linkState = ref.watch(citizenLinkProvider);
    final walletState = ref.watch(walletProvider);
    final networkState = ref.watch(networkProvider);

    final signer = walletState.signer;
    final selectedNetwork = networkState.selectedNetwork;
    final networkInfo = NetworkInfo.fromId(selectedNetwork);

    return Scaffold(
      appBar: AppBar(title: const Text('Activity')),
      body: ListView(
        padding: const EdgeInsets.fromLTRB(16, 16, 16, 150),
        children: [
          Card(
            child: Padding(
              padding: const EdgeInsets.fromLTRB(16, 16, 16, 150),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    children: [
                      Icon(
                        networkState.isSelectedAlive ? Icons.check_circle : Icons.error_outline,
                        color: networkState.isSelectedAlive ? Colors.green : Colors.orange,
                        size: 20,
                      ),
                      const SizedBox(width: 8),
                      Text(
                        networkInfo.label,
                        style: Theme.of(context).textTheme.titleSmall,
                      ),
                    ],
                  ),
                  const SizedBox(height: 8),
                  if (signer != null)
                    Text(
                      signer.did,
                      style: Theme.of(context).textTheme.bodySmall?.copyWith(
                            color: Theme.of(context).colorScheme.onSurface.withValues(alpha: 0.6),
                          ),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                ],
              ),
            ),
          ),
          const SizedBox(height: 16),
          Row(
            children: [
              Expanded(
                child: Text(
                  'Signing requests',
                  style: Theme.of(context).textTheme.titleMedium,
                ),
              ),
              if (linkState.notifications.isNotEmpty)
                TextButton(
                  onPressed: () => ref.read(citizenLinkProvider.notifier).clearNotifications(),
                  child: const Text('Clear'),
                ),
            ],
          ),
          const SizedBox(height: 8),
          if (linkState.notifications.isEmpty)
            Card(
              child: ListTile(
                leading: const Icon(Icons.notifications_none, color: Colors.grey),
                title: const Text('No dApp requests yet'),
                subtitle: const Text('Pair a dApp from Wallet Connect and its requests will appear here.'),
              ),
            )
          else
            ...linkState.notifications.map(
              (notification) => Card(
                child: ListTile(
                  leading: Icon(
                    notification.status == LinkNotificationStatus.pending
                        ? Icons.notifications_active
                        : notification.status == LinkNotificationStatus.approved
                            ? Icons.check_circle
                            : Icons.cancel,
                    color: switch (notification.status) {
                      LinkNotificationStatus.pending => Colors.orangeAccent,
                      LinkNotificationStatus.approved => Colors.blueAccent,
                      LinkNotificationStatus.rejected => Colors.redAccent,
                      LinkNotificationStatus.submitted => Colors.greenAccent,
                    },
                  ),
                  title: Text(notification.title, style: const TextStyle(fontSize: 14)),
                  subtitle: Text(
                    notification.status == LinkNotificationStatus.submitted && notification.blockHeight != null
                        ? 'Finalized in block ${notification.blockHeight}. Tap the icon to verify in the explorer.'
                        : '${notification.dappName} - ${notification.receivedAt.toLocal().toString().substring(0, 19)}',
                    style: const TextStyle(fontSize: 12),
                  ),
                  trailing: notification.status == LinkNotificationStatus.pending
                      ? Chip(
                          label: const Text('pending', style: TextStyle(fontSize: 10)),
                          visualDensity: VisualDensity.compact,
                        )
                      : notification.status == LinkNotificationStatus.submitted && notification.explorerUrl != null
                          ? IconButton(
                              tooltip: 'Open in explorer',
                              icon: const Icon(Icons.open_in_new, size: 18),
                              onPressed: () => launchUrl(
                                Uri.parse(notification.explorerUrl!),
                                mode: LaunchMode.externalApplication,
                              ),
                            )
                          : Text(
                              notification.status.name,
                              style: const TextStyle(fontSize: 11, color: Colors.grey),
                            ),
                ),
              ),
            ),
          const SizedBox(height: 16),
          Text(
            'Recent Activity',
            style: Theme.of(context).textTheme.titleMedium,
          ),
          const SizedBox(height: 8),
          if (activity.entries.isEmpty)
            Card(
              child: ListTile(
                leading: const Icon(Icons.history, color: Colors.grey),
                title: const Text('No activity yet'),
                subtitle: const Text('Signing and submission events will appear here.'),
              ),
            )
          else
            ...activity.entries.map((entry) => Card(
                  child: ListTile(
                    leading: const Icon(Icons.flash_on, color: Colors.blue),
                    title: Text(entry.method, style: const TextStyle(fontSize: 14)),
                    subtitle: Text(
                      '${entry.origin} - ${entry.requestedAt.substring(0, 19)}',
                      style: const TextStyle(fontSize: 12),
                    ),
                  ),
                )),
        ],
      ),
    );
  }
}
