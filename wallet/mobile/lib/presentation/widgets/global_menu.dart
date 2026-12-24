import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../providers/security_provider.dart';
import '../../router/app_router.dart';
import '../screens/activity_screen.dart';
import '../screens/compose_screen.dart';
import '../screens/connect_screen.dart';
import '../screens/decrypt_screen.dart';
import '../screens/profile_screen.dart';
import '../screens/security_screen.dart';
import '../screens/vault_screen.dart';
import '../screens/vote_screen.dart';

const menuBackground = Color(0xFF2A2C35);
const _menuCard = Color(0xFF1F212A);
const _menuCircle = Color(0xFF2B2D37);
const _menuButtonFill = Color(0xFFA6A6A6);
const _menuLabel = Color(0xFFF2F2F2);

class GlobalMenuOverlay extends ConsumerStatefulWidget {
  const GlobalMenuOverlay({super.key, required this.child});

  final Widget child;

  @override
  ConsumerState<GlobalMenuOverlay> createState() => _GlobalMenuOverlayState();
}

class _GlobalMenuOverlayState extends ConsumerState<GlobalMenuOverlay>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 320),
  );
  double _dragStartValue = 0;

  @override
  void initState() {
    super.initState();
    rootRouteEvents.addListener(_stackChanged);
  }

  @override
  void dispose() {
    rootRouteEvents.removeListener(_stackChanged);
    _controller.dispose();
    super.dispose();
  }

  void _stackChanged() {
    if (mounted) setState(() {});
  }

  /// The circle button belongs to the main page only: any route stacked on
  /// top of the root navigator (a menu entry, a screen's own push, or a
  /// dialog) hides it, and popping back to the base brings it back.
  bool get _onMainPage =>
      !(rootNavigatorKey.currentState?.canPop() ?? false);

  bool get _sheetOpen => _controller.value > 0.5;

  void _toggle() {
    if (_sheetOpen) {
      _controller.animateBack(0, curve: Curves.easeOutCubic);
    } else {
      _controller.animateTo(1, curve: Curves.easeOutCubic);
    }
  }

  void _close() {
    _controller.animateBack(0, curve: Curves.easeOutCubic);
  }

  void _open(Widget screen) {
    _close();
    rootNavigatorKey.currentState?.push(MaterialPageRoute(builder: (_) => screen));
  }

  void _onDragStart(DragStartDetails details) {
    _dragStartValue = _controller.value;
  }

  void _onDragUpdate(DragUpdateDetails details) {
    final travel = MediaQuery.of(context).size.height * 0.94;
    final next = _dragStartValue - details.primaryDelta! / travel;
    _dragStartValue = next;
    _controller.value = next.clamp(0.0, 1.0);
  }

  void _onDragEnd(DragEndDetails details) {
    final velocity = details.primaryVelocity ?? 0;
    if (velocity < -350 || (velocity.abs() <= 350 && _controller.value > 0.6)) {
      _controller.animateTo(1, curve: Curves.easeOutCubic);
    } else {
      _controller.animateBack(0, curve: Curves.easeOutCubic);
    }
  }

  @override
  Widget build(BuildContext context) {
    final security = ref.watch(securityProvider);
    final locked = security.hasPassword && !security.isUnlocked;

    return Stack(
      children: [
        widget.child,
        if (!locked && _onMainPage)
          AnimatedBuilder(
            animation: _controller,
            builder: (context, _) {
              final value = _controller.value;
              return Stack(
                children: [
                  if (value > 0)
                    Positioned.fill(
                      child: IgnorePointer(
                        ignoring: value == 0,
                        child: GestureDetector(
                          onTap: _close,
                          child: Container(
                            color: Colors.black.withValues(alpha: 0.45 * value),
                          ),
                        ),
                      ),
                    ),
                  if (value > 0)
                    Positioned.fill(
                      child: Align(
                        alignment: Alignment.bottomCenter,
                        child: FractionallySizedBox(
                          heightFactor: 0.94,
                          child: Transform.translate(
                            offset: Offset(0, (1 - value) * MediaQuery.of(context).size.height * 0.94),
                            child: _MenuSheet(
                              onClose: _close,
                              onDragStart: _onDragStart,
                              onDragUpdate: _onDragUpdate,
                              onDragEnd: _onDragEnd,
                              onOpen: _open,
                            ),
                          ),
                        ),
                      ),
                    ),
                  Positioned(
                    left: 0,
                    right: 0,
                    bottom: 36,
                    child: Center(
                      child: Transform.rotate(
                        angle: value * 2 * math.pi,
                        child: _MenuButton(open: value > 0.5, onPressed: _toggle),
                      ),
                    ),
                  ),
                ],
              );
            },
          ),
      ],
    );
  }
}

class _MenuSheet extends StatelessWidget {
  const _MenuSheet({
    required this.onClose,
    required this.onDragStart,
    required this.onDragUpdate,
    required this.onDragEnd,
    required this.onOpen,
  });

  final VoidCallback onClose;
  final GestureDragStartCallback onDragStart;
  final GestureDragUpdateCallback onDragUpdate;
  final GestureDragEndCallback onDragEnd;
  final void Function(Widget screen) onOpen;

