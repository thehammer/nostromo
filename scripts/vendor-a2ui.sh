#!/usr/bin/env bash
# Vendor the pinned A2UI Swift sources (and the two swift-json-schema targets they use) into
# Shared/A2UI, run upstream's schema generator once outside any build, and write the manifest.
#
#   scripts/vendor-a2ui.sh           rewrite Shared/A2UI/{a2ui,swift-json-schema} and MANIFEST.sha256
#   scripts/vendor-a2ui.sh --check   do the same into a temporary directory and diff it with the
#                                    committed tree; exit 1 on any difference
#
# Needs network (git fetch of the two pinned revisions) and macOS (`xcrun swiftc` builds the
# generator). It is a maintainer and reviewer tool: the offline drift check is
# tests/vendor_policy. See Shared/A2UI/README.md for the procedure on a pin bump.
set -euo pipefail

# Pins: the single source of truth. Shared/A2UI/README.md and tests/vendor_policy are checked
# against these lines.
A2UI_URL=https://github.com/a2ui-project/a2ui
A2UI_TAG=v0.12.0+swift
A2UI_REV=0c08d86cc0437474d860533096a1fe127f133e71
JSON_SCHEMA_URL=https://github.com/ajevans99/swift-json-schema
JSON_SCHEMA_TAG=v0.13.2
JSON_SCHEMA_REV=c0a9375ea9cd3fd47d875c98ed7f027ea61c03cb

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="$REPO/Shared/A2UI"

mode="write"
case "${1:-}" in
  "") ;;
  --check) mode="check" ;;
  *) echo "usage: $0 [--check]" >&2; exit 2 ;;
esac

SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/vendor-a2ui.XXXXXX")"
trap 'rm -rf "$SCRATCH"' EXIT

# fetch_pinned <url> <rev> <dir>: a repository in <dir> whose FETCH_HEAD is exactly <rev>.
fetch_pinned() {
  local url="$1" rev="$2" dir="$3"
  mkdir -p "$dir"
  git -C "$dir" init -q
  git -C "$dir" fetch -q --depth 1 "$url" "$rev"
  local got
  got="$(git -C "$dir" rev-parse FETCH_HEAD)"
  if [ "$got" != "$rev" ]; then
    echo "error: $url fetched $got, expected $rev" >&2
    exit 1
  fi
}

OUT="$SCRATCH/out"                     # stands in for Shared/A2UI
A2UI_GIT="$SCRATCH/a2ui.git"
JSON_GIT="$SCRATCH/swift-json-schema.git"
GEN_ROOT="$SCRATCH/generator-root"     # what the generator treats as the a2ui repo root
mkdir -p "$OUT/a2ui" "$OUT/swift-json-schema" "$GEN_ROOT"

fetch_pinned "$A2UI_URL" "$A2UI_REV" "$A2UI_GIT"
fetch_pinned "$JSON_SCHEMA_URL" "$JSON_SCHEMA_REV" "$JSON_GIT"

# Exactly the listed paths, nothing else.
git -C "$A2UI_GIT" archive FETCH_HEAD -- \
  LICENSE \
  swift/core/Sources/A2UIJSON \
  swift/core/Sources/A2UICore \
  swift/core/Sources/BasicCatalog \
  swift/swiftui/Sources/A2UISwiftUI \
  swift/swiftui/Sources/BasicCatalog | tar -x -C "$OUT/a2ui"
git -C "$A2UI_GIT" show FETCH_HEAD:Package.swift > "$OUT/a2ui/Package.swift.upstream"

git -C "$JSON_GIT" archive FETCH_HEAD -- \
  LICENSE Sources/JSONSchema Sources/OrderedJSON | tar --exclude '*/Documentation.docc*' -x -C "$OUT/swift-json-schema"
git -C "$JSON_GIT" show FETCH_HEAD:Package.swift > "$OUT/swift-json-schema/Package.swift.upstream"

# Guard the generator's contract: a pin bump that changed it must fail loudly, not regenerate
# something subtly different.
PLUGIN_PATH=swift/core/Plugins/A2UISchemaGeneratorPlugin/A2UISchemaGeneratorPlugin.swift
plugin_uses="$(grep -c 'plugins: \["A2UISchemaGeneratorPlugin"\]' "$OUT/a2ui/Package.swift.upstream" || true)"
if [ "$plugin_uses" != 2 ]; then
  echo "error: upstream Package.swift names plugins: [\"A2UISchemaGeneratorPlugin\"] $plugin_uses times, expected 2." >&2
  echo "The generator's contract changed; review upstream's Package.swift before vendoring this pin." >&2
  grep -n 'plugins:' "$OUT/a2ui/Package.swift.upstream" >&2 || true
  exit 2
