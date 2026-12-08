// NostromoKit — InterfaceCatalogs.swift
//
// The catalogs a described interface may use, and nothing else: `List` (basic catalog id) and
// `KeyValueRow` (instruments catalog id). Anything else an interface names cannot resolve, counts an
// error, and the pane draws its fallback.

#if canImport(A2UISwiftUI)

import A2UICore
import A2UISwiftUI
import BasicCatalog

@MainActor
public enum InterfaceCatalogs {
    public static let basicID = BasicCatalog.catalogURI(version: .v10)
    public static let instrumentsID = KeyValueRow.catalogID

    public static let basic = Catalog<ComponentImplementation>(
        id: basicID, protocolVersion: .v10, components: [PaneList.implementation], functions: [])

    public static let instruments = Catalog<ComponentImplementation>(
        id: instrumentsID, protocolVersion: .v10, components: [KeyValueRow.implementation], functions: [])

    public static let all = [basic, instruments]
}

#endif
