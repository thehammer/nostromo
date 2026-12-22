#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — NotificationEnricher.swift
//
// The Notification Service Extension's whole decision, with the extension host taken out (W16): given
// the push's `userInfo` and the visible contract content, return what to show. Every path that is
// not a successful, permitted fetch returns the contract content **unchanged**:
//
//   - not one of ours, a replacement (`resolved`), a Summary, a work or unknown host, a host the
//     operator switched details off for;
//   - no pairing address or no token (never paired, or before first unlock);
//   - the primary unreachable (VPN down), slow (past the budget), or answering with anything but a
//     `push_detail` for this item; `waiting: false` or a withheld text.
//
// It never throws, never returns placeholder or error text, and never logs the text.

import Foundation

public struct NotificationEnricher: Sendable {
    public typealias TransportFactory = @Sendable (_ address: SharedPushState.Address, _ credential: DeviceCredential) -> PushDetailTransport

    private let state: SharedPushState
    private let credential: @Sendable () -> DeviceCredential?
    private let transport: TransportFactory
    private let clock: DeadlineClock

    /// `credential` reads the shared Keychain item, on demand, for every push: its current token and
    /// its pin are used (never a rotation's previous token), and nothing here ever writes it.
    public init(state: SharedPushState,
                credential: @escaping @Sendable () -> DeviceCredential?,
                transport: @escaping TransportFactory = { WebSocketPushDetailTransport(host: $0.host, port: $0.port, credential: $1) },
                clock: DeadlineClock = SystemDeadlineClock()) {
        self.state = state
        self.credential = credential
        self.transport = transport
        self.clock = clock
    }

    public func enrich(userInfo: [AnyHashable: Any], contract: NotificationContent) async -> NotificationContent {
        guard let payload = PushPayload.parse(userInfo: userInfo),
              EnrichmentPolicy.shouldEnrich(payload: payload, hostClasses: state.hostClasses,
                                            prefs: state.enrichment),
              let address = state.address,
              let credential = credential(), !credential.token.isEmpty
        else { return contract }
        let fetcher = PushDetailFetcher(transport: transport(address, credential), clock: clock)
        let detail = await fetcher.fetch(itemRef: payload.item)
        return NotificationContentComposer.compose(contract: contract, payload: payload, detail: detail)
    }
}
#endif
