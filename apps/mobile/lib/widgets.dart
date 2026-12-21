import 'package:flutter/material.dart';

import 'src/rust/api/simple.dart';
import 'theme.dart';

enum Tone { attention, ok, quiet, error, live }

Color toneColor(Tone tone) => switch (tone) {
  Tone.attention => Shade.attention,
  Tone.ok => Shade.ok,
  Tone.quiet => Shade.quiet,
  Tone.error => Shade.error,
  Tone.live => Shade.live,
};

/// How a session's agent state reads on the phone, or null for a plain shell.
({String label, Tone tone})? agentState(AgentState? state) => switch (state) {
  AgentState.permissionPrompt => (
    label: 'Needs approval',
    tone: Tone.attention,
  ),
  AgentState.waitingForInput => (
    label: 'Waiting for you',
    tone: Tone.attention,
  ),
  AgentState.error => (label: 'Error', tone: Tone.error),
  AgentState.processing => (label: 'Working', tone: Tone.ok),
  AgentState.waitingForBackground => (
    label: 'Background work',
    tone: Tone.quiet,
  ),
  AgentState.idlePrompt => (label: 'Idle', tone: Tone.quiet),
  _ => null,
};

/// Whether a session is stopped until its user acts.
bool needsYou(AgentState? state) =>
    state == AgentState.permissionPrompt ||
    state == AgentState.waitingForInput ||
    state == AgentState.error;

/// A state as a dot and a word, so colour is never the only signal.
class StateMark extends StatelessWidget {
  const StateMark(
    this.label,
    this.tone, {
    super.key,
    this.pulse = false,
    this.hollow = false,
  });
  final String label;
  final Tone tone;
  final bool pulse;

  /// A ring instead of a dot, for something that has not started.
  final bool hollow;

  @override
  Widget build(BuildContext context) {
    final color = toneColor(tone);
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        StatusDot(color, pulse: pulse, hollow: hollow),
        const SizedBox(width: 6),
        Flexible(
          child: Text(
            label,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: Face.tag.copyWith(color: color),
          ),
        ),
      ],
    );
  }
}

/// A 7 dp state dot. A working one breathes unless motion is reduced.
class StatusDot extends StatefulWidget {
  const StatusDot(
    this.color, {
    super.key,
    this.pulse = false,
    this.hollow = false,
  });
  final Color color;
  final bool pulse;
  final bool hollow;

  @override
  State<StatusDot> createState() => _StatusDotState();
}

class _StatusDotState extends State<StatusDot>
    with SingleTickerProviderStateMixin {
  AnimationController? _breath;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _sync();
  }

  @override
  void didUpdateWidget(StatusDot oldWidget) {
    super.didUpdateWidget(oldWidget);
    _sync();
  }

  void _sync() {
    final animate = widget.pulse && !MediaQuery.disableAnimationsOf(context);
    if (animate && _breath == null) {
      _breath = AnimationController(
        vsync: this,
        duration: const Duration(milliseconds: 1400),
      )..repeat(reverse: true);
    } else if (!animate && _breath != null) {
      _breath!.dispose();
      _breath = null;
    }
  }

  @override
  void dispose() {
    _breath?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final dot = Container(
      width: 7,
      height: 7,
      decoration: BoxDecoration(
        shape: BoxShape.circle,
        color: widget.hollow ? null : widget.color,
        border: widget.hollow
            ? Border.all(color: widget.color, width: 1.5)
            : null,
      ),
    );
    final breath = _breath;
    if (breath == null) return dot;
    return FadeTransition(
      opacity: Tween(
        begin: 1.0,
        end: .35,
      ).animate(CurvedAnimation(parent: breath, curve: Curves.easeInOut)),
      child: dot,
    );
  }
}

/// Whether text is at one of the phone's accessibility sizes. A row's pieces
/// no longer fit side by side there, so rows stack them instead.
bool largeText(BuildContext context) =>
    MediaQuery.textScalerOf(context).scale(10) > 15;

/// A small tracked capital label that opens a group of rows.
class SectionLabel extends StatelessWidget {
  const SectionLabel(this.text, {super.key, this.trailing});
  final String text;
  final Widget? trailing;

  @override
  Widget build(BuildContext context) {
    final label = Semantics(
      header: true,
      child: Text(
        text.toUpperCase(),
        style: Face.section,
        semanticsLabel: text,
      ),
    );
    return Padding(
      padding: const EdgeInsets.fromLTRB(20, 20, 8, 0),
      child: largeText(context)
          // Beside the label while it fits, on a line of its own after.
          ? SizedBox(
              width: double.infinity,
              child: Wrap(
                alignment: WrapAlignment.spaceBetween,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [label, ?trailing],
              ),
            )
          : SizedBox(
              height: 36,
              child: Row(
                children: [
                  Expanded(child: label),
                  ?trailing,
                ],
              ),
            ),
    );
  }
}

