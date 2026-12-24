# App Store listing

Draft text and answers for the iPhone app's App Store Connect record.
Nothing here is submitted yet. The notes for the reviewer are in `README.md`
under "Notes for App Review", and the privacy policy is `PRIVACY.md`.

## Listing text

Apple's limits are in brackets.

**Name** [30]. Apple rejects a name another app already holds, and tells you
when you create the record. Several apps start with "Scribe", so have the
second one ready.

    Scribe
    Scribe Terminal

**Subtitle** [30]

    Your computer's terminals

**Promotional text** [170]

    Watch and steer the terminal sessions running on your Mac or Linux computer. Answer the agent that is waiting on you, from wherever you are.

**Keywords** [100, no space after a comma]

    terminal,remote,shell,console,command line,developer,coding,agent,linux,mac,session,cli,devops

**Description** [4000]

    Scribe puts the terminal sessions of your own computer on your phone.

    Your Mac or Linux computer runs the free, open source Scribe terminal. This app connects to it and shows every window, workspace, tab and pane as the desktop draws them, each with a live picture of what is on screen. Sessions that are waiting on you come first, so a coding agent asking for permission at 11pm does not sit there until morning.

    Open a session and you see the real thing: full colour, scrollback and inline images. Drag to scroll back, pinch to change the text size, long-press to select and copy.

    Take control when you want to type. A row of keys above the keyboard gives you Esc, Tab, the arrows, Ctrl and Alt, and a second sheet has function keys, Ctrl chords and shell symbols. A hardware keyboard types straight in. For longer text there is a compose field with autocorrect and dictation, and a paste with line breaks shows you what it will send first.

    For a session inside a project, one line shows how its GitHub CI runs are doing and what its Beads board holds. Both are read-only.

    Pairing is yours to control. The phone shows six words, your computer shows the same six, and nothing connects until you approve the phone on the computer. After that the two talk directly over an encrypted connection, on your local network or over Tailscale.

    There are no accounts and no sign-in. The app collects nothing, and the developer runs no server it could send anything to.

    No computer to hand? Tap "Demo computer" on the first screen to try every screen on sample sessions built into the app.

    Requires the Scribe desktop app on a Mac or Linux computer. Get it at github.com/sharaf-nassar/scribe.

## App information

| Field | Answer |
| --- | --- |
| Bundle ID | `com.scribeterminal.mobile` |
| Primary category | Developer Tools |
| Secondary category | Utilities |
| Price | Free |
| Age rating | Answer "None" to every content question, which gives 4+ |
| Sign-in required | No |
| Copyright | 2026 Sharaf Nassar |
| Support URL | https://github.com/sharaf-nassar/scribe/issues |
| Marketing URL | https://github.com/sharaf-nassar/scribe |
| Privacy policy URL | https://github.com/sharaf-nassar/scribe/blob/main/apps/mobile/PRIVACY.md |
| App privacy | "Data Not Collected". The app sends data only to the user's own computer, which Apple does not count as collection |
| Licence agreement | Apple's standard one. `LICENSE-APP-STORE-EXCEPTION` was written to allow this and no lawyer has reviewed it |

The privacy policy URL works once `PRIVACY.md` is on `main`.

## Screenshots

Apple requires at least one for an iPhone with Dynamic Island, medium
display, and one for a 13-inch iPad because the app runs on iPad. Those are
1206 x 2622 and 2064 x 2752 pixels in portrait, which are the iPhone 17 Pro
and iPad Air 13-inch simulators already on the Mac. No alpha channel.

Take them on the demo computer so no real terminal content is published:

    xcrun simctl io <simulator> screenshot shot.png

1. The windows screen, with the tab bar and the pane previews.
2. The agent session asking for permission, with the key row up.
3. The shell session after `help` and `ls`.
4. The project line opened to its CI runs.
5. The board.

## Before submitting

Things that can stop a review, most likely first.

1. **Paste can ask twice.** iOS shows its own "Allow Paste" alert when an
   app reads the clipboard from a button. The app then sends one line at
   once, and shows its preview only for text with a line break, so a
   reviewer pasting several lines sees both. It is allowed. Apple's own
   paste button would remove the alert and needs a Mac to build and check.
2. **Encryption.** The app carries its own TLS library and does not use
   Apple's. Apple then wants a French encryption declaration if the app is
   sold in France, and nothing otherwise. Either file the declaration or
   leave France out of the countries at first. `Info.plist` already answers
   that no export documents are needed, and the owner of the developer
   account is responsible for that answer.
3. **Guideline 4.2.7, remote desktop clients.** It asks that client and host
   be on one local network. Scribe is a terminal client and not a screen
   mirror, and it also reaches the computer over Tailscale. If a reviewer
   cites it, the answer is that sessions run only on the user's own computer
   and the app has no accounts, no store and no cloud service.
4. **Privacy manifest.** Apple scans each upload for certain system calls
   and emails "ITMS-91053" when it wants a reason declared. The app's Swift
   uses none of them. The Rust library may, for timers and file times, and
   only an upload will tell. The fix is a `PrivacyInfo.xcprivacy` in
   `ios/Runner`.
5. **The screen recording for the reviewer.** The app blanks itself while
   the screen is recorded, so film the phone and the computer with a second
   camera.
6. **iPad.** The app supports iPad, so the reviewer may use one. Rotation,
   pinch and VoiceOver are still unchecked on a real device.
