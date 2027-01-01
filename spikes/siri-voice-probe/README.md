# Voice Probe (throwaway, never merged)

A small iPhone app that tests what Siri and the Keychain allow, mostly on a locked phone. It has no
network code and its own bundle id, so it cannot send anything or reach another app's keys.

## Install

From a clean clone, on a Mac with Xcode 26 and an iPhone on iOS 26 or later with a passcode and Face ID:

1. `git checkout spike/siri-voice-probe`
2. `open spikes/siri-voice-probe/VoiceProbe.xcodeproj`
3. Select the `VoiceProbe` target, then **Signing & Capabilities**, and choose your team (automatic signing).
4. Connect the iPhone, pick it as the run destination and press Run.
5. Open the app once, so iOS learns the Siri phrases.

Then tap **Arm** (it asks for Face ID, not the passcode, and makes three test keys).

## Remove

1. Tap **Delete test keys** first. Keychain items outlive an app, so deleting the app alone leaves them.
2. Delete the app from the phone.

## Phrases

| Say | What it does |
|---|---|
| "Test signing in Voice Probe" | Tries keys A, B and C and says which signed |
| "Test conversation in Voice Probe" | Reads an invented message, takes a reply, asks before "sending" (nothing is sent) |
| "Test Face ID in Voice Probe" | Comes to the foreground, asks for Face ID, signs with A |
| "Test waiting in Voice Probe" | Asks for a number of seconds (at most 900), waits, speaks |
| "Test long reading in Voice Probe" | Reads 60, 150 or 300 words, ending "The purple walrus has now closed the library." |
| "Talk to <name> in Voice Probe" | Says which name it matched (set names under **Names** first) |

## Keys

| Key | Readable | Needs | Stands for |
|---|---|---|---|
| A | unlocked, passcode set | Face ID or passcode | the signing key used today |
| B | after first unlock | Face ID or passcode | the same rule, readable while locked |
| C | after first unlock | nothing more | a separate, limited hands-free key |

## Reading the results

Each run writes a line when it starts and one when it ends; a start with no end means iOS stopped it.
A line says: check, time, seconds since Arm, locked or not, same launch as Arm or a new one, time
taken, and the outcome or error domain and code. iOS can take about 10 seconds after locking to
report "locked". Nothing dictated and no name is logged. Names are stored on the phone only, but
saving them hands them to Siri so that it can match them.
