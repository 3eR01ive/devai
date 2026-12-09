//! The console's thin-client facade lives in `devai-client` and is shared with
//! the window (REQ-SRV-05): ONE door, one set of operations, so the console
//! and the window cannot drift into two readings of the same platform.

pub use devai_client::Platform;
