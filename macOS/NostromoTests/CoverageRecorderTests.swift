import XCTest

// `CoverageRecorder` (macOS/NostromoTests/CoverageRecorder.swift) writes one coverage profile per test class
// while the nightly "Test class map" workflow runs the suite; scripts/test_selection_map.py turns the profiles
// into the class map the advisory selector reads. These tests pin what it does with the hooks XCTest calls,
// through a fake profile runtime: nothing here touches the real profile runtime, and nothing registers the
// recorder with `XCTestObservationCenter`.
//
// Contract:
//   * `NOSTROMO_TEST_COVERAGE_DIR` names the directory; missing or empty means the recorder is off;
//   * a class-level suite (a non-empty suite whose tests are all test cases, named after the class) resets the
//     counters when it starts, in both profile modes;
//   * buffered mode (`isContinuous == false`): when it finishes, the recorder points the runtime at
//     `<dir>/<Class>.profraw` and writes it;
//   * continuous mode (the runtime keeps its counters mapped to a live file, so it can neither be renamed nor
//     asked to write): when it finishes, the recorder copies the live file (`currentFilename`) to
//     `<dir>/<Class>.profraw`, replacing any older one, and calls neither `setFilename` nor `write`. A missing
//     file name, a missing file or a failed copy is reported like a failed write and leaves no profile for the
//     class, so an old profile can never pass as this class's;
//   * `activeLine` is the one line that says the recorder is on, and names the mode and the runtime's file;
//   * a suite of suites (the bundle, "All tests", "Selected tests"), an empty suite and a suite whose name is not
//     a plain identifier (it would become part of a file name) cause no runtime call at all;
//   * when the bundle finishes the runtime is pointed at `<dir>/_tail.profraw` so the exit-time write lands in a
//     file the map script ignores, and nothing is written;
//   * starting without a profile runtime creates `RECORDER-ERROR` in the directory and returns no recorder, so
//     the workflow fails the shard instead of publishing a half map.
//
// Mutations (to be run by hand), and the tests that fail for each:
//   R1 no reset at the start of a class suite            -> testAClassSuiteStartingResetsTheCounters
//   R2 write when a suite of suites finishes             -> testSuitesOfSuitesCauseNoRuntimeCall
//   R3 class profile not named after the class           -> testAClassSuiteFinishingWritesItsProfileNamedAfterTheClass
//   R4 write before setFilename                          -> testAClassSuiteFinishingWritesItsProfileNamedAfterTheClass
//   R5 bundle finish writes, or does not redirect        -> testTheBundleFinishingPointsTheRuntimeAtTheTailFileWithoutWriting
//   R6 class name not validated                          -> testASuiteNamedLikeAPathCausesNoRuntimeCall, testOnlyPlainIdentifiersAreValidClassNames
//   R7 empty suite treated as a class                    -> testAnEmptySuiteCausesNoRuntimeCall
//   R8 no error marker without a runtime                 -> testStartingWithoutAProfileRuntimeLeavesAnErrorMarkerAndNoRecorder
//   R9 error marker with a runtime                       -> testStartingWithAProfileRuntimeCreatesTheDirectoryAndNoMarker
//   R10 empty value accepted as a directory              -> testTheDirectoryIsNilWhenTheVariableIsEmpty
//   R11 a runtime is linked without the recorder condition -> testWithoutTheRecorderConditionNoProfileRuntimeIsLinked
//   R12 install is silent when the runtime is missing      -> testInstallingWithoutTheRecorderConditionLeavesAnErrorMarker
//   R13 write result / missing file ignored              -> testAFailingWriteReportsAnErrorLineAndLeavesTheMarker, testAWriteThatReturnsZeroButCreatesNoFileIsAnError
//   R14 continuous mode renames/writes instead of copying -> testInContinuousModeAClassSuiteFinishingCopiesTheLiveFileUnderTheClassName
//   R15 the live file is moved or linked, not copied     -> testInContinuousModeEachClassGetsTheLiveFileAsItWasWhenThatClassEnded
//   R16 an older profile of the class is kept            -> testInContinuousModeAnOlderProfileOfTheClassIsReplaced, testInContinuousModeAFailedCopyLeavesNoOlderProfileBehind
//   R17 a failed copy or a missing name is ignored       -> testInContinuousModeAMissingLiveFileIsAnError, testInContinuousModeNoFileNameIsAnError
//   R18 no reset in continuous mode                      -> testInContinuousModeAClassSuiteStartingStillResetsTheCounters
//   R19 the live file is copied in buffered mode         -> testInBufferedModeTheRuntimesFileIsNeverCopied
//   R20 the active line omits or mislabels mode or file  -> testTheActiveLineNames..., testTheActiveLineSaysNoneWithoutAFileName
//   R21 a non-class suite copies in continuous mode      -> testInContinuousModeSuitesThatAreNotClassesCopyNothing
// The tests for R11 and R12 only exist in a build without NOSTROMO_COVERAGE_RECORDER, which is every PR build and
// every local run; the nightly compiles them out (it is the one build that links the real runtime).
final class CoverageRecorderTests: XCTestCase {

