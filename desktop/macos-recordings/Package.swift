// swift-tools-version:6.0
// NexusAI Recordings for macOS (2026-11-17). Spec
// docs/superpowers/specs/2026-11-17-mac-recordings-app-design.md.
// NexusMTP is the pure, unit-tested core (MTP codec, AE-2 decryptor, copy
// job); the app target holds only IOUSBHost glue and SwiftUI.
import PackageDescription

let package = Package(
    name: "NexusAIRecordings",
    platforms: [.macOS(.v13)],
    targets: [
        .target(name: "NexusMTP"),
        .executableTarget(
            name: "NexusAIRecordings",
            dependencies: ["NexusMTP"],
            linkerSettings: [.linkedFramework("IOUSBHost"), .linkedFramework("IOKit")]
        ),
        .testTarget(
            name: "NexusMTPTests",
            dependencies: ["NexusMTP"],
            resources: [.copy("Fixtures")]
        ),
    ]
)
