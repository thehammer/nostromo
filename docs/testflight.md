# TestFlight for the iPhone / iPad and Apple TV apps

Internal testing only: no App Review, no public listing. What it gives you over a build from Xcode:
over-the-air updates to your devices, and Apple's **production** push endpoint.

`scripts/testflight.sh` archives, verifies, exports and uploads (`make testflight`). You run it on your Mac. CI never
runs it and never calls Apple: CI's only part is an unsigned archive check (see the end). Everything here is about the
iOS app unless it says [tvOS](#tvos).

## One-time setup

1. **App record.** In App Store Connect, create an app record for the bundle id `com.hammer.nostromo.ios`
   (the notification extension, `com.hammer.nostromo.ios.NotificationService`, needs no record of its own).
2. **Agreements.** Accept the agreements App Store Connect asks for. Uploads are refused until you have.
3. **API key.** In Users and Access, Integrations, create an App Store Connect API key with the
   **App Manager** role (that is all an upload needs: never create an Admin key for this). Download the
   `.p8` once (Apple will not show it again), keep it **outside the repo**, `chmod 600` it, and **keep the
   name Apple gave it**, `AuthKey_<key id>.p8` (the upload tool finds the key by that name). Note its key id
   and the issuer id shown on that page.
4. **Environment.** In your shell profile (not in the repo):
   `export ASC_KEY_ID=...`, `export ASC_ISSUER_ID=...`, `export ASC_KEY_PATH=/path/to/the/key.p8`.
5. **Tester.** Under the app's TestFlight tab, add yourself as an internal tester (an App Store Connect user).
6. **Encryption answer.** The app declares `ITSAppUsesNonExemptEncryption = NO` because it uses only the
   operating system's encryption (HTTPS through `URLSession`, CryptoKit hashing and signing, the Keychain).
   Confirm that answer when App Store Connect asks on the first build.
7. **Signing (no Xcode account needed).** The export is signed manually, from the login keychain and two
   installed profiles; Xcode's Apple sign-in is never used, and the API key is not used for signing (Apple
   allows cloud signing only for an Admin key).
   * Create an **Apple Distribution** certificate (Keychain Access ▸ Certificate Assistant ▸ Request a
     Certificate From a Certificate Authority, saved to disk; then developer.apple.com ▸ Certificates ▸ +).
     Install the `.cer` into the **login** keychain
     (`security import file.cer -k ~/Library/Keychains/login.keychain-db`). `security find-identity -v -p
     codesigning` must then list "Apple Distribution: Name (TEAMID)": that needs the private key from the same Mac.
   * Create two **App Store Connect** provisioning profiles, one for `com.hammer.nostromo.ios` and one for
     `com.hammer.nostromo.ios.NotificationService`, both with that certificate. The app's App ID needs Push
     Notifications, App Groups and Time Sensitive Notifications; the extension needs the App
     Group. Download both and double-click each to install it.
   * Set, in your shell profile: `export NOSTROMO_DIST_IDENTITY="Apple Distribution: Name (TEAMID)"`,
     `export NOSTROMO_PROFILE_APP="<the app profile's name>"`, `export NOSTROMO_PROFILE_NSE="<the extension profile's name>"`.
   * Another Mac: export the certificate with its private key as a `.p12` (strong passphrase), move it yourself,
     import it into that Mac's login keychain, delete the file, and copy the two profiles.
   * Profiles expire after a year and need re-downloading when capabilities change; `make testflight-check`
     says whether the certificate and both profiles are present and unexpired.

## The watch app

**The watch app is not in the iOS upload yet.** The iOS app embeds it in every other build (Xcode, the simulator,
dev installs, pull request checks), but an upload needs App Store profiles for it. Until you set them up,
`scripts/testflight.sh` archives a temporary copy of HEAD (under the output directory, removed afterwards) in which
the iOS app neither depends on nor embeds `NostromoWatch`, so the watch app and everything inside it is not built,
signed or shipped. The committed project is not changed. The script prints a `watch app:` line saying which shape
this build is, and stops if the exported app does not match it.

To include it:

1. At developer.apple.com, create two App IDs: `com.hammer.nostromo.ios.watchkitapp` (the watch app) and
   `com.hammer.nostromo.ios.watchkitapp.widgets` (its widgets; only needed once the project has a
   `NostromoWatchWidgets` target). Give each the App Groups capability with the shared app group
   `group.com.hammer.nostromo.ios`.
2. Create an **App Store Connect** provisioning profile for each, with the same Apple Distribution certificate.
   Download them and double-click each to install it.
3. In your shell profile: `export NOSTROMO_PROFILE_WATCH="<the watch app profile's name>"` and
   `export NOSTROMO_PROFILE_WATCH_WIDGETS="<the widgets profile's name>"`. Set both or neither: with only one, the
   script stops and names the missing one. While the project has no widgets target, the first is enough.
