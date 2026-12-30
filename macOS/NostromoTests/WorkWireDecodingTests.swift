import XCTest
import NostromoKit

// NostromodClient, ServerMsg and the work models are compiled into this test
// target directly (see NotificationDecodeTests.swift) — no host app needed.
// The JSON fixtures are the shapes the Rust round-trip tests in
// `src/ipc/protocol.rs` (`work_wire_tests`) produce.

final class WorkWireDecodingTests: XCTestCase {
    private var client: NostromodClient!

    override func setUp() {
        super.setUp()
        client = NostromodClient(socketPath: "/dev/null")
    }

    private func decode(_ json: String) throws -> ServerMsg {
        let raw = json.data(using: .utf8)!
        let obj = try JSONSerialization.jsonObject(with: raw) as! [String: Any]
        return client.decode(type_: obj["type"] as! String, json: obj, raw: raw)
    }

    // MARK: - Server frames

    func testWorkSourceStatusDecodes() throws {
        let msg = try decode("""
        {"type":"work_source_status","status":{"source":"jira","state":"rate_limited",
         "updated_at":"2026-10-09T14:30:00Z","reason":"slow down","retry_at":"2026-10-09T14:31:00.250Z",
         "count":4,"group_errors":[{"group":"repo","reason":"boom"}]}}
        """)
        guard case .workSourceStatus(let s) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(s.source, .jira)
        XCTAssertEqual(s.state, .rateLimited)
        XCTAssertEqual(s.reason, "slow down")
        XCTAssertNotNil(s.updatedAt)
        XCTAssertNotNil(s.retryAt, "fractional-second dates decode too")
        XCTAssertEqual(s.count, 4)
        XCTAssertEqual(s.groupErrors, [GroupError(group: "repo", reason: "boom")])
        XCTAssertFalse(s.complete, "this frame predates `complete`: unknown must not read as complete")
    }

