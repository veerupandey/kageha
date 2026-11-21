//! Embedded encrypted credential storage and durable OAuth refresh.
pub use kageha_core::contracts::credentials::*;
pub mod crypto;
pub mod keys;
pub mod oauth;
pub mod recovery;
pub mod repository;
pub mod sources;
pub mod vault;
pub use vault::Vault;
