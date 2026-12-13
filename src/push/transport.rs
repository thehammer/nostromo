//! The seam between the engine and Apple: one notification to one device, and
//! what came of it. The daemon's transport is [`ApnsSender`]; tests use the
//! loopback fake server through it, or a [`RecordingTransport`].

use async_trait::async_trait;

use crate::push::apns::{ApnsSender, SendResult, SenderStatus};
use crate::push::devices::PushDevice;
use crate::push::publisher::RelayRequest;

#[async_trait]
pub trait PushTransport: Send + Sync {
    /// Send `req` to `device`. No retry here: the next change of state is the retry.
    async fn send(&self, req: &RelayRequest, device: &PushDevice) -> SendResult;

    /// Figures for `nostromo push status`. Never a token, key or JWT.
    fn status(&self) -> SenderStatus {
        SenderStatus::default()
    }
}

#[async_trait]
impl PushTransport for ApnsSender {
    async fn send(&self, req: &RelayRequest, device: &PushDevice) -> SendResult {
        self.send_with_probe(req, device.environment, device.env_confirmed)
            .await
    }

    fn status(&self) -> SenderStatus {
        ApnsSender::status(self)
    }
}

#[cfg(feature = "test-support")]
pub use recording::RecordingTransport;

#[cfg(feature = "test-support")]
mod recording {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::PushTransport;
    use crate::push::apns::{SendResult, SenderStatus};
    use crate::push::devices::PushDevice;
    use crate::push::publisher::RelayRequest;
    use crate::push::wire::PushResultClass;

    /// A transport that records every request and answers from a script (then
    /// `Delivered`). Nothing leaves the process.
    #[derive(Default)]
    pub struct RecordingTransport {
        sent: Mutex<Vec<RelayRequest>>,
        script: Mutex<VecDeque<SendResult>>,
        status: Mutex<SenderStatus>,
    }

    impl RecordingTransport {
        pub fn new() -> Self {
            Self::default()
        }

        /// The next sends answer with these, in order.
        pub fn script(&self, results: Vec<SendResult>) {
            self.script.lock().unwrap().extend(results);
        }

        pub fn set_status(&self, status: SenderStatus) {
            *self.status.lock().unwrap() = status;
        }

        pub fn sent(&self) -> Vec<RelayRequest> {
            self.sent.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl PushTransport for RecordingTransport {
        async fn send(&self, req: &RelayRequest, device: &PushDevice) -> SendResult {
            self.sent.lock().unwrap().push(req.clone());
            self.script
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(SendResult {
                    class: PushResultClass::Delivered,
                    status: Some(200),
                    reason: None,
                    env_used: device.environment,
                    env_confirmed: None,
                })
        }

        fn status(&self) -> SenderStatus {
            *self.status.lock().unwrap()
        }
    }
}
