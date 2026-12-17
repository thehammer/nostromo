import Darwin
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

    init(directory: URL, runtime: ProfileRuntime) {
        self.directory = directory
        self.runtime = runtime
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

    /// Creates `directory`. Without a runtime (the profile symbols are missing) it writes `<dir>/RECORDER-ERROR`,
    /// which fails the nightly shard rather than publishing an empty map, and returns nil.
    static func start(directory: URL, runtime: ProfileRuntime?) -> CoverageRecorder? {
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        guard let runtime else {
            FileManager.default.createFile(atPath: directory.appendingPathComponent(errorMarker).path,
                                           contents: Data("runtime symbols missing\n".utf8))
            return nil
        }
        return CoverageRecorder(directory: directory, runtime: runtime)
    }

    /// Called once by `TestBundleSetup`. Prints one marker line to stderr that the nightly checks for.
    static func install(environment: [String: String] = ProcessInfo.processInfo.environment) {
        guard let dir = directory(from: environment) else { return }
        let runtime = LLVMProfileRuntime(imagePath: Bundle(for: CoverageRecorder.self).executablePath)
        guard let recorder = start(directory: dir, runtime: runtime) else {
            printToStandardError("coverage-recorder: ERROR runtime symbols missing")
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
        runtime.setFilename(directory.appendingPathComponent(testSuite.name + ".profraw").path)
        _ = runtime.write()
    }

    func testBundleDidFinish(_ testBundle: Bundle) {
        runtime.setFilename(directory.appendingPathComponent(Self.tailName + ".profraw").path)
    }

    private static func printToStandardError(_ line: String) {
        FileHandle.standardError.write(Data((line + "\n").utf8))
    }
}

/// The real profile runtime of the test bundle's own image, resolved with `dlsym` at run time. Never declared
/// with `@_silgen_name`/extern: an uninstrumented build (every PR build) has no such symbols and must still link.
/// `init` fails when any symbol is absent.
final class LLVMProfileRuntime: ProfileRuntime {
    private typealias Reset = @convention(c) () -> Void
    private typealias SetFilename = @convention(c) (UnsafePointer<CChar>) -> Void
    private typealias Write = @convention(c) () -> Int32

    private let resetCounters: Reset
    private let setFilenamePointer: SetFilename
    private let writeFile: Write

    init?(imagePath: String?) {
        guard let imagePath, let handle = dlopen(imagePath, RTLD_NOLOAD | RTLD_LAZY),
              let reset = dlsym(handle, "__llvm_profile_reset_counters"),
              let setName = dlsym(handle, "__llvm_profile_set_filename"),
              let write = dlsym(handle, "__llvm_profile_write_file")
        else { return nil }
        resetCounters = unsafeBitCast(reset, to: Reset.self)
        setFilenamePointer = unsafeBitCast(setName, to: SetFilename.self)
        writeFile = unsafeBitCast(write, to: Write.self)
    }

    func reset() { resetCounters() }

    /// The runtime keeps the pointer it is given (it does not copy the name), so each name is a C string that is
    /// deliberately never freed: one small allocation per test class, for the life of the process.
    func setFilename(_ path: String) {
        guard let name = strdup(path) else { return }
        setFilenamePointer(name)
    }

    func write() -> Int32 { writeFile() }
}
