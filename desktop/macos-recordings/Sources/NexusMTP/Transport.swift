// The one seam between the pure core and USB (2026-11-17).  The app's
// IOUSBHost transport and the tests' FakeBoard both implement it, so every
// byte the session and copy job handle is exercised without hardware.
import Foundation

public protocol MTPTransport: Sendable {
    /// Write one whole container on bulk OUT.
    func send(_ data: Data) async throws(MTPError)
    /// Read one whole container from bulk IN (reassembled by its length).
    func receive() async throws(MTPError) -> Data
    /// Wait for the next event on the interrupt pipe.
    func nextEvent() async throws(MTPError) -> Container
}
