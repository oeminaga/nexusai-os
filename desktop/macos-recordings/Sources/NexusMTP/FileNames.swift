// Destination naming (2026-11-17).  Names come from the board, so they are
// untrusted input to the Mac's file system: only the last path component
// survives, `:` (Finder's old separator) becomes `_`, control characters
// are dropped, and leading dots are stripped so nothing lands hidden or as
// `..`.  An existing file is never overwritten.
import Foundation

public func safeFileName(_ s: String) -> String {
    let last = s.split(separator: "/", omittingEmptySubsequences: true).last.map(String.init) ?? ""
    var out = ""
    for ch in last {
        if ch.unicodeScalars.allSatisfy({ CharacterSet.controlCharacters.contains($0) }) { continue }
        out.append(ch == ":" ? "_" : ch)
    }
    while out.hasPrefix(".") { out.removeFirst() }
    out = out.trimmingCharacters(in: .whitespaces)
    return out.isEmpty ? "recording" : out
}

/// `name`, else `base (1).ext`, `base (2).ext`, ...  A candidate is free only
/// if neither it nor its `.partial` exists — the copy writes the partial
/// first, and must never truncate (then delete) a user's own file of that
/// name (final review M2).
public func uniqueDestination(folder: URL, name: String) -> URL {
    let fm = FileManager.default
    func free(_ u: URL) -> Bool {
        !fm.fileExists(atPath: u.path) && !fm.fileExists(atPath: u.appendingPathExtension("partial").path)
    }
    let first = folder.appendingPathComponent(name)
    if free(first) { return first }
    let ns = name as NSString
    let ext = ns.pathExtension
    let base = ext.isEmpty ? name : ns.deletingPathExtension
    var n = 1
    while true {
        let candidate = folder.appendingPathComponent(ext.isEmpty ? "\(base) (\(n))" : "\(base) (\(n)).\(ext)")
        if free(candidate) { return candidate }
        n += 1
    }
}
