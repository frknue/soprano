# Soprano for iOS

Native SwiftUI iPhone app talking to `crates/soprano-mobile` over `tailscale serve` HTTPS,
using the same API as the PWA (`crates/soprano-mobile/pwa`).

## Commands

Run from the repository root (requires Xcode with an iOS Simulator runtime and XcodeGen):

```bash
./scripts/ios.sh generate    # regenerate ios/Soprano.xcodeproj from project.yml
./scripts/ios.sh test        # SopranoKit tests (swift test on macOS)
./scripts/ios.sh build       # simulator build (--device for unsigned device build)
./scripts/ios.sh sim         # build, install, and launch in iOS Simulator
./scripts/ios.sh device      # sign and install on connected iPhone
./scripts/ios.sh teams       # list signing teams for Local.xcconfig
```

Override targets with `SOPRANO_SIMULATOR` (device name) or `SOPRANO_IOS_DEVICE` (UDID).

## Structure and conventions

- `SopranoKit/` — Foundation-only Swift package holding the wire format, HTTP/pairing client,
  live WebSocket connection, app model, and rendering helpers; unit-tested on macOS.
- `Soprano/` — SwiftUI views (pairing, inbox, thread, new thread, settings).
- `project.yml` — XcodeGen spec; `Soprano.xcodeproj` is generated and gitignored. Run
  `./scripts/ios.sh generate` after adding or removing files.
- `Config/Local.xcconfig` holds personal signing settings (gitignored; see `ios/README.md`
  for free Apple ID setup). The app version is taken from root `Cargo.toml`.
- **Protocol coupling**: any change to the mobile wire protocol must update
  `crates/soprano-mobile`, the PWA (`crates/soprano-mobile/pwa`), `SopranoKit`, and the
  fixtures in `SopranoKit/Tests`.
