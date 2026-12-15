import Testing
@testable import NexusMTP

@Test func statusFromBoardState() {
    #expect(nextStatus(hasTransport: false, storageIDs: nil, friendlyName: nil) == .noBoard)
    #expect(nextStatus(hasTransport: false, storageIDs: [mtpStorageID], friendlyName: "NexusAI 5B") == .noBoard)
    #expect(nextStatus(hasTransport: true, storageIDs: [], friendlyName: "NexusAI 5B") == .signInOnBoard)
    #expect(nextStatus(hasTransport: true, storageIDs: nil, friendlyName: nil) == .signInOnBoard)
    #expect(nextStatus(hasTransport: true, storageIDs: [mtpStorageID], friendlyName: "NexusAI 5B") == .connected(name: "NexusAI 5B"))
    #expect(nextStatus(hasTransport: true, storageIDs: [mtpStorageID], friendlyName: nil) == .connected(name: "NexusAI board"))
}

@Test func statusText() {
    #expect(BoardStatus.noBoard.message == "No board connected.")
    #expect(BoardStatus.signInOnBoard.message == "Sign in on the board to see recordings.")
    #expect(BoardStatus.connected(name: "NexusAI 5B").message == "Connected to NexusAI 5B.")
}

@Test func outcomeText() {
    #expect(CopyResult.Outcome.wrongPassphrase.message == "Wrong passphrase.")
    #expect(CopyResult.Outcome.integrityFailed.message == "Integrity check failed — file not saved.")
    #expect(CopyResult.Outcome.disconnected.message == "Board disconnected — file not saved.")
}
