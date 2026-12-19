import 'dart:io';

import 'package:code_assets/code_assets.dart';
import 'package:flutter_rust_bridge_hooks/flutter_rust_bridge_hooks.dart';

void main(List<String> args) async {
  await build(args, (input, output) async {
    if (!input.config.buildCodeAssets) return;
    final code = input.config.code;
    final environment = <String, String>{};
    if (code.targetOS == OS.android) {
      final triple = switch (code.targetArchitecture) {
        Architecture.arm64 => 'aarch64-linux-android',
        Architecture.x64 => 'x86_64-linux-android',
        _ => throw UnsupportedError('The probe supports Android arm64 and x64'),
      };
      final compiler = code.cCompiler;
      if (compiler == null) throw StateError('Android NDK compiler is missing');
      final root = compiler.compiler.resolve('.');
      final suffix = Platform.isWindows ? '.cmd' : '';
      final prefix = '$triple${code.android.targetNdkApi}';
      final key = triple.replaceAll('-', '_');
      // native_toolchain_rust 1.0.4 hardcodes API 35. Honor Flutter's actual
      // minimum instead so the Rust library cannot silently require a newer OS.
      environment['CC_$key'] = root
          .resolve('$prefix-clang$suffix')
          .toFilePath();
      environment['CXX_$key'] = root
          .resolve('$prefix-clang++$suffix')
          .toFilePath();
      environment['CARGO_TARGET_${key.toUpperCase()}_LINKER'] =
          environment['CC_$key']!;
    }
    if (code.targetOS == OS.iOS) {
      // Nothing hands cargo the oldest iOS the app runs on, and hooks do not
      // see Xcode's environment. Left alone, Rust builds for its own floor
      // while the C in the TLS library builds for the newest SDK, and the
      // two do not link.
      environment['IPHONEOS_DEPLOYMENT_TARGET'] = '${code.iOS.targetVersion}';
    }
    await FlutterRustBridgeNativeAssetsBuilder(
      cratePath: 'rust',
      extraCargoBuildArgs: const ['--locked', '--jobs', '4'],
      extraCargoEnvironmentVariables: environment,
    ).run(input: input, output: output);
  });
}