  @override
  Widget build(BuildContext context) {
    final entries = <_MenuEntry>[
      _MenuEntry('Profile', Icons.person_outline, () => onOpen(const ProfileScreen())),
      _MenuEntry('Security', Icons.shield_outlined, () => onOpen(const SecurityScreen())),
      _MenuEntry('Vault', Icons.account_balance_wallet_outlined, () => onOpen(const VaultScreen())),
      _MenuEntry('Decrypt', Icons.lock_open_outlined, () => onOpen(const DecryptScreen())),
      _MenuEntry('Compose', Icons.edit_note_outlined, () => onOpen(const ComposeScreen())),
      _MenuEntry('Vote', Icons.how_to_vote_outlined, () => onOpen(const VoteScreen())),
      _MenuEntry('Wallet\nConnect', Icons.link_outlined, () => onOpen(const ConnectScreen())),
      _MenuEntry('Activity', Icons.receipt_long_outlined, () => onOpen(const ActivityScreen())),
    ];

    return Material(
      color: menuBackground,
      borderRadius: const BorderRadius.vertical(top: Radius.circular(28)),
      clipBehavior: Clip.antiAlias,
      child: Column(
        children: [
          GestureDetector(
            behavior: HitTestBehavior.opaque,
            onVerticalDragStart: onDragStart,
            onVerticalDragUpdate: onDragUpdate,
            onVerticalDragEnd: onDragEnd,
            child: Column(
              children: [
                const SizedBox(height: 10),
                Container(
                  height: 4,
                  width: 44,
                  decoration: BoxDecoration(
                    color: Colors.white.withValues(alpha: 0.25),
                    borderRadius: BorderRadius.circular(2),
                  ),
                ),
                Align(
                  alignment: Alignment.centerRight,
                  child: Padding(
                    padding: const EdgeInsets.only(right: 8, top: 2),
                    child: IconButton(
                      onPressed: onClose,
                      icon: const Icon(Icons.close, color: Colors.white, size: 30),
                    ),
                  ),
                ),
              ],
            ),
          ),
          Expanded(
            child: SingleChildScrollView(
              padding: const EdgeInsets.fromLTRB(24, 0, 24, 170),
              child: Column(
                children: [
                  _MenuCard(
                    title: 'Transact',
                    child: GridView(
                      shrinkWrap: true,
                      physics: const NeverScrollableScrollPhysics(),
                      gridDelegate: const SliverGridDelegateWithFixedCrossAxisCount(
                        crossAxisCount: 3,
                        mainAxisSpacing: 14,
                        crossAxisSpacing: 12,
                        mainAxisExtent: 118,
                      ),
                      children: [
                        for (final entry in entries)
                          _MenuGridItem(entry: entry),
                      ],
                    ),
                  ),
                  const SizedBox(height: 16),
                  const _MenuCard(title: 'Ecosystem Explorer', child: SizedBox(height: 96)),
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class _MenuEntry {
  const _MenuEntry(this.label, this.icon, this.onTap);

  final String label;
  final IconData icon;
  final VoidCallback onTap;
}

class _MenuCard extends StatelessWidget {
  const _MenuCard({required this.title, required this.child});

  final String title;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    return Container(
      decoration: BoxDecoration(
        color: _menuCard,
        borderRadius: BorderRadius.circular(24),
      ),
      padding: const EdgeInsets.fromLTRB(20, 18, 20, 18),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(
            title,
            style: const TextStyle(
              color: Colors.white,
              fontSize: 22,
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 14),
          Container(height: 1, color: Colors.white.withValues(alpha: 0.12)),
          const SizedBox(height: 18),
          child,
        ],
      ),
    );
  }
}

class _MenuGridItem extends StatelessWidget {
  const _MenuGridItem({required this.entry});

  final _MenuEntry entry;

  @override
  Widget build(BuildContext context) {
    return InkWell(
      onTap: entry.onTap,
      borderRadius: BorderRadius.circular(16),
      child: Column(
        children: [
          Container(
            height: 64,
            width: 64,
            decoration: const BoxDecoration(
              color: _menuCircle,
              shape: BoxShape.circle,
            ),
            child: Icon(entry.icon, color: _menuLabel, size: 27),
          ),
          const SizedBox(height: 8),
          Text(
            entry.label,
            textAlign: TextAlign.center,
            style: const TextStyle(color: _menuLabel, fontSize: 13.5, height: 1.15),
          ),
        ],
      ),
    );
  }
}

class _MenuButton extends StatelessWidget {
  const _MenuButton({required this.open, required this.onPressed});

  final bool open;
  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) {
    return GestureDetector(
      onTap: onPressed,
      child: Container(
        height: 104,
        width: 104,
        decoration: const BoxDecoration(
          color: _menuButtonFill,
          shape: BoxShape.circle,
        ),
        alignment: Alignment.center,
        child: open
            ? Container(
                height: 72,
                width: 72,
                decoration: const BoxDecoration(
                  color: menuBackground,
                  shape: BoxShape.circle,
                ),
                alignment: Alignment.center,
                child: const Text(
                  'MENU',
                  style: TextStyle(
                    color: _menuLabel,
                    fontSize: 14,
                    fontWeight: FontWeight.w500,
                    letterSpacing: 0.5,
                  ),
                ),
              )
            : const Text(
                'MENU',
                style: TextStyle(
                  color: Color(0xFF1E1E1E),
                  fontSize: 14,
                  fontWeight: FontWeight.w500,
                  letterSpacing: 0.5,
                ),
              ),
      ),
    );
  }
}
