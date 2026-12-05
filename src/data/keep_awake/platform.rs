//! What the keep-awake service needs from the machine: read the power facts,
//! take and release the assertion. The real macOS implementation is in
//! `macos.rs`; everything else uses [`NoPower`] or, in tests, [`FakePower`].

use super::decide::{Lid, Power};

/// A held assertion (the IOPM assertion id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssertionToken(pub u32);

/// The facts the decision reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerFacts {
    pub lid: Lid,
    /// `None`: the display list could not be read.
    pub external_displays: Option<u32>,
    pub power: Power,
    pub battery_percent: Option<u8>,
}

/// The facts could not be read at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FactsError;

pub trait PowerPlatform: Send + Sync {
    /// Can this platform hold an assertion at all?
    fn supported(&self) -> bool;
    fn read(&self) -> Result<PowerFacts, FactsError>;
    /// Take the assertion; `Err` carries the `IOReturn` code.
    fn take(&self, name: &str) -> Result<AssertionToken, i32>;
    /// Release the assertion; `Err` carries the `IOReturn` code. The caller
    /// keeps the token and retries on `Err`.
    fn release(&self, token: AssertionToken) -> Result<(), i32>;
}

/// Never asserts: Linux, the QA daemon, and `NOSTROMO_KEEP_AWAKE=off`.
pub struct NoPower;

impl PowerPlatform for NoPower {
    fn supported(&self) -> bool {
        false
    }
    fn read(&self) -> Result<PowerFacts, FactsError> {
        Err(FactsError)
    }
    fn take(&self, _name: &str) -> Result<AssertionToken, i32> {
        Err(-1)
    }
    fn release(&self, _token: AssertionToken) -> Result<(), i32> {
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use fake::{FakeOp, FakePower};

#[cfg(any(test, feature = "test-support"))]
mod fake {
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
    use std::time::Duration;

    use super::*;

    /// The calls a [`FakePower`] can be told to panic in.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FakeOp {
        Read,
        Take,
        Release,
    }

    #[derive(Debug)]
    struct Inner {
        facts: Result<PowerFacts, FactsError>,
        fail_takes: u32,
        fail_releases: u32,
        panics: Vec<FakeOp>,
        next_id: u32,
        takes: Vec<String>,
        releases: Vec<AssertionToken>,
        reads: u32,
        reads_in_flight: u32,
        max_reads_in_flight: u32,
    }

    /// Scripted facts; records every take and release. Clones share state.
    /// Reads can be held shut (a stalled system call) and any call can be
    /// told to panic once.
    #[derive(Clone)]
    pub struct FakePower {
        inner: Arc<Mutex<Inner>>,
        /// `true` while reads are held shut.
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    /// A test must never hang on a closed gate.
    const GATE_CAP: Duration = Duration::from_secs(10);

    impl FakePower {
        pub fn new(facts: PowerFacts) -> Self {
            Self {
                inner: Arc::new(Mutex::new(Inner {
                    facts: Ok(facts),
                    fail_takes: 0,
                    fail_releases: 0,
                    panics: Vec::new(),
                    next_id: 1,
                    takes: Vec::new(),
                    releases: Vec::new(),
                    reads: 0,
                    reads_in_flight: 0,
                    max_reads_in_flight: 0,
                })),
                gate: Arc::new((Mutex::new(false), Condvar::new())),
            }
        }

        fn inner(&self) -> MutexGuard<'_, Inner> {
            self.inner.lock().unwrap_or_else(PoisonError::into_inner)
        }

        pub fn set_facts(&self, facts: PowerFacts) {
            self.inner().facts = Ok(facts);
        }

        pub fn fail_reads(&self) {
            self.inner().facts = Err(FactsError);
        }

        /// The next `n` takes fail.
        pub fn fail_next_takes(&self, n: u32) {
            self.inner().fail_takes = n;
        }

        /// The next `n` releases fail (the assertion stays held).
        pub fn fail_next_releases(&self, n: u32) {
            self.inner().fail_releases = n;
        }

        /// The next call of this kind panics, once.
        pub fn panic_next(&self, op: FakeOp) {
            self.inner().panics.push(op);
        }

        /// Reads block until [`FakePower::open_reads`] (or ten seconds).
        pub fn close_reads(&self) {
            *self.gate.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
        }

        pub fn open_reads(&self) {
            *self.gate.0.lock().unwrap_or_else(PoisonError::into_inner) = false;
            self.gate.1.notify_all();
        }

        pub fn takes(&self) -> Vec<String> {
            self.inner().takes.clone()
        }

        /// Successful releases.
        pub fn releases(&self) -> usize {
            self.inner().releases.len()
        }

        /// Takes not yet matched by a release: what macOS would show held.
        pub fn held(&self) -> usize {
            let i = self.inner();
            i.takes.len() - i.releases.len()
        }

        /// How many reads have started.
        pub fn reads(&self) -> u32 {
            self.inner().reads
        }

        /// The most reads ever running at once.
        pub fn max_reads_in_flight(&self) -> u32 {
            self.inner().max_reads_in_flight
        }

        fn should_panic(&self, op: FakeOp) -> bool {
            let mut i = self.inner();
            match i.panics.iter().position(|p| *p == op) {
                Some(at) => {
                    i.panics.remove(at);
                    true
                }
                None => false,
            }
        }
    }

    impl PowerPlatform for FakePower {
        fn supported(&self) -> bool {
            true
        }
        fn read(&self) -> Result<PowerFacts, FactsError> {
            if self.should_panic(FakeOp::Read) {
                panic!("fake platform: read panicked");
            }
            {
                let mut i = self.inner();
                i.reads += 1;
                i.reads_in_flight += 1;
                i.max_reads_in_flight = i.max_reads_in_flight.max(i.reads_in_flight);
            }
            {
                let (lock, cv) = &*self.gate;
                let closed = lock.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = cv
                    .wait_timeout_while(closed, GATE_CAP, |closed| *closed)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            let mut i = self.inner();
            i.reads_in_flight -= 1;
            i.facts
        }
        fn take(&self, name: &str) -> Result<AssertionToken, i32> {
            if self.should_panic(FakeOp::Take) {
                panic!("fake platform: take panicked");
            }
            let mut i = self.inner();
            if i.fail_takes > 0 {
                i.fail_takes -= 1;
                return Err(-536870212);
            }
            i.takes.push(name.to_owned());
            let id = i.next_id;
            i.next_id += 1;
            Ok(AssertionToken(id))
        }
        fn release(&self, token: AssertionToken) -> Result<(), i32> {
            if self.should_panic(FakeOp::Release) {
                panic!("fake platform: release panicked");
            }
            let mut i = self.inner();
            if i.fail_releases > 0 {
                i.fail_releases -= 1;
                return Err(-536870212);
            }
            i.releases.push(token);
            Ok(())
        }
    }
}
