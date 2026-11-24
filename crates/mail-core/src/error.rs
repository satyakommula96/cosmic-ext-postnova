// SPDX-License-Identifier: GPL-3.0-only

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("IMAP: {0}")]
    Imap(#[from] async_imap::error::Error),
    #[error("SMTP: {0}")]
    Smtp(#[from] lettre::transport::smtp::Error),
    #[error("could not build message: {0}")]
    Message(String),
    #[error("network: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS: {0}")]
    Tls(String),
    #[error("password storage: {0}")]
    Secret(String),
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("the server rejected the login: {0}")]
    Auth(String),
    #[error("timed out")]
    Timeout,
}

pub type Result<T> = std::result::Result<T, Error>;