    private enum Call: Equatable {
        case reset
        case setFilename(String)
        case write
    }

    /// Behaves like a healthy buffered runtime by default: `write()` creates the named file and returns 0.
    /// `result` and `createsFile` make it fail the two ways the real one can. `isContinuous` and
    /// `currentFilename` describe a runtime in continuous mode.
    private final class FakeProfileRuntime: ProfileRuntime {
        private(set) var calls: [Call] = []
        private var path: String?
        var result: Int32 = 0
        var createsFile = true
        var isContinuous = false
        var currentFilename: String? = nil
        func reset() { calls.append(.reset) }
        func setFilename(_ path: String) {
            calls.append(.setFilename(path))
            self.path = path
        }
        func write() -> Int32 {
            calls.append(.write)
            if createsFile, let path { FileManager.default.createFile(atPath: path, contents: Data("x".utf8)) }
            return result
        }
    }

    private var reported: [String] = []
    private var markerURL: URL { directory.appendingPathComponent(CoverageRecorder.errorMarker) }

    private var directory: URL!
    private var runtime: FakeProfileRuntime!
    private var recorder: CoverageRecorder!

    /// Holds the file a continuous-mode runtime keeps its counters in: outside the recorder's directory, as in
    /// the nightly. `liveBytes` is deliberately not text.
    private var liveDirectory: URL!
    private var liveFile: URL { liveDirectory.appendingPathComponent("live.profraw") }
    private let liveBytes = Data([0x81, 0x72, 0x66, 0x6f, 0x72, 0x70, 0x6c, 0xff, 0x00, 0x00, 0x09, 0x00])

    override func setUpWithError() throws {
        try super.setUpWithError()
        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("coverage-recorder-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        liveDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("coverage-recorder-live-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: liveDirectory, withIntermediateDirectories: true)
        runtime = FakeProfileRuntime()
        reported = []
        recorder = CoverageRecorder(directory: directory, runtime: runtime) { [unowned self] in self.reported.append($0) }
    }

    override func tearDownWithError() throws {
        recorder = nil
        runtime = nil
        if let directory { try? FileManager.default.removeItem(at: directory) }
        directory = nil
        if let liveDirectory { try? FileManager.default.removeItem(at: liveDirectory) }
        liveDirectory = nil
        try super.tearDownWithError()
    }

    // MARK: - Suites built by hand

    /// A class-level suite: named after a class, holding one real test case.
    private func classSuite(_ name: String) -> XCTestSuite {
        let suite = XCTestSuite(name: name)
        for test in CoverageRecorderSuiteSubject.defaultTestSuite.tests { suite.addTest(test) }
        return suite
    }

    /// A suite of suites, like the bundle, "All tests" and "Selected tests".
    private func suiteOfSuites(_ name: String, _ children: [XCTestSuite]) -> XCTestSuite {
        let suite = XCTestSuite(name: name)
        for child in children { suite.addTest(child) }
        return suite
    }

    /// The profile path a call carries, checked to sit directly in the recorder's directory.
    private func assertProfileCall(
        _ call: Call?, named fileName: String, file: StaticString = #filePath, line: UInt = #line
    ) {
        guard case .setFilename(let path)? = call else {
            return XCTFail("expected a setFilename call, got \(String(describing: call))", file: file, line: line)
        }
        let url = URL(fileURLWithPath: path)
        XCTAssertEqual(url.lastPathComponent, fileName, file: file, line: line)
        XCTAssertEqual(
            url.deletingLastPathComponent().resolvingSymlinksInPath().path,
            directory.resolvingSymlinksInPath().path,
            "the profile belongs directly in the coverage directory", file: file, line: line)
    }

