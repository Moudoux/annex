//! Sleeping with the PC (PLAN 4.8) isn't planned on macOS yet: no events. The same interface
//! as the Linux module.
#![allow(dead_code)]

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

pub enum Event {
    Sleep(Hold),
    Wake,
}

pub struct Hold;

impl Hold {
    pub fn release(self) {}
}

pub fn spawn() -> UnboundedReceiver<Event> {
    unbounded_channel().1
}
