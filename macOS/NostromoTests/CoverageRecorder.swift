import Foundation
import XCTest

/// The three LLVM profile-runtime calls `CoverageRecorder` needs, behind a protocol so its tests use a fake.
protocol ProfileRuntime: AnyObject {
    func reset()
    func setFilename(_ path: String)
    func write() -> Int32
}

/// Per-class coverage for the nightly test class map (`.github/workflows/test-class-map-nightly.yml`,
/// docs/ci.md "Test selection (advisory)").
///
/// Inert unless `NOSTROMO_TEST_COVERAGE_DIR` is set and non-empty: every PR run leaves it unset, so nothing is
/// installed. When it is set (the nightly, with `-enableCodeCoverage YES`), the counters are reset when a test
/// class's suite starts and written to `<dir>/<Class>.profraw` when it finishes, so each profile holds exactly what
/// that class executed. Granularity is the class, never finer. Code run before the first class (bundle setup) is
/// attributed to no class. At bundle end the file name moves to `<dir>/_tail.profraw`, so the runtime's own
/// at-exit write never overwrites the last class.
final class CoverageRecorder: NSObject, XCTestObservation {
    static let environmentKey = "NOSTROMO_TEST_COVERAGE_DIR"
    static let errorMarker = "RECORDER-ERROR"
    static let tailName = "_tail"

    private let directory: URL
    private let runtime: ProfileRuntime
    private let report: (String) -> Void
    private var failedClasses = 0

    /// `report` receives each `coverage-recorder: ...` line (stderr by default; tests collect them).
    init(directory: URL, runtime: ProfileRuntime, report: @escaping (String) -> Void = CoverageRecorder.printToStandardError) {
        self.directory = directory
        self.runtime = runtime
        self.report = report
        super.init()
    }

    /// The profile directory, or nil when the variable is missing or empty (the recorder stays off).
    static func directory(from env: [String: String]) -> URL? {
        guard let value = env[environmentKey], !value.isEmpty else { return nil }
        return URL(fileURLWithPath: value, isDirectory: true)
    }

    /// `^[A-Za-z_][A-Za-z0-9_]*$`, checked by hand: the name becomes part of a file path.
    static func isValidClassName(_ name: String) -> Bool {
        let scalars = Array(name.unicodeScalars)
        guard let first = scalars.first else { return false }
        func letter(_ s: Unicode.Scalar) -> Bool { (s >= "A" && s <= "Z") || (s >= "a" && s <= "z") || s == "_" }
        return letter(first) && scalars.dropFirst().allSatisfy { letter($0) || ($0 >= "0" && $0 <= "9") }
    }

    /// Creates `directory`. Without a runtime (a build without the recorder condition) it writes
    /// `<dir>/RECORDER-ERROR`, which fails the nightly shard rather than publishing an empty map, and returns nil.
    static func start(directory: URL, runtime: ProfileRuntime?) -> CoverageRecorder? {
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        guard let runtime else {
            FileManager.default.createFile(atPath: directory.appendingPathComponent(errorMarker).path,
                                           contents: Data("profile runtime not compiled in\n".utf8))
            return nil
        }
        return CoverageRecorder(directory: directory, runtime: runtime)
    }

    /// The real profile runtime, or nil in a build without the NOSTROMO_COVERAGE_RECORDER compilation condition
    /// (every PR build): only the nightly compiles `CoverageRecorderProfileRuntime.swift`, see there.
    static func linkedRuntime() -> ProfileRuntime? {
        #if NOSTROMO_COVERAGE_RECORDER
        return LLVMProfileRuntime()
        #else
        return nil
        #endif
    }

    /// Called once by `TestBundleSetup`. Prints one marker line to stderr that the nightly checks for.
    static func install(environment: [String: String] = ProcessInfo.processInfo.environment) {
        guard let dir = directory(from: environment) else { return }
        guard let recorder = start(directory: dir, runtime: linkedRuntime()) else {
            printToStandardError("coverage-recorder: ERROR profile runtime not compiled in (NOSTROMO_COVERAGE_RECORDER unset)")
            return
        }
        printToStandardError("coverage-recorder: active dir=\(dir.path)")
        XCTestObservationCenter.shared.addTestObserver(recorder)
    }

    /// A suite made only of test cases: one test class. The bundle, "All tests" and "Selected tests" suites
    /// hold suites, so they never qualify.
    static func isClassSuite(_ suite: XCTestSuite) -> Bool {
        !suite.tests.isEmpty && suite.tests.allSatisfy { $0 is XCTestCase } && isValidClassName(suite.name)
    }

    func testSuiteWillStart(_ testSuite: XCTestSuite) {
        guard Self.isClassSuite(testSuite) else { return }
        runtime.reset()
    }

    func testSuiteDidFinish(_ testSuite: XCTestSuite) {
        guard Self.isClassSuite(testSuite) else { return }
        let path = directory.appendingPathComponent(testSuite.name + ".profraw").path
        runtime.setFilename(path)
        let result = runtime.write()
        let exists = FileManager.default.fileExists(atPath: path)
        guard result == 0, exists else {
            recordFailure(className: testSuite.name, result: result, fileExists: exists)
            return
        }
        let size = (try? FileManager.default.attributesOfItem(atPath: path)[.size] as? NSNumber)?.intValue ?? -1
        report("coverage-recorder: wrote class=\(testSuite.name) result=\(result) bytes=\(size)")
    }

    func testBundleDidFinish(_ testBundle: Bundle) {
        runtime.setFilename(directory.appendingPathComponent(Self.tailName + ".profraw").path)
    }

    /// One `ERROR` line with every condition the nightly's failure message needs, and the `RECORDER-ERROR` marker
    /// (appended: later classes add their line). Never file contents, only counts, paths and flags.
    private func recordFailure(className: String, result: Int32, fileExists: Bool) {
        failedClasses += 1
        var isDirectory: ObjCBool = false
        let directoryExists = FileManager.default.fileExists(atPath: directory.path, isDirectory: &isDirectory)
        let writable = FileManager.default.isWritableFile(atPath: directory.path)
        let profileFileEnv = ProcessInfo.processInfo.environment["LLVM_PROFILE_FILE"] != nil
        let line = "coverage-recorder: ERROR class=\(className) write_result=\(result) file_exists=\(fileExists) "
            + "dir_exists=\(directoryExists && isDirectory.boolValue) dir_writable=\(writable) "
            + "LLVM_PROFILE_FILE_set=\(profileFileEnv) failed_classes=\(failedClasses)"
        report(line)
        let marker = directory.appendingPathComponent(Self.errorMarker)
        let existing = (try? String(contentsOf: marker, encoding: .utf8)) ?? ""
        try? Data((existing + line + "\n").utf8).write(to: marker)
    }

    static func printToStandardError(_ line: String) {
        FileHandle.standardError.write(Data((line + "\n").utf8))
    }
}
