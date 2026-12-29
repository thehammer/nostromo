//! The Mac's **"Perri from devices"** switch: off by default, and changed live
//! only by the verified operator app (the Mac app's click, with the
//! connection's nonce). `[devices] perri_from_devices` in `config.toml` is
//! where it lives; a hand edit applies on the next start, like every config key.
//!
//! [`DevicePerriSwitch::set`] writes the file **first** and applies the change
//! only if the write worked, so what the Mac shows is what a restart keeps. The
//! operator-app connections that asked are told the new state, and the
//! satellite's projection publisher is woken by [`DevicePerriSwitch::subscribe`].
//! (`docs/perri-from-devices.md`; the same shape as `device_decisions`.)

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use super::protocol::{DevicePerriError, ServerMsg};

/// Where the switch's state is sent: a local operator-app connection.
type FollowerTx = UnboundedSender<ServerMsg>;

pub struct DevicePerriSwitch {
    on: watch::Sender<bool>,
    /// The `config.toml` the switch is written to; `None` (tests): applied in
    /// memory only.
    config_path: Mutex<Option<PathBuf>>,
    followers: Mutex<HashMap<String, FollowerTx>>,
}

impl Default for DevicePerriSwitch {
    fn default() -> Self {
        Self {
            on: watch::Sender::new(false),
            config_path: Mutex::default(),
            followers: Mutex::default(),
        }
    }
}

impl DevicePerriSwitch {
    /// Is the switch on?
    pub fn enabled(&self) -> bool {
        *self.on.borrow()
    }

    /// Start-up: the value `config.toml` holds, and the file a live change is
    /// written to.
    pub fn configure(&self, enabled: bool, config_path: Option<PathBuf>) {
        self.on.send_replace(enabled);
        *self.config_path.lock().unwrap() = config_path;
    }

    /// Switch it, from the verified operator app: the file is written, then the
    /// change is applied. A failed save applies nothing.
    pub fn set(&self, enabled: bool) -> Result<(), DevicePerriError> {
        let path = self.config_path.lock().unwrap().clone();
        if let Some(path) = path {
            crate::config::edit::set_perri_from_devices(&path, enabled)
                .map_err(|_| DevicePerriError::SaveFailed)?;
        }
        self.on.send_replace(enabled);
        Ok(())
    }

    /// A receiver that sees every change of the switch.
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.on.subscribe()
    }

    /// An operator-app connection follows the switch from now on.
    pub fn follow(&self, conn_key: &str, tx: &FollowerTx) {
        self.followers
            .lock()
            .unwrap()
            .insert(conn_key.to_string(), tx.clone());
    }

    /// The state frame, in reply to `request_id`.
    pub fn state(&self, request_id: Option<String>, error: Option<DevicePerriError>) -> ServerMsg {
        ServerMsg::DevicePerriState {
            request_id,
            // A refused peer is never told the value.
            enabled: (error != Some(DevicePerriError::NotOperatorApp)).then(|| self.enabled()),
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
    fn a_failed_save_applies_nothing_and_a_good_one_applies_persists_and_wakes() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("config.toml");
        std::fs::create_dir_all(&bad).unwrap();
        let switch = DevicePerriSwitch::default();
        assert!(!switch.enabled(), "off by default");
        let mut rx = switch.subscribe();
        switch.configure(false, Some(bad));
        assert_eq!(switch.set(true), Err(DevicePerriError::SaveFailed));
        assert!(!switch.enabled(), "nothing was applied");

        let good = dir.path().join("ok.toml");
        switch.configure(false, Some(good.clone()));
        rx.mark_unchanged();
        switch.set(true).unwrap();
        assert!(switch.enabled());
        assert!(rx.has_changed().unwrap(), "the publisher is woken");
        assert!(
            crate::config::Config::load(Some(&good))
                .unwrap()
                .devices
                .perri_from_devices
        );
    }

    #[test]
    fn a_refused_peer_is_never_told_the_value() {
        let switch = DevicePerriSwitch::default();
        switch.configure(true, None);
        let ServerMsg::DevicePerriState { enabled, error, .. } =
            switch.state(Some("r".into()), Some(DevicePerriError::NotOperatorApp))
        else {
            panic!("not a device_perri_state");
        };
        assert_eq!(enabled, None);
        assert_eq!(error, Some(DevicePerriError::NotOperatorApp));
    }
}
