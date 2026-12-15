// PTP datasets the Mac reads from the board (2026-11-17).  Layouts mirror
// src/kernel/mtp_proto.rs: ObjectInfo is 52 fixed bytes then four strings;
// a string is a u8 count of UTF-16 units including the NUL (0 = empty).
import Foundation

public struct ObjectInfo: Equatable, Sendable {
    public var storageID: UInt32
    /// CompressedSize: the exact byte length the board will serve.
    public var size: UInt32
    public var name: String
    public var modified: Date?

    public init(storageID: UInt32, size: UInt32, name: String, modified: Date?) {
        self.storageID = storageID
        self.size = size
        self.name = name
        self.modified = modified
    }
}

private let objectInfoFixedLength = 52

public func parseObjectInfo(_ payload: Data) throws(MTPError) -> ObjectInfo {
    guard payload.count >= objectInfoFixedLength else { throw .short }
    var at = objectInfoFixedLength
    let name = try parseMTPString(payload, at: &at)
    _ = try parseMTPString(payload, at: &at) // capture date
    let modified = try parseMTPString(payload, at: &at)
    return ObjectInfo(storageID: payload.le32(at: 0), size: payload.le32(at: 8),
                      name: name, modified: parseMTPDate(modified))
}

public func parseU32Array(_ payload: Data) throws(MTPError) -> [UInt32] {
    guard payload.count >= 4 else { throw .short }
    let n = Int(payload.le32(at: 0))
    guard n <= (payload.count - 4) / 4 else { throw .short }
    return (0..<n).map { payload.le32(at: 4 + 4 * $0) }
}

public func parseMTPString(_ d: Data, at: inout Int) throws(MTPError) -> String {
    guard at < d.count else { throw .short }
    let count = Int(d[d.startIndex + at])
    at += 1
    if count == 0 { return "" }
    guard at + 2 * count <= d.count else { throw .badString }
    var units: [UInt16] = []
    units.reserveCapacity(count)
    for i in 0..<count { units.append(d.le16(at: at + 2 * i)) }
    at += 2 * count
    guard units.last == 0 else { throw .badString }
    units.removeLast()
    return String(decoding: units, as: UTF16.self)
}

/// `YYYYMMDDThhmmss`, UTC (the board never sends a zone or tenths).
public func parseMTPDate(_ s: String) -> Date? {
    let f = DateFormatter()
    f.locale = Locale(identifier: "en_US_POSIX")
    f.timeZone = TimeZone(identifier: "UTC")
    f.dateFormat = "yyyyMMdd'T'HHmmss"
    return f.date(from: String(s.prefix(15)))
}
