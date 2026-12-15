// The one window (2026-11-17): status, file table, Copy to…, passphrase
// sheet, progress, results.  Wording for status and failures comes from
// NexusMTP (BoardStatus.message / Outcome.message) so it is tested.
import AppKit
import NexusMTP
import SwiftUI

struct MainView: View {
    @ObservedObject var model: AppModel
    // Sheet state lives in the model: SwiftUI's @State is a compiler macro
    // whose plugin ships only with Xcode, and this builds with Command Line
    // Tools alone.

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 8) {
                Image(systemName: statusIcon).foregroundStyle(statusColor)
                Text(model.status.message).font(.headline)
                Spacer()
                if model.hasPassphrase {
                    Button("Forget passphrase") { model.clearPassphrase() }
                }
            }
            if let e = model.errorText {
                Text(e).foregroundStyle(.red).font(.callout)
            }

            Table(model.files, selection: $model.selection) {
                TableColumn("Name") { item in
                    Label(item.info.name, systemImage: item.isEncrypted ? "lock.doc" : "doc")
                }
                TableColumn("Size") { item in
                    Text(ByteCountFormatter.string(fromByteCount: Int64(item.info.size), countStyle: .file))
                }
                .width(90)
                TableColumn("Modified") { item in
                    Text(item.info.modified.map { $0.formatted(date: .abbreviated, time: .shortened) } ?? "—")
                }
                .width(170)
            }
            .disabled(model.copying != nil)

            HStack {
                Button("Select All") { model.selection = Set(model.files.map(\.handle)) }
                    .disabled(model.files.isEmpty || model.copying != nil)
                Spacer()
                if let c = model.copying {
                    ProgressView(value: c.fraction) { Text("Copying \(c.name)") }
                        .frame(width: 260)
                    Button("Cancel") { model.cancelCopy() }
                }
                Button("Copy to…") { startCopy() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(model.selection.isEmpty || model.copying != nil)
            }

            if !model.results.isEmpty {
                Divider()
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        ForEach(Array(model.results.enumerated()), id: \.offset) { _, r in
                            HStack(alignment: .top) {
                                Image(systemName: isSaved(r) ? "checkmark.circle.fill" : "xmark.octagon.fill")
                                    .foregroundStyle(isSaved(r) ? .green : .red)
                                VStack(alignment: .leading) {
                                    Text(r.name).bold()
                                    Text(r.outcome.message).font(.caption).textSelection(.enabled)
                                }
                            }
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 160)
            }
        }
        .padding(16)
        .frame(minWidth: 640, minHeight: 420)
        .sheet(isPresented: $model.askPassphrase) { passphraseSheet }
    }

    private var passphraseSheet: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Enter the passphrase shown on the board").font(.headline)
            Text("It unlocks every file in this session. It is kept in memory only and forgotten when the board ends the session or is unplugged.")
                .font(.callout).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            SecureField("xxxxx-xxxxx-xxxxx-xxxxx-xxxxx-xxxxx", text: $model.passphraseText)
                .textFieldStyle(.roundedBorder)
                .onSubmit { submitPassphrase() }
            HStack {
                Spacer()
                Button("Cancel") { model.passphraseText = ""; model.askPassphrase = false }
                    .keyboardShortcut(.cancelAction)
                Button("Continue") { submitPassphrase() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(model.passphraseText.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
        .padding(20)
        .frame(width: 440)
    }

    private func startCopy() {
        if model.needsPassphrase { model.askPassphrase = true } else { chooseFolderAndCopy(passphrase: nil) }
    }

    private func submitPassphrase() {
        let p = model.passphraseText
        model.passphraseText = "" // do not keep it in view state
        model.askPassphrase = false
        chooseFolderAndCopy(passphrase: p)
    }

    private func chooseFolderAndCopy(passphrase: String?) {
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.prompt = "Copy Here"
        panel.message = "Choose where to save the recordings. Unlocked copies are saved only here."
        guard panel.runModal() == .OK, let folder = panel.url else { return }
        model.startCopy(to: folder, passphrase: passphrase)
    }

    private func isSaved(_ r: CopyResult) -> Bool {
        if case .saved = r.outcome { return true }
        return false
    }

    private var statusIcon: String {
        switch model.status {
        case .noBoard: "cable.connector.slash"
        case .signInOnBoard: "person.badge.key"
        case .connected: "checkmark.circle"
        }
    }

    private var statusColor: Color {
        switch model.status {
        case .noBoard: .secondary
        case .signInOnBoard: .orange
        case .connected: .green
        }
    }
}
