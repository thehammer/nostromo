# Watch probe run sheet (THROWAWAY SPIKE — never merged)

Setup (the operator, by hand):
1. iPhone: Settings ▸ Privacy & Security ▸ Developer Mode on. Watch: Settings ▸ Privacy & Security ▸ Developer Mode on
   (appears after the watch has been connected to Xcode once).
2. `git fetch && git switch spike/apple-watch-probe`, open `iOS/Nostromo.xcodeproj`, select the `Nostromo` scheme and
   the iPhone, Run (Xcode's automatic signing registers the new watch bundle id under team `656WFH973S`; accept its
   prompts). Then select the `NostromoProbeWatch` scheme and the watch, Run. Allow local network access if asked on
   either device.
3. Open the phone app once so it sends the primary's address to the watch.

Runs (record each in the probe; the label list is in the app):
- **R1 home-phone-near:** phone in pocket, locked, Bluetooth on. Watch probe ▸ Reach ▸ Probe (the prefilled address;
  also the primary's LAN address if the prefilled one is a VPN address).
- **R2 home-wifi-phone-off:** on the phone, Settings ▸ Bluetooth off and Settings ▸ Wi-Fi off (not Control Centre).
  Wait 30 s. Watch ▸ Reach ▸ Probe both addresses. Turn them back on.
- **R3 away-cellular-phone-near-vpn-on:** away from home (phone on cellular), VPN connected on the phone, phone locked
  in pocket. Watch ▸ Reach ▸ Probe the VPN address. Then **R3b** the same with the VPN off.
- **R4 relay:** phone locked for at least 2 minutes, the iPhone app not opened in that time (swipe it away first).
  Watch ▸ Relay ▸ Ask iPhone, at home and once away with the VPN on.
- **R5 wrist:** Wrist ▸ Check on the wrist; take the watch off (it locks), unlock it with the passcode while off the
  wrist, Check; put it back on, turn Settings ▸ Passcode ▸ Wrist Detection off, Check; turn it back on.
- **R6 keys:** Keys ▸ make A and B; Sign A, Sign B (tick whether a passcode prompt appeared); Sign B with a
  wrist-detection context; "Sign A and B in 15 s" and take the watch off before 15 s.
- **R7 notification:** phone app ▸ Settings ▸ Watch probe ▸ Test notification in 15 s, lock the phone, watch on the
  wrist. On the watch: does it appear, with no buttons on the long look? (On Series 9 / Ultra 2 or later, double tap
  while viewing it: does anything happen?) Do not dismiss it on the watch. Unlock the phone: is it in Notification
  Center? Tap it: does the app open? Then repeat and **dismiss it on the watch**: is it gone from the phone too?
- Watch ▸ Send results to iPhone; phone ▸ Settings ▸ Watch probe ▸ Share, and paste into the planning session with the
  answers to R7 (typed).
