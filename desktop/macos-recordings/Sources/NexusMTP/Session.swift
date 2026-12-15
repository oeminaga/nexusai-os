// Read-only MTP session (2026-11-17).  The op codes below are the whole of
// what the Mac ever sends the board: listing and reading, never a write,
// delete, rename or format (spec: the Mac stays read-only even though the
// board refuses those too — defence on both ends).
import Foundation

public let mtpStorageID: UInt32 = 0x0001_0001

enum Op {
    static let getDeviceInfo: UInt16 = 0x1001
    static let openSession: UInt16 = 0x1002
    static let closeSession: UInt16 = 0x1003
    static let getStorageIDs: UInt16 = 0x1004
    static let getObjectHandles: UInt16 = 0x1007
    static let getObjectInfo: UInt16 = 0x1008
    static let getPartialObject: UInt16 = 0x101B
    static let getDevicePropValue: UInt16 = 0x1015
}

private let rcOK: UInt16 = 0x2001
private let rcSessionAlreadyOpen: UInt16 = 0x201E
private let propFriendlyName: UInt32 = 0xD402

public actor MTPSession {
    private let transport: MTPTransport
    private var nextTID: UInt32 = 1
    // Whole-transaction lock.  Actors are re-entrant: without it a refresh's
    // send/receive could land between a copy's data phase and its response,
    // and the IN pipe would stay one container out of step for good
    // (final review I1, 2026-11-17).  FIFO so a copy's chunks are not starved.
    private var busy = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    public init(transport: MTPTransport) {
        self.transport = transport
    }

    public func open() async throws(MTPError) {
        do {
            _ = try await transaction(Op.openSession, [1])
        } catch .response(rcSessionAlreadyOpen) {
            // The board kept our session across an app relaunch; reuse it.
        }
    }

    public func close() async {
        _ = try? await transaction(Op.closeSession, [])
    }

    public func friendlyName() async throws(MTPError) -> String {
        let d = try await transaction(Op.getDevicePropValue, [propFriendlyName])
        var at = 0
        return try parseMTPString(d, at: &at)
    }

    /// Empty until someone signs in on the board.
    public func storageIDs() async throws(MTPError) -> [UInt32] {
        try parseU32Array(try await transaction(Op.getStorageIDs, []))
    }

    public func objects(storage: UInt32) async throws(MTPError) -> [(handle: UInt32, info: ObjectInfo)] {
        let handles = try parseU32Array(
            try await transaction(Op.getObjectHandles, [storage, 0, 0xFFFF_FFFF]))
        var out: [(handle: UInt32, info: ObjectInfo)] = []
        for h in handles {
            out.append((h, try parseObjectInfo(try await transaction(Op.getObjectInfo, [h]))))
        }
        return out
    }

    public func readChunk(handle: UInt32, offset: UInt32, maxLength: UInt32) async throws(MTPError) -> Data {
        try await transaction(Op.getPartialObject, [handle, offset, maxLength])
    }

    private func acquire() async {
        if !busy {
            busy = true
            return
        }
        await withCheckedContinuation { waiters.append($0) }
    }

    private func release() {
        if waiters.isEmpty { busy = false } else { waiters.removeFirst().resume() }
    }

    /// Command, then (optionally) the data phase, then the response.
    private func transaction(_ code: UInt16, _ params: [UInt32]) async throws(MTPError) -> Data {
        await acquire()
        defer { release() }
        let tid = nextTID
        nextTID &+= 1
        try await transport.send(encodeCommand(code: code, transactionID: tid, params: params))
        var payload = Data()
        var c = try await receiveFor(tid)
        if c.type == .data {
            payload = c.payload
            c = try await receiveFor(tid)
        }
        guard c.type == .response else { throw .transport("unexpected container for transaction \(tid)") }
        guard c.code == rcOK else { throw .response(c.code) }
        return payload
    }

    /// Next container of transaction `tid`.  Containers of EARLIER
    /// transactions (a late response after a timeout) are drained, at most a
    /// few, so one hiccup does not desync every later operation.
    private func receiveFor(_ tid: UInt32) async throws(MTPError) -> Container {
        for _ in 0..<8 {
            let c = try parseContainer(try await transport.receive())
            if c.transactionID == tid { return c }
            let stale = c.transactionID < tid && tid &- c.transactionID < 0x1000
            guard stale, c.type != .event else {
                throw .transport("container for transaction \(c.transactionID), expected \(tid)")
            }
        }
        throw .transport("too many stale containers before transaction \(tid)")
    }
}
