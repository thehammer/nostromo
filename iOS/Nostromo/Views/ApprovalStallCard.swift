// Nostromo iOS — ApprovalStallCard.swift
//
// A tool-permission prompt of the focus, as the host told it: "Claude wants to run <tool>:
// <target>. Approve it on <host>." and then "Approved on <host>" / "Denied on <host>". It has no
// control of any kind (PRD A19, D2): the phone never approves.

import SwiftUI
import NostromoKit

struct ApprovalStallCard: View {
    let stall: ApprovalStall
    let host: String
    /// Whether this device may answer it: only said when the host says so, to explain why not.
    var gate: ApprovalsGate = .unknown
    /// Where it stands among the prompts this phone may answer: a later one says so, and nothing else.
    var place: ApprovalSequence.Place = .elsewhere

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: icon)
                .imageScale(.small)
                .foregroundStyle(.secondary)
            Text(text)
                .font(.subheadline)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.secondary.opacity(0.1))
        .clipShape(RoundedRectangle(cornerRadius: 10))
        .accessibilityElement(children: .combine)
    }

    private var text: String {
        switch stall.state {
        case .approved: return HostedChatCopy.approvedOnHost(host)
        case .denied:   return HostedChatCopy.deniedOnHost(host)
        case .waiting, .unknown:
            if case .next(let position, let count) = place, gate == .open {
                return ApprovalSequence.nextText(position: position, of: count)
            }
            switch gate {
            case .switchedOff: return ActCopy.approvalsOff(host: host)
            case .focusClosed: return ActCopy.keptOnHost(host)
            case .open, .notAccepted, .unknown:
                return HostedChatCopy.stallBody(tool: stall.tool, target: stall.target, host: host)
            }
        }
    }

    private var icon: String {
        switch stall.state {
        case .approved: return "checkmark.circle"
        case .denied:   return "xmark.circle"
        case .waiting, .unknown: return "hourglass"
        }
    }
}
