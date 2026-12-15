// One verified copy (2026-11-17).  Anti-goals from the spec drive the shape:
// decrypted bytes only ever go to `<dest>.partial` in the folder the user
// chose, the final name appears only after the AE-2 HMAC verifies, and every
// failure path deletes the partial.  An encrypted zip is never written to
// disk at all — the Mac receives ciphertext and writes plaintext.
import CryptoKit
import Foundation

public struct CopyResult: Equatable, Sendable {
    public enum Outcome: Equatable, Sendable {
        case saved(url: URL, sha256: String)
        case wrongPassphrase
        case integrityFailed
        case disconnected
        case cancelled
        case failed(String)
    }

    public var name: String
    public var outcome: Outcome

    public init(name: String, outcome: Outcome) {
        self.name = name
        self.outcome = outcome
    }
}

/// 1 MiB: a pulled cable loses at most one chunk and progress stays exact.
public let defaultChunkSize: UInt32 = 1_048_576
/// Enough for the AE-2 header with any name the board can send (<= 254
/// UTF-16 units, so <= 762 UTF-8 bytes), read once before streaming.
private let headProbe = 4096

private enum CopyFailure: Error {
    case mtp(MTPError)
    case ae2(AE2Error)
    case io(String)
    case short
    case cancelled
}

/// Response codes the board gives once its export session has ended under a
/// running copy (StoreRemoved: the handle is gone, mtp_proto.rs `meta`) —
/// that is a disconnect for the user, not a refusal (final review I3).
private let sessionGoneCodes: Set<UInt16> = [0x2003, 0x2008, 0x2009]

