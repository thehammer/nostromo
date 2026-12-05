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
    fn release(&self, token: AssertionToken);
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
    fn release(&self, _token: AssertionToken) {}
}

#[cfg(any(test, feature = "test-support"))]
pub use fake::FakePower;

#[cfg(any(test, feature = "test-support"))]
mod fake {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Debug)]
    struct Inner {
        facts: Result<PowerFacts, FactsError>,
        fail_takes: u32,
        next_id: u32,
        takes: Vec<String>,
        releases: Vec<AssertionToken>,
    }

    /// Scripted facts; records every take and release. Clones share state.
    #[derive(Clone)]
    pub struct FakePower(Arc<Mutex<Inner>>);

    impl FakePower {
        pub fn new(facts: PowerFacts) -> Self {
            Self(Arc::new(Mutex::new(Inner {
                facts: Ok(facts),
                fail_takes: 0,
                next_id: 1,
                takes: Vec::new(),
                releases: Vec::new(),
            })))
        }

        pub fn set_facts(&self, facts: PowerFacts) {
            self.0.lock().unwrap().facts = Ok(facts);
        }

        pub fn fail_reads(&self) {
            self.0.lock().unwrap().facts = Err(FactsError);
        }

        /// The next `n` takes fail.
        pub fn fail_next_takes(&self, n: u32) {
            self.0.lock().unwrap().fail_takes = n;
        }

        pub fn takes(&self) -> Vec<String> {
            self.0.lock().unwrap().takes.clone()
        }

        pub fn releases(&self) -> usize {
            self.0.lock().unwrap().releases.len()
        }
    }

    impl PowerPlatform for FakePower {
        fn supported(&self) -> bool {
            true
        }
        fn read(&self) -> Result<PowerFacts, FactsError> {
            self.0.lock().unwrap().facts
        }
        fn take(&self, name: &str) -> Result<AssertionToken, i32> {
            let mut i = self.0.lock().unwrap();
            if i.fail_takes > 0 {
                i.fail_takes -= 1;
                return Err(-536870212);
            }
            i.takes.push(name.to_owned());
            let id = i.next_id;
            i.next_id += 1;
            Ok(AssertionToken(id))
        }
        fn release(&self, token: AssertionToken) {
            self.0.lock().unwrap().releases.push(token);
        }
    }
}
