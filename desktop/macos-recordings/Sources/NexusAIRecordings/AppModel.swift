// Window state (2026-11-17).  Owns the one MTP session for the plugged-in
// board.  The passphrase is held here only, in memory: it is dropped when
// the board ends the session (StoreRemoved), on unplug and on quit, and is
// never written to disk, logs, UserDefaults or the keychain (spec anti-goal).
// Swift Strings cannot be zeroised in place, so "cleared" means released.
import AppKit
import Combine
import Foundation
import NexusMTP

struct Item: Identifiable, Hashable {
    let handle: UInt32
    let info: ObjectInfo
    var id: UInt32 { handle }
    var isEncrypted: Bool { info.name.lowercased().hasSuffix(".zip") }

    static func == (a: Item, b: Item) -> Bool { a.handle == b.handle && a.info == b.info }
    func hash(into h: inout Hasher) { h.combine(handle) }
}

@MainActor
final class AppModel: ObservableObject {
    @Published private(set) var status: BoardStatus = .noBoard
    @Published private(set) var files: [Item] = []
    @Published var selection: Set<UInt32> = []
    @Published private(set) var results: [CopyResult] = []
    @Published private(set) var copying: (name: String, fraction: Double)?
    @Published private(set) var errorText: String?
    /// Passphrase sheet: shown, and its field (cleared as soon as it is used).
    @Published var askPassphrase = false
    @Published var passphraseText = ""

    let watcher = DeviceWatcher()
    private var session: MTPSession?
    private var passphrase: String?
    private var eventTask: Task<Void, Never>?
    private var pollTask: Task<Void, Never>?
    private var copyTask: Task<Void, Never>?
    /// The `.partial` being written right now, so quitting can delete it:
    /// it holds decrypted, not-yet-verified bytes (final review I2).
    private let activePartial = PartialBox()
    private var bag: Set<AnyCancellable> = []

    init() {
        watcher.$transport
            .receive(on: RunLoop.main)
            .sink { [weak self] t in self?.transportChanged(t) }
            .store(in: &bag)
        watcher.$lastError
            .receive(on: RunLoop.main)
            .sink { [weak self] e in if let e { self?.errorText = "Could not open the board (\(e)). Close Image Capture and plug it in again." } }
            .store(in: &bag)
        NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.copyTask?.cancel()
                self?.activePartial.removeNow()
                self?.clearPassphrase()
            }
        }
    }

    func start() { watcher.start() }

    var hasPassphrase: Bool { passphrase != nil }

    var needsPassphrase: Bool {
        passphrase == nil && files.contains { selection.contains($0.handle) && $0.isEncrypted }
    }

    func clearPassphrase() {
        passphrase = nil
        passphraseText = ""
    }

    func refresh() async {
        guard let s = session else { return }
        do {
            let ids = try await s.storageIDs()
            let name = try? await s.friendlyName()
            let st = nextStatus(hasTransport: true, storageIDs: ids, friendlyName: name)
            if st != status, case .connected = status { clearPassphrase() } // session ended on the board
            status = st
            if case .connected = st {
                files = try await s.objects(storage: mtpStorageID).map { Item(handle: $0.handle, info: $0.info) }
                selection.formIntersection(Set(files.map(\.handle)))
            } else {
                files = []
                selection = []
            }
            errorText = nil
        } catch {
            errorText = "Could not read the board: \(error)"
        }
    }

    func startCopy(to folder: URL, passphrase: String?) {
        guard copyTask == nil else { return }
        copyTask = Task { [weak self] in
            await self?.copySelected(to: folder, passphrase: passphrase)
            self?.copyTask = nil
        }
    }

    /// Stops after the current chunk; the copy deletes its partial file.
    func cancelCopy() { copyTask?.cancel() }

    private func copySelected(to folder: URL, passphrase entered: String?) async {
        guard let s = session, copying == nil else { return }
        if let p = entered, !p.isEmpty { passphrase = p }
        let chosen = files.filter { selection.contains($0.handle) }
        for item in chosen {
            copying = (item.info.name, 0)
            let total = max(Double(item.info.size), 1)
            let r = await copyObject(session: s, handle: item.handle, info: item.info, to: folder,
                                     passphrase: passphrase, progress: { done in
                                         Task { @MainActor [weak self] in
                                             if self?.copying?.name == item.info.name {
                                                 self?.copying = (item.info.name, Double(done) / total)
                                             }
                                         }
                                     }, partial: { [activePartial] url in activePartial.set(url) })
            results.insert(r, at: 0)
            if r.outcome == .wrongPassphrase { passphrase = nil; break }
            if r.outcome == .disconnected || r.outcome == .cancelled { break }
        }
        copying = nil
    }

    // MARK: lifecycle

    private func transportChanged(_ t: USBTransport?) {
        eventTask?.cancel()
        pollTask?.cancel()
        guard let t else {
            session = nil
            files = []
            selection = []
            clearPassphrase()
            status = .noBoard
            return
        }
        let s = MTPSession(transport: t)
        session = s
        status = .signInOnBoard
        Task {
            do { try await s.open() } catch { errorText = "Could not start a session: \(error)"; return }
            await refresh()
        }
        // StoreAdded/StoreRemoved: the board shows storage only after sign-in.
        eventTask = Task { [weak self] in
            while !Task.isCancelled {
                guard let ev = try? await t.nextEvent() else { return }
                if ev.code == 0x4004 || ev.code == 0x4005 {
                    if ev.code == 0x4005 { self?.clearPassphrase() }
                    await self?.refresh()
                }
            }
        }
        // Fallback in case an event is missed: re-check every 3 s while idle.
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 3_000_000_000)
                guard let self, self.copying == nil else { continue }
                await self.refresh()
            }
        }
    }
}

/// Thread-safe holder for the in-flight partial path (set from the copy,
/// read on quit).
final class PartialBox: @unchecked Sendable {
    private let lock = NSLock()
    private var url: URL?

    func set(_ u: URL?) {
        lock.lock()
        url = u
        lock.unlock()
    }

    func removeNow() {
        lock.lock()
        let u = url
        url = nil
        lock.unlock()
        if let u { try? FileManager.default.removeItem(at: u) }
    }
}
