//! Google Cloud.
#[cfg(feature = "bigtable-emulator")]
use gcloud_sdk as _; // The tests create tables with it.

#[cfg(feature = "bigtable")]
pub mod bigtable;
#[cfg(feature = "firestore")]
pub mod firestore;
