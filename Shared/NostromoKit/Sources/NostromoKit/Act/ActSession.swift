#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — ActSession.swift
//
// The Act session: the span in which the operator has passed Face ID or the passcode and the phone
// may sign and send. Operator decision D3, Ada's definition, exactly:
//
//   Starts  when the operator passes Face ID or the passcode. The prompt appears on the first
//           action attempted while no session is open (Send, Stop, a choice); the action proceeds
//           once it succeeds and is dropped if it fails or is cancelled. Watching never asks.
//   Lasts   while the app is in the foreground, with no idle timeout. Control Center, a banner, the
//           system Face ID sheet, an alert, Split View and Slide Over do not end it: iOS reports
//           them as `inactive`, not `background`.
//   Ends    at the first of: the app goes to the background; the screen locks
//           (`protectedDataWillBecomeUnavailable`); the app terminates (memory only, nothing is
//           persisted); the device's Act is withdrawn or revoked (`tierChanged(to: .watch)`,
//           `unpaired()`); the operator taps Lock.
//
// The session is an evaluated `LAContext` and the signer loaded with it. Ending the session
// invalidates the context and drops the signer, so nothing can sign afterwards.

import Foundation
import SwiftUI
import LocalAuthentication

/// Asks the operator for Face ID or the passcode. Tests inject a fake.
public protocol ActAuthenticator {
    /// An evaluated context when the operator passed, nil when they failed or cancelled.
    func authenticate(reason: String) async -> LAContext?
}

/// The system's own prompt: `.deviceOwnerAuthentication`, so the passcode is the fallback.
public struct LocalAuthenticationAuthenticator: ActAuthenticator {
    public init() {}

    public func authenticate(reason: String) async -> LAContext? {
        let context = LAContext()
        // Never a reused authentication: every prompt is the system's own, fresh.
        // watchOS: the property is unavailable there (no Touch ID reuse window exists to turn off).
        #if !os(watchOS)
        context.touchIDAuthenticationAllowableReuseDuration = 0
        #endif
        do {
            let passed = try await context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason)
            if passed { return context }
        } catch {}
        context.invalidate()
        return nil
    }
}

@MainActor
public final class ActSession: ObservableObject {

    public enum State: Equatable {
        case locked
        case unlocking
        case unlocked
    }

    /// Why a session ended.
    public enum EndReason: Equatable {
        case background
        case protectedDataUnavailable
        case operatorLock
        case tierWithdrawn
        /// The primary holds Act for this device under a key that is not this device's own.
        case keyMismatch
        /// The key exists but cannot be read now (the phone is locked): not a mismatch.
        case keyUnreadable
        /// The key cannot be used even with the phone unlocked: Withdraw and grant again.
        case keyBroken
        case unpaired
    }

    @Published public private(set) var state: State = .locked
    /// Whether the Face ID prompt for one Allow is up (read-only; a route is held while it is).
    @Published public private(set) var allowPromptUp = false
    private var allowPrompts = 0 { didSet { allowPromptUp = allowPrompts > 0 } }
    /// What ended the last session, for a view that says so. Nil before the first end.
    @Published public private(set) var lastEndReason: EndReason?
    /// The app's scene phase as `scenePhaseChanged(to:)` last said. Starts `.inactive`: nothing is
    /// sent until the app says it is active.
    @Published public private(set) var scenePhase: ScenePhase = .inactive

    /// "Sending unlocked" is shown exactly while this is true.
    public var isUnlocked: Bool { state == .unlocked }

    private let authenticator: any ActAuthenticator
    private let keyStore: any ActKeyStore
    private var context: LAContext?
    private var signer: (any ActSigner)?
    private var waiting: [Pending] = []
    /// Bumped on every end, so an authentication that returns after the session was ended is dropped.
    private var generation = 0
    /// Callers waiting for the Face ID / passcode sheet to be gone (the app `.inactive` until it is).
    private var activeWaiters: [CheckedContinuation<Void, Never>] = []

    /// An action waiting for the prompt, with what to do if it is dropped.
    private struct Pending {
        let run: (any ActSigner) async -> Void
        let onDrop: (@MainActor () -> Void)?
    }

    public init(authenticator: any ActAuthenticator, keyStore: any ActKeyStore) {
        self.authenticator = authenticator
        self.keyStore = keyStore
    }

    // MARK: - Acting

