//! NodePanel: a control panel for VLESS + TCP + REALITY servers, built on Xray-core.

pub mod agent;
pub mod panel;
mod quic;
pub mod shared;
pub mod target;
pub mod tls;
pub mod util;
pub mod xray;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
