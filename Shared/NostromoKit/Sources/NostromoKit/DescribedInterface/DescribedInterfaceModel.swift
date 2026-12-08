// NostromoKit — DescribedInterfaceModel.swift
//
// One pane's A2UI renderer state. `apply` takes the daemon's payload: when the first two messages
// (createSurface, updateComponents) match what is already applied it processes only the third
// (updateDataModel, a whole-model replacement); otherwise it starts a fresh processor. Renderer
// errors are counted per version; a parse failure or a missing root node counts as one.

#if canImport(A2UISwiftUI)

import A2UICore
import A2UISwiftUI
import Foundation

@MainActor
public final class DescribedInterfaceModel: ObservableObject {
    /// The surface to draw; nil until a version applied, or when the payload did not parse.
    @Published public private(set) var viewModel: SurfaceViewModel?
    /// The version last applied.
    @Published public private(set) var appliedVersion: UInt64?
    /// Errors counted for `appliedVersion`.
    @Published public private(set) var errorCount = 0

    /// Called once per applied version with (version, errors).
    public var onApplied: ((UInt64, Int) -> Void)?

    public var failed: Bool { errorCount > 0 }

    private var processor: MessageProcessor?
    private var collector = ErrorCollector()
    private var structure: [String] = []
    private var structureErrors = 0
    private var lastPayload: DescribedInterfacePayload?

    public init() {}

    deinit {
        // `dispose` is main-actor isolated; the processor is released with the model otherwise.
    }

    /// Identity of the processor in use, for tests.
    var currentProcessor: AnyObject? { processor }

    public func apply(_ payload: DescribedInterfacePayload) {
        if payload == lastPayload { return }
        lastPayload = payload

        guard payload.messages.count == 3 else {
            reset()
            finish(version: payload.version, errors: 1)
            return
        }

        let head = Array(payload.messages.prefix(2))
        if processor == nil || head != structure {
            reset()
            structure = head
            let processor = MessageProcessor(
                catalogs: InterfaceCatalogs.all, actionHandler: collector)
            self.processor = processor
            guard process(head, with: processor) else {
                structureErrors = max(collector.count, 1)
                finish(version: payload.version, errors: structureErrors)
                return
            }
            structureErrors = collector.count
            if surface(of: processor)?.rootNode == nil { structureErrors += 1 }
        }

        guard let processor else { return }
        collector.count = 0
        let parsed = process([payload.messages[2]], with: processor)
        let dataErrors = parsed ? collector.count : max(collector.count, 1)
        collector.count = structureErrors
        viewModel = surface(of: processor)
        finish(version: payload.version, errors: structureErrors + dataErrors)
    }

    /// Releases the renderer; the model draws nothing until the next `apply`.
    public func clear() {
        reset()
        lastPayload = nil
        appliedVersion = nil
        errorCount = 0
    }

    private func reset() {
        processor?.dispose()
        processor = nil
        viewModel = nil
        structure = []
        structureErrors = 0
        collector = ErrorCollector()
    }

    private func finish(version: UInt64, errors: Int) {
        errorCount = errors
        appliedVersion = version
        onApplied?(version, errors)
    }

    /// Parses and processes each message; false if one did not parse.
    private func process(_ messages: [String], with processor: MessageProcessor) -> Bool {
        let parser = MessageParser()
        for text in messages {
            guard let message = try? parser.parse(jsonString: text) else {
                collector.count += 1
                return false
            }
            processor.process(message: message)
        }
        return true
    }

    private func surface(of processor: MessageProcessor) -> SurfaceViewModel? {
        processor.surfaceGroupModel.surfacesMap.values.first
    }
}

/// Counts what the renderer reports. The processor holds its handler weakly, so the model keeps it.
private final class ErrorCollector: ActionHandling, @unchecked Sendable {
    var count = 0

    func handle(action: ResolvedAction, from surfaceID: String) {}

    func handle(error: RendererError, from surfaceID: String) {
        MainActor.assumeIsolated { count += 1 }
    }
}

#endif
