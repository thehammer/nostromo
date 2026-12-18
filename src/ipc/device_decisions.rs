//! The Mac's **"Decisions from devices"** switch: off by default, and changed
//! live only by the verified operator app (the Mac app's click, with the
//! connection's nonce). `[devices] decisions_from_devices` in `config.toml` is
//! where it lives; a hand edit applies on the next start, like every config key.
//!
//! [`DeviceDecisionsSwitch::set`] writes the file **first** and applies the
//! change only if the write worked, so what the Mac shows is what a restart
//! keeps. The operator-app connections that asked are told the new state.
//! (`docs/device-decisions.md`; the same shape as `device_approvals`.)

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use tokio::sync::mpsc::UnboundedSender;

use super::protocol::{DeviceDecisionsError, ServerMsg};

/// Where the switch's state is sent: a local operator-app connection.
type FollowerTx = UnboundedSender<ServerMsg>;

#[derive(Default)]
pub struct DeviceDecisionsSwitch {
    on: AtomicBool,
    /// The `config.toml` the switch is written to; `None` (tests): applied in
    /// memory only.
    config_path: Mutex<Option<PathBuf>>,
    followers: Mutex<HashMap<String, FollowerTx>>,
}

impl DeviceDecisionsSwitch {
    /// Is the switch on?
    pub fn enabled(&self) -> bool {
        self.on.load(Ordering::SeqCst)
    }

    /// Start-up: the value `config.toml` holds, and the file a live change is
    /// written to.
    pub fn configure(&self, enabled: bool, config_path: Option<PathBuf>) {
        self.on.store(enabled, Ordering::SeqCst);
        *self.config_path.lock().unwrap() = config_path;
    }

    /// Switch it, from the verified operator app: the file is written, then the
    /// change is applied. A failed save applies nothing.
    pub fn set(&self, enabled: bool) -> Result<(), DeviceDecisionsError> {
        let path = self.config_path.lock().unwrap().clone();
        if let Some(path) = path {
            crate::config::edit::set_decisions_from_devices(&path, enabled)
                .map_err(|_| DeviceDecisionsError::SaveFailed)?;
        }
        self.on.store(enabled, Ordering::SeqCst);
        Ok(())
    }

    /// An operator-app connection follows the switch from now on.
    pub fn follow(&self, conn_key: &str, tx: &FollowerTx) {
        self.followers
            .lock()
            .unwrap()
            .insert(conn_key.to_string(), tx.clone());
    }

    /// The state frame, in reply to `request_id`.
    pub fn state(
        &self,
        request_id: Option<String>,
        error: Option<DeviceDecisionsError>,
    ) -> ServerMsg {
        ServerMsg::DeviceDecisionsState {
            request_id,
            // A refused peer is never told the value.
            enabled: (error != Some(DeviceDecisionsError::NotOperatorApp)).then(|| self.enabled()),
            error,
        }
    }

    /// Tell every following operator-app connection the state now.
    pub fn announce(&self) {
        let frame = self.state(None, None);
        self.followers
            .lock()
            .unwrap()
            .retain(|_, tx| tx.send(frame.clone()).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_save_applies_nothing_and_a_good_one_applies_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("config.toml");
        std::fs::create_dir_all(&bad).unwrap();
        let switch = DeviceDecisionsSwitch::default();
        switch.configure(false, Some(bad));
        assert_eq!(switch.set(true), Err(DeviceDecisionsError::SaveFailed));
        assert!(!switch.enabled(), "nothing was applied");

        let good = dir.path().join("ok.toml");
        switch.configure(false, Some(good.clone()));
        switch.set(true).unwrap();
        assert!(switch.enabled());
        assert!(
            crate::config::Config::load(Some(&good))
                .unwrap()
                .devices
                .decisions_from_devices
        );
    }
}
