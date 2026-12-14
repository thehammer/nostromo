//! The login-Keychain credential store (macOS only; gated in `mod.rs`).
//!
//! One generic-password item: service `dev.nostromo.fred.slack`, account
//! `default`. The calls block, and the first read after an update of
//! `nostromd` may show a macOS prompt, so callers use
//! `credentials::run_blocking`. A denial never deletes the item.
//!
//! Accessibility: the item goes in the user's login keychain with
//! `set_generic_password`'s default class, so it is readable while the login
//! keychain is unlocked (after the person's first login) and is not synced to
//! iCloud. The token JSON, the stored struct and the token strings are zeroed
//! when dropped.

use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use super::credentials::{
    classify_os_status, OsStatusClass, SlackCredentialStore, SlackCredentials, SlackSecret,
    StoreError,
};

pub const SERVICE: &str = "dev.nostromo.fred.slack";
pub const ACCOUNT: &str = "default";

#[derive(Serialize, Deserialize)]
struct StoredV1 {
    v: u32,
    user_token: String,
    app_token: Option<String>,
    team_id: String,
    user_id: String,
}

impl Drop for StoredV1 {
    fn drop(&mut self) {
        self.user_token.zeroize();
        self.app_token.zeroize();
    }
}

#[derive(Default)]
pub struct KeychainStore;

impl KeychainStore {
    pub fn new() -> Self {
        Self
    }
}

fn map_err(e: security_framework::base::Error) -> Result<(), StoreError> {
    match classify_os_status(e.code()) {
        OsStatusClass::NotFound => Ok(()),
        OsStatusClass::Denied => Err(StoreError::Denied),
        OsStatusClass::Other(code) => Err(StoreError::Other(code)),
    }
}

impl SlackCredentialStore for KeychainStore {
    fn load(&self) -> Result<Option<SlackCredentials>, StoreError> {
        let bytes = match get_generic_password(SERVICE, ACCOUNT) {
            Ok(b) => Zeroizing::new(b),
            Err(e) => {
                return match classify_os_status(e.code()) {
                    OsStatusClass::NotFound => Ok(None),
                    OsStatusClass::Denied => Err(StoreError::Denied),
                    OsStatusClass::Other(code) => Err(StoreError::Other(code)),
                };
            }
        };
        let mut stored: StoredV1 =
            serde_json::from_slice(&bytes).map_err(|_| StoreError::Corrupt)?;
        if stored.v != 1 {
            return Err(StoreError::Corrupt);
        }
        Ok(Some(SlackCredentials {
            user_token: SlackSecret::new(std::mem::take(&mut stored.user_token)),
            app_token: stored.app_token.take().map(SlackSecret::new),
            team_id: std::mem::take(&mut stored.team_id),
            user_id: std::mem::take(&mut stored.user_id),
        }))
    }

    fn save(&self, creds: &SlackCredentials) -> Result<(), StoreError> {
        let json = serde_json::to_vec(&StoredV1 {
            v: 1,
            user_token: creds.user_token.expose().to_owned(),
            app_token: creds.app_token.as_ref().map(|t| t.expose().to_owned()),
            team_id: creds.team_id.clone(),
            user_id: creds.user_id.clone(),
        })
        .map(Zeroizing::new)
        .map_err(|_| StoreError::Corrupt)?;
        set_generic_password(SERVICE, ACCOUNT, &json).map_err(|e| {
            match classify_os_status(e.code()) {
                OsStatusClass::Denied => StoreError::Denied,
                OsStatusClass::NotFound => StoreError::Other(e.code()),
                OsStatusClass::Other(code) => StoreError::Other(code),
            }
        })
    }

    /// Only an explicit sign-out calls this; nothing deletes on `Denied`.
    fn delete(&self) -> Result<(), StoreError> {
        delete_generic_password(SERVICE, ACCOUNT).or_else(map_err)
    }
}
