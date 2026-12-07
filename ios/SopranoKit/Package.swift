// swift-tools-version: 6.0
// SopranoKit: the iOS app's wire protocol, API client, live connection and the Markdown, diff and
// color parsing its views draw from. Foundation only, so `swift test` runs it on the Mac.

import PackageDescription

let package = Package(
    name: "SopranoKit",
    platforms: [.iOS(.v18), .macOS(.v15)],
    products: [
        .library(name: "SopranoKit", targets: ["SopranoKit"]),
    ],
    targets: [
        .target(name: "SopranoKit"),
        .testTarget(
            name: "SopranoKitTests",
            dependencies: ["SopranoKit"],
            resources: [.copy("Fixtures")]
        ),
    ]
)
