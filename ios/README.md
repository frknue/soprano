# Soprano for iPhone

A native SwiftUI app for Soprano's mobile access: the agents in the desktop's sections,
live conversations, approvals and questions, replies, steering, Stop, and new threads. It
talks to the same server as the PWA (`crates/soprano-mobile`, served over `tailscale serve`
HTTPS) with the same API, so the desktop needs no change and both clients work side by side.

- `SopranoKit/` — a Swift package with everything but the screens: the wire format, the
  client and pairing, the live WebSocket connection, the app model, and text helpers
  (Markdown, diffs, durations, CSS colors). Foundation only; its tests run on the Mac.
- `Soprano/` — the SwiftUI app: pairing (QR scanner or pasted link), inbox, thread,
  new thread, settings.
- `project.yml` — the XcodeGen spec. `Soprano.xcodeproj` is generated from it and not in git.
- `Config/` — build settings; your signing team goes in `Local.xcconfig` (not in git).

## Requirements

- Xcode with the iOS SDK and an iOS Simulator runtime (the app targets iOS 18; built
  with Xcode 27).
- [XcodeGen](https://github.com/yonaskolb/XcodeGen): `brew install xcodegen`.
- On the computer: Soprano with **Settings ▸ Mobile** turned on (Tailscale running on both
  the computer and the iPhone).

## Commands

```bash
scripts/ios.sh generate      # write ios/Soprano.xcodeproj from project.yml
scripts/ios.sh test          # SopranoKit's tests (swift test, on the Mac)
scripts/ios.sh build         # simulator build; --device for an unsigned device build
scripts/ios.sh sim           # build, install and launch in the iOS Simulator
scripts/ios.sh device        # build signed and install on the connected iPhone
scripts/ios.sh teams         # list the signing teams Xcode knows
```

`SOPRANO_SIMULATOR` picks the simulator by name (default: the first iPhone);
`SOPRANO_IOS_DEVICE` the iPhone's UDID (`xcrun devicectl list devices`) when several are
reachable. The app's version is
the workspace version from `Cargo.toml`, its build number the commit count.

To work in Xcode, run `scripts/ios.sh generate` and open `ios/Soprano.xcodeproj`; run it
again after adding or removing files.

## Installing on your iPhone without a paid developer account

A free Apple ID is enough. Apple limits what it signs:

- The app stays installed but stops opening after **7 days**; run `scripts/ios.sh device`
  again to re-sign it (pairing and drafts are kept).
- A free team can have three such apps on a device at a time.
- No push notifications (see below).

Once:

1. Xcode ▸ Settings ▸ Accounts: add your Apple ID. Select its Personal Team, choose
   **Manage Certificates**, and add an **Apple Development** certificate.
2. `cp ios/Config/Local.xcconfig.example ios/Config/Local.xcconfig`, then set
   `SOPRANO_DEVELOPMENT_TEAM` to the id `scripts/ios.sh teams` prints and
   `SOPRANO_BUNDLE_ID` to an id of your own (for example `com.<you>.soprano`).
3. On the iPhone: turn on **Settings ▸ Privacy & Security ▸ Developer Mode** (it appears
   after the iPhone was connected to Xcode once) and restart when asked.

Then, with the iPhone connected by cable or on the same network:

```bash
scripts/ios.sh device
```

It builds for that iPhone and lets Xcode register it with your team. If signing still fails
(Xcode reports no provisioning profile), run `scripts/ios.sh generate`, open
`ios/Soprano.xcodeproj`, pick the iPhone as the run destination and run once from Xcode;
`scripts/ios.sh device` works from then on.

On the first launch iOS refuses the app until you trust it: **Settings ▸ General ▸ VPN &
Device Management**, select your Apple ID, **Trust**.

The app is iPhone-only for now; an iPad runs it in iPhone compatibility mode.

## Pairing

In Soprano on the computer, open **Settings ▸ Mobile** and show a pairing code. In the app,
tap **Scan QR code** and point the camera at it, or copy the pairing link and use
**Paste**. Scan inside the app, not with the Camera app: a code pairs once, and the Camera
app would open it in Safari.

The app keeps its session in the keychain. **Settings ▸ Unpair this iPhone** forgets it on
the phone; the computer lists the device until you revoke it there, and a revoked iPhone
returns to the pair screen on its own.

## Testing against the demo server

The PWA's demo server runs the real mobile server with fixture agents and prints a
single-use pairing link:

```bash
cargo run -p soprano-mobile --example pwa_demo
```

- In the simulator, open the link through the app's URL scheme without the system prompt:
  `xcrun simctl launch booted <bundle id> -SopranoOpenURL "soprano://pair?link=<url-encoded link>"`
  (Debug builds only). `soprano://new` and `soprano://thread?id=<pane:tab>` open screens.
- SopranoKit's end-to-end test pairs with it, follows the inbox over the WebSocket, answers
  an approval and replies:
  `SOPRANO_DEMO_PAIR_LINK='<link>' swift test --package-path ios/SopranoKit --filter DemoServer`.
  Every run needs a fresh link.

## Limits

- **No notifications while the app is closed.** Remote push needs a paid Apple Developer
  membership (an APNs key) and a push sender on the computer. The app refreshes when it
  returns to the foreground.
- **No App Store or TestFlight build** for the same reason; every install is signed with
  your own team.