fi
plugin_src="$(git -C "$A2UI_GIT" show "FETCH_HEAD:$PLUGIN_PATH")"
case_lines="$(printf '%s\n' "$plugin_src" | grep -E '^\s*case "[A-Za-z0-9]+":' | sed -E 's/^[[:space:]]+//')"
expected_cases='case "A2UIJSON":
case "BasicCatalog":'
outputs="$(printf '%s\n' "$plugin_src" | grep -E 'outputFileName = "' | sed -E 's/^[[:space:]]+//')"
expected_outputs='outputFileName = "GeneratedA2UIJSONSchemas.swift"
outputFileName = "GeneratedBasicCatalogComponents.swift"'
if [ "$case_lines" != "$expected_cases" ] || [ "$outputs" != "$expected_outputs" ]; then
  echo "error: $PLUGIN_PATH no longer maps only A2UIJSON -> GeneratedA2UIJSONSchemas.swift and" >&2
  echo "BasicCatalog -> GeneratedBasicCatalogComponents.swift. It now has:" >&2
  printf '%s\n%s\n' "$case_lines" "$outputs" >&2
  exit 2
fi

# The generator reads the specification and catalogs from a repo root: give it just those.
git -C "$A2UI_GIT" archive FETCH_HEAD -- \
  specification/v0_9_1/json specification/v1_0/json \
  catalogs/basic/v0_9_1 catalogs/basic/v1 \
  swift/core/Tools/A2UISchemaGenerator | tar -x -C "$GEN_ROOT"

xcrun swiftc -O -parse-as-library \
  "$GEN_ROOT/swift/core/Tools/A2UISchemaGenerator/A2UISchemaGenerator.swift" \
  -o "$SCRATCH/A2UISchemaGenerator"

generate() { # <target> <output file name>
  local dest_dir="$OUT/a2ui/swift/core/Sources/$1/Generated"
  mkdir -p "$dest_dir"
  "$SCRATCH/A2UISchemaGenerator" --target "$1" --repo-root "$GEN_ROOT" --output "$dest_dir/$2"
}
generate A2UIJSON GeneratedA2UIJSONSchemas.swift
generate BasicCatalog GeneratedBasicCatalogComponents.swift

# MANIFEST.sha256: `shasum -c` format, paths relative to Shared/A2UI.
(cd "$OUT" && find a2ui swift-json-schema -type f | LC_ALL=C sort | xargs shasum -a 256) \
  > "$OUT/MANIFEST.sha256"

if [ "$mode" = "check" ]; then
  status=0
  echo "pinned: a2ui $A2UI_TAG ($A2UI_REV), swift-json-schema $JSON_SCHEMA_TAG ($JSON_SCHEMA_REV)"
  # The README's pin block must name the same URLs, tags and revisions as the lines above.
  for line in "A2UI_URL=$A2UI_URL" "A2UI_TAG=$A2UI_TAG" "A2UI_REV=$A2UI_REV" \
              "JSON_SCHEMA_URL=$JSON_SCHEMA_URL" "JSON_SCHEMA_TAG=$JSON_SCHEMA_TAG" \
              "JSON_SCHEMA_REV=$JSON_SCHEMA_REV"; do
    if ! grep -qxF -- "$line" "$TARGET/README.md"; then
      echo "DRIFT: Shared/A2UI/README.md does not contain the pin line: $line" >&2
      status=1
    fi
  done
  for part in a2ui swift-json-schema; do
    diff -r "$OUT/$part" "$TARGET/$part" || status=1
  done
  diff "$OUT/MANIFEST.sha256" "$TARGET/MANIFEST.sha256" || status=1
  if [ "$status" = 0 ]; then
    echo "ok: Shared/A2UI is exactly upstream ($A2UI_REV, $JSON_SCHEMA_REV) plus generator output"
  else
    echo "DRIFT: Shared/A2UI differs from a fresh vendoring of the pinned revisions" >&2
  fi
  exit "$status"
fi

rm -rf "$TARGET/a2ui" "$TARGET/swift-json-schema"
mkdir -p "$TARGET"
cp -R "$OUT/a2ui" "$TARGET/a2ui"
cp -R "$OUT/swift-json-schema" "$TARGET/swift-json-schema"
cp "$OUT/MANIFEST.sha256" "$TARGET/MANIFEST.sha256"

echo "Vendored a2ui $A2UI_TAG ($A2UI_REV), swift-json-schema $JSON_SCHEMA_TAG ($JSON_SCHEMA_REV)"
echo "MANIFEST.sha256 sha256: $(shasum -a 256 "$TARGET/MANIFEST.sha256" | cut -d' ' -f1)"
echo "Update Shared/A2UI/README.md (Manifest SHA-256, pins) in the same commit."
