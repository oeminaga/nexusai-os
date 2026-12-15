// Passphrase entry tolerance (2026-11-17).  The board shows 30 symbols from
// `0123456789abcdefghjkmnpqrstvwxyz` in dash-separated groups of 5
// (src/kernel/usb_export_rules.rs `passphrase_from`).  People retype what a
// screen shows in caps, with spaces, or without the dashes; all of those
// mean the same key, so fold them back to the board's exact form.
import Foundation

public func normalizePassphrase(_ s: String) -> String {
    let symbols = s.lowercased().filter { !$0.isWhitespace && $0 != "-" }
    guard symbols.count == 30 else {
        return s.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }
    var out = ""
    for (i, c) in symbols.enumerated() {
        if i > 0 && i % 5 == 0 { out.append("-") }
        out.append(c)
    }
    return out
}
