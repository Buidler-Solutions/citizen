import 'package:flutter_local_notifications/flutter_local_notifications.dart';

/// Local notification catcher for incoming Citizen Link requests.
///
/// Notifications fire while the app process is alive (foreground or
/// recently backgrounded). Delivery while the app is fully stopped would
/// need push messaging, which the relay does not provide yet.
class NotificationService {
  NotificationService._();

  static final NotificationService instance = NotificationService._();

  static const _channelId = 'citizen_link_requests';
  static const _channelName = 'dApp requests';
  static const _channelDescription = 'Signing and decrypt requests from paired dApps';

  final FlutterLocalNotificationsPlugin _plugin = FlutterLocalNotificationsPlugin();
  bool _initialized = false;

  Future<void> initialize() async {
    if (_initialized) return;
    const settings = InitializationSettings(
      android: AndroidInitializationSettings('@mipmap/ic_launcher'),
      iOS: DarwinInitializationSettings(),
    );
    await _plugin.initialize(settings);
    final android = _plugin.resolvePlatformSpecificImplementation<
        AndroidFlutterLocalNotificationsPlugin>();
    await android?.requestNotificationsPermission();
    _initialized = true;
  }

  Future<void> showRequestNotification({
    required String dappName,
    required String title,
    required String body,
    required int notificationId,
  }) async {
    if (!_initialized) {
      await initialize();
    }
    const details = NotificationDetails(
      android: AndroidNotificationDetails(
        _channelId,
        _channelName,
        channelDescription: _channelDescription,
        importance: Importance.high,
        priority: Priority.high,
      ),
      iOS: DarwinNotificationDetails(),
    );
    await _plugin.show(
      notificationId,
      title,
      '$dappName: $body',
      details,
    );
  }

  Future<void> cancelAll() async {
    await _plugin.cancelAll();
  }
}
