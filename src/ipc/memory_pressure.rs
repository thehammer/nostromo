//! The machine's memory pressure, for the daemon's unattended session starts
//! (`docs/session-autostart.md`): a start is deferred while the OS says memory
//! is tight.
//!
//! The parsers are pure and run on every platform; only [`read`] depends on
//! the OS. Anything unreadable is [`MemorySignal::Unknown`], which callers
//! treat as normal.

use std::sync::atomic::{AtomicBool, Ordering};

/// How tight memory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySignal {
    Normal,
    Elevated,
    Unknown,
}

impl MemorySignal {
    /// Whether starts should wait.
    pub fn is_elevated(self) -> bool {
        self == Self::Elevated
    }
}

/// macOS `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning, 4
/// critical. Anything else is unknown.
pub fn parse_macos_level(level: i64) -> MemorySignal {
    match level {
        1 => MemorySignal::Normal,
        2 | 4 => MemorySignal::Elevated,
        _ => MemorySignal::Unknown,
    }
}

/// Linux `/proc/pressure/memory`: `some avg10 >= 10.0` is elevated.
pub fn parse_psi(text: &str) -> MemorySignal {
    let some = text.lines().find(|l| l.starts_with("some "));
    let avg10 = some.and_then(|l| {
        l.split_whitespace()
            .find_map(|w| w.strip_prefix("avg10="))
            .and_then(|v| v.parse::<f64>().ok())
    });
    match avg10 {
        Some(v) if v >= 10.0 => MemorySignal::Elevated,
        Some(_) => MemorySignal::Normal,
        None => MemorySignal::Unknown,
    }
}

/// Linux `/proc/meminfo`: `MemAvailable` under 10% of `MemTotal` is elevated.
pub fn parse_meminfo(text: &str) -> MemorySignal {
    let field = |name: &str| -> Option<u64> {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse().ok())
    };
    match (field("MemAvailable"), field("MemTotal")) {
        (Some(avail), Some(total)) if total > 0 => {
            if avail.saturating_mul(10) < total {
                MemorySignal::Elevated
            } else {
                MemorySignal::Normal
            }
        }
        _ => MemorySignal::Unknown,
    }
}

/// The machine's memory pressure now.
pub fn read() -> MemorySignal {
    let signal = read_impl();
    if signal == MemorySignal::Unknown {
        static NOTED: AtomicBool = AtomicBool::new(false);
        if !NOTED.swap(true, Ordering::Relaxed) {
            tracing::info!(
                target: "session_autostart",
                signal = "unknown",
                "memory pressure unreadable; treated as normal"
            );
        }
    }
    signal
}

#[cfg(target_os = "macos")]
fn read_impl() -> MemorySignal {
    let mut level: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::size_t;
    // SAFETY: the sysctl fills one `c_int`; `len` is its size and both outlive
    // the call.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&raw mut level).cast::<libc::c_void>(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        parse_macos_level(i64::from(level))
    } else {
        MemorySignal::Unknown
    }
}

#[cfg(target_os = "linux")]
fn read_impl() -> MemorySignal {
    if let Ok(text) = std::fs::read_to_string("/proc/pressure/memory") {
        let signal = parse_psi(&text);
        if signal != MemorySignal::Unknown {
            return signal;
        }
    }
    std::fs::read_to_string("/proc/meminfo")
        .map(|t| parse_meminfo(&t))
        .unwrap_or(MemorySignal::Unknown)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read_impl() -> MemorySignal {
    MemorySignal::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_levels() {
        assert_eq!(parse_macos_level(1), MemorySignal::Normal);
        assert_eq!(parse_macos_level(2), MemorySignal::Elevated);
        assert_eq!(parse_macos_level(4), MemorySignal::Elevated);
        assert_eq!(parse_macos_level(0), MemorySignal::Unknown);
        assert_eq!(parse_macos_level(3), MemorySignal::Unknown);
        assert_eq!(parse_macos_level(-7), MemorySignal::Unknown);
    }

    #[test]
    fn psi_lines() {
        let calm = "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        let tight = "some avg10=10.00 avg60=3.00 avg300=1.00 total=99\nfull avg10=50.00 avg60=0.00 avg300=0.00 total=1\n";
        let below = "some avg10=9.99 avg60=30.00 avg300=1.00 total=99\n";
        assert_eq!(parse_psi(calm), MemorySignal::Normal);
        assert_eq!(parse_psi(tight), MemorySignal::Elevated);
        assert_eq!(parse_psi(below), MemorySignal::Normal);
        assert_eq!(parse_psi(""), MemorySignal::Unknown);
        assert_eq!(parse_psi("some avg10=oops"), MemorySignal::Unknown);
        assert_eq!(parse_psi("full avg10=90.00"), MemorySignal::Unknown);
    }

    #[test]
    fn meminfo_ratio() {
        let ok = "MemTotal:       16000000 kB\nMemFree: 100 kB\nMemAvailable:    4000000 kB\n";
        let tight = "MemTotal:       16000000 kB\nMemAvailable:    1599999 kB\n";
        let edge = "MemTotal:       1000 kB\nMemAvailable:    100 kB\n";
        assert_eq!(parse_meminfo(ok), MemorySignal::Normal);
        assert_eq!(parse_meminfo(tight), MemorySignal::Elevated);
        assert_eq!(parse_meminfo(edge), MemorySignal::Normal);
        assert_eq!(
            parse_meminfo("MemTotal: 0 kB\nMemAvailable: 0 kB"),
            MemorySignal::Unknown
        );
        assert_eq!(parse_meminfo("garbage"), MemorySignal::Unknown);
    }

    #[test]
    fn unreadable_is_not_elevated() {
        assert!(!MemorySignal::Unknown.is_elevated());
        assert!(MemorySignal::Elevated.is_elevated());
    }
}
