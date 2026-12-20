import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:scribe_mobile/main.dart';
import 'package:scribe_mobile/src/rust/frb_generated.dart';
import 'package:scribe_mobile/storage.dart';
import 'package:scribe_mobile/terminal_view.dart';
import 'package:scribe_mobile/window_map.dart';
import 'package:scribe_mobile/windows_screen.dart';

import 'support.dart';

const _shell = '5c1be000-0000-4000-8000-000000000001';
const _agent = '5c1be000-0000-4000-8000-000000000002';

bool _shows(Widget widget, String text) =>
    widget is SessionViewport && widget.transcript.contains(text);

/// Type [typed] and press return, as the on-screen keyboard would.
Future<void> _enter(WidgetTester tester, String typed) async {
  final text = '${tester.testTextInput.editingState!['text']}$typed';
  tester.testTextInput.updateEditingValue(
    TextEditingValue(
      text: text,
      selection: TextSelection.collapsed(offset: text.length),
    ),
  );
  await tester.testTextInput.receiveAction(TextInputAction.newline);
  await tester.pump();
}

/// The demo computer on a real phone or simulator: the whole app, from the
/// first screen to typing in a session, with no computer and no fixture.
void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    await RustLib.init();
    await settleSimulator();
  });

  testWidgets('the demo computer shows every screen with nothing to reach', (
    tester,
  ) async {
    tester.testTextInput.register();
    addTearDown(tester.testTextInput.unregister);
    await tester.pumpWidget(const ScribeApp());
    await waitFor(tester, key('demo-host'));
    await tapVisible(tester, key('demo-host'));

    // Its one window lists two workspaces and draws the first, panes filled.
    await waitFor(tester, find.byType(WorkspaceEntry));
    expect(find.byType(WorkspaceEntry), findsNWidgets(2));
    // The first screen is still laid out underneath, with its own row.
    expect(find.text('Demo computer').hitTestable(), findsOneWidget);
    await waitFor(
      tester,
      find.byWidgetPredicate(
        (widget) => widget is WorkspaceMap && widget.previews.length >= 2,
      ),
    );

    // The agent is waiting on a person; answering sets it to work.
    await openSession(tester, _agent);
    await waitFor(
      tester,
      find.byWidgetPredicate((widget) => _shows(widget, 'Allow editing')),
    );
    await tapVisible(tester, find.text('Take control'));
    await waitFor(tester, key('you-control'));
    await _enter(tester, '1');
    await waitFor(
      tester,
      find.byWidgetPredicate((widget) => _shows(widget, 'Done.')),
    );
    await releaseControl(tester);
    await tester.tap(find.byTooltip('Back').hitTestable());
    // Long enough for the session's screen to slide away.
    await tester.pump(const Duration(milliseconds: 400));

    // The shell runs what is typed, and fits itself to the phone when asked.
    await openSession(tester, _shell);
    await waitFor(
      tester,
      find.byWidgetPredicate((widget) => _shows(widget, 'demo computer')),
    );
    await tapVisible(tester, find.text('Take control'));
    await waitFor(tester, key('you-control'));
    await _enter(tester, 'ls');
    await waitFor(
      tester,
      find.byWidgetPredicate((widget) => _shows(widget, 'Cargo.toml')),
    );
    await tapVisible(tester, key('session-menu'));
    await waitFor(tester, key('fit-to-phone'));
    await tapVisible(tester, key('fit-to-phone'));
    await waitFor(
      tester,
      find.byWidgetPredicate(
        (widget) => widget is SessionViewport && widget.frame.columns != 80,
      ),
    );
    await releaseControl(tester);
    await waitFor(
      tester,
      find.byWidgetPredicate(
        (widget) => widget is SessionViewport && widget.frame.columns == 80,
      ),
    );
    await backToComputers(tester);
    // The demo was never saved as one of the user's computers.
    final saved = SavedState();
    await saved.load();
    expect(saved.hosts.where((host) => host.address == 'demo'), isEmpty);
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
  });
}
