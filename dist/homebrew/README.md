# Homebrew cask for Nostromo

The cask is served from the operator's own tap first, and moves to homebrew-cask core later.

- `nostromo.rb.template`: the cask with placeholders. `scripts/release/mac-release.sh` fills in the version, SHA-256,
  GitHub repo and the zap list (`zap-paths.txt`) and writes `dist/homebrew/out/nostromo.rb` (git-ignored).
- `zap-paths.txt`: every path the app and daemon write under the home directory. One list, shared with the docs and tests.

## The tap

A tap is a GitHub repository named `homebrew-<name>`:

```
<tap-owner>/homebrew-nostromo
└── Casks/
    └── nostromo.rb        # the rendered cask, copied here by hand for each release
```

Users install with:

```
brew tap <tap-owner>/nostromo
brew install --cask nostromo
```

or the one-liner `brew install --cask <tap-owner>/nostromo/nostromo`. `brew upgrade --cask nostromo` picks up a new
`version` once the tap has it. The cask sets `auto_updates false` until the app updates itself.

## Later: homebrew-cask core

Submitting to homebrew-cask core needs the cask to pass `brew audit --cask --new` and the app to meet their notability bar.
When that happens the cask moves there unchanged (minus the tap name), and the tap is retired.

See `docs/release-mac.md` for the release steps, including the ones only the operator can do.
