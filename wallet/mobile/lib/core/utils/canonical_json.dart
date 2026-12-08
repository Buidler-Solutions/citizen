import 'dart:convert';
import 'dart:math' as math;

int _compareUtf8Bytes(String left, String right) {
  final leftBytes = utf8.encode(left);
  final rightBytes = utf8.encode(right);
  final length = math.min(leftBytes.length, rightBytes.length);
  for (var index = 0; index < length; index += 1) {
    if (leftBytes[index] != rightBytes[index]) {
      return leftBytes[index] - rightBytes[index];
    }
  }
  return leftBytes.length - rightBytes.length;
}

dynamic _canonicalizeValue(dynamic value) {
  if (value is List) {
    return value.map(_canonicalizeValue).toList();
  }
  if (value is Map) {
    final entries = value.entries.toList()
      ..sort((a, b) => _compareUtf8Bytes(a.key as String, b.key as String));
    final sorted = <String, dynamic>{};
    for (final entry in entries) {
      sorted[entry.key as String] = _canonicalizeValue(entry.value);
    }
    return sorted;
  }
  return value;
}

String canonicalJson(dynamic value) {
  return jsonEncode(_canonicalizeValue(value));
}