    /// Runs `action` with the signer. Locked: asks once, and runs it only if the operator passes;
    /// concurrent actions wait for the same prompt and all run or all drop. Unlocked: runs at once.
    /// `onDrop` is called once if the action never runs (the prompt failed or was cancelled, or the
    /// session ended before it ran): a caller that marks work "in flight" clears it there.
    /// `reason` is what the prompt says it is for, when this call is the one that asks.
    public func perform(reason: String = ActCopy.unlockReason, _ action: @escaping (any ActSigner) async -> Void,
                        onDrop: (@MainActor () -> Void)? = nil) {
        switch state {
        case .unlocked:
            if let signer {
                let current = generation
                Task { @MainActor [weak self] in
                    // Ended between the call and the run: nothing may sign any more.
                    guard let self, self.generation == current else { onDrop?(); return }
                    await action(signer)
                }
            } else {
                onDrop?()
            }
        case .unlocking:
            waiting.append(Pending(run: action, onDrop: onDrop))
        case .locked:
            state = .unlocking
            waiting = [Pending(run: action, onDrop: onDrop)]
            let started = generation
            let authenticator = self.authenticator
            Task { @MainActor [weak self] in
                let context = await authenticator.authenticate(reason: reason)
                await self?.finishUnlock(context, started: started)
            }
        }
    }

    // MARK: - One Allow

    /// Face ID or the passcode for ONE Allow, always asked, even while the session is open: a fresh
    /// `LAContext` (no reuse), never the session's own. nil when the operator failed or cancelled.
    /// The caller loads a signer with `signer(with:)`, signs once, and invalidates the context.
    public func authenticateForAllow(reason: String) async -> LAContext? {
        allowPrompts += 1
        defer { allowPrompts -= 1 }
        return await authenticator.authenticate(reason: reason)
    }

    /// The key bound to `context` (from `authenticateForAllow`), not kept: the session does not hold it.
    public func signer(with context: LAContext) -> (any ActSigner)? {
        (try? keyStore.load(context: context)) ?? nil
    }

    /// The signer of the open session, nil when none is open (a Deny uses it, a locked one starts it).
    public var openSigner: (any ActSigner)? { state == .unlocked ? signer : nil }

    // MARK: - Inputs that end it

    /// Only `.background` ends the session: `.inactive` (Control Center, a banner, the Face ID
    /// sheet, Split View) does not.
    public func scenePhaseChanged(to phase: ScenePhase) {
        scenePhase = phase
        if phase == .background { lock(reason: .background) }
        if phase != .inactive { resumeActiveWaiters() }
    }

    /// Returns once the app is in the foreground: at once when it is, after the system sheet (or a
    /// banner, Control Center) is gone when it is `.inactive`. False when the app went to the
    /// background or the session was ended meanwhile. The sheet that unlocks the session leaves the
    /// app `.inactive` and the action runs the moment it passes, so an action waits here before it
    /// signs or sends: the phone sends only while `.active`, never because it was not told yet.
    public func waitUntilActive() async -> Bool {
        let started = generation
        if scenePhase == .inactive {
            await withCheckedContinuation { activeWaiters.append($0) }
        }
        return scenePhase == .active && started == generation
    }

    /// The screen locked (`UIApplication.protectedDataWillBecomeUnavailableNotification`).
    public func protectedDataWillBecomeUnavailable() {
        lock(reason: .protectedDataUnavailable)
    }

    /// The device's Act changed: anything but Act ends the session.
    public func tierChanged(to tier: ActTier) {
        if tier != .act { lock(reason: .tierWithdrawn) }
    }

    /// The device was un-paired or revoked.
    public func unpaired() {
        lock(reason: .unpaired)
    }

    /// Ends the session now: invalidates the context, drops the signer and any action still waiting
    /// for the prompt. The next action asks again.
    public func lock(reason: EndReason = .operatorLock) {
        // A session that was open (or opening) ends: what was waiting on it is void.
        if state != .locked { generation += 1 }
        context?.invalidate()
        context = nil
        signer = nil
        dropWaiting()
        if state != .locked { lastEndReason = reason }
        state = .locked
        resumeActiveWaiters()
    }

    // MARK: - Private

    /// Forgets every action waiting for the prompt and tells each one it was dropped.
    private func dropWaiting() {
        let dropped = waiting
        waiting = []
        for pending in dropped { pending.onDrop?() }
    }

    private func resumeActiveWaiters() {
        let resumed = activeWaiters
        activeWaiters = []
        for waiter in resumed { waiter.resume() }
    }

    private func finishUnlock(_ context: LAContext?, started: Int) async {
        // Ended while the prompt was up: the context (if any) is no one's.
        guard started == generation, state == .unlocking else {
            context?.invalidate()
            return
        }
        guard let context else {
            state = .locked
            dropWaiting()
            return
        }
        guard let signer = (try? keyStore.load(context: context)) ?? nil else {
            context.invalidate()
            state = .locked
            dropWaiting()
            return
        }
        self.context = context
        self.signer = signer
        state = .unlocked
        let queued = waiting
        waiting = []
        for (position, pending) in queued.enumerated() {
            guard started == generation else {
                // The session ended while an earlier action ran: the rest never run.
                for rest in queued[position...] { rest.onDrop?() }
                return
            }
            await pending.run(signer)
        }
    }
}
#endif
