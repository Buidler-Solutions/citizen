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
  static const int _encapsulationRandomnessLength = 32;
  static const int _wrapNonceLength = 24;
  static const int _wrappedDekHexLength = 2322;
  // ed25519 (32) + ML-DSA-65 (1952) bytes, hex encoded.
  static const int _hybridPublicKeyHexLength = 3968;
  // "hybrid-ed25519-mldsa65:" + ed25519 (64) + ML-DSA-65 (3309) bytes in hex.
  static const int _hybridSignatureHexLength = 6769;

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

  /// Wraps a 32-byte DEK for a reader using the hybrid
  /// `x25519-mlkem768-hkdfsha256-xchacha20poly1305` construction and returns
  /// the wrapped DEK hex. The caller supplies all randomness.
  Future<String> wrapDek({
    required String dekHex,
    required Uint8List authorX25519Secret,
    required Uint8List readerX25519Public,
    required String readerMlkemPublicKeyHex,
    required String wrapContext,
    required String readerDid,
    required Uint8List encapsulationRandomness,
    required Uint8List wrapNonce,
  }) async {
    if (dekHex.length != _dekLength * 2) {
      throw ArgumentError.value(dekHex.length, 'dekHex', 'expected 64 hex chars');
    }
    if (authorX25519Secret.length != _x25519SecretLength) {
      throw ArgumentError.value(authorX25519Secret.length, 'authorX25519Secret', 'expected 32 raw bytes');
    }
    if (readerX25519Public.length != _x25519PublicLength) {
      throw ArgumentError.value(readerX25519Public.length, 'readerX25519Public', 'expected 32 raw bytes');
    }
    if (readerMlkemPublicKeyHex.length != _mlkem768PublicKeyHexLength) {
      throw ArgumentError.value(
        readerMlkemPublicKeyHex.length,
        'readerMlkemPublicKeyHex',
        'expected $_mlkem768PublicKeyHexLength hex chars',
      );
    }
    if (encapsulationRandomness.length != _encapsulationRandomnessLength) {
      throw ArgumentError.value(
        encapsulationRandomness.length,
        'encapsulationRandomness',
        'expected $_encapsulationRandomnessLength raw bytes',
      );
    }
    if (wrapNonce.length != _wrapNonceLength) {
      throw ArgumentError.value(wrapNonce.length, 'wrapNonce', 'expected $_wrapNonceLength raw bytes');
    }

    final dek = _hexToBytes(dekHex);
    final mlkem = utf8.encode(readerMlkemPublicKeyHex);
    final context = utf8.encode(wrapContext);
    final did = utf8.encode(readerDid);

    final dekPtr = _allocAndWrite(dek);
    final secretPtr = _allocAndWrite(authorX25519Secret);
    final readerPtr = _allocAndWrite(readerX25519Public);
    final mlkemPtr = _allocAndWrite(mlkem);
    final contextPtr = _allocAndWrite(context);
    final didPtr = _allocAndWrite(did);
    final randomnessPtr = _allocAndWrite(encapsulationRandomness);
    final noncePtr = _allocAndWrite(wrapNonce);
    final outPtr = _alloc(_wrappedDekHexLength);
    try {
      final written = _call('pq_wrap', [
        dekPtr,
        secretPtr,
        readerPtr,
        mlkemPtr,
        mlkem.length,
        contextPtr,
        context.length,
        didPtr,
        did.length,
        randomnessPtr,
        noncePtr,
        outPtr,
        _wrappedDekHexLength,
      ]);
      if (written < 0) {
        throw PqWrapException(written, _describe(written));
      }
      if (written != _wrappedDekHexLength) {
        throw PqWrapException(-1, 'unexpected wrapped DEK length $written');
      }
      return ascii.decode(_read(outPtr, written));
    } finally {
      _dealloc(dekPtr, dek.length);
      _dealloc(secretPtr, _x25519SecretLength);
      _dealloc(readerPtr, _x25519PublicLength);
      _dealloc(mlkemPtr, mlkem.length);
      _dealloc(contextPtr, context.length);
      _dealloc(didPtr, did.length);
      _dealloc(randomnessPtr, _encapsulationRandomnessLength);
      _dealloc(noncePtr, _wrapNonceLength);
      _dealloc(outPtr, _wrappedDekHexLength);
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

  /// Returns the hybrid login public key hex (`ed25519 || ML-DSA-65`) for the
  /// two 32-byte seeds that back the wallet identity.
  Future<String> hybridPublicKeyHex({
    required String ed25519SeedHex,
    required String mldsaSeedHex,
  }) async {
    final edSeed = utf8.encode(ed25519SeedHex);
    final mlSeed = utf8.encode(mldsaSeedHex);
    final edPtr = _allocAndWrite(edSeed);
    final mlPtr = _allocAndWrite(mlSeed);
    final outPtr = _alloc(_hybridPublicKeyHexLength);
    try {
      final written = _call('pq_hybrid_public_key', [
        edPtr,
        edSeed.length,
        mlPtr,
        mlSeed.length,
        outPtr,
        _hybridPublicKeyHexLength,
      ]);
      if (written < 0) {
        throw PqWrapException(written, _describe(written));
      }
      if (written != _hybridPublicKeyHexLength) {
        throw PqWrapException(-1, 'unexpected hybrid public key length $written');
      }
      return ascii.decode(_read(outPtr, written));
    } finally {
      _dealloc(edPtr, edSeed.length);
      _dealloc(mlPtr, mlSeed.length);
      _dealloc(outPtr, _hybridPublicKeyHexLength);
    }
  }

  /// Signs [message] with the hybrid login key and returns the
  /// `hybrid-ed25519-mldsa65:` labelled signature the relay verifies.
  Future<String> hybridLoginSignature({
    required String ed25519SeedHex,
    required String mldsaSeedHex,
    required String domain,
    required String message,
  }) async {
    final edSeed = utf8.encode(ed25519SeedHex);
    final mlSeed = utf8.encode(mldsaSeedHex);
    final domainBytes = utf8.encode(domain);
    final messageBytes = utf8.encode(message);
    final edPtr = _allocAndWrite(edSeed);
    final mlPtr = _allocAndWrite(mlSeed);
    final domainPtr = _allocAndWrite(domainBytes);
    final messagePtr = _allocAndWrite(messageBytes);
    final outPtr = _alloc(_hybridSignatureHexLength);
    try {
      final written = _call('pq_hybrid_sign', [
        edPtr,
        edSeed.length,
        mlPtr,
        mlSeed.length,
        domainPtr,
        domainBytes.length,
        messagePtr,
        messageBytes.length,
        outPtr,
        _hybridSignatureHexLength,
      ]);
      if (written < 0) {
        throw PqWrapException(written, _describe(written));
      }
      if (written != _hybridSignatureHexLength) {
        throw PqWrapException(-1, 'unexpected hybrid signature length $written');
      }
      return ascii.decode(_read(outPtr, written));
    } finally {
      _dealloc(edPtr, edSeed.length);
      _dealloc(mlPtr, mlSeed.length);
      _dealloc(domainPtr, domainBytes.length);
      _dealloc(messagePtr, messageBytes.length);
      _dealloc(outPtr, _hybridSignatureHexLength);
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

  static Uint8List _hexToBytes(String hex) {
    final bytes = Uint8List(hex.length ~/ 2);
    for (var index = 0; index < bytes.length; index++) {
      bytes[index] = int.parse(hex.substring(index * 2, index * 2 + 2), radix: 16);
    }
    return bytes;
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
