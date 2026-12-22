// Nostromo iOS — PhoneStateSampler.swift
//
// Once a second while measuring: thermal state, Low Power Mode and memory (the app's footprint, and what
// the system says it may still use). Numbers and enums only.

import Foundation
import os
import NostromoKit

struct PhoneStateReading: Equatable {
    var thermal: DiagThermal
    var lowPower: Bool
    var footprintMB: Int
    var availableMB: Int

    static func read() -> PhoneStateReading {
        PhoneStateReading(
            thermal: DiagThermal(ProcessInfo.processInfo.thermalState),
            lowPower: ProcessInfo.processInfo.isLowPowerModeEnabled,
            footprintMB: footprintBytes() / 1_048_576,
            availableMB: os_proc_available_memory() / 1_048_576)
    }

    /// `phys_footprint` from `task_vm_info`; 0 if the kernel does not answer.
    private static func footprintBytes() -> Int {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<natural_t>.size)
        let result = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
            }
        }
        return result == KERN_SUCCESS ? Int(info.phys_footprint) : 0
    }
}

extension DiagThermal {
    init(_ state: ProcessInfo.ThermalState) {
        switch state {
        case .nominal: self = .nominal
        case .fair: self = .fair
        case .serious: self = .serious
        case .critical: self = .critical
        @unknown default: self = .unknown
        }
    }
}

final class PhoneStateSampler: DiagRunnable, @unchecked Sendable {
    private let recorder: DiagRecorder
    private let timers: DiagTimers
    private let read: () -> PhoneStateReading
    private let onSample: () -> Void
    private let lock = NSLock()
    private var cancelTimer: (() -> Void)?

    init(recorder: DiagRecorder, timers: DiagTimers = .system,
         read: @escaping () -> PhoneStateReading = PhoneStateReading.read,
         onSample: @escaping () -> Void = {}) {
        self.recorder = recorder
        self.onSample = onSample
        self.timers = timers
        self.read = read
    }

    func start() {
        lock.lock(); defer { lock.unlock() }
        guard cancelTimer == nil else { return }
        sample()
        cancelTimer = timers.every(1) { [weak self] in self?.sample() }
    }

    func stop() {
        lock.lock(); defer { lock.unlock() }
        cancelTimer?()
        cancelTimer = nil
    }

    func sample() {
        let r = read()
        recorder.setPhoneState(thermal: r.thermal, lowPower: r.lowPower, footprintMB: r.footprintMB, availableMB: r.availableMB)
        onSample()
    }
}
