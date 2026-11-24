// SPDX-License-Identifier: GPL-3.0-only

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("account {0} not found")]
    AccountNotFound(AccountId),
    #[error("folder {0} not found")]
    FolderNotFound(FolderId),
}

use crate::models::{AccountId, FolderId};

pub type Result<T> = std::result::Result<T, Error>;
