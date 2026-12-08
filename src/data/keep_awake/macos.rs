//! The macOS power platform: IOKit and CoreGraphics reads plus one IOPM
//! assertion. No privilege is needed. Every CF object that is ours is
//! released and every pointer is null-checked; a failed read becomes
//! `Unknown` or a `FactsError`, never a panic.
//!
//! The assertion type is `PreventUserIdleSystemSleep` only (the `caffeinate
//! -i` kind). The display kinds are never used, so displays sleep as usual.

use std::ffi::{c_char, c_void, CString};
use std::sync::atomic::{AtomicBool, Ordering};

use core_foundation::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
use core_foundation::base::{CFGetTypeID, CFRelease, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionaryGetValue, CFDictionaryRef};
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use tracing::warn;

use super::decide::{Lid, Power};
use super::platform::{AssertionToken, FactsError, PowerFacts, PowerPlatform};

const ASSERTION_TYPE: &str = "PreventUserIdleSystemSleep";
/// `kIOPMAssertionLevelOn`.
const LEVEL_ON: u32 = 255;
const MAX_DISPLAYS: u32 = 16;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
    fn IOPSGetProvidingPowerSourceType(blob: CFTypeRef) -> CFStringRef;
    fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> CFArrayRef;
    fn IOPSGetPowerSourceDescription(blob: CFTypeRef, ps: CFTypeRef) -> CFDictionaryRef;
    fn IOServiceMatching(name: *const c_char) -> CFDictionaryRef;
    fn IOServiceGetMatchingService(main_port: u32, matching: CFDictionaryRef) -> u32;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        key: CFStringRef,
        allocator: *const c_void,
        options: u32,
    ) -> CFTypeRef;
    fn IOObjectRelease(object: u32) -> i32;
    fn IOPMAssertionCreateWithName(
        assertion_type: CFStringRef,
        level: u32,
        name: CFStringRef,
        id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGGetOnlineDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayIsBuiltin(id: u32) -> u32;
}

#[derive(Default)]
pub struct MacPower {
    /// The display read failed once already (logged once only).
    display_failure_logged: AtomicBool,
}

impl MacPower {
    pub fn new() -> Self {
        Self::default()
    }
}

impl PowerPlatform for MacPower {
    fn supported(&self) -> bool {
        true
    }

    fn read(&self) -> Result<PowerFacts, FactsError> {
        let (power, battery_percent) = read_power();
        Ok(PowerFacts {
            lid: read_lid(),
            external_displays: self.read_external_displays(),
            power,
            battery_percent,
        })
    }

    fn take(&self, name: &str) -> Result<AssertionToken, i32> {
        let kind = CFString::from_static_string(ASSERTION_TYPE);
        let name = CFString::new(name);
        let mut id: u32 = 0;
        // SAFETY: both strings outlive the call; `id` is a valid out pointer.
        let rc = unsafe {
            IOPMAssertionCreateWithName(
                kind.as_concrete_TypeRef(),
                LEVEL_ON,
                name.as_concrete_TypeRef(),
                &mut id,
            )
        };
        if rc == 0 {
            Ok(AssertionToken(id))
        } else {
            Err(rc)
        }
    }

    fn release(&self, token: AssertionToken) -> Result<(), i32> {
        // SAFETY: the id came from a successful `take`.
        let rc = unsafe { IOPMAssertionRelease(token.0) };
        if rc == 0 {
            Ok(())
        } else {
            Err(rc)
        }
    }
}

impl MacPower {
    /// Online (not active) non-builtin displays: an asleep display is still
    /// online. A `CGError` gives `None`, logged once.
    fn read_external_displays(&self) -> Option<u32> {
        let mut ids = [0u32; MAX_DISPLAYS as usize];
        let mut n: u32 = 0;
        // SAFETY: `ids` holds MAX_DISPLAYS entries; `n` is a valid out pointer.
        let rc = unsafe { CGGetOnlineDisplayList(MAX_DISPLAYS, ids.as_mut_ptr(), &mut n) };
        if rc != 0 {
            if !self.display_failure_logged.swap(true, Ordering::Relaxed) {
                warn!(
                    cg_error = rc,
                    "keep-awake: display list unreadable; treating as no external display"
                );
            }
            return None;
        }
        let n = (n as usize).min(ids.len());
        // SAFETY: plain value call on ids CoreGraphics just returned.
        Some(
            ids[..n]
                .iter()
                .filter(|id| unsafe { CGDisplayIsBuiltin(**id) } == 0)
                .count() as u32,
        )
    }
}

/// The providing source and the internal battery's percentage.
fn read_power() -> (Power, Option<u8>) {
    // SAFETY: Copy rule: we own `blob` and release it below.
    let blob = unsafe { IOPSCopyPowerSourcesInfo() };
    if blob.is_null() {
        return (Power::Unknown, None);
    }
    let power = {
        // SAFETY: Get rule: not owned; valid while `blob` lives.
        let s = unsafe { IOPSGetProvidingPowerSourceType(blob) };
        if s.is_null() {
            Power::Unknown
        } else {
            // SAFETY: non-null CFString under the get rule.
            let s = unsafe { CFString::wrap_under_get_rule(s) }.to_string();
            match s.as_str() {
                "AC Power" | "UPS Power" => Power::Mains,
                "Battery Power" => Power::Battery,
                _ => Power::Unknown,
            }
        }
    };
    let percent = battery_percent(blob);
    // SAFETY: we own `blob`.
    unsafe { CFRelease(blob) };
    // A desktop has no internal battery and reads AC.
    (power, percent)
}

