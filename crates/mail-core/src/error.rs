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

impl Error {
    /// Worth trying again later: the server could not be reached or asked
    /// to retry. Rejections (a bad address, a refused login) are not.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Io(_) | Self::Timeout => true,
            Self::Smtp(e) => {
                e.is_transient()
                    || e.is_timeout()
                    || !(e.is_permanent() || e.is_client() || e.is_response() || e.is_tls())
            }
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
