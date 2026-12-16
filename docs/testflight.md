# TestFlight for the iPhone / iPad app

Internal testing only: no App Review, no public listing. What it gives you over a build from Xcode:
over-the-air updates to your devices, and Apple's **production** push endpoint.

`scripts/testflight.sh` archives, verifies, exports and uploads (`make testflight`). You run it on your Mac. CI never
runs it and never calls Apple: CI's only part is an unsigned archive check (see the end).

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
7. **Xcode** is signed in (Settings, Accounts) to the team that owns the bundle id. The export is signed
   through that Apple ID session, which creates the distribution profile; the API key is not used for signing,
   only for the upload.

## Each release

```
git checkout main && git pull
make testflight-check                # one OK/FAIL line per precondition; nothing is built or sent
make testflight                      # archive, verify, export, upload
```

`make testflight-check` is `scripts/testflight.sh --check`: HEAD is `origin/main` and up to date, no tracked
edits, `ASC_KEY_ID`, `ASC_ISSUER_ID` and `ASC_KEY_PATH` set, the key file present with mode 0600 under its
Apple filename, an upload tool present, and at least 10 GB of free disk (an archive needs several GB). It
prints no value, and it cannot tell whether Xcode is signed in to the team, so it says so: look in Settings,
Accounts. If it lists tracked edits, set them aside with `git stash` (then `git stash pop`); do not discard them.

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
* both `PrivacyInfo.xcprivacy` files and the encryption declaration are inside the archive;
* the exported app is signed with `aps-environment = production`.

**Versions.** `MARKETING_VERSION` lives in `iOS/Version.xcconfig` only and is shared by the app, the extension
and the tests. The build number is `git rev-list --count HEAD` (`scripts/testflight.sh build-number`), passed
at archive time as `CURRENT_PROJECT_VERSION`; it is never committed, so every new commit on main gives a
higher number. A branch build (`--allow-branch`) counts that branch's commits, so it can collide with a main
build of the same count: build from main when you can.

The archive is exported once, signed by the Xcode account; the upload then sends that `.ipa` with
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
  Resources build phase, or was removed. Both bundles need one.
* **Duplicate build number** (App Store Connect rejects the upload): the number was already used, usually a
  branch build with the same commit count. Land a commit on main and run again.
* **`aps-environment` is not `production`**: the export did not use the distribution profile; check that
  Xcode is signed in to the right team and run again.
* **Refuses a loose key file**: `chmod 600` it.
* **Refuses the key file's name** (`rename the key file to the name Apple gave it`): the file must be called
  `AuthKey_<key id>.p8` for the `ASC_KEY_ID` you set.
* **`Cloud signing permission error` / `No signing certificate "iOS Distribution" found`**: this means an old
  version of the script, or an upload attempted with `xcodebuild -exportArchive -authenticationKey*`.
  Xcode uses cloud-managed signing for an export authenticated with an API key, which Apple allows only for
  an Admin key. Do not create an Admin key: update the script (it exports with the signed-in Xcode account and
  uploads with `altool`, which an App Manager key can do).
* **A new required-reason API in the code** fails `tests/ios_policy` until its category (and an Apple-listed
  reason code) is added to both `PrivacyInfo.xcprivacy` files.

## CI

The `iOS simulator build` job also runs an unsigned Release archive (`CODE_SIGNING_ALLOWED=NO`) and checks
it with `scripts/ios_archive_check.py`: manifests in the archive, matching versions, the encryption
declaration, the entitlements file. No signing, no upload, no Apple.