4. **App icon (not done yet).** The watch app has no app icon, so App Store Connect is likely to reject an upload
   that includes it. Add one before turning it on.

## Each release

```
git checkout main && git pull
make testflight-check                # one OK/FAIL line per precondition; nothing is built or sent
make testflight                      # archive, verify, export, upload
```

`make testflight-check` is `scripts/testflight.sh --check`: HEAD is `origin/main` and up to date, no tracked
edits, `ASC_KEY_ID`, `ASC_ISSUER_ID` and `ASC_KEY_PATH` set, the key file present with mode 0600 under its
Apple filename, an upload tool present, the signing variables set (and, for the watch app, both of its variables or
neither), the distribution certificate in the keychain,
each profile installed and unexpired, and at least 10 GB of free disk (an archive needs several GB). It
prints no value. If it lists tracked edits, set them aside with `git stash` (then `git stash pop`); do not discard them.

Other forms: `scripts/testflight.sh --dry-run` (what it would do, touches nothing) and
`scripts/testflight.sh --no-upload` (archive, verify, export; nothing leaves the Mac). `make testflight
ARGS=--no-upload` passes them through.

**When to ship.** After a batch of iOS or Shared changes has merged to main: `scripts/testflight.sh
--since-last` (read-only, no network) says how many commits on `origin/main` since the last upload touched
`iOS/` or `Shared/` (the paths the app is built from) and lists up to ten subjects. It reads
`~/.nostromo/testflight/last-upload.json`, which a successful upload writes (commit, build number,
marketing version and time; never a key id, issuer id or path). `git fetch` first for a current count.

What it checks before it lets anything go:

* the archive's `NostromoBuildCommit` is HEAD and `NostromoBuildDirty` is `0`, so the build reports a clean commit;
* the app and the extension have the same version and build number;
* the watch app is absent when it was left out, and present when it was included;
* the app's and the extension's `PrivacyInfo.xcprivacy` and the encryption declaration are inside the archive;
* the exported app is signed with `aps-environment = production`.

**Versions.** `MARKETING_VERSION` lives in `iOS/Version.xcconfig` only and is shared by the app, the extension
and the tests. The build number is `git rev-list --count HEAD` (`scripts/testflight.sh build-number`), passed
at archive time as `CURRENT_PROJECT_VERSION`; it is never committed, so every new commit on main gives a
higher number. A branch build (`--allow-branch`) counts that branch's commits, so it can collide with a main
build of the same count: build from main when you can.

