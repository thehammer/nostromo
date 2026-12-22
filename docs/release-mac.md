# Releasing the Mac app (Developer ID, notarization, Homebrew)

`scripts/release/mac-release.sh` builds the distributed Nostromo.app (the daemon and its helpers bundled inside),
signs it with a Developer ID certificate, notarizes and staples it, zips it, and renders the Homebrew cask.
You run it on your Mac (`make mac-notarized-release`). CI never runs it except as `--dry-run`, and the script
never uploads, never pushes to the tap and never publishes a release: those are the **human-only steps** below.

(The Makefile's `mac-release` target is the unsigned Release build that `make mac-install` uses. The notarized
release is `mac-notarized-release`.)

TestFlight (the iPhone app) is separate and unchanged: `docs/testflight.md`.

## Human-only steps

Nothing in this repo or its agents does these. Each is yours.

### One-time setup

1. **Certificate.** In the Apple Developer account, create a **Developer ID Application** certificate and install it
   in the login keychain.
2. **Notary profile.** Run `xcrun notarytool store-credentials <profile>` with an app-specific password or an API key.
   Put the profile name in your shell profile as `NOSTROMO_NOTARY_PROFILE`, and the certificate's common name as
   `NOSTROMO_DEVELOPER_ID`. Neither belongs in the repo, a commit message or a PR. (Optional:
   `NOSTROMO_GITHUB_REPO=owner/repo`; the default is parsed from `origin`.)
3. **Tap.** Create the public GitHub repository `<tap-owner>/homebrew-nostromo`. `dist/homebrew/README.md` says how it is laid out.

### Each release

4. Tag the release commit on `origin/main`: `git tag vX.Y.Z && git push origin vX.Y.Z`. Then
   `make mac-notarized-release-check` (one OK/FAIL line per precondition, no values), then `make mac-notarized-release`.
   Pass the previous release's zip to stop on a changed signing identity:
   `make mac-notarized-release ARGS="--previous-zip /path/to/Nostromo-<previous>.zip"`.
   - **TODO (distribution M3):** `--previous-zip` runs `scripts/release/check-signing-stability.sh`, which is not in the
     repo until M3 merges. Until then the script refuses `--previous-zip` rather than skip the check.
5. Create the GitHub release for the tag and upload `dist/homebrew/out/Nostromo-X.Y.Z.zip`.
6. Copy `dist/homebrew/out/nostromo.rb` into the tap as `Casks/nostromo.rb`, commit and push.
7. **Verify on a real Mac** that never had Nostromo (DM4-7), and run M3's DM3-6 checks:
   `brew tap <tap-owner>/nostromo && brew install --cask nostromo`; open the app, expecting no Gatekeeper warning;
   `spctl -a -vv /Applications/Nostromo.app` says "Notarized Developer ID";
   `brew uninstall --cask nostromo` leaves no process and no listening port; `brew uninstall --zap --cask nostromo`
   leaves none of the paths listed below.

### The app's version

The script stops if the built app's `CFBundleShortVersionString` differs from the release version, and a real run
refuses a `--version` that is not the `vX.Y.Z` tag at HEAD. The app's version lives in `macOS/Nostromo/Info.plist`:
set `CFBundleShortVersionString` to `X.Y.Z`, commit and merge it to `main`, and only then tag `vX.Y.Z` (step 4).
If the two disagree the script stops after the build; fix the plist and re-tag.

## What the script does

`--dry-run` prints this sequence (credentials as `$NOSTROMO_DEVELOPER_ID`, never their values; a real run does print the certificate name, because
`xcodebuild`, `codesign` and `spctl` echo it) and runs none of it:

1. `cargo build --release` with `NOSTROMO_BUILD_FLAVOR=distributed` for the helpers; `xcodebuild` Release with the
   identity, hardened runtime and `--timestamp` (a secure timestamp, required for notarization; `make mac-install`'s
   offline `--timestamp=none` is the from-source path).
2. `codesign` each helper in `Contents/Helpers`, then the app, then `codesign --verify --deep --strict`.
3. `ditto` to a zip, `xcrun notarytool submit --keychain-profile ... --wait`, `xcrun stapler staple`, then `spctl -a -vv`
   (only after stapling), then re-zip so the ticket is inside the download, and the SHA-256.
4. With `--previous-zip`, `check-signing-stability.sh old new`; a mismatch stops the release.
5. Render `dist/homebrew/nostromo.rb.template` into `dist/homebrew/out/nostromo.rb` (git-ignored).

**First real run: a known risk.** The `xcodebuild` step uses manual signing with a Developer ID identity and no team
id, which Xcode may refuse. If it does, build ad hoc (`CODE_SIGN_IDENTITY=-`) and let the script's own `codesign`
steps sign everything afterwards: they sign every helper and the app regardless. The build flags are untested without a
real certificate, so they have not been changed here.

`--check` runs no build: it reports, per line, whether HEAD is `origin/main`, the tree is clean, a `vX.Y.Z` tag is at
HEAD, the environment variables are set and `xcrun notarytool` exists. It never prints a value.

## The zap list (B8's contract)

`brew uninstall --zap --cask nostromo` removes exactly the paths in `dist/homebrew/zap-paths.txt`. That file is the one
list: the cask is rendered from it, and `tests/mac_release` fails if the cask, this page or the code's paths disagree.
Today it is:

- `~/.config/nostromo`
- `~/.nostromo`
- `~/.nostromo-spaces`
- `~/.cache/nostromo`
- `~/.cache/nostromd`
- `~/Library/Application Support/nostromo`
- `~/Library/Application Support/Nostromo`
- `~/Library/Preferences/dev.nostromo.mac.plist`
- `~/Library/Caches/dev.nostromo.mac`
- `~/Library/HTTPStorages/dev.nostromo.mac`
- `~/Library/Saved Application State/dev.nostromo.mac.savedState`
- `~/Library/WebKit/dev.nostromo.mac`

`~/Library/WebKit/dev.nostromo.mac` holds the browser pane's saved sign-ins (the persistent
`WKWebsiteDataStore(forIdentifier:)` in `BrowserProfile.swift`). The exact folder name is confirmed during DM4-7 on a real Mac.

`~/.claude/activity.jsonl` is written by the bundled `nostromo-activity-hook`. It is intentionally **not** zapped: it
lives in Claude Code's own folder, not Nostromo's.

`~/.nostromo-spaces` holds the working folders of conversations that have no codebase, so `--zap` deletes that work.
`uninstall` (without `--zap`) stops the bundled launch agent (`dev.nostromo.nostromd.app`) and quits the app
(`dev.nostromo.mac`), and touches none of these.

When the app or daemon starts writing a new path under the home directory, add it to `zap-paths.txt` and to the list above.
