// NostromoKit — DescribedInterfacePayload.swift
//
// The `interface` object of a `json_snapshot` frame: the daemon's version number and the three A2UI
// messages (createSurface, updateComponents, updateDataModel), each kept as a JSON string with
// sorted keys so two payloads with the same messages compare equal byte for byte. The surface id
// inside the messages is opaque here.

import Foundation

public struct DescribedInterfacePayload: Equatable, Sendable, Decodable {
    public let version: UInt64
    public let messages: [String]

    public init(version: UInt64, messages: [String]) {
        self.version = version
        self.messages = messages
    }

    private enum CodingKeys: String, CodingKey { case version, messages }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        version = try c.decode(UInt64.self, forKey: .version)
        let raw = try c.decode([RawJSON].self, forKey: .messages)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        messages = try raw.map { message in
            guard let text = String(data: try encoder.encode(message), encoding: .utf8) else {
                throw DecodingError.dataCorrupted(
                    .init(codingPath: [CodingKeys.messages], debugDescription: "message is not UTF-8"))
            }
            return text
        }
    }

    /// From `JSONSerialization` output (a dictionary with `version` and `messages`); nil if it does not decode.
    public init?(jsonObject: Any) {
        guard JSONSerialization.isValidJSONObject(jsonObject),
              let data = try? JSONSerialization.data(withJSONObject: jsonObject),
              let decoded = try? JSONDecoder().decode(DescribedInterfacePayload.self, from: data)
        else { return nil }
        self = decoded
    }

    /// From the JSON bytes of the `interface` object.
    public init?(data: Data) {
        guard let decoded = try? JSONDecoder().decode(DescribedInterfacePayload.self, from: data) else { return nil }
        self = decoded
    }
}

/// A JSON value that keeps its structure, so a message can be written back out with sorted keys.
private enum RawJSON: Codable {
    case null
    case bool(Bool)
    case int(Int64)
    case double(Double)
    case string(String)
    case array([RawJSON])
    case object([String: RawJSON])

    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if c.decodeNil() { self = .null }
        else if let v = try? c.decode(Bool.self) { self = .bool(v) }
        else if let v = try? c.decode(Int64.self) { self = .int(v) }
        else if let v = try? c.decode(Double.self) { self = .double(v) }
        else if let v = try? c.decode(String.self) { self = .string(v) }
        else if let v = try? c.decode([RawJSON].self) { self = .array(v) }
        else { self = .object(try c.decode([String: RawJSON].self)) }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case .null: try c.encodeNil()
        case .bool(let v): try c.encode(v)
        case .int(let v): try c.encode(v)
        case .double(let v): try c.encode(v)
        case .string(let v): try c.encode(v)
        case .array(let v): try c.encode(v)
        case .object(let v): try c.encode(v)
        }
    }
}
