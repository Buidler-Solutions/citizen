import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';

import 'package:flutter/material.dart';

import '../presentation/screens/lock_screen.dart';
import '../presentation/screens/main_screen.dart';
import '../providers/security_provider.dart';

final rootNavigatorKey = GlobalKey<NavigatorState>();

/// Pulses on every push, pop, replace, or remove on the root navigator, so
/// widgets above the navigator (the circle menu) can follow the stack without
/// owning navigation.
final rootRouteEvents = ValueNotifier<int>(0);

class _RootStackObserver extends NavigatorObserver {
  void _bump() => rootRouteEvents.value++;

  @override
  void didPush(Route<dynamic> route, Route<dynamic>? previousRoute) => _bump();

  @override
  void didPop(Route<dynamic> route, Route<dynamic>? previousRoute) => _bump();

  @override
  void didReplace({Route<dynamic>? newRoute, Route<dynamic>? oldRoute}) =>
      _bump();

  @override
  void didRemove(Route<dynamic> route, Route<dynamic>? previousRoute) =>
      _bump();
}

final appRouterProvider = Provider<GoRouter>((ref) {
  final securityState = ref.watch(securityProvider);

  return GoRouter(
    navigatorKey: rootNavigatorKey,
    observers: [_RootStackObserver()],
    initialLocation: '/',
    redirect: (context, state) {
      final isLocked = securityState.hasPassword && !securityState.isUnlocked;
      final isOnLock = state.matchedLocation == '/lock';

      if (isLocked && !isOnLock) return '/lock';
      if (!isLocked && isOnLock) return '/';
      return null;
    },
    routes: [
      GoRoute(
        path: '/lock',
        builder: (context, state) => const LockScreen(),
      ),
      GoRoute(
        path: '/',
        builder: (context, state) => const MainScreen(),
      ),
    ],
  );
});
