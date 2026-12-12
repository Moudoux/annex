//! Touch on macOS: not supported (decided 2026-12-12; macOS has no public multi-touch
//! injection). The same interface as the Linux module; touch frames are dropped.

use annex_keys::Store;
use annex_proto::control::Contact;
use tracing::info;

use crate::Result;

#[derive(Clone)]
pub struct Input;

impl Input {
    pub fn spawn(_store: Store) -> Result<Self> {
        Ok(Self)
    }

    pub fn session_start(&self) {
        info!("touch is not supported on macOS: the viewer's touches are ignored");
    }

    pub fn touch(&self, _t_us: u64, _recv_us: u64, _contacts: Vec<Contact>) {}

    pub fn session_end(&self) {}
}
