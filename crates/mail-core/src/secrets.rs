// SPDX-License-Identifier: GPL-3.0-only

//! Account passwords. Stored in the desktop keyring (Secret Service), never in
//! the database.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::error::{Error, Result};
use crate::models::AccountId;

const SERVICE: &str = "io.github.satyakommula96.CosmicMail";

pub trait SecretStore: Send + Sync {
    fn set(&self, account: AccountId, secret: &str) -> Result<()>;
    fn get(&self, account: AccountId) -> Result<String>;
    fn delete(&self, account: AccountId) -> Result<()>;
}

/// The system keyring.
pub struct Keyring;

impl Keyring {
    fn entry(account: AccountId) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, &format!("account-{account}"))
            .map_err(|e| Error::Secret(e.to_string()))
    }
}

impl SecretStore for Keyring {
    fn set(&self, account: AccountId, secret: &str) -> Result<()> {
        Self::entry(account)?
            .set_password(secret)
            .map_err(|e| Error::Secret(e.to_string()))
    }

    fn get(&self, account: AccountId) -> Result<String> {
        Self::entry(account)?
            .get_password()
            .map_err(|e| Error::Secret(e.to_string()))
    }

    fn delete(&self, account: AccountId) -> Result<()> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(Error::Secret(e.to_string())),
        }
    }
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<AccountId, String>>);

impl SecretStore for MemoryStore {
    fn set(&self, account: AccountId, secret: &str) -> Result<()> {
        self.0.lock().unwrap().insert(account, secret.to_owned());
        Ok(())
    }

    fn get(&self, account: AccountId) -> Result<String> {
        self.0
            .lock()
            .unwrap()
            .get(&account)
            .cloned()
            .ok_or(Error::NotFound("password"))
    }

    fn delete(&self, account: AccountId) -> Result<()> {
        self.0.lock().unwrap().remove(&account);
        Ok(())
    }
}
