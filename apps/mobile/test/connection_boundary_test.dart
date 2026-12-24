import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';
import 'package:scribe_mobile/src/rust/frb_generated.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async => RustLib.init());

  test(
    'invalid endpoints and cancelled dials fail before network access',
    () async {
      final dial = Dial();
      addTearDown(dial.dispose);
      await expectLater(
        dial.connect(
          options: const ConnectionOptions(
            host: '',
            port: 0,
            tailnet: false,
            deviceName: 'Test phone',
          ),
        ),
        throwsA(
          isA<Failure>().having(
            (error) => error.code,
            'code',
            FailureCode.address,
          ),
        ),
      );
      dial.cancel();
      await expectLater(
        dial.connect(
          options: const ConnectionOptions(
            host: '127.0.0.1',
            port: 1,
            tailnet: true,
            deviceName: 'Test phone',
          ),
        ),
        throwsA(
          isA<Failure>().having(
            (error) => error.code,
            'code',
            FailureCode.closed,
          ),
        ),
      );
    },
  );
}
