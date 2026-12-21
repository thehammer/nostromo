#if !os(tvOS)
// NostromoKit — DiagIdentity.swift
//
// Which app and which phone a snapshot came from. The app reads its own values on the device and passes
// them in as primitives; each one passes a strict validator or becomes `unknown`. Nothing free-form ever
// reaches a snapshot (the device's name, the user's name and any other text have no way in).

import Foundation

public struct DiagIdentity: Equatable, Sendable {
    public static let unknownValue = "unknown"
    public static let simulatorModel = "simulator"

    public let app: ClientDiagSnapshot.App
    public let os: ClientDiagSnapshot.OS
    public let device: ClientDiagSnapshot.Device

    public static let unknown = DiagIdentity(
        appVersion: unknownValue, build: unknownValue, buildIdentity: .unknown,
        osFamily: unknownValue, osVersion: unknownValue, deviceModel: unknownValue)

    /// `osFamily` is `ios` or `ipados`; `deviceModel` is a hardware id such as `iPhone17,2`, or `simulator`.
    public init(
        appVersion: String, build: String, buildIdentity: BuildIdentity,
        osFamily: String, osVersion: String, deviceModel: String
    ) {
        app = .init(
            version: Self.isValidVersion(appVersion) ? appVersion : Self.unknownValue,
            build: Self.isValidBuild(build) ? build : Self.unknownValue,
            commit: buildIdentity.commit,
            dirty: buildIdentity.dirty)
        os = .init(
            family: DiagOSFamily(rawValue: osFamily) ?? .unknown,
            version: Self.isValidVersion(osVersion) ? osVersion : Self.unknownValue)
        device = .init(model: Self.isValidModel(deviceModel) || deviceModel == Self.unknownValue ? deviceModel : Self.unknownValue)
    }

    /// `^[0-9]{1,4}(\.[0-9]{1,4}){0,3}$`
    public static func isValidVersion(_ s: String) -> Bool {
        isDotted(s, components: 1...4, firstMaxDigits: 4, restMaxDigits: 4)
    }

    /// `^[0-9]{1,6}(\.[0-9]{1,4}){0,2}$`
    public static func isValidBuild(_ s: String) -> Bool {
        isDotted(s, components: 1...3, firstMaxDigits: 6, restMaxDigits: 4)
    }

    /// `^(iPhone|iPad)[0-9]{1,3},[0-9]{1,2}$`, or `simulator`.
    public static func isValidModel(_ s: String) -> Bool {
        if s == simulatorModel { return true }
        for prefix in ["iPhone", "iPad"] where s.hasPrefix(prefix) {
            let parts = s.dropFirst(prefix.count).split(separator: ",", omittingEmptySubsequences: false)
            return parts.count == 2 && isDigits(parts[0], 1...3) && isDigits(parts[1], 1...2)
        }
        return false
    }

    private static func isDotted(_ s: String, components: ClosedRange<Int>, firstMaxDigits: Int, restMaxDigits: Int) -> Bool {
        let parts = s.split(separator: ".", omittingEmptySubsequences: false)
        guard components.contains(parts.count) else { return false }
        return parts.enumerated().allSatisfy { i, p in isDigits(p, 1...(i == 0 ? firstMaxDigits : restMaxDigits)) }
    }

    private static func isDigits(_ s: Substring, _ length: ClosedRange<Int>) -> Bool {
        length.contains(s.utf8.count) && s.utf8.allSatisfy { $0 >= 0x30 && $0 <= 0x39 }
    }
}
#endif
