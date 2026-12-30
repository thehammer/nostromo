import NostromoKit

/// The rules of auto mode as this Mac shows them. The text and its digest are NostromoKit's, the ones the phone
/// shows; a Mac adds the account it posts as and, for a work Mac, what a device cannot do there.
extension PerriAutoRules {
    static let workMacLine = "Your iPhone or iPad can see it and turn it off. Turning it on and keeping it on happen here."

    func macLines(account: String, hostEgress: PerriAutoHostEgress) -> [String] {
        lines(postsAs: account) + (hostEgress == .work ? [Self.workMacLine] : [])
    }
}
