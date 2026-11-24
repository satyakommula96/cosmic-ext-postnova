// SPDX-License-Identifier: GPL-3.0-only

//! Mail backend for COSMIC Mail.
//!
//! Phase 0 holds only the data model and sample data so the UI can be built
//! against it. IMAP sync, the SQLite cache, SMTP and OAuth land in Phase 0.5.

pub mod demo;
pub mod error;
pub mod models;

pub use error::{Error, Result};
