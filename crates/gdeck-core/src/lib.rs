//! gdeck-core: talk to Logitech G peripherals on Linux.
//!
//! Layers, bottom up:
//! - [`hidraw`]: find and open /dev/hidrawN nodes.
//! - [`hidpp`] / [`centurion`]: the two wire protocols, each exposed as a [`Channel`].
//! - [`device`]: discovery and the feature table of each device.

pub mod centurion;
pub mod channel;
pub mod device;
pub mod error;
pub mod features;
pub mod hidpp;
pub mod hidraw;
pub mod lighting;
pub mod settings;
pub mod uinput;

pub use channel::{Channel, Protocol};
pub use device::{Device, Event, FeatureInfo, Identity, Link, discover, probe};
pub use error::{Error, Result};