    func testWorkSourceStatusDecodesCompleteTrue() throws {
        let msg = try decode(#"{"type":"work_source_status","status":{"source":"jira","state":"fresh","count":3,"complete":true}}"#)
        guard case .workSourceStatus(let s) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(s.state, .fresh)
        XCTAssertEqual(s.count, 3)
        XCTAssertTrue(s.complete)
    }

    func testWorkSourceStatusDecodesCompleteFalse() throws {
        // A cut list is still `fresh` (with a reason), but is not known to be whole.
        let msg = try decode("""
        {"type":"work_source_status","status":{"source":"jira","state":"fresh","count":500,
         "reason":"showing the first 500 issues; Jira has more","complete":false}}
        """)
        guard case .workSourceStatus(let s) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(s.state, .fresh)
        XCTAssertEqual(s.reason, "showing the first 500 issues; Jira has more")
        XCTAssertFalse(s.complete)
    }

    func testWorkSourceStatusWithoutCompleteDecodesAsNotComplete() throws {
        // What an older daemon sends: every field except `complete`.
        let msg = try decode("""
        {"type":"work_source_status","status":{"source":"repo_docs","state":"fresh",
         "updated_at":"2026-10-09T14:30:00Z","count":12,"group_errors":[]}}
        """)
        guard case .workSourceStatus(let s) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(s.state, .fresh)
        XCTAssertEqual(s.count, 12)
        XCTAssertFalse(s.complete, "absent means unknown, and unknown is never complete")
    }

    func testWorkSourceStatusWithOnlyRequiredFieldsDecodes() throws {
        let msg = try decode(#"{"type":"work_source_status","status":{"source":"todos","state":"loading"}}"#)
        guard case .workSourceStatus(let s) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(s.state, .loading)
        XCTAssertNil(s.updatedAt)
        XCTAssertEqual(s.count, 0)
        XCTAssertTrue(s.groupErrors.isEmpty)
        XCTAssertFalse(s.complete)
    }

    func testUnknownSourceStateDecodesAsErrorNotAFailure() throws {
        let msg = try decode(#"{"type":"work_source_status","status":{"source":"sentry","state":"from_the_future"}}"#)
        guard case .workSourceStatus(let s) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(s.state, .error)
    }

    func testWorkSnapshotDecodesItemsAndGroup() throws {
        let msg = try decode("""
        {"type":"work_snapshot","source":"repo_docs","group":"nostromo","items":[
          {"id":"jira:CORE-1","source":"jira","kind":"story","title":"Fix the thing","project":"CORE",
           "status":"In Progress","status_category":"in_progress","priority":{"label":"High","rank":2},
           "created_at":"2026-10-09T14:30:00Z","updated_at":"2026-10-09T14:30:00Z","due":"2026-10-12",
           "url":"https://example.invalid/CORE-1","metrics":{"events":3},"linked":["todo:abc"],
           "search_text":"fix the thing",
           "sent":[{"kind":"focus","target_id":"core-1","label":"CORE-1","created_at":"2026-10-09T14:30:00Z"}]}
        ]}
        """)
        guard case .workSnapshot(let source, let group, let items) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(source, .repoDocs)
        XCTAssertEqual(group, "nostromo")
        XCTAssertEqual(items.count, 1)
        let item = items[0]
        XCTAssertEqual(item.id, "jira:CORE-1")
        XCTAssertEqual(item.statusCategory, "in_progress")
        XCTAssertEqual(item.priority, WorkPriority(label: "High", rank: 2))
        XCTAssertEqual(item.due, "2026-10-12")
        XCTAssertEqual(item.metrics, ["events": 3])
        XCTAssertEqual(item.linked, ["todo:abc"])
        XCTAssertEqual(item.sent.first?.targetId, "core-1")
        XCTAssertNil(item.repo)
    }

    func testEmptyWorkSnapshotWithNoGroupDecodes() throws {
        let msg = try decode(#"{"type":"work_snapshot","source":"todos","items":[]}"#)
        guard case .workSnapshot(let source, let group, let items) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(source, .todos)
        XCTAssertNil(group)
        XCTAssertTrue(items.isEmpty)
    }

    func testTeriPicksDecodes() throws {
        let msg = try decode("""
        {"type":"teri_picks","picks":{"generated_at":"2026-10-09T14:30:00Z","generating":false,
         "unavailable_sources":["sentry"],
         "items":[{"item_id":"jira:CORE-1","source":"jira","title":"Fix the thing","reason":"due soon","done_since":false}]}}
        """)
        guard case .teriPicks(let p) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(p.unavailableSources, [.sentry])
        XCTAssertEqual(p.items.first?.reason, "due soon")
        XCTAssertEqual(p.items.first?.doneSince, false)
        XCTAssertNil(p.error)
    }

    func testWorkDetailOkDecodesFieldPairs() throws {
        let msg = try decode("""
        {"type":"work_detail","request_id":"r1","result":{"status":"ok","value":{
          "item_id":"jira:CORE-1","title":"Fix the thing","fields":[["Status","In Progress"]],
          "markdown":"# hi","files":["a.md"],"links":[{"label":"Open","url":"https://example.invalid"}]}}}
        """)
        guard case .workDetail(let id, let result) = msg, case .ok(let d) = result else { return XCTFail("got \(msg)") }
        XCTAssertEqual(id, "r1")
        XCTAssertEqual(d.fields, [WorkDetailField(label: "Status", value: "In Progress")])
        XCTAssertEqual(d.links.first?.label, "Open")
        XCTAssertEqual(d.markdown, "# hi")
    }

    func testWorkDetailErrDecodesCodeAndMessage() throws {
        let msg = try decode("""
        {"type":"work_detail","request_id":"r1","result":{"status":"err","value":{"code":"not_available","message":"not available yet"}}}
        """)
        guard case .workDetail(_, let result) = msg, case .err(let e) = result else { return XCTFail("got \(msg)") }
        XCTAssertEqual(e.code, "not_available")
    }

    func testWorkSendPreviewDecodes() throws {
        let msg = try decode("""
        {"type":"work_send_preview","request_id":"r2","result":{"status":"ok","value":{
          "item_id":"jira:CORE-1","agent":"claude","working_directory":"/tmp/repo","label":"CORE-1","context":"do it"}}}
        """)
        guard case .workSendPreview(let id, let result) = msg, case .ok(let p) = result else { return XCTFail("got \(msg)") }
        XCTAssertEqual(id, "r2")
        XCTAssertEqual(p.workingDirectory, "/tmp/repo")
        XCTAssertTrue(p.existing.isEmpty)
    }

    func testWorkSendPreviewCarriesTheInstructionAndTheReadOnlyContext() throws {
        let msg = try decode("""
        {"type":"work_send_preview","request_id":"r2","result":{"status":"ok","value":{
          "item_id":"jira:CORE-1","agent":"claude","label":"CORE-1","instruction":"Look into this","context":"item text"}}}
        """)
        guard case .workSendPreview(_, let result) = msg, case .ok(let p) = result else { return XCTFail("got \(msg)") }
        XCTAssertEqual(p.instruction, "Look into this")
        XCTAssertEqual(p.context, "item text")
    }

    func testWorkSendPreviewFromADaemonWithoutAnInstructionStillDecodesWithAnEmptyOne() throws {
        let msg = try decode("""
        {"type":"work_send_preview","request_id":"r2","result":{"status":"ok","value":{
          "item_id":"jira:CORE-1","agent":"claude","label":"CORE-1","context":"item text"}}}
        """)
        guard case .workSendPreview(_, let result) = msg, case .ok(let p) = result else { return XCTFail("got \(msg)") }
        XCTAssertEqual(p.instruction, "")
        XCTAssertEqual(p.context, "item text")
    }

    func testWorkSendResultOkAndRefusalDecode() throws {
        let ok = try decode("""
        {"type":"work_send_result","request_id":"r3","result":{"status":"ok","value":{"kind":"seeded","focus_tag":"fred"}}}
        """)
        guard case .workSendResult(_, let okResult) = ok, case .ok(let o) = okResult else { return XCTFail("got \(ok)") }
        XCTAssertEqual(o.kind, "seeded")
        XCTAssertEqual(o.focusTag, "fred")
        XCTAssertNil(o.jobId)

        let refused = try decode("""
        {"type":"work_send_result","request_id":"r3","result":{"status":"err","value":{"code":"requires_secure_connection","message":"x"}}}
        """)
        guard case .workSendResult(_, let errResult) = refused, case .err(let e) = errResult else { return XCTFail("got \(refused)") }
        XCTAssertEqual(e.code, "requires_secure_connection")
    }

    func testWithheldDecodes() throws {
        let msg = try decode(#"{"type":"withheld","topics":["fred","teri","work"],"reason":"requires_secure_connection"}"#)
        guard case .withheld(let topics, let reason) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(topics, ["fred", "teri", "work"])
        XCTAssertEqual(reason, "requires_secure_connection")
    }

    func testUnknownFieldsAreIgnored() throws {
        let msg = try decode("""
        {"type":"work_snapshot","source":"jira","extra":1,"items":[
          {"id":"jira:A-1","source":"jira","kind":"bug","title":"t","brand_new_field":{"x":1}}]}
        """)
        guard case .workSnapshot(_, _, let items) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(items.first?.id, "jira:A-1")
        XCTAssertEqual(items.first?.searchText, "")
    }

    // MARK: - FocusMeta

    func testFocusCreatedWithNewFieldsMapsLabelAndProjectPath() throws {
        let msg = try decode("""
        {"type":"focus_created","meta":{"tag":"cody-core-1","display_name":"Cody","agent_name":"cody",
         "is_built_in":false,"label":"CORE-1","project_path":"/Users/x/admin-portal","select_for_client":"abc"}}
        """)
        guard case .focusCreated(let meta) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(meta.selectForClient, "abc")
        let focus = meta.toFocus()
        XCTAssertEqual(focus.label, "CORE-1")
        XCTAssertEqual(focus.projectPath, "/Users/x/admin-portal")
        XCTAssertEqual(focus.daemonTag, "cody-core-1")
        XCTAssertEqual(focus.sessionTag, "cody-core-1")
    }

    func testFocusCreatedFromAnOlderDaemonStillDecodes() throws {
        let msg = try decode("""
        {"type":"focus_created","meta":{"tag":"cody-x","display_name":"Cody","agent_name":"cody","is_built_in":false}}
        """)
        guard case .focusCreated(let meta) = msg else { return XCTFail("got \(msg)") }
        XCTAssertNil(meta.selectForClient)
        let focus = meta.toFocus()
        XCTAssertNil(focus.label)
        XCTAssertNil(focus.projectPath)
    }

    // MARK: - Client frames

    private func encode(_ m: WorkClientMessage) throws -> [String: Any] {
        let data = try JSONEncoder().encode(m)
        return try JSONSerialization.jsonObject(with: data) as! [String: Any]
    }

    func testClientFramesEncodeTheWireShape() throws {
        let detail = try encode(.detailRequest(requestId: "r1", itemId: "mail:abc"))
        XCTAssertEqual(detail["type"] as? String, "work_detail_request")
        XCTAssertEqual(detail["request_id"] as? String, "r1")
        XCTAssertEqual(detail["item_id"] as? String, "mail:abc")

        let refresh = try encode(.refresh(source: .jira, fred: false))
        XCTAssertEqual(refresh["type"] as? String, "work_refresh")
        XCTAssertEqual(refresh["source"] as? String, "jira")
        XCTAssertEqual(refresh["fred"] as? Bool, false)

        let refreshAll = try encode(.refresh(source: nil, fred: true))
        XCTAssertNil(refreshAll["source"])
        XCTAssertEqual(refreshAll["fred"] as? Bool, true)

        let picks = try encode(.picksRefresh(reason: "manual"))
        XCTAssertEqual(picks["type"] as? String, "picks_refresh")
        XCTAssertEqual(picks["reason"] as? String, "manual")

        let preview = try encode(.sendPreviewRequest(requestId: "r2", itemId: "todo:1"))
        XCTAssertEqual(preview["type"] as? String, "work_send_preview_request")

        let send = try encode(.send(WorkSendRequest(
            requestId: "r3", itemId: "todo:1", destination: "focus", agent: "claude",
            workingDirectory: nil, label: "a", instruction: "b", allowDuplicate: true)))
        XCTAssertEqual(send["type"] as? String, "work_send")
        XCTAssertEqual(send["destination"] as? String, "focus")
        XCTAssertEqual(send["allow_duplicate"] as? Bool, true)
        XCTAssertNil(send["working_directory"])
        XCTAssertEqual(send["instruction"] as? String, "b", "the user's words are the only text sent")
        XCTAssertNil(send["context"], "the item's text is never sent")
        XCTAssertEqual(send["request_id"] as? String, "r3")
        XCTAssertEqual(send["item_id"] as? String, "todo:1")
        XCTAssertEqual(send["label"] as? String, "a")
        XCTAssertEqual(send["agent"] as? String, "claude")

        let seed = try encode(.fredSeed(requestId: "r4", text: "hi"))
        XCTAssertEqual(seed["type"] as? String, "fred_seed")
        XCTAssertEqual(seed["text"] as? String, "hi")
    }

    // MARK: - Fred refresh: which source, and why

    /// The daemon's golden frames (`tests/fixtures/fred/work-refresh-fred-source.json`). The fixture writes
    /// an absent `source` as null; the app omits it: both mean "no work source".
    private func goldenFredRefreshFrames() throws -> [[String: Any]] {
        let root = URL(fileURLWithPath: #filePath)   // …/macOS/NostromoTests/WorkWireDecodingTests.swift
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let data = try Data(contentsOf: root.appendingPathComponent("tests/fixtures/fred/work-refresh-fred-source.json"))
        let frames = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [[String: Any]])
        return frames.map { $0.filter { !($0.value is NSNull) } }
    }

    func testFredRefreshFramesNameTheSourceAndTheReasonLikeTheDaemonsGolden() throws {
        let golden = try goldenFredRefreshFrames()
        XCTAssertEqual(golden.count, 2)

        let opened = try encode(.refresh(source: nil, fred: true, fredSource: .calendar, fredReason: .opened))
        let retry = try encode(.refresh(source: nil, fred: true, fredSource: .mail, fredReason: .retry))

        XCTAssertEqual(NSDictionary(dictionary: opened), NSDictionary(dictionary: golden[0]))
        XCTAssertEqual(NSDictionary(dictionary: retry), NSDictionary(dictionary: golden[1]))
    }

    func testFredRefreshWithoutASourceOrReasonOmitsBothFromTheWire() throws {
        let refresh = try encode(.refresh(source: nil, fred: true))
        XCTAssertEqual(refresh["type"] as? String, "work_refresh")
        XCTAssertEqual(refresh["fred"] as? Bool, true)
        XCTAssertNil(refresh["fred_source"])
        XCTAssertNil(refresh["fred_reason"])
    }

    // MARK: - Fred archive requests

    /// Asserts the frame's whole key set and values, and that the time went out as an integer.
    private func assertFrame<T: Encodable>(_ request: T, is expected: [String: Any], timeKey: String,
                                           file: StaticString = #filePath, line: UInt = #line) throws {
        let data = try JSONEncoder().encode(request)
        let obj = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(NSDictionary(dictionary: obj), NSDictionary(dictionary: expected), file: file, line: line)
        let text = String(decoding: data, as: UTF8.self)
        XCTAssertTrue(text.contains("\"\(timeKey)\":1790000000123"), text, file: file, line: line)
    }

    func testFredArchiveRequestEncodesTheWireShape() throws {
        try assertFrame(
            FredArchiveRequest(requestId: "r1", messageId: "m1", committedAtMs: 1_790_000_000_123,
                               operatorNonce: "n1"),
            is: ["type": "fred_archive", "request_id": "r1", "message_id": "m1",
                 "committed_at_ms": Int64(1_790_000_000_123), "operator_nonce": "n1"],
            timeKey: "committed_at_ms")
    }

    func testFredArchiveRequestWithoutANonceOmitsIt() throws {
        try assertFrame(
            FredArchiveRequest(requestId: "r1", messageId: "m1", committedAtMs: 1_790_000_000_123),
            is: ["type": "fred_archive", "request_id": "r1", "message_id": "m1",
                 "committed_at_ms": Int64(1_790_000_000_123)],
            timeKey: "committed_at_ms")
    }

    func testFredUndoArchiveRequestEncodesTheWireShape() throws {
        try assertFrame(
            FredUndoArchiveRequest(requestId: "r2", messageId: "m1", requestedAtMs: 1_790_000_000_123,
                                   operatorNonce: "n1"),
            is: ["type": "fred_undo_archive", "request_id": "r2", "message_id": "m1",
                 "requested_at_ms": Int64(1_790_000_000_123), "operator_nonce": "n1"],
            timeKey: "requested_at_ms")
    }

    func testFredUndoArchiveRequestWithoutANonceOmitsIt() throws {
        try assertFrame(
            FredUndoArchiveRequest(requestId: "r2", messageId: "m1", requestedAtMs: 1_790_000_000_123),
            is: ["type": "fred_undo_archive", "request_id": "r2", "message_id": "m1",
                 "requested_at_ms": Int64(1_790_000_000_123)],
            timeKey: "requested_at_ms")
    }

    // MARK: - Fred archive result

    private func archiveResult(_ json: String) throws -> FredArchiveResult {
        try JSONDecoder().decode(FredArchiveResult.self, from: Data(json.utf8))
    }

    func testFredArchiveResultSuccessHasNoReason() throws {
        let result = try archiveResult("""
        {"type":"fred_archive_result","request_id":"r1","op":"archive","ok":true,"message_id":"m1"}
        """)
        XCTAssertEqual(result.requestId, "r1")
        XCTAssertEqual(result.op, .archive)
        XCTAssertTrue(result.ok)
        XCTAssertNil(result.reason)
    }

    func testFredArchiveResultDecodesEveryReasonWord() throws {
        let words: [(String, FredArchiveResult.Reason)] = [
            ("not_operator_app", .notOperatorApp),
            ("invalid_request", .invalidRequest),
            ("not_in_inbox", .notInInbox),
            ("not_microsoft", .notMicrosoft),
            ("undo_not_allowed", .undoNotAllowed),
            ("needs_permission", .needsPermission),
            ("already_gone", .alreadyGone),
            ("throttled", .throttled),
            ("server_error", .serverError),
            ("network", .network),
            ("sign_in_expired", .signInExpired),
            ("in_archive_folder", .inArchiveFolder),
            ("unconfirmed", .unconfirmed),
            ("unknown", .unknown),
            ("a_newer_daemons_word", .unknown),
        ]
        for (word, reason) in words {
            // No message_id: the daemon omits it when the request named no valid id.
            let result = try archiveResult("""
            {"type":"fred_archive_result","request_id":"r1","op":"archive","ok":false,"reason":"\(word)"}
            """)
            XCTAssertEqual(result.reason, reason, word)
            XCTAssertFalse(result.ok, word)
            XCTAssertEqual(result.requestId, "r1", word)
        }
    }

    func testFredArchiveResultDecodesOpWords() throws {
        let words: [(String, FredArchiveResult.Op)] = [
            ("archive", .archive),
            ("undo", .undo),
            ("unknown", .unknown),
            ("a_newer_daemons_word", .unknown),
        ]
        for (word, op) in words {
            let result = try archiveResult("""
            {"type":"fred_archive_result","request_id":"r1","op":"\(word)","ok":true}
            """)
            XCTAssertEqual(result.op, Optional(op), word)
        }
    }

    func testFredArchiveResultWithoutAnOpStillDecodes() throws {
        let result = try archiveResult(#"{"type":"fred_archive_result","request_id":"r1","ok":true}"#)
        XCTAssertNil(result.op)
        XCTAssertEqual(result.requestId, "r1")
        XCTAssertTrue(result.ok)
    }
}