    // MARK: - The directory

    func testTheDirectoryIsNilWhenTheVariableIsMissing() {
        XCTAssertNil(CoverageRecorder.directory(from: [:]))
        XCTAssertNil(CoverageRecorder.directory(from: ["SOMETHING_ELSE": "/tmp/x"]))
    }

    func testTheDirectoryIsNilWhenTheVariableIsEmpty() {
        XCTAssertNil(CoverageRecorder.directory(from: [CoverageRecorder.environmentKey: ""]))
    }

    func testTheDirectoryIsTheValueOfTheVariable() {
        let url = CoverageRecorder.directory(from: [CoverageRecorder.environmentKey: "/tmp/coverage-profiles"])
        XCTAssertEqual(url?.path, "/tmp/coverage-profiles")
    }

    func testTheVariableIsNamedWhatTheWorkflowSets() {
        XCTAssertEqual(CoverageRecorder.environmentKey, "NOSTROMO_TEST_COVERAGE_DIR")
    }

    // MARK: - Class names

    func testOnlyPlainIdentifiersAreValidClassNames() {
        for name in ["FooTests", "_Foo", "A", "Foo2Tests", "Foo_Bar_Tests", "ZRealNostromoGuardShard1Tests"] {
            XCTAssertTrue(CoverageRecorder.isValidClassName(name), name)
        }
        for name in [
            "", "1Foo", "Foo Tests", "Foo/../x", "Foo.Bar", "NostromoTests.xctest", "All tests", "Foo-Bar",
            "Foo\n", "\nFoo", "Foo\0", "Ünï", "Foo$", "Foo;rm", "../Foo",
        ] {
            XCTAssertFalse(CoverageRecorder.isValidClassName(name), name.debugDescription)
        }
    }

    // MARK: - Class-level suites

    func testAClassSuiteStartingResetsTheCounters() {
        recorder.testSuiteWillStart(classSuite("FooTests"))
        XCTAssertEqual(runtime.calls, [.reset])
    }

    func testAClassSuiteFinishingWritesItsProfileNamedAfterTheClass() {
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        XCTAssertEqual(runtime.calls.count, 2, "\(runtime.calls)")
        assertProfileCall(runtime.calls.first, named: "FooTests.profraw")
        XCTAssertEqual(runtime.calls.last, .write, "the file is named before it is written")
    }

    func testAClassSuiteGoesThroughResetNameAndWriteInOrder() {
        let suite = classSuite("FooTests")
        recorder.testSuiteWillStart(suite)
        recorder.testSuiteDidFinish(suite)
        XCTAssertEqual(runtime.calls.count, 3, "\(runtime.calls)")
        XCTAssertEqual(runtime.calls.first, .reset)
        assertProfileCall(runtime.calls.dropFirst().first, named: "FooTests.profraw")
        XCTAssertEqual(runtime.calls.last, .write)
    }

    func testEachClassGetsItsOwnProfile() {
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        recorder.testSuiteDidFinish(classSuite("BarTests"))
        XCTAssertEqual(runtime.calls.count, 4, "\(runtime.calls)")
        assertProfileCall(runtime.calls[0], named: "FooTests.profraw")
        assertProfileCall(runtime.calls[2], named: "BarTests.profraw")
    }

    // MARK: - Write failures

    func testASuccessfulWriteReportsNoErrorAndLeavesNoMarker() {
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        XCTAssertFalse(reported.contains { $0.contains("ERROR") }, "\(reported)")
        XCTAssertTrue(reported.contains { $0.contains("wrote class=FooTests") }, "\(reported)")
        XCTAssertFalse(FileManager.default.fileExists(atPath: markerURL.path))
    }

    func testAFailingWriteReportsAnErrorLineAndLeavesTheMarker() throws {
        runtime.result = -1
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        let line = try XCTUnwrap(reported.first { $0.hasPrefix("coverage-recorder: ERROR") }, "\(reported)")
        XCTAssertTrue(line.contains("class=FooTests"), line)
        XCTAssertTrue(line.contains("write_result=-1"), line)
        XCTAssertTrue(line.contains("dir_exists=true"), line)
        XCTAssertTrue(FileManager.default.fileExists(atPath: markerURL.path), "the workflow fails the shard on this marker")
    }

