import Foundation
@testable import NexusMTP

/// A scripted stand-in for the board's MTP responder (src/kernel/mtp_proto.rs):
/// same op codes, response codes, dataset layouts and storage id.
final class FakeBoard: MTPTransport, @unchecked Sendable {
    struct File {
        var name: String
        var bytes: Data
        /// Reported ObjectInfo size, when it differs from `bytes.count`
        /// (the board caps it at u32::MAX for > 4 GiB plain exports).
        var reportedSize: UInt32? = nil
    }

    private let lock = NSLock()
    private var files: [File]
    private var hasStorage: Bool
    private var queue: [Data] = []
    private var partialReads = 0
    /// Drop the link (every later call throws `.sessionEnded`) after this
    /// many GetPartialObject replies.
    var dropAfterChunks: Int?
    private var dropped = false
    private(set) var sentTransactionIDs: [UInt32] = []
    private(set) var sentCodes: [UInt16] = []
    /// Suspend inside send/receive so concurrent transactions can interleave
    /// (the real transport suspends on every USB call).
    var yields = false
    /// After this many GetPartialObject replies the board ends the export
    /// session: storage disappears and every handle answers 0x2009.
    var endSessionAfterChunks: Int?
    /// Called after each GetPartialObject reply (tests cancel from here).
    var onChunk: (@Sendable () -> Void)?
    /// Queue a stale response (previous transaction id) before the next reply.
    var injectStale = false

    init(files: [File], hasStorage: Bool = true) {
        self.files = files
        self.hasStorage = hasStorage
    }

    func send(_ data: Data) async throws(MTPError) {
        if yields { await Task.yield() }
        try sendSync(data)
    }

    func receive() async throws(MTPError) -> Data {
        if yields { await Task.yield(); await Task.yield() }
        return try receiveSync()
    }

    private func sendSync(_ data: Data) throws(MTPError) {
        lock.lock()
        defer { lock.unlock() }
        if dropped { throw .sessionEnded }
        let c = try parseContainer(data)
        sentTransactionIDs.append(c.transactionID)
        sentCodes.append(c.code)
        handle(c)
    }

    private func receiveSync() throws(MTPError) -> Data {
        lock.lock()
        defer { lock.unlock() }
        if dropped || queue.isEmpty { throw .sessionEnded }
        return queue.removeFirst()
    }

    func nextEvent() async throws(MTPError) -> Container { throw .sessionEnded }

    // MARK: responder

    private func reply(_ code: UInt16, _ tid: UInt32, _ params: [UInt32] = []) {
        var d = Data()
        d.appendLE(UInt32(12 + 4 * params.count)); d.appendLE(UInt16(3)); d.appendLE(code); d.appendLE(tid)
        for p in params { d.appendLE(p) }
        queue.append(d)
    }

    private func data(_ code: UInt16, _ tid: UInt32, _ payload: Data) {
        var d = Data()
        d.appendLE(UInt32(12 + payload.count)); d.appendLE(UInt16(2)); d.appendLE(code); d.appendLE(tid)
        d.append(payload)
        queue.append(d)
    }

    private func handle(_ c: Container) {
        let tid = c.transactionID
        if injectStale {
            injectStale = false
            reply(0x2001, tid &- 1)
        }
        let p = { (i: Int) -> UInt32 in i < c.params.count ? c.params[i] : 0 }
        switch c.code {
        case 0x1002:
            reply(0x2001, tid)
        case 0x1003:
            reply(0x2001, tid)
        case 0x1004:
            var w = LE()
            if hasStorage { w.u32(1); w.u32(0x0001_0001) } else { w.u32(0) }
            data(c.code, tid, w.d); reply(0x2001, tid)
        case 0x1007:
            guard hasStorage, p(0) == 0x0001_0001 else { reply(0x2008, tid); return }
            var w = LE()
            w.u32(UInt32(files.count))
            for i in files.indices { w.u32(UInt32(i + 1)) }
            data(c.code, tid, w.d); reply(0x2001, tid)
        case 0x1008:
            let h = Int(p(0))
            guard h >= 1, h <= files.count else { reply(0x2009, tid); return }
            let f = files[h - 1]
            data(c.code, tid, boardObjectInfo(name: f.name, size: f.reportedSize ?? UInt32(f.bytes.count), date: "20251113T022000"))
            reply(0x2001, tid)
        case 0x101B:
            let h = Int(p(0))
            guard h >= 1, h <= files.count else { reply(0x2009, tid); return }
            let f = files[h - 1]
            let off = Int(p(1))
            guard off <= f.bytes.count else { reply(0x201D, tid); return }
            let len = min(Int(p(2)), f.bytes.count - off)
            data(c.code, tid, f.bytes.subdata(in: off ..< off + len))
            reply(0x2001, tid, [UInt32(len)])
            partialReads += 1
            if let n = dropAfterChunks, partialReads >= n { dropped = true; queue.removeAll() }
            if let n = endSessionAfterChunks, partialReads >= n { files = []; hasStorage = false }
            onChunk?()
        case 0x1015:
            guard p(0) == 0xD402 else { reply(0x200A, tid); return }
            var w = LE()
            w.str("NexusAI 5B")
            data(c.code, tid, w.d); reply(0x2001, tid)
        default:
            reply(0x2005, tid)
        }
    }
}
