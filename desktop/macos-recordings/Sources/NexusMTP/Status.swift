// What the window says about the board, and the user-facing copy for each
// outcome (2026-11-17).  Pure so the wording the spec fixes is tested.
import Foundation

public enum BoardStatus: Equatable, Sendable {
    case noBoard
    /// Plugged in, but the board shows no storage until someone signs in on it.
    case signInOnBoard
    case connected(name: String)

    public var message: String {
        switch self {
        case .noBoard: "No board connected."
        case .signInOnBoard: "Sign in on the board to see recordings."
        case .connected(let name): "Connected to \(name)."
        }
    }
}

public func nextStatus(hasTransport: Bool, storageIDs: [UInt32]?, friendlyName: String?) -> BoardStatus {
    guard hasTransport else { return .noBoard }
    guard let ids = storageIDs, ids.contains(mtpStorageID) else { return .signInOnBoard }
    return .connected(name: friendlyName ?? "NexusAI board")
}

extension CopyResult.Outcome {
    public var message: String {
        switch self {
        case .saved(let url, let sha): "Saved \(url.lastPathComponent) — sha256 \(sha)"
        case .wrongPassphrase: "Wrong passphrase."
        case .integrityFailed: "Integrity check failed — file not saved."
        case .disconnected: "Board disconnected — file not saved."
        case .cancelled: "Copy cancelled — file not saved."
        case .failed(let why): why
        }
    }
}
