import XCTest
@testable import Mio

/// MIO-63: the health line stops when the settings sheet closes, and a read that answers after that
/// writes nothing. The system daemons themselves need Xcode; this covers the rule around them.
final class MioHealthRefreshTests: XCTestCase {
    @MainActor func testANewerRefreshSupersedesTheOlderOne() async {
        let refresh = MioHealthRefresh()
        let first = refresh.begin()
        let second = refresh.begin()
        XCTAssertFalse(refresh.accepts(first))
        XCTAssertTrue(refresh.accepts(second))
        let value = await refresh.read(token: first) { 1 }
        XCTAssertNil(value, "En ersatt läsning får inte skriva")
    }

    @MainActor func testAClosedSheetNeverStartsTheNextRead() async {
        let refresh = MioHealthRefresh()
        let token = refresh.begin()
        refresh.cancel()
        var started = 0
        let value = await refresh.read(token: token) { started += 1; return 7 }
        XCTAssertNil(value)
        XCTAssertEqual(started, 0, "Ett stängt ark startar ingen ny daemonläsning")
    }

    @MainActor func testCancellationStopsTheChainBeforeTheNextRead() async {
        let refresh = MioHealthRefresh()
        var calls = 0
        let work = Task { @MainActor in
            let token = refresh.begin()
            let first = await refresh.read(token: token) {
                calls += 1
                // Arket stängs medan den första läsningen väntar: uppgiften avbryts inifrån, så nästa
                // läsning ska se avbrottet direkt i stället för att starta ett nytt daemonanrop.
                withUnsafeCurrentTask { $0?.cancel() }
                return 1
            }
            XCTAssertNil(first, "Det avbrutna svaret lämnas inte vidare")
            _ = await refresh.read(token: token) { calls += 1; return 2 }
        }
        await work.value
        XCTAssertEqual(calls, 1, "Avbrottet stoppar kedjan före nästa läsning")
    }
}
