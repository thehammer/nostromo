# A2UI (vendored)

The [A2UI](https://github.com/a2ui-project/a2ui) Swift renderer sources, and the two
[swift-json-schema](https://github.com/ajevans99/swift-json-schema) targets they use, copied into the repo at
pinned revisions and built as an ordinary local Swift package (`Package.swift`, identity `a2ui`).
NostromoKit depends on it by path (`.package(path: "../A2UI")`), so both apps get it through NostromoKit.

**The rule: never edit anything under `a2ui/` or `swift-json-schema/`.** Those two directories are the output of
`scripts/vendor-a2ui.sh` and nothing else. Change a pin by editing the script and running it. `tests/vendor_policy`
fails if a file there differs from `MANIFEST.sha256`, and `scripts/vendor-a2ui.sh --check` refetches upstream and
proves the tree is exactly upstream plus generator output.

Why vendored and not a package dependency: A2UI's package runs a build-tool plugin (`A2UISchemaGeneratorPlugin`),
which command-line `xcodebuild` refuses without `-skipPackagePluginValidation` (the repo avoids that flag, see
`docs/ci.md`), and it is a 623 MB monorepo clone. Vendoring means no plugin, no macro, no new `xcodebuild` flag and
no large clone.

## Pins

These six lines are copied from `scripts/vendor-a2ui.sh`, the single source of truth; `tests/vendor_policy` checks
that they match.

```
A2UI_URL=https://github.com/a2ui-project/a2ui
A2UI_TAG=v0.12.0+swift
A2UI_REV=0c08d86cc0437474d860533096a1fe127f133e71
JSON_SCHEMA_URL=https://github.com/ajevans99/swift-json-schema
JSON_SCHEMA_TAG=v0.13.2
JSON_SCHEMA_REV=c0a9375ea9cd3fd47d875c98ed7f027ea61c03cb
```

`Shared/NostromoKit/Sources/NostromoKit/DescribedInterface/A2UIPin.swift` carries the A2UI tag and revision too.

## Upstream

### a2ui

- URL, tag, revision: the `A2UI_*` lines above. Protocol v1.0.
- Licence: Apache-2.0 (`a2ui/LICENSE`, copied). No NOTICE file upstream. Every source file keeps its Google
  copyright header.
- Taken (upstream paths kept under `a2ui/`): `LICENSE`; `swift/core/Sources/A2UIJSON`, `A2UICore`, `BasicCatalog`
  (including `Resources/PluralCategories.stringsdict`); `swift/swiftui/Sources/A2UISwiftUI`, `BasicCatalog`; upstream's
  `Package.swift`, renamed `Package.swift.upstream` (not a manifest; kept so a pin bump can diff upstream's target
  graph against ours).
- Left out: upstream's tests (they need Yams and the monorepo's conformance fixtures, and cover far more than we
  use); the schema generator (`A2UISchemaGenerator`) and its build-tool plugin, which run once, outside the build,
  in the vendoring script; every other directory of the monorepo.

### swift-json-schema

- URL, tag, revision: the `JSON_SCHEMA_*` lines above.
- Licence: MIT, Copyright (c) 2024 Austin Evans (`swift-json-schema/LICENSE`, copied). No NOTICE file; the sources
  carry no per-file headers.
- Taken (upstream paths kept under `swift-json-schema/`): `LICENSE`; `Sources/JSONSchema` (including
  `Resources/draft2020-12/**`) and `Sources/OrderedJSON`; upstream's `Package.swift` as `Package.swift.upstream`.
- Left out: the macro target `JSONSchemaMacro` and with it swift-syntax, `swift-docc-plugin` and
  swift-snapshot-testing (A2UI uses only `JSONSchema` and `OrderedJSON`); upstream's tests; `Documentation.docc`.

## Generated files

Two files are not upstream's bytes but upstream's generator's output for the pinned revision (what the plugin would
produce during a SwiftPM build, verified byte-identical), committed as is with no header added:

- `a2ui/swift/core/Sources/A2UIJSON/Generated/GeneratedA2UIJSONSchemas.swift`
- `a2ui/swift/core/Sources/BasicCatalog/Generated/GeneratedBasicCatalogComponents.swift`

The script builds the generator once and runs it for each target:

```
xcrun swiftc -O -parse-as-library swift/core/Tools/A2UISchemaGenerator/A2UISchemaGenerator.swift -o A2UISchemaGenerator
A2UISchemaGenerator --target A2UIJSON --repo-root <a2ui checkout> --output .../A2UIJSON/Generated/GeneratedA2UIJSONSchemas.swift
A2UISchemaGenerator --target BasicCatalog --repo-root <a2ui checkout> --output .../BasicCatalog/Generated/GeneratedBasicCatalogComponents.swift
```

## Local modifications

None. The only files that are not verbatim upstream are the two generated files above and the two renamed
`Package.swift.upstream` copies. `Package.swift` and this README are ours and sit beside the vendored directories,
not inside them.

## Remote dependency

`swift-collections` (`OrderedCollections`) is the only remote package: `.package(url:
"https://github.com/apple/swift-collections", exact: "1.2.1")`, revision `8c0c0a8b49e080e54e5e328cc552821ff07cd341`,
Apache-2.0 with the Swift runtime library exception. It is pinned exactly because 1.3.0 and later need Swift tools 6.2+
and enable experimental compiler features (1.7.x needs tools 6.4); 1.2.1 is tools 5.10 with no plugin, no macro and no
experimental features. Both committed `Package.resolved` files record it.

## Module names

Upstream's module names are kept (`A2UIJSON`, `A2UICore`, `BasicCatalog`, `A2UISwiftUI`, `BasicCatalogSwiftUI`,
`JSONSchema`, `OrderedJSON`). If a package ever brings swift-json-schema or another module with one of the names
`JSONSchema`, `OrderedJSON` or `BasicCatalog`, SwiftPM will refuse the clash: rename here then.

## Regenerating on a pin bump

1. Edit the pins at the top of `scripts/vendor-a2ui.sh` and run `scripts/vendor-a2ui.sh` (network and macOS needed).
   It fails loudly (exit 2) if upstream changed the generator's contract.
2. Review `git diff --stat`. Diff the two `Package.swift.upstream` files against their previous versions and update
   `Package.swift` here to match the target graph.
3. Update the pins in this README and the `Manifest SHA-256` line below (the script prints the new hash), in the same
   commit.
4. Update `A2UIPin.tag` and `A2UIPin.revision`, rerun the renderer's fixtures, and update `docs/third-party-notices.md`
   (check upstream's `LICENSE` again).
5. Run `scripts/vendor-a2ui.sh --check` and `python3 -m unittest discover -s tests/vendor_policy -v`.

Manifest SHA-256: 714d1c013290bbd1a82fe3a11e785121129d9d7f332defae813128f8d456946b
