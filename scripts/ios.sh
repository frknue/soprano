#!/bin/bash
# Soprano for iOS (ios/): project generation, tests, simulator and device builds.
#
#   scripts/ios.sh generate      write ios/Soprano.xcodeproj from ios/project.yml (XcodeGen)
#   scripts/ios.sh test          SopranoKit's tests (swift test, on the Mac)
#   scripts/ios.sh build         simulator build, unsigned for a device check with --device
#   scripts/ios.sh sim           build, then install and launch in the iOS Simulator
#   scripts/ios.sh device        build signed and install on the connected iPhone
#   scripts/ios.sh teams         list the signing teams Xcode knows (for Local.xcconfig)
#
# SOPRANO_SIMULATOR names the simulator (default: the first available iPhone);
# SOPRANO_IOS_DEVICE the iPhone's UDID for `device` (default: the only connected one).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
IOS="$ROOT/ios"
DERIVED="$IOS/build/DerivedData"
PROJECT="$IOS/Soprano.xcodeproj"
TMP="$(mktemp -d)"

cleanup() {
    rm -rf "$TMP"
}
trap cleanup EXIT

die() {
    echo "ios.sh: $*" >&2
    exit 1
}

workspace_version() {
    sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p;}' "$ROOT/Cargo.toml" | head -n 1
}

generate() {
    command -v xcodegen >/dev/null || die "XcodeGen is missing: brew install xcodegen"
    local version
    version="$(workspace_version)"
    [[ -n "$version" ]] || die "no [workspace.package] version in Cargo.toml"
    local build
    build="$(git -C "$ROOT" rev-list --count HEAD 2>/dev/null || echo 1)"
    cat >"$IOS/Config/Version.xcconfig" <<EOF
// Written by scripts/ios.sh from Cargo.toml; do not edit.
MARKETING_VERSION = $version
CURRENT_PROJECT_VERSION = $build
EOF
    xcodegen generate --spec "$IOS/project.yml" --project "$IOS" --quiet
    echo "Generated $PROJECT (version $version, build $build)"
}

simulator_id() {
    local name="${SOPRANO_SIMULATOR:-}"
    xcrun simctl list devices available --json | /usr/bin/python3 -I -c '
import json, sys
name = sys.argv[1]
devices = [d for runtime, ds in json.load(sys.stdin)["devices"].items() if "iOS" in runtime for d in ds]
pick = [d for d in devices if d["name"] == name] if name else [d for d in devices if d["name"].startswith("iPhone")]
if not pick:
    sys.exit("no available simulator" + (f" named {name}" if name else ""))
booted = [d for d in pick if d["state"] == "Booted"]
print((booted or pick)[0]["udid"])
' "$name"
}

build_simulator() {
    generate
    xcodebuild -project "$PROJECT" -scheme Soprano -configuration Debug \
        -destination "generic/platform=iOS Simulator" -derivedDataPath "$DERIVED" \
        -quiet build
    echo "Built $DERIVED/Build/Products/Debug-iphonesimulator/Soprano.app"
}

build_device_unsigned() {
    generate
    xcodebuild -project "$PROJECT" -scheme Soprano -configuration Release \
        -destination "generic/platform=iOS" -derivedDataPath "$DERIVED" \
        CODE_SIGNING_ALLOWED=NO -quiet build
    echo "Built $DERIVED/Build/Products/Release-iphoneos/Soprano.app (unsigned)"
}

bundle_id() {
    /usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "$1/Info.plist"
}

run_simulator() {
    build_simulator
    local udid app
    udid="$(simulator_id)"
    app="$DERIVED/Build/Products/Debug-iphonesimulator/Soprano.app"
    xcrun simctl boot "$udid" 2>/dev/null || true
    open -a Simulator --args -CurrentDeviceUDID "$udid"
    xcrun simctl bootstatus "$udid" -b >/dev/null
    xcrun simctl install "$udid" "$app"
    xcrun simctl launch "$udid" "$(bundle_id "$app")"
    echo "Running in simulator $udid"
}

# The connected iPhone's UDID: what xcodebuild's `id=` destination and devicectl both take.
connected_device() {
    if [[ -n "${SOPRANO_IOS_DEVICE:-}" ]]; then
        echo "$SOPRANO_IOS_DEVICE"
        return
    fi
    xcrun devicectl list devices --json-output "$TMP/devices.json" >/dev/null
    /usr/bin/python3 -I -c '
import json, sys
devices = json.load(open(sys.argv[1]))["result"]["devices"]
# devicectl lists simulators too; "unavailable" is a paired iPhone out of reach.
phones = [d for d in devices
          if d.get("hardwareProperties", {}).get("platform") == "iOS"
          and d.get("hardwareProperties", {}).get("reality") == "physical"
          and d.get("connectionProperties", {}).get("tunnelState") != "unavailable"]
if len(phones) != 1:
    names = ", ".join(d["deviceProperties"]["name"] for d in phones) or "none"
    sys.exit(f"connect exactly one iPhone or set SOPRANO_IOS_DEVICE (found: {names})")
phone = phones[0]
print(phone.get("hardwareProperties", {}).get("udid") or phone["identifier"])
' "$TMP/devices.json"
}

install_device() {
    [[ -f "$IOS/Config/Local.xcconfig" ]] ||
        die "no ios/Config/Local.xcconfig: copy Local.xcconfig.example and set your team (scripts/ios.sh teams)"
    generate
    local device app
    device="$(connected_device)"
    # A free team signs only for registered devices: build for this one and let Xcode register it.
    xcodebuild -project "$PROJECT" -scheme Soprano -configuration Release \
        -destination "id=$device" -derivedDataPath "$DERIVED" \
        -allowProvisioningUpdates -allowProvisioningDeviceRegistration -quiet build
    app="$DERIVED/Build/Products/Release-iphoneos/Soprano.app"
    xcrun devicectl device install app --device "$device" "$app"
    echo "Installed on $device. First launch with a free Apple ID: trust the developer in"
    echo "Settings ▸ General ▸ VPN & Device Management on the iPhone."
}

list_teams() {
    security find-certificate -a -c "Apple Development" -p >"$TMP/all.pem" 2>/dev/null || true
    awk -v dir="$TMP" '/BEGIN CERTIFICATE/ {n++} n {print > (dir "/cert" n ".pem")}' "$TMP/all.pem"
    local cert found=0
    for cert in "$TMP"/cert*.pem; do
        [[ -f "$cert" ]] || continue
        found=1
        openssl x509 -in "$cert" -noout -subject -nameopt multiline |
            awk -F' = ' '/organizationalUnitName/ {team = $2} /commonName/ {name = $2} END {print team "  " name}'
    done
    if [[ "$found" == 0 ]]; then
        echo "No Apple Development certificate yet. Add your Apple ID in Xcode ▸ Settings ▸ Accounts,"
        echo "select its Personal Team and choose Manage Certificates ▸ + ▸ Apple Development."
    fi
}

case "${1:-}" in
    generate) generate ;;
    test) swift test --package-path "$IOS/SopranoKit" ;;
    build)
        if [[ "${2:-}" == "--device" ]]; then build_device_unsigned; else build_simulator; fi
        ;;
    sim) run_simulator ;;
    device) install_device ;;
    teams) list_teams ;;
    *)
        awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"
        exit 2
        ;;
esac
