#![forbid(unsafe_code)]

#[cfg(any(
    feature = "gateway",
    feature = "remote-provider",
    feature = "image-client"
))]
pub mod images;
pub mod protocol;
#[cfg(feature = "worker")]
pub mod worker;

#[cfg(any(feature = "gateway", feature = "provider"))]
pub mod agent;
#[cfg(feature = "gateway")]
pub mod gateway;
#[cfg(feature = "gateway")]
pub mod store;

pub mod metadata;

#[cfg(any(
    feature = "gateway",
    feature = "remote-worker",
    feature = "remote-provider"
))]
pub mod shared;

#[cfg(feature = "client")]
pub mod client;
