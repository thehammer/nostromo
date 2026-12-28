// The real LLVM profile runtime for `CoverageRecorder`, compiled ONLY when the build sets the
// NOSTROMO_COVERAGE_RECORDER compilation condition. The nightly class-map workflow does that, together
// with `-enableCodeCoverage YES`, through MAC_TEST_EXTRA_FLAGS (the NostromoTests target maps
// NOSTROMO_COVERAGE_RECORDER_CONDITION into SWIFT_ACTIVE_COMPILATION_CONDITIONS). Every other build
// (every PR, every local `make mac-test`) compiles this file to nothing.
//
// The five functions are bound at link time. They are hidden-visibility symbols in compiler-rt's
// profile runtime, so once linked they are local to the image and `dlsym` can never find them; a direct
// reference resolves against the runtime the linker pulls in for an instrumented build. Without
// instrumentation the references would be undefined and the link would fail, hence the condition.
// tests/ci_policy/test_test_selection_workflows.py keeps these names in this file and inside the `#if`.
#if NOSTROMO_COVERAGE_RECORDER
import Foundation

@_silgen_name("__llvm_profile_reset_counters")
private func llvmProfileResetCounters()

@_silgen_name("__llvm_profile_set_filename")
private func llvmProfileSetFilename(_ name: UnsafePointer<CChar>)

@_silgen_name("__llvm_profile_write_file")
private func llvmProfileWriteFile() -> Int32

@_silgen_name("__llvm_profile_is_continuous_mode_enabled")
private func llvmProfileIsContinuousModeEnabled() -> Int32

@_silgen_name("__llvm_profile_get_filename")
private func llvmProfileGetFilename() -> UnsafePointer<CChar>?

final class LLVMProfileRuntime: ProfileRuntime {
    func reset() { llvmProfileResetCounters() }

    /// The runtime keeps the pointer it is given (it does not copy the name), so each name is a C string that is
    /// deliberately never freed: one small allocation per test class, for the life of the process.
    func setFilename(_ path: String) {
        guard let name = strdup(path) else { return }
        llvmProfileSetFilename(name)
    }

    func write() -> Int32 { llvmProfileWriteFile() }

    var isContinuous: Bool { llvmProfileIsContinuousModeEnabled() != 0 }

    var currentFilename: String? { llvmProfileGetFilename().map { String(cString: $0) } }
}
#endif
