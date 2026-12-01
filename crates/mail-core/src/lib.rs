// SPDX-License-Identifier: GPL-3.0-only

//! Mail backend for COSMIC Mail: accounts, IMAP sync into a local SQLite
//! cache, message bodies, flags and SMTP sending. Independent of the UI.

pub mod autoconfig;
pub mod calendar;
pub mod compose;
pub mod config;
pub mod crypto;
pub mod db;
pub mod document;
pub mod error;
pub mod events;
pub mod http;
pub mod imap;
pub mod models;
pub mod oauth;
pub mod parse;
pub mod search;
pub mod secrets;
pub mod service;
pub mod smtp;
mod tls;

pub use error::{Error, Result};
pub use service::MailService;
