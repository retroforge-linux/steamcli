//! Steam content downloader.
//!
//! - [`cdn`]: content servers, ranked by measured speed, with failover.
//! - [`manifest`]: depot manifests (file lists with chunk maps).
//! - [`chunk`]: decrypt + decompress chunks (VZip/LZMA, VZstd, zip).
//! - [`install`]: install/update a set of depots into a folder.
//! - [`space`]: free disk space, and what an install takes of it.
//!
//! Getting depot keys, manifest request codes and the server list needs a
//! logged-in CM connection; that orchestration lives in the `client` crate.

pub mod cdn;
pub mod chunk;
pub mod crypto;
pub mod install;
pub mod manifest;
pub mod resume;
pub mod space;

pub use cdn::{Cdn, Server};
pub use install::{
    DepotJob, Phase, Prepared, Progress, Report, install, prepare, space_from_scratch,
};
pub use manifest::Manifest;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("download failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("disk error: {0}")]
    Io(#[from] std::io::Error),
    #[error("bad data: {0}")]
    Format(String),
    #[error("bad manifest: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("decryption failed: {0}")]
    Crypto(String),
    #[error("no content servers available")]
    NoServers,
    #[error("cancelled")]
    Cancelled,
    /// Set aside for another download; what's on disk is kept.
    #[error("stopped")]
    Stopped,
}

pub type Result<T> = std::result::Result<T, Error>;
