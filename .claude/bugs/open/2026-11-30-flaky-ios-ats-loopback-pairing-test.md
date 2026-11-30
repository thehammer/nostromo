# Flaky: iOS AppTransportSecurityTests loopback pairing test

## Seen
iOS `NostromoTests.AppTransportSecurityTests.testAPairingSocketReachesLoopbackOnIPv4AndIPv6`
failed in a manually dispatched run with `NSURLErrorDomain -999 "cancelled"`.

## Same commit elsewhere
The PR's own iOS job passed this test on the same commit. Not investigated.

## Suggested next step
Reproduce in a loop on the iOS simulator (repeat the test, also with the
manual-dispatch run's conditions). Check whether the request is cancelled by a
timeout or a session teardown racing the loopback listener. Then harden the
test (wait for the listener, retry on cancel) or quarantine it with a note here.
