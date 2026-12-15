//! Where the Slack tokens live. The trait is platform-neutral; the macOS
//! Keychain implementation is in `keychain.rs`.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zeroize::Zeroize;

/// A token. `Debug` is redacted; there is no `Display` and no `Serialize`.
/// The memory is zeroed on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct SlackSecret(String);

impl Drop for SlackSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl SlackSecret {
    /// Only the credential store and a sign-in request build one.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// The raw token, for the `Authorization` header and the store.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SlackSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SlackSecret(<redacted>)")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct SlackCredentials {
    pub user_token: SlackSecret,
    /// `xapp-` token for Socket Mode (S1c).
    pub app_token: Option<SlackSecret>,
    pub team_id: String,
    pub user_id: String,
}

/// Prints only whether each token is present: not the tokens, not the ids.
impl fmt::Debug for SlackCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackCredentials")
            .field("user_token", &"<redacted>")
            .field("app_token", &self.app_token.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    /// The person denied access, or there was no UI to ask.
    Denied,
    /// This platform has no store.
    Unsupported,
    /// The stored item is not what we wrote.
    Corrupt,
    /// An OS status code we do not classify.
    Other(i32),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied => f.write_str("can't read the Slack sign-in from the Keychain"),
            Self::Unsupported => f.write_str("Slack sign-in storage is not available here"),
            Self::Corrupt => f.write_str("the stored Slack sign-in is unreadable"),
            Self::Other(code) => write!(f, "the Keychain returned status {code}"),
        }
    }
}

impl std::error::Error for StoreError {}

pub trait SlackCredentialStore: Send + Sync {
    /// `Ok(None)` when nothing is stored.
    fn load(&self) -> Result<Option<SlackCredentials>, StoreError>;
    fn save(&self, creds: &SlackCredentials) -> Result<(), StoreError>;
    fn delete(&self) -> Result<(), StoreError>;
}

/// What a Keychain OSStatus means to us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsStatusClass {
    NotFound,
    Denied,
    Other(i32),
}

const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
const ERR_SEC_AUTH_FAILED: i32 = -25293;
const ERR_SEC_USER_CANCELED: i32 = -128;
const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;

pub fn classify_os_status(code: i32) -> OsStatusClass {
    match code {
        ERR_SEC_ITEM_NOT_FOUND => OsStatusClass::NotFound,
        ERR_SEC_AUTH_FAILED | ERR_SEC_USER_CANCELED | ERR_SEC_INTERACTION_NOT_ALLOWED => {
            OsStatusClass::Denied
        }
        other => OsStatusClass::Other(other),
    }
}

/// The store on platforms without one.
pub struct UnsupportedStore;

impl SlackCredentialStore for UnsupportedStore {
    fn load(&self) -> Result<Option<SlackCredentials>, StoreError> {
        Err(StoreError::Unsupported)
    }
    fn save(&self, _: &SlackCredentials) -> Result<(), StoreError> {
        Err(StoreError::Unsupported)
    }
    fn delete(&self) -> Result<(), StoreError> {
        Err(StoreError::Unsupported)
    }
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemoryStore(Mutex<Option<SlackCredentials>>);

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SlackCredentialStore for MemoryStore {
    fn load(&self) -> Result<Option<SlackCredentials>, StoreError> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, creds: &SlackCredentials) -> Result<(), StoreError> {
        *self.0.lock().unwrap() = Some(creds.clone());
        Ok(())
    }
    fn delete(&self) -> Result<(), StoreError> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

/// A Keychain permission prompt waits for the person; give them this long.
pub const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(120);

/// Run a blocking store call off the async threads. An unanswered prompt
/// (no result within `timeout`) is `Denied`.
pub async fn run_blocking<T, F>(
    store: Arc<dyn SlackCredentialStore>,
    timeout: Duration,
    op: F,
) -> Result<T, StoreError>
where
    T: Send + 'static,
    F: FnOnce(&dyn SlackCredentialStore) -> Result<T, StoreError> + Send + 'static,
{
    let job = tokio::task::spawn_blocking(move || op(store.as_ref()));
    match tokio::time::timeout(timeout, job).await {
        Ok(Ok(result)) => result,
        Ok(Err(_join)) => Err(StoreError::Other(0)),
        Err(_elapsed) => Err(StoreError::Denied),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds() -> SlackCredentials {
        SlackCredentials {
            user_token: SlackSecret::new("xoxp-SECRET-1".into()),
            app_token: Some(SlackSecret::new("xapp-SECRET-2".into())),
            team_id: "T1".into(),
            user_id: "U1".into(),
        }
    }

    #[test]
    fn secret_debug_is_redacted_everywhere() {
        let c = creds();
        for text in [
            format!("{:?}", c.user_token),
            format!("{c:?}"),
            format!("{:#?}", Some(&c)),
        ] {
            assert!(!text.contains("SECRET"), "{text}");
        }
        assert_eq!(format!("{:?}", c.user_token), "SlackSecret(<redacted>)");
    }

    #[test]
    fn credentials_debug_shows_presence_only_and_no_ids() {
        let mut c = creds();
        c.team_id = "T-IDENTITY".into();
        c.user_id = "U-IDENTITY".into();
        let text = format!("{c:?} {c:#?}");
        assert!(!text.contains("IDENTITY"), "{text}");
        assert!(!text.contains("SECRET"), "{text}");
        assert!(text.contains("user_token"), "{text}");
        c.app_token = None;
        assert!(format!("{c:?}").contains("app_token: None"));
    }

    #[test]
    fn memory_store_round_trip() {
        let s = MemoryStore::new();
        assert_eq!(s.load(), Ok(None));
        s.save(&creds()).unwrap();
        assert_eq!(s.load().unwrap(), Some(creds()));
        s.delete().unwrap();
        assert_eq!(s.load(), Ok(None));
    }

    #[test]
    fn unsupported_store_says_so() {
        let s = UnsupportedStore;
        assert_eq!(s.load(), Err(StoreError::Unsupported));
        assert_eq!(s.save(&creds()), Err(StoreError::Unsupported));
        assert_eq!(s.delete(), Err(StoreError::Unsupported));
    }

    #[test]
    fn os_status_mapping() {
        use OsStatusClass::*;
        let table = [
            (-25300, NotFound),
            (-25293, Denied),
            (-128, Denied),
            (-25308, Denied),
            (-25299, Other(-25299)), // duplicate item
            (-34018, Other(-34018)),
            (0, Other(0)),
        ];
        for (code, want) in table {
            assert_eq!(classify_os_status(code), want, "{code}");
        }
    }

    #[tokio::test]
    async fn an_unanswered_prompt_is_denied() {
        struct Slow;
        impl SlackCredentialStore for Slow {
            fn load(&self) -> Result<Option<SlackCredentials>, StoreError> {
                std::thread::sleep(Duration::from_millis(400));
                Ok(None)
            }
            fn save(&self, _: &SlackCredentials) -> Result<(), StoreError> {
                Ok(())
            }
            fn delete(&self) -> Result<(), StoreError> {
                Ok(())
            }
        }
        let r = run_blocking(Arc::new(Slow), Duration::from_millis(50), |s| s.load()).await;
        assert_eq!(r, Err(StoreError::Denied));
    }

    #[tokio::test]
    async fn run_blocking_passes_results_through() {
        let store: Arc<dyn SlackCredentialStore> = Arc::new(MemoryStore::new());
        let r = run_blocking(store, KEYCHAIN_TIMEOUT, |s| s.load()).await;
        assert_eq!(r, Ok(None));
    }
}
