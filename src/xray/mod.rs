pub mod api;
pub mod config;
pub mod exits;
pub mod keys;
pub mod release;

/// Types generated from the trimmed Xray-core definitions in `proto/`.
#[allow(clippy::all, clippy::pedantic, dead_code)]
pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/xray_api.rs"));
}
