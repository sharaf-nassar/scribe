import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/connection.dart';
import 'package:scribe_mobile/device.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';
import 'package:scribe_mobile/src/rust/frb_generated.dart';
import 'package:scribe_mobile/terminal_view.dart';

import 'support.dart';

/// Wait for the link's polling to bring [done] about.
Future<void> _until(bool Function() done, String what) async {
  for (var tries = 0; tries < 200 && !done(); tries++) {
    await Future<void>.delayed(const Duration(milliseconds: 25));
  }
  expect(done(), isTrue, reason: what);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async => RustLib.init());

  // The real connection and the real Rust side, with no computer anywhere:
  // the demo is the app's own client talking to a host inside the app.
  test('the demo computer works with nothing saved and nothing to reach', () async {
    // A phone whose storage refuses, to show the demo asks nothing of it.
    final phone = fakeDevice()
      ..refusal = PlatformException(code: errorStorage)
      ..vpn = false;
    final link = Connection();
    addTearDown(link.dispose);
    await link.load();
    expect(link.storageReady, isFalse);

    await link.connect(demoHost);
    expect(link.error, isNull);
    expect(link.online, isTrue);
    expect(link.host, same(demoHost));
    expect(link.layoutAvailable, isTrue);
    expect(link.windows, hasLength(1));
    expect(link.windows.single.workspaces, hasLength(2));
    expect(link.sessions, hasLength(4));
    // One session waits on a person, which the windows screen lists first.
    expect(
      link.sessions.where(
        (session) => session.state == AgentState.permissionPrompt,
      ),
      hasLength(1),
    );
    // Nothing about the demo is kept, and nothing was searched for or dialled.
    expect(link.saved.hosts, isEmpty);
    expect(link.saved.credential, isNull);
    expect(phone.state, isNull);
    expect(phone.searched, isNull);

    final shell = link.sessions.firstWhere((session) => session.title == 'zsh');
    await link.open(shell);
    await _until(() => link.frame != null, 'the session shows its screen');
    expect(transcriptOf(link.frame!), contains('demo computer'));
    expect(link.controlling, isFalse);

    await link.toggleControl();
    expect(link.controlling, isTrue);
    expect(
      await link.sendText('echo typed on the phone', submit: true),
      isTrue,
    );
    await _until(
      () => transcriptOf(link.frame!).contains('\ntyped on the phone'),
      'the command ran',
    );
    // Fitting the session to the phone reflows it; releasing gives 80 back.
    await link.resize(40, 20);
    await _until(() => link.frame!.columns == 40, 'the session was resized');
    await link.toggleControl();
    expect(link.controlling, isFalse);
    await _until(() => link.frame!.columns == 80, 'the size came back');

    // Leaving and coming back finds the computer as it was left.
    link.leaveHost();
    expect(link.online, isFalse);
    await link.connect(demoHost);
    await link.open(shell);
    await _until(() => link.frame != null, 'the session shows its screen');
    expect(transcriptOf(link.frame!), contains('typed on the phone'));
  });
}
