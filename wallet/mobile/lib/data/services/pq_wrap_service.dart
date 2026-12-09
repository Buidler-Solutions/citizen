import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter/services.dart' show rootBundle;
import 'package:wasm_run/wasm_run.dart';

/// Raised when the post-quantum WASM module rejects an operation.
class PqWrapException implements Exception {
  PqWrapException(this.code, this.message);

  final int code;
  final String message;

  @override
  String toString() => 'PqWrapException($code): $message';
}

/// Host for the zero-import `citizen-pq-wasm` module.
///
/// The module cannot draw randomness, so every random value is supplied by the
/// caller. Only reader-side key material is passed in: unwrapping a hybrid
/// X25519 + ML-KEM-768 DEK wrap.
class PqWrapService {
  PqWrapService._(this._instance, this._memory);

  final WasmInstance _instance;
  final WasmMemory _memory;

  static const int _dekLength = 32;
  static const int _x25519SecretLength = 32;
  static const int _x25519PublicLength = 32;
  static const int _outputCapacity = 512;
  static const int _mlkem768PublicKeyHexLength = 2368;

  static Future<PqWrapService> load(Uint8List wasmBytes) async {
    await _ensureRuntime();
    final module = await compileWasmModule(wasmBytes);
    final instance = await module.builder().build();
    final memory = instance.getMemory('memory');
    if (memory == null) {
      throw StateError('citizen-pq-wasm has no memory export');
    }
    return PqWrapService._(instance, memory);
  }

  /// Loads the WASM runtime on device. Desktop tests resolve it from the
  /// package tool directory, so this is a no-op there.
  static Future<void> _ensureRuntime() async {
    if (WasmRunLibrary.isReachable()) {
      return;
    }
    await WasmRunLibrary.setUp(
      override: false,
      isFlutter: true,
      loadAsset: rootBundle.load,
    );
  }

  /// Unwraps a `x25519-mlkem768-hkdfsha256-xchacha20poly1305` wrap and returns
  /// the 32-byte DEK as hex.
  Future<String> unwrapDek({
    required String wrappedDekHex,
    required Uint8List readerX25519Secret,
    required String readerMlkemSeedHex,
    required Uint8List authorX25519Public,
    required String wrapContext,
    required String readerDid,
  }) async {
    if (readerX25519Secret.length != _x25519SecretLength) {
      throw ArgumentError.value(
        readerX25519Secret.length,
        'readerX25519Secret',
        'expected 32 raw bytes',
      );
    }
    if (authorX25519Public.length != _x25519PublicLength) {
      throw ArgumentError.value(
        authorX25519Public.length,
        'authorX25519Public',
        'expected 32 raw bytes',
      );
    }

    final wrapped = utf8.encode(wrappedDekHex);
    final seed = utf8.encode(readerMlkemSeedHex);
    final context = utf8.encode(wrapContext);
    final did = utf8.encode(readerDid);

    final wrappedPtr = _allocAndWrite(wrapped);
    final seedPtr = _allocAndWrite(seed);
    final contextPtr = _allocAndWrite(context);
    final didPtr = _allocAndWrite(did);
    final secretPtr = _allocAndWrite(readerX25519Secret);
    final authorPtr = _allocAndWrite(authorX25519Public);
    final outPtr = _alloc(_outputCapacity);
    try {
      final written = _call('pq_unwrap', [
        wrappedPtr,
        wrapped.length,
        secretPtr,
        seedPtr,
        seed.length,
        authorPtr,
        contextPtr,
        context.length,
        didPtr,
        did.length,
        outPtr,
        _outputCapacity,
      ]);
      if (written < 0) {
        throw PqWrapException(written, _describe(written));
      }
      final dekHex = ascii.decode(_read(outPtr, written));
      if (dekHex.length != _dekLength * 2) {
        throw PqWrapException(-1, 'unexpected DEK length ${dekHex.length}');
      }
      return dekHex;
    } finally {
      _dealloc(wrappedPtr, wrapped.length);
      _dealloc(seedPtr, seed.length);
      _dealloc(contextPtr, context.length);
      _dealloc(didPtr, did.length);
      _dealloc(secretPtr, _x25519SecretLength);
      _dealloc(authorPtr, _x25519PublicLength);
      _dealloc(outPtr, _outputCapacity);
    }
  }

  /// Returns the ML-KEM-768 public key hex for a 64-byte hex seed.
  Future<String> mlkemPublicKeyHex(String seedHex) async {
    final seed = utf8.encode(seedHex);
    final seedPtr = _allocAndWrite(seed);
    final outPtr = _alloc(_mlkem768PublicKeyHexLength);
    try {
      final written = _call('pq_mlkem_public_key', [
        seedPtr,
        seed.length,
        outPtr,
        _mlkem768PublicKeyHexLength,
      ]);
      if (written < 0) {
        throw PqWrapException(written, _describe(written));
      }
      if (written != _mlkem768PublicKeyHexLength) {
        throw PqWrapException(-1, 'unexpected ML-KEM public key length $written');
      }
      return ascii.decode(_read(outPtr, written));
    } finally {
      _dealloc(seedPtr, seed.length);
      _dealloc(outPtr, _mlkem768PublicKeyHexLength);
    }
  }

  int _call(String name, List<Object?> args) {
    final function = _instance.getFunction(name);
    if (function == null) {
      throw StateError('citizen-pq-wasm is missing the $name export');
    }
    final results = function.call(args);
    if (results.isEmpty) {
      throw StateError('$name returned no value');
    }
    final result = results.first;
    if (result is int) return result;
    if (result is BigInt) return result.toInt();
    throw StateError('unexpected $name return value: $result');
  }

  int _alloc(int length) {
    final pointer = _call('pq_alloc', [length]);
    if (pointer <= 0) {
      throw PqWrapException(-1, 'allocation of $length bytes failed');
    }
    return pointer;
  }

  void _dealloc(int pointer, int length) {
    final function = _instance.getFunction('pq_dealloc');
    if (function == null) {
      throw StateError('citizen-pq-wasm is missing the pq_dealloc export');
    }
    function.call([pointer, length]);
  }

  int _allocAndWrite(List<int> bytes) {
    final pointer = _alloc(bytes.length);
    _memory.view.setRange(pointer, pointer + bytes.length, bytes);
    return pointer;
  }

  Uint8List _read(int pointer, int length) =>
      Uint8List.fromList(_memory.view.sublist(pointer, pointer + length));

  String _describe(int code) => switch (code) {
        -1 => 'invalid input',
        -2 => 'wrap failed',
        -3 => 'unwrap failed',
        -4 => 'output buffer too small',
        _ => 'unknown error',
      };
}
