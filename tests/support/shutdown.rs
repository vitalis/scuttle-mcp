//! Ends a test server as a client would.
use std::{
    process::Child,
    thread,
    time::{Duration, Instant},
};

/// Longer than the five seconds the MCP library gives unfinished calls once its input
/// has closed.
const EXIT_LIMIT: Duration = Duration::from_secs(10);

/// Waits for a server whose input the caller has closed, and kills it only if it does
/// not exit. A killed process writes no coverage profile.
pub fn finish(child: &mut Child) {
    let deadline = Instant::now() + EXIT_LIMIT;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    // Does nothing to a server that has exited.
    let _ = child.kill();
    let _ = child.wait();
}
