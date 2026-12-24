# Scribe phone app privacy policy

Last updated 22 December 2026.

Scribe for iPhone, iPad and Android shows and controls the terminal sessions
of your own computer, which runs the Scribe desktop app. Sharaf Nassar
develops it, and its source is public at
https://github.com/sharaf-nassar/scribe.

## What the developer collects

Nothing. The app has no accounts, no sign-in, no ads, no analytics and no
crash reporting. It contains no tracking code from anyone else. The
developer runs no server that the app talks to, so nothing you do in the app
reaches the developer.

## What the app keeps on your phone

The app saves two things.

- An identity for this phone, which is a certificate and its private key.
  The app creates it the first time you connect to a computer.
- The computers you added. For each one it keeps the address, the port,
  whether you reach it over Tailscale, the name you gave it and its
  fingerprint.

Both are encrypted. An iPhone or iPad keeps them in the Keychain, readable
only while the device is unlocked, never synced to iCloud and never restored
onto another device. Android seals them with a key from the Android Keystore
in storage that backups skip.

The app does not save terminal content. What you see in a session lives in
memory while the session is open and is gone when you close it.

Deleting the app on Android deletes what it saved. An iPhone keeps Keychain
items after an app is deleted, so the app erases the old identity the first
time it runs after being installed again.

## What the app sends, and where

The app talks to the computers you add and to nothing else, with one
exception on Android described below.

A computer you connect to receives:

- the phone's certificate, which is how the computer recognises it,
- the phone's name. Android gives the name you set for the phone, or its
  model. An iPhone or iPad gives only "iPhone" or "iPad",
- what you type, paste or send into a session.

The computer keeps the phone's name and certificate in its list of approved
devices until you remove the phone there.

The connection is encrypted with TLS and both sides prove who they are. It
runs directly between your phone and your computer, over your local network
or your Tailscale network. If you use Tailscale, that traffic is also subject
to Tailscale's privacy policy. The app never signs in to Tailscale or reads
your Tailscale account.

To list computers near you, the app searches your local network for
computers advertising Scribe. An iPhone asks your permission first.

## The clipboard, the keyboard and the screen

The app reads the clipboard only when you tap Paste. On Android it shows you
what it read and sends it only after you confirm. On an iPhone or iPad, iOS
asks whether to allow the paste, and the app then sends a single line at
once and shows you anything with a line break first. It writes to the
clipboard when you copy text or a link.

Your phone's keyboard and dictation belong to the phone or to the keyboard
app you installed, and their own policies cover what you type and say.

The app hides its content in the app switcher. An iPhone also blanks the app
while the screen is recorded or mirrored, and Android refuses screenshots.

## Updates on Android

The Android app from GitHub Releases asks GitHub whether a newer version
exists each time it starts, and downloads the update from GitHub if you
accept it. GitHub sees your IP address, as it does for any download, under
GitHub's privacy statement. The iPhone and iPad app does not do this. The
App Store updates it.

## The demo computer

The demo computer runs inside the app. It uses no network and saves nothing.

## Children

The app is not aimed at children, and it collects nothing from anyone.

## Changes and contact

Changes to this policy appear in this file, and the repository keeps every
earlier version. For a question or a request, open an issue at
https://github.com/sharaf-nassar/scribe/issues.