public func copyObject(session: MTPSession, handle: UInt32, info: ObjectInfo, to folder: URL,
                       passphrase: String?, chunkSize: UInt32 = defaultChunkSize,
                       progress: @Sendable (UInt64) -> Void,
                       partial report: @Sendable (URL?) -> Void = { _ in }) async -> CopyResult {
    let total = Int(info.size)
    var partial: URL?
    func fail(_ o: CopyResult.Outcome) -> CopyResult {
        if let p = partial {
            try? FileManager.default.removeItem(at: p)
            report(nil)
        }
        return CopyResult(name: info.name, outcome: o)
    }
    // The board caps ObjectInfo's u32 size at u32::MAX for plain exports
    // over 4 GiB; copying that many bytes would save a truncated file and
    // call it done (final review I4).  GetPartialObject offsets are u32 too.
    guard info.size != UInt32.max else { return fail(.failed("Too large for this app (over 4 GiB).")) }
    do {
        let headLength = min(total, headProbe)
        let head = try await read(session, handle, 0, UInt32(headLength))

        var layout: AE2Layout?
        do {
            layout = try parseAE2Header(head, totalLength: total)
        } catch .notAE2 {
            // Only a file that is plainly not a zip is a plain-mode export.
            // Anything zip-shaped that is not the board's exact AE-2 form is
            // rejected, never copied through (final review I5).
            let zipSignature = head.count >= 4 && head.le32(at: 0) == 0x0403_4B50
            if zipSignature || info.name.lowercased().hasSuffix(".zip") { return fail(.integrityFailed) }
            layout = nil
        } catch {
            return fail(.integrityFailed)
        }

        var decryptor: AE2Decryptor?
        if let l = layout {
            guard let pass = passphrase else { return fail(.wrongPassphrase) }
            let salt = head.subdata(in: l.dataOffset - ae2SaltLength - ae2VerifierLength ..< l.dataOffset - ae2VerifierLength)
            let verifier = head.subdata(in: l.dataOffset - ae2VerifierLength ..< l.dataOffset)
            decryptor = try AE2Decryptor(passphrase: normalizePassphrase(pass), salt: salt, verifier: verifier)
        }

        let finalName = safeFileName(layout?.name ?? info.name)
        let dest = uniqueDestination(folder: folder, name: finalName)
        let tmp = dest.appendingPathExtension("partial")
        guard FileManager.default.createFile(atPath: tmp.path, contents: nil) else {
            return fail(.failed("Cannot write to \(folder.path)."))
        }
        partial = tmp
        report(tmp)
        let out = try FileHandle(forWritingTo: tmp)
        defer { try? out.close() }

        var hasher = SHA256()
        // Absolute byte ranges inside the object.
        let cipher = layout.map { $0.dataOffset ..< $0.dataOffset + $0.cipherLength } ?? 0 ..< total
        let tagRange = layout.map { $0.dataOffset + $0.cipherLength ..< $0.dataOffset + $0.cipherLength + ae2TagLength }
        var tag = Data()
        let trailerRange = layout.map { $0.dataOffset + $0.cipherLength + ae2TagLength ..< total }
        var trailer = Data()

        func consume(_ chunk: Data, at offset: Int) throws {
            let range = offset ..< offset + chunk.count
            let c = range.clamped(to: cipher)
            if !c.isEmpty {
                let slice = chunk.subdata(in: c.lowerBound - offset ..< c.upperBound - offset)
                let plain = decryptor?.update(slice) ?? slice
                hasher.update(data: plain)
                try out.write(contentsOf: plain)
            }
            if let t = tagRange {
                let tr = range.clamped(to: t)
                if !tr.isEmpty { tag.append(chunk.subdata(in: tr.lowerBound - offset ..< tr.upperBound - offset)) }
            }
            if let t = trailerRange {
                let tr = range.clamped(to: t)
                if !tr.isEmpty { trailer.append(chunk.subdata(in: tr.lowerBound - offset ..< tr.upperBound - offset)) }
            }
        }

        try consume(head, at: 0)
        var offset = head.count
        progress(UInt64(offset))
        while offset < total {
            if Task.isCancelled { throw CopyFailure.cancelled }
            let want = UInt32(min(Int(chunkSize), total - offset))
            let chunk = try await read(session, handle, UInt32(offset), want)
            try consume(chunk, at: offset)
            offset += chunk.count
            progress(UInt64(offset))
        }

        if let d = decryptor { try d.finish(tag: tag) }
        if let l = layout { try verifyAE2Trailer(trailer, layout: l) }
        if Task.isCancelled { throw CopyFailure.cancelled }
        try out.synchronize()
        try out.close()
        // The destination may have appeared during a long copy: re-pick.
        let target = FileManager.default.fileExists(atPath: dest.path)
            ? uniqueDestination(folder: folder, name: finalName) : dest
        try FileManager.default.moveItem(at: tmp, to: target)
        partial = nil
        report(nil)
        let hex = hasher.finalize().map { String(format: "%02x", $0) }.joined()
        return CopyResult(name: info.name, outcome: .saved(url: target, sha256: hex))
    } catch let e as CopyFailure {
        switch e {
        case .mtp(.transport), .mtp(.sessionEnded): return fail(.disconnected)
        case .mtp(.response(let code)) where sessionGoneCodes.contains(code): return fail(.disconnected)
        case .mtp(.response(let code)): return fail(.failed(String(format: "The board refused the read (0x%04X).", code)))
        case .mtp: return fail(.disconnected)
        case .ae2(.wrongPassphrase): return fail(.wrongPassphrase)
        case .ae2: return fail(.integrityFailed)
        case .short: return fail(.disconnected)
        case .io(let m): return fail(.failed(m))
        case .cancelled: return fail(.cancelled)
        }
    } catch let e as AE2Error {
        return fail(e == .wrongPassphrase ? .wrongPassphrase : .integrityFailed)
    } catch {
        return fail(.failed(error.localizedDescription))
    }
}

private func read(_ s: MTPSession, _ handle: UInt32, _ offset: UInt32, _ len: UInt32) async throws(CopyFailure) -> Data {
    let d: Data
    do {
        d = try await s.readChunk(handle: handle, offset: offset, maxLength: len)
    } catch {
        throw .mtp(error)
    }
    // A short or empty reply before the end means the board stopped.
    guard d.count == Int(len) else { throw .short }
    return d
}
