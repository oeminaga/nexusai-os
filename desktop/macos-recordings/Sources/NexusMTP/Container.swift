// MTP/PTP container codec (2026-11-17, NexusAI Recordings for macOS).
//
// The board side is src/kernel/mtp_proto.rs: every container is a 12-byte
// little-endian header (u32 length, u16 type, u16 code, u32 transaction id)
// followed by u32 params (command/response/event) or an opaque payload
// (data).  This file is the Mac's mirror of that framing and nothing else —
// it never decides what to send, so the read-only rule lives in Session.swift.
import Foundation

public enum ContainerType: UInt16, Sendable {
    case command = 1, data, response, event
}

public struct Container: Equatable, Sendable {
    public var type: ContainerType
    public var code: UInt16
    public var transactionID: UInt32
    public var params: [UInt32]
    public var payload: Data

    public init(type: ContainerType, code: UInt16, transactionID: UInt32,
                params: [UInt32] = [], payload: Data = Data()) {
        self.type = type
        self.code = code
        self.transactionID = transactionID
        self.params = params
        self.payload = payload
    }
}

public enum MTPError: Error, Equatable, Sendable {
    case short
    case badType(UInt16)
    case badString
    /// A non-OK response code from the board (e.g. 0x2009 invalid handle).
    case response(UInt16)
    case transport(String)
    /// The board went away or ended the session (unplug, StoreRemoved).
    case sessionEnded
}

public let containerHeaderLength = 12

public func encodeCommand(code: UInt16, transactionID: UInt32, params: [UInt32]) -> Data {
    var d = Data(capacity: containerHeaderLength + 4 * params.count)
    d.appendLE(UInt32(containerHeaderLength + 4 * params.count))
    d.appendLE(ContainerType.command.rawValue)
    d.appendLE(code)
    d.appendLE(transactionID)
    for p in params { d.appendLE(p) }
    return d
}

/// Parse one whole container.  The declared length must fit in `bytes`
/// (a cut-off read is `.short`, never a silently shortened payload).
public func parseContainer(_ bytes: Data) throws(MTPError) -> Container {
    guard bytes.count >= containerHeaderLength else { throw .short }
    let length = Int(bytes.le32(at: 0))
    guard length >= containerHeaderLength, length <= bytes.count else { throw .short }
    let rawType = bytes.le16(at: 4)
    guard let type = ContainerType(rawValue: rawType) else { throw .badType(rawType) }
    let code = bytes.le16(at: 6)
    let tid = bytes.le32(at: 8)
    let body = bytes.subdata(in: bytes.startIndex + containerHeaderLength ..< bytes.startIndex + length)
    if type == .data {
        return Container(type: type, code: code, transactionID: tid, payload: body)
    }
    let params = stride(from: 0, to: body.count / 4 * 4, by: 4).map { body.le32(at: $0) }
    return Container(type: type, code: code, transactionID: tid, params: params)
}

extension Data {
    mutating func appendLE<T: FixedWidthInteger>(_ v: T) {
        Swift.withUnsafeBytes(of: v.littleEndian) { append(contentsOf: $0) }
    }

    /// Little-endian reads relative to `startIndex` (slices keep their
    /// parent's indices).  Callers bounds-check first.
    func le16(at i: Int) -> UInt16 {
        let b = startIndex + i
        return UInt16(self[b]) | UInt16(self[b + 1]) << 8
    }

    func le32(at i: Int) -> UInt32 {
        let b = startIndex + i
        return UInt32(self[b]) | UInt32(self[b + 1]) << 8
            | UInt32(self[b + 2]) << 16 | UInt32(self[b + 3]) << 24
    }
}