fn battery_percent(blob: CFTypeRef) -> Option<u8> {
    // SAFETY: Copy rule: owned, released below.
    let list = unsafe { IOPSCopyPowerSourcesList(blob) };
    if list.is_null() {
        return None;
    }
    let mut found = None;
    // SAFETY: `list` is a valid CFArray.
    let count = unsafe { CFArrayGetCount(list) };
    let type_key = CFString::from_static_string("Type");
    let cur_key = CFString::from_static_string("Current Capacity");
    let max_key = CFString::from_static_string("Max Capacity");
    for i in 0..count {
        // SAFETY: index in range; Get rule.
        let ps = unsafe { CFArrayGetValueAtIndex(list, i) };
        if ps.is_null() {
            continue;
        }
        // SAFETY: Get rule, valid while `blob` lives.
        let desc = unsafe { IOPSGetPowerSourceDescription(blob, ps) };
        if desc.is_null() {
            continue;
        }
        if dict_string(desc, &type_key).as_deref() != Some("InternalBattery") {
            continue;
        }
        if let (Some(cur), Some(max)) = (dict_i64(desc, &cur_key), dict_i64(desc, &max_key)) {
            if max > 0 {
                found = Some((cur.max(0) * 100 / max).clamp(0, 100) as u8);
                break;
            }
        }
    }
    // SAFETY: we own `list`.
    unsafe { CFRelease(list as CFTypeRef) };
    found
}

fn dict_value(dict: CFDictionaryRef, key: &CFString) -> *const c_void {
    // SAFETY: valid dictionary and key; Get rule.
    unsafe { CFDictionaryGetValue(dict, key.as_concrete_TypeRef() as *const c_void) }
}

fn dict_string(dict: CFDictionaryRef, key: &CFString) -> Option<String> {
    let v = dict_value(dict, key);
    // SAFETY: type checked before wrapping.
    if v.is_null() || unsafe { CFGetTypeID(v) } != CFString::type_id() {
        return None;
    }
    Some(unsafe { CFString::wrap_under_get_rule(v as CFStringRef) }.to_string())
}

fn dict_i64(dict: CFDictionaryRef, key: &CFString) -> Option<i64> {
    let v = dict_value(dict, key);
    // SAFETY: type checked before wrapping.
    if v.is_null() || unsafe { CFGetTypeID(v) } != CFNumber::type_id() {
        return None;
    }
    unsafe { CFNumber::wrap_under_get_rule(v as _) }.to_i64()
}

/// `AppleClamshellState` on `IOPMrootDomain`. A Mac without the property has
/// no lid (`None`); anything we could not read at all is `Unknown`, which the
/// decision treats as closed.
fn read_lid() -> Lid {
    let name = match CString::new("IOPMrootDomain") {
        Ok(n) => n,
        Err(_) => return Lid::Unknown,
    };
    // SAFETY: `IOServiceGetMatchingService` consumes the matching dictionary.
    let svc = unsafe {
        let matching = IOServiceMatching(name.as_ptr());
        if matching.is_null() {
            return Lid::Unknown;
        }
        IOServiceGetMatchingService(0, matching)
    };
    if svc == 0 {
        return Lid::Unknown;
    }
    let key = CFString::from_static_string("AppleClamshellState");
    // SAFETY: Copy rule: owned, released below.
    let value = unsafe {
        IORegistryEntryCreateCFProperty(svc, key.as_concrete_TypeRef(), std::ptr::null(), 0)
    };
    // SAFETY: we own `svc`.
    unsafe { IOObjectRelease(svc) };
    if value.is_null() {
        return Lid::None;
    }
    // SAFETY: type checked; released after reading.
    let lid = if unsafe { CFGetTypeID(value) } == CFBoolean::type_id() {
        let closed: bool = unsafe { CFBoolean::wrap_under_get_rule(value as _) }.into();
        if closed {
            Lid::Closed
        } else {
            Lid::Open
        }
    } else {
        Lid::Unknown
    };
    unsafe { CFRelease(value) };
    lid
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the real power facts from this Mac (never takes an assertion: only
    /// `read()` and `supported()`) and asserts what holds on every Mac the tests
    /// can run on: a laptop, a desktop with no battery, a headless CI runner.
    /// So it assumes no hardware: the lid and the power source may be any
    /// variant (`Unknown` included); the battery percentage, when there is one,
    /// is at most 100; the external display count, when it could be read, is
    /// within what the read can report. What it does guard: the read returns
    /// facts rather than an error, within a deadline (a hang fails with a
    /// message instead of blocking the run), and the platform says it is
    /// supported. The facts are printed (`--nocapture`) to compare by hand with
    /// `pmset -g batt` and `ioreg -r -k AppleClamshellState -d 1`.
    #[test]
    fn reading_power_facts_returns_plausible_facts_in_time_on_any_mac() {
        use std::sync::mpsc;
        use std::time::Duration;

        const DEADLINE: Duration = Duration::from_secs(10);

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(MacPower::new().read());
        });
        let read = rx.recv_timeout(DEADLINE).unwrap_or_else(|e| {
            panic!("reading the power facts did not finish within {DEADLINE:?}: {e}")
        });
        let facts = read.expect(
            "reading the power facts returned an error; a failed read must become Unknown/None",
        );
        eprintln!("{facts:?}");

        if let Some(percent) = facts.battery_percent {
            assert!(percent <= 100, "battery percent {percent} is above 100");
        }
        if let Some(displays) = facts.external_displays {
            assert!(
                displays <= MAX_DISPLAYS,
                "{displays} external displays is more than the {MAX_DISPLAYS} the read can report"
            );
        }
        assert!(
            MacPower::new().supported(),
            "macOS must report the platform as supported"
        );
    }
}
