// NexusAI Recordings for macOS (2026-11-17): copies the board's exported
// recordings over USB (MTP) and unlocks the AES-256 zips.  Spec
// docs/superpowers/specs/2026-11-17-mac-recordings-app-design.md.
import AppKit
import SwiftUI

@main
struct NexusAIRecordingsApp: App {
    @StateObject private var model = AppModel()

    init() {
        // Also run as a normal app when launched as a bare binary (swift run).
        NSApplication.shared.setActivationPolicy(.regular)
    }

    var body: some Scene {
        Window("NexusAI Recordings", id: "main") {
            MainView(model: model)
                .onAppear { model.start() }
        }
        .windowResizability(.contentMinSize)
    }
}