    func testAWriteThatReturnsZeroButCreatesNoFileIsAnError() throws {
        runtime.createsFile = false
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        let line = try XCTUnwrap(reported.first { $0.hasPrefix("coverage-recorder: ERROR") }, "\(reported)")
        XCTAssertTrue(line.contains("write_result=0"), line)
        XCTAssertTrue(line.contains("file_exists=false"), line)
        XCTAssertTrue(FileManager.default.fileExists(atPath: markerURL.path))
    }

    func testEachFailingClassAddsALineToTheMarker() throws {
        runtime.createsFile = false
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        recorder.testSuiteDidFinish(classSuite("BarTests"))
        let marker = try String(contentsOf: markerURL, encoding: .utf8)
        XCTAssertTrue(marker.contains("class=FooTests") && marker.contains("class=BarTests"), marker)
    }

    // MARK: - Suites that are not classes

    func testSuitesOfSuitesCauseNoRuntimeCall() {
        let foo = classSuite("FooTests")
        for name in ["All tests", "Selected tests", "NostromoTests.xctest"] {
            let suite = suiteOfSuites(name, [foo, classSuite("BarTests")])
            recorder.testSuiteWillStart(suite)
            recorder.testSuiteDidFinish(suite)
        }
        XCTAssertEqual(runtime.calls, [])
    }

    func testASuiteHoldingBothTestsAndSuitesCausesNoRuntimeCall() {
        let mixed = XCTestSuite(name: "MixedTests")
        mixed.addTest(classSuite("FooTests"))
        for test in CoverageRecorderSuiteSubject.defaultTestSuite.tests { mixed.addTest(test) }
        recorder.testSuiteWillStart(mixed)
        recorder.testSuiteDidFinish(mixed)
        XCTAssertEqual(runtime.calls, [])
    }

    func testAnEmptySuiteCausesNoRuntimeCall() {
        let empty = XCTestSuite(name: "EmptyTests")
        recorder.testSuiteWillStart(empty)
        recorder.testSuiteDidFinish(empty)
        XCTAssertEqual(runtime.calls, [])
    }

    func testASuiteNamedLikeAPathCausesNoRuntimeCall() {
        for name in ["Foo Tests/../x", "", "../Foo", "Foo.Bar", "Foo\n"] {
            let suite = classSuite(name)
            recorder.testSuiteWillStart(suite)
            recorder.testSuiteDidFinish(suite)
        }
        XCTAssertEqual(runtime.calls, [], "a class name that is not an identifier never becomes a file name")
    }

    // MARK: - The bundle

    func testTheBundleFinishingPointsTheRuntimeAtTheTailFileWithoutWriting() {
        recorder.testBundleDidFinish(Bundle(for: CoverageRecorderTests.self))
        XCTAssertEqual(runtime.calls.count, 1, "\(runtime.calls)")
        assertProfileCall(runtime.calls.first, named: "_tail.profraw")
        XCTAssertFalse(runtime.calls.contains(.write), "the exit-time write is the runtime's, into the tail file")
    }

    // MARK: - Continuous mode

    private func profileURL(_ className: String) -> URL {
        directory.appendingPathComponent(className + ".profraw")
    }

    private func useContinuousMode() {
        runtime.isContinuous = true
        runtime.currentFilename = liveFile.path
    }

    /// A class whose profile could not be copied: one ERROR line, the same line in the marker, no profile.
    private func assertCopyFailure(of className: String, file: StaticString = #filePath, line: UInt = #line) throws {
        let error = try XCTUnwrap(
            reported.first { $0.hasPrefix("coverage-recorder: ERROR class=\(className) ") },
            "\(reported)", file: file, line: line)
        XCTAssertTrue(error.contains("write_result=copy_failed"), error, file: file, line: line)
        XCTAssertTrue(error.contains("file_exists=false"), error, file: file, line: line)
        XCTAssertTrue(error.contains("dir_exists=true"), error, file: file, line: line)
        XCTAssertFalse(reported.contains { $0.contains("wrote class=\(className)") }, "\(reported)", file: file, line: line)
        XCTAssertFalse(
            FileManager.default.fileExists(atPath: profileURL(className).path),
            "a failed class leaves no profile", file: file, line: line)
        let marker = try String(contentsOf: markerURL, encoding: .utf8)
        XCTAssertTrue(marker.contains(error + "\n"), marker, file: file, line: line)
        XCTAssertEqual(runtime.calls, [], file: file, line: line)
    }