The archive is signed at archive time with the Distribution certificate, each target using its own profile (an
unsigned archive loses the app's entitlements and the export is rejected), then exported once with manual signing
(above); the upload then sends that `.ipa` with
`xcrun altool --upload-app` (`xcrun iTMSTransporter` if this Xcode's altool cannot upload; if neither is there
the script stops before the archive and says so). The script reads the key file by path only and never prints
the key, its id or the issuer id. `altool` takes the key id and issuer on its command line, so other users of
the same Mac can see them in `ps` while the upload runs: acceptable on a single-user workstation. An upload
failure's output goes to `iOS/build/testflight/upload.log` (untracked) rather than the terminal.

## What changes for a TestFlight build

* **Push goes through Apple's production endpoint.** A development build (from Xcode) registers with the
  sandbox endpoint; a TestFlight build with the production one. The device token differs, so open the
  TestFlight build and let it register; the server must store the new token, because the development
  token will not work for it.
* **Install over the existing app.** The first TestFlight install replaces the Xcode-installed app (same
  bundle id), keeping its Keychain items and settings. Do not delete the app first.
* **Builds expire after 90 days.** Upload a fresh one before then. The script reminds you at the end.
* Processing after upload takes a few minutes; the build then shows in TestFlight on your devices.

## Troubleshooting

* **Version mismatch** (`version mismatch: app '0.1', extension ...`): a target set its own
  `MARKETING_VERSION`. Remove it; `iOS/Version.xcconfig` is the only place. `tests/ios_policy` catches this.
* **Missing manifest** (`has no PrivacyInfo.xcprivacy inside the archive`): the file is not in the target's
  Resources build phase, or was removed. The app, the extension and the TV app each need one.
* **Duplicate build number** (App Store Connect rejects the upload): the number was already used, usually a
  branch build with the same commit count. Land a commit on main and run again.
* **`aps-environment` is not `production`**: the export did not use the distribution profile; check that
  the profile names point at App Store profiles for this app and run `make testflight-check`.
* **Refuses a loose key file**: `chmod 600` it.
* **Refuses the key file's name** (`rename the key file to the name Apple gave it`): the file must be called
  `AuthKey_<key id>.p8` for the `ASC_KEY_ID` you set.
* **`Cloud signing permission error` / `No signing certificate "iOS Distribution" found`**: an old script,
  or an export tried with `xcodebuild -exportArchive -authenticationKey*`. Cloud signing needs an Admin key,
  which we do not create; the script signs manually from the keychain instead.
* **`No profile for team … matching …`**: the profile name in `NOSTROMO_PROFILE_APP`/`_NSE` does not match an
  installed profile exactly, or the profile does not include the certificate.
* **A new required-reason API in the code** fails `tests/ios_policy` until its category (and an Apple-listed
  reason code) is added to the `PrivacyInfo.xcprivacy` of each bundle that uses it (the app and the extension
  carry the same list; `NostromoKit` code counts for the TV app too).

## tvOS

`scripts/testflight.sh --platform tvos` does the same for the Apple TV app (scheme `NostromoTV`). It reads the same
bundle id as the iOS app, so one App Store Connect record carries both (universal purchase; docs/tv-app.md).
Without `--platform` the script builds the iOS app, as before.

### One-time setup

The iOS setup above (record, agreements, API key, environment, tester, Distribution certificate) is shared. In addition:

1. **Platform.** In App Store Connect, open the existing app record and add the **tvOS** platform to it. Do not
   create a second record.
2. **Profile.** At developer.apple.com, create a **tvOS App Store** provisioning profile for the app's bundle id
   (`com.hammer.nostromo.ios`) with the same Apple Distribution certificate. Download it and double-click it to install.
   The iOS app's profile does not work: it has the same bundle id but another platform. The TV app has no
   extensions, so this is the only profile.
3. **Environment.** In your shell profile: `export NOSTROMO_PROFILE_TV="<the tvOS profile's name>"`.
4. **SDK.** The tvOS platform must be installed in Xcode (Settings, Components). `xcodebuild -showsdks` can list
   the SDK before the platform component is downloaded, so install it even if the check passes.
5. **Privacy manifest.** Nothing to do: `iOS/NostromoTV/PrivacyInfo.xcprivacy` is in the `NostromoTV` target's
   Resources and declares the app's one required-reason API, `UserDefaults` (`CA92.1`; the TV app has no app group).

### Each release

```
git checkout main && git pull
make testflight-tv-check             # one OK/FAIL line per precondition; nothing is built or sent
make testflight-tv                   # archive, verify, export, upload
```

`ARGS=` passes `--no-upload`, `--allow-branch` or `--dry-run` through, and `scripts/testflight.sh --platform tvos
--since-last` counts the commits since the last **tvOS** upload that touched `iOS/NostromoTV`, the Xcode project,
`iOS/Version.xcconfig` or `Shared/`. The tvOS dry run shows the signing variables by name, not by value.

* **Build numbers are shared.** iOS and tvOS builds of one commit carry the same number (the commit count). App
  Store Connect requires a number to be unique per platform only, so sharing is valid, and one number then names
  one commit on both.
* **Records are separate.** `last-upload.json` holds one entry per platform, so an iOS upload never marks tvOS as
  done. A record written before this was added is read as the iOS one.
* **Separate output.** The tvOS archive, export and `upload.log` are in `iOS/build/testflight-tv`.
* **What is checked.** The archive's build number, privacy manifest and encryption declaration. The TV target stamps no build commit,
  so the clean-tree and `origin/main` guards are what tie the build to a commit; it has no push, app group or
  extension, so no entitlement is checked.

### Getting the build onto an Apple TV

1. On the Apple TV, install **TestFlight** from the tvOS App Store.
2. Sign in to it with the same Apple ID as your internal tester.
3. When App Store Connect has finished processing the upload, accept the build in TestFlight and install it.

Builds expire after 90 days, as on iOS.

### If App Store Connect rejects a tvOS build

* **Missing API declaration** (`ITMS-91053`): add the category and an Apple-listed reason code to
  `iOS/NostromoTV/PrivacyInfo.xcprivacy`.
* **Icon or Top Shelf image**: the images in `iOS/NostromoTV/Assets.xcassets` are placeholders (docs/tv-app.md).
* A failed upload's output is in `iOS/build/testflight-tv/upload.log`; a later processing problem arrives by email.

## CI

The `iOS simulator build` job also runs an unsigned Release archive (`CODE_SIGNING_ALLOWED=NO`) and checks
it with `scripts/ios_archive_check.py`: manifests in the archive, matching versions, the encryption
declaration, the entitlements file. A second unsigned archive, from the copy without the watch app
(`scripts/ios_without_watch.py`), checks that it succeeds and holds no `Watch/` directory. No signing, no upload, no Apple. It runs on pull requests that touch a packaging path
(the iOS project, version, `Info.plist`, entitlements, privacy manifests, the archive scripts; [ci.md](ci.md), "The `bundle`
and `archive` gates") and on every scheduled full run of `main`. A pull request that changes only `scripts/testflight.sh` or
`scripts/ExportOptions.plist` does not run it, because the iOS job itself is skipped then.
