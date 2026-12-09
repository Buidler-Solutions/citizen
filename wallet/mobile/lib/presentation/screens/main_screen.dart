import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../data/models/network_config.dart';
import '../../providers/network_provider.dart';
import '../../providers/walletconnect_provider.dart';
import '../widgets/wc_request_dialog.dart';

const _background = Color(0xFF2A2C35);

class MainScreen extends ConsumerStatefulWidget {
  const MainScreen({super.key});

  @override
  ConsumerState<MainScreen> createState() => _MainScreenState();
}

class _MainScreenState extends ConsumerState<MainScreen> {
  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      final networkState = ref.read(networkProvider);
      if (networkState.selectedNetwork == NetworkId.mainnet &&
          networkState.liveness.isEmpty) {
        ref.read(networkProvider.notifier).checkLiveness();
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    ref.listen(walletConnectProvider, (previous, next) {
      if (next.pendingProposal != null || next.pendingRequest != null) {
        WCRequestDialog.show(context);
      }
    });

    return Scaffold(
      backgroundColor: _background,
      body: SafeArea(
        child: Center(
          child: Padding(
            padding: const EdgeInsets.fromLTRB(32, 0, 32, 180),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: const [
                FittedBox(
                  fit: BoxFit.scaleDown,
                  child: Text(
                    'Citizen Ecosystem',
                    textAlign: TextAlign.center,
                    maxLines: 1,
                    style: TextStyle(
                      color: Colors.white,
                      fontSize: 36,
                      fontWeight: FontWeight.w300,
                      letterSpacing: -0.5,
                    ),
                  ),
                ),
                SizedBox(height: 56),
                Text(
                  'Welcome frontpage\nof the app',
                  textAlign: TextAlign.center,
                  style: TextStyle(
                    color: Colors.white,
                    fontSize: 31,
                    height: 1.15,
                    fontWeight: FontWeight.w400,
                    letterSpacing: -0.5,
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