/// A flat tappable row ruled by a hairline. Rows never sit in cards. The
/// row reads to a screen reader as one button; [action] stays its own.
class RowTile extends StatelessWidget {
  const RowTile({
    super.key,
    required this.title,
    this.detail,
    this.leading,
    this.trailing,
    this.action,
    this.onTap,
    this.onLongPress,
    this.first = false,
    this.titleLines = 1,
  });
  final String title;

  /// How many lines the title may take before it is cut short.
  final int titleLines;
  final Widget? detail;
  final Widget? leading;
  final Widget? trailing;
  final Widget? action;
  final VoidCallback? onTap;
  final VoidCallback? onLongPress;
  final bool first;

  @override
  Widget build(BuildContext context) =>
      // A bare glyph fits beside text of any size.
      _build(largeText(context) && trailing is! GlyphIcon);

  Widget _build(bool stacked) => DecoratedBox(
    decoration: BoxDecoration(
      border: Border(
        top: first ? const BorderSide(color: Shade.hairline) : BorderSide.none,
        bottom: const BorderSide(color: Shade.hairline),
      ),
    ),
    child: Row(
      children: [
        Expanded(
          child: MergeSemantics(
            child: InkWell(
              onTap: onTap,
              onLongPress: onLongPress,
              child: ConstrainedBox(
                constraints: const BoxConstraints(minHeight: 64),
                child: Padding(
                  padding: EdgeInsets.fromLTRB(
                    20,
                    10,
                    action == null ? 20 : 4,
                    10,
                  ),
                  child: Row(
                    children: [
                      if (leading != null) ...[
                        leading!,
                        const SizedBox(width: 14),
                      ],
                      Expanded(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            Text(
                              title,
                              maxLines: titleLines,
                              overflow: TextOverflow.ellipsis,
                              style: Face.title,
                            ),
                            if (detail != null) ...[
                              const SizedBox(height: 3),
                              detail!,
                            ],
                            if (stacked && trailing != null) ...[
                              const SizedBox(height: 3),
                              trailing!,
                            ],
                          ],
                        ),
                      ),
                      if (!stacked && trailing != null) ...[
                        const SizedBox(width: 12),
                        trailing!,
                      ],
                    ],
                  ),
                ),
              ),
            ),
          ),
        ),
        if (action != null)
          Padding(padding: const EdgeInsets.only(right: 4), child: action),
      ],
    ),
  );
}

/// One line of machine text that keeps its end when it cannot all fit.
class DataText extends StatelessWidget {
  const DataText(this.text, {super.key});
  final String text;

  @override
  Widget build(BuildContext context) => Text(
    text,
    maxLines: 1,
    overflow: TextOverflow.ellipsis,
    style: Face.data,
  );
}

/// An inline notice. It is announced, and says what to do about itself.
class Notice extends StatelessWidget {
  const Notice(
    this.text, {
    super.key,
    this.tone = Tone.error,
    this.action,
    this.onAction,
  });
  final String text;
  final Tone tone;
  final String? action;
  final VoidCallback? onAction;

  @override
  Widget build(BuildContext context) {
    final color = toneColor(tone);
    return Container(
      margin: const EdgeInsets.fromLTRB(16, 8, 16, 8),
      padding: const EdgeInsets.fromLTRB(12, 4, 4, 4),
      constraints: const BoxConstraints(minHeight: 48),
      decoration: BoxDecoration(
        border: Border(left: BorderSide(color: color, width: 2)),
        color: Shade.wash,
      ),
      child: Row(
        children: [
          Expanded(
            child: Padding(
              padding: const EdgeInsets.symmetric(vertical: 8),
              child: Semantics(
                liveRegion: true,
                child: Text(
                  text,
                  style: Face.caption.copyWith(color: Shade.text),
                ),
              ),
            ),
          ),
          if (action != null)
            TextButton(onPressed: onAction, child: Text(action!)),
        ],
      ),
    );
  }
}

/// A 2 dp line that runs while something is in flight, and holds its space
/// when idle so the layout below never jumps.
class Activity extends StatelessWidget {
  const Activity(this.active, {super.key});
  final bool active;

  @override
  Widget build(BuildContext context) => SizedBox(
    height: 2,
    child: active
        ? const LinearProgressIndicator(
            minHeight: 2,
            color: Shade.live,
            backgroundColor: Colors.transparent,
          )
        : const ColoredBox(color: Shade.hairline),
  );
}

