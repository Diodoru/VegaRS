//! Helpers for the tests of this crate.

use std::sync::OnceLock;

use crate::compositor::headless_device;

/// The graphics device of the tests, or `None` (with a message) on a machine
/// without one: tests that need it then skip themselves.
///
/// All tests share a single device. Windows' software adapter, the one found
/// on machines without a graphics card such as CI runners, crashes when
/// several devices come and go at the same time.
pub fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    static DEVICE: OnceLock<Option<(wgpu::Device, wgpu::Queue)>> = OnceLock::new();
    let device = DEVICE.get_or_init(headless_device).clone();
    if device.is_none() {
        eprintln!("no graphics adapter: skipped");
    }
    device
}