    func testInContinuousModeAClassSuiteStartingStillResetsTheCounters() {
        useContinuousMode()
        recorder.testSuiteWillStart(classSuite("FooTests"))
        XCTAssertEqual(runtime.calls, [.reset])
    }

    func testInContinuousModeAClassSuiteFinishingCopiesTheLiveFileUnderTheClassName() throws {
        useContinuousMode()
        try liveBytes.write(to: liveFile)
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        XCTAssertEqual(try Data(contentsOf: profileURL("FooTests")), liveBytes)
        XCTAssertEqual(try Data(contentsOf: liveFile), liveBytes, "the runtime still has its counters mapped there")
        XCTAssertEqual(runtime.calls, [], "a continuous-mode runtime is neither renamed nor asked to write")
        XCTAssertEqual(reported, ["coverage-recorder: wrote class=FooTests result=0 bytes=\(liveBytes.count)"])
        XCTAssertFalse(FileManager.default.fileExists(atPath: markerURL.path))
    }

    func testInContinuousModeEachClassGetsTheLiveFileAsItWasWhenThatClassEnded() throws {
        useContinuousMode()
        let foo = Data("counters of FooTests".utf8)
        let bar = Data("counters of BarTests, which are longer".utf8)
        // Written in place (not atomically), as the runtime changes the file it has mapped.
        try foo.write(to: liveFile)
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        try bar.write(to: liveFile)
        recorder.testSuiteDidFinish(classSuite("BarTests"))
        XCTAssertEqual(try Data(contentsOf: profileURL("FooTests")), foo)
        XCTAssertEqual(try Data(contentsOf: profileURL("BarTests")), bar)
    }

    func testInContinuousModeAnOlderProfileOfTheClassIsReplaced() throws {
        useContinuousMode()
        try Data("left over from an earlier run, and longer than the live file".utf8).write(to: profileURL("FooTests"))
        try liveBytes.write(to: liveFile)
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        XCTAssertEqual(try Data(contentsOf: profileURL("FooTests")), liveBytes)
        XCTAssertFalse(reported.contains { $0.contains("ERROR") }, "\(reported)")
        XCTAssertFalse(FileManager.default.fileExists(atPath: markerURL.path))
    }

    func testInContinuousModeAFailedCopyLeavesNoOlderProfileBehind() throws {
        useContinuousMode()
        try Data("left over".utf8).write(to: profileURL("FooTests"))
        recorder.testSuiteDidFinish(classSuite("FooTests"))  // the live file does not exist
        try assertCopyFailure(of: "FooTests")

        runtime.currentFilename = nil
        try Data("left over".utf8).write(to: profileURL("BarTests"))
        recorder.testSuiteDidFinish(classSuite("BarTests"))
        try assertCopyFailure(of: "BarTests")
    }

    func testInContinuousModeAMissingLiveFileIsAnError() throws {
        useContinuousMode()
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        try assertCopyFailure(of: "FooTests")
        recorder.testSuiteDidFinish(classSuite("BarTests"))
        try assertCopyFailure(of: "BarTests")
        let marker = try String(contentsOf: markerURL, encoding: .utf8)
        XCTAssertTrue(marker.contains("class=FooTests"), "later failures add to the marker: \(marker)")
    }

    func testInContinuousModeNoFileNameIsAnError() throws {
        runtime.isContinuous = true
        runtime.currentFilename = nil
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        try assertCopyFailure(of: "FooTests")
    }

