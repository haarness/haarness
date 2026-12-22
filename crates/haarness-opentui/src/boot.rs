//! When this system last started. It lives here because this crate is the one
//! place the workspace allows unsafe Rust for native calls.

use std::time::{Duration, SystemTime};

/// When Windows last started, sleep and hibernation counted, on the clock as
/// it reads now. A shutdown with Fast Startup on does not count as one.
#[allow(unsafe_code)]
#[must_use]
pub fn last_boot() -> Option<SystemTime> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTickCount64() -> u64;
    }
    // SAFETY: the call takes nothing and only returns a count.
    let up = Duration::from_millis(unsafe { GetTickCount64() });
    SystemTime::now().checked_sub(up)
}