/// The frame every sheet shares: a title, an optional explanation, content.
class SheetBody extends StatelessWidget {
  const SheetBody({
    super.key,
    required this.title,
    this.message,
    this.children = const [],
  });
  final String title;
  final String? message;
  final List<Widget> children;

  @override
  Widget build(BuildContext context) => SafeArea(
    child: Padding(
      padding: EdgeInsets.only(bottom: MediaQuery.viewInsetsOf(context).bottom),
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(20, 24, 20, 16),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Semantics(
              header: true,
              child: Text(
                title,
                style: Face.title.copyWith(fontSize: 19, letterSpacing: -0.2),
              ),
            ),
            if (message != null) ...[
              const SizedBox(height: 8),
              Text(message!, style: Face.body),
            ],
            const SizedBox(height: 20),
            ...children,
          ],
        ),
      ),
    ),
  );
}

/// Two actions side by side: the quiet one first, the committing one last.
class SheetActions extends StatelessWidget {
  const SheetActions({
    super.key,
    required this.cancel,
    required this.confirm,
    required this.onConfirm,
    this.confirmKey,
    this.destructive = false,
  });
  final String cancel;
  final String confirm;
  final VoidCallback? onConfirm;
  final Key? confirmKey;
  final bool destructive;

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.only(top: 8),
    child: Row(
      children: [
        Expanded(
          child: OutlinedButton(
            onPressed: () => Navigator.pop(context, false),
            child: Text(cancel),
          ),
        ),
        const SizedBox(width: 12),
        Expanded(
          child: FilledButton(
            key: confirmKey,
            style: destructive
                ? FilledButton.styleFrom(backgroundColor: Shade.error)
                : null,
            onPressed: onConfirm,
            child: Text(confirm),
          ),
        ),
      ],
    ),
  );
}

/// Ask a yes/no question in a sheet. Dismissing it answers no.
Future<bool> confirmSheet(
  BuildContext context, {
  required String title,
  required String message,
  required String confirm,
  String cancel = 'Cancel',
  bool destructive = false,
}) async =>
    await showModalBottomSheet<bool>(
      context: context,
      isScrollControlled: true,
      builder: (context) => SheetBody(
        title: title,
        message: message,
        children: [
          SheetActions(
            cancel: cancel,
            confirm: confirm,
            destructive: destructive,
            onConfirm: () => Navigator.pop(context, true),
          ),
        ],
      ),
    ) ??
    false;

/// A line of a sheet menu.
class MenuRow extends StatelessWidget {
  const MenuRow(
    this.label, {
    super.key,
    this.detail,
    this.onTap,
    this.destructive = false,
  });
  final String label;
  final String? detail;
  final VoidCallback? onTap;
  final bool destructive;

  @override
  Widget build(BuildContext context) => InkWell(
    onTap: onTap,
    child: ConstrainedBox(
      constraints: const BoxConstraints(minHeight: 52),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 20, vertical: 10),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            Text(
              label,
              style: Face.title.copyWith(
                color: onTap == null
                    ? Shade.quiet
                    : destructive
                    ? Shade.error
                    : Shade.text,
              ),
            ),
            if (detail != null) ...[
              const SizedBox(height: 2),
              Text(detail!, style: Face.caption.copyWith(color: Shade.dim)),
            ],
          ],
        ),
      ),
    ),
  );
}

/// Show a short menu of [rows] in a sheet.
Future<void> menuSheet(BuildContext context, List<Widget> rows) =>
    showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      builder: (context) => SafeArea(
        child: SingleChildScrollView(
          padding: const EdgeInsets.symmetric(vertical: 8),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            // Without this a menu is only as wide as its longest row.
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: rows,
          ),
        ),
      ),
    );

/// The two-line header every screen below the first shares.
class ScreenHeader extends StatelessWidget {
  const ScreenHeader({
    super.key,
    required this.title,
    required this.detail,
    required this.onBack,
    this.actions = const [],
  });
  final String title;
  final Widget detail;
  final VoidCallback onBack;
  final List<Widget> actions;

  @override
  Widget build(BuildContext context) => ConstrainedBox(
    // A floor, not a height: large text makes both lines taller.
    constraints: const BoxConstraints(minHeight: 60),
    child: Row(
      children: [
        const SizedBox(width: 4),
        IconButton(
          tooltip: 'Back',
          onPressed: onBack,
          icon: const GlyphIcon(Glyph.back),
        ),
        Expanded(
          child: Column(
            mainAxisAlignment: MainAxisAlignment.center,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Semantics(
                header: true,
                child: Text(
                  title,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: Face.title,
                ),
              ),
              const SizedBox(height: 2),
              detail,
            ],
          ),
        ),
        ...actions,
        const SizedBox(width: 4),
      ],
    ),
  );
}