    func testInContinuousModeSuitesThatAreNotClassesCopyNothing() throws {
        useContinuousMode()
        try liveBytes.write(to: liveFile)
        var suites = ["All tests", "Selected tests", "NostromoTests.xctest"].map {
            suiteOfSuites($0, [classSuite("FooTests"), classSuite("BarTests")])
        }
        suites += [XCTestSuite(name: "EmptyTests"), classSuite("Foo.Bar")]
        for suite in suites {
            recorder.testSuiteWillStart(suite)
            recorder.testSuiteDidFinish(suite)
        }
        XCTAssertEqual(runtime.calls, [])
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: directory.path), [])
        XCTAssertEqual(reported, [])
    }

    func testInContinuousModeTheBundleFinishingStillOnlyRedirectsToTheTailFile() {
        useContinuousMode()
        recorder.testBundleDidFinish(Bundle(for: CoverageRecorderTests.self))
        XCTAssertEqual(runtime.calls.count, 1, "\(runtime.calls)")
        assertProfileCall(runtime.calls.first, named: "_tail.profraw")
    }

    func testInBufferedModeTheRuntimesFileIsNeverCopied() throws {
        runtime.currentFilename = liveFile.path
        try liveBytes.write(to: liveFile)
        recorder.testSuiteDidFinish(classSuite("FooTests"))
        XCTAssertEqual(runtime.calls.count, 2, "\(runtime.calls)")
        assertProfileCall(runtime.calls.first, named: "FooTests.profraw")
        XCTAssertEqual(runtime.calls.last, .write)
        XCTAssertEqual(try Data(contentsOf: profileURL("FooTests")), Data("x".utf8), "what `write()` produced")
    }

    // MARK: - The line that says the recorder is on

    private func activeLine() -> String {
        CoverageRecorder.activeLine(
            directory: URL(fileURLWithPath: "/tmp/coverage-profiles", isDirectory: true), runtime: runtime)
    }

    func testTheActiveLineNamesContinuousModeAndTheFile() {
        runtime.isContinuous = true
        runtime.currentFilename = "/tmp/live/default.profraw"
        XCTAssertEqual(
            activeLine(),
            "coverage-recorder: active dir=/tmp/coverage-profiles mode=continuous profile_file=/tmp/live/default.profraw")
    }

    func testTheActiveLineNamesBufferedModeAndTheFile() {
        runtime.currentFilename = "/tmp/live/default.profraw"
        XCTAssertEqual(
            activeLine(),
            "coverage-recorder: active dir=/tmp/coverage-profiles mode=buffered profile_file=/tmp/live/default.profraw")
    }

    func testTheActiveLineSaysNoneWithoutAFileName() {
        XCTAssertEqual(
            activeLine(), "coverage-recorder: active dir=/tmp/coverage-profiles mode=buffered profile_file=none")
    }

    // MARK: - Starting the recorder

    func testStartingWithoutAProfileRuntimeLeavesAnErrorMarkerAndNoRecorder() {
        let fresh = directory.appendingPathComponent("never-created-before", isDirectory: true)
        XCTAssertFalse(FileManager.default.fileExists(atPath: fresh.path))
        let started = CoverageRecorder.start(directory: fresh, runtime: nil)
        XCTAssertNil(started)
        XCTAssertTrue(
            FileManager.default.fileExists(atPath: fresh.appendingPathComponent("RECORDER-ERROR").path),
            "the workflow fails the shard on this marker")
    }

    func testStartingWithAProfileRuntimeCreatesTheDirectoryAndNoMarker() {
        let fresh = directory.appendingPathComponent("a/b/profiles", isDirectory: true)
        let started = CoverageRecorder.start(directory: fresh, runtime: FakeProfileRuntime())
        XCTAssertNotNil(started)
        var isDirectory: ObjCBool = false
        XCTAssertTrue(FileManager.default.fileExists(atPath: fresh.path, isDirectory: &isDirectory))
        XCTAssertTrue(isDirectory.boolValue)
        XCTAssertFalse(FileManager.default.fileExists(atPath: fresh.appendingPathComponent("RECORDER-ERROR").path))
    }

    // MARK: - Builds without the recorder condition (every PR build)

    #if !NOSTROMO_COVERAGE_RECORDER
    func testWithoutTheRecorderConditionNoProfileRuntimeIsLinked() {
        XCTAssertNil(CoverageRecorder.linkedRuntime())
    }

    /// The nightly fails loudly if its build flags ever stop reaching the test target: asking for a recording
    /// in a build that cannot make one leaves the marker its check step looks for.
    func testInstallingWithoutTheRecorderConditionLeavesAnErrorMarker() {
        let fresh = directory.appendingPathComponent("install-without-runtime", isDirectory: true)
        CoverageRecorder.install(environment: [CoverageRecorder.environmentKey: fresh.path])
        XCTAssertTrue(
            FileManager.default.fileExists(atPath: fresh.appendingPathComponent("RECORDER-ERROR").path),
            "the workflow fails the shard on this marker")
    }
    #endif
}

/// One trivially passing test, so `defaultTestSuite` yields a real test case to build class-level suites from.
final class CoverageRecorderSuiteSubject: XCTestCase {
    func testNothingToSee() {}
}
