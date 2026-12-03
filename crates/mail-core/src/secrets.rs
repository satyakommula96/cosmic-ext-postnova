// SPDX-License-Identifier: GPL-3.0-only

//! Account passwords. Stored in the desktop keyring (Secret Service), never in
//! the database.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::error::{Error, Result};
use crate::models::AccountId;

const SERVICE: &str = "io.github.satyakommula96.Postnova";
/// Where passwords were kept before the app was renamed from "COSMIC Mail";
/// read when the new entry is missing, and copied under the new name.
const OLD_SERVICE: &str = "io.github.satyakommula96.CosmicMail";

pub trait SecretStore: Send + Sync {
    fn set(&self, account: AccountId, secret: &str) -> Result<()>;
    fn get(&self, account: AccountId) -> Result<String>;
    fn delete(&self, account: AccountId) -> Result<()>;
}

/// The system keyring.
pub struct Keyring;

impl Keyring {
    /// The keyring service: `POSTNOVA_KEYRING_SERVICE` when set, so a
    /// separate profile (`XDG_DATA_HOME` elsewhere, for development or
    /// screenshots) cannot read or overwrite the real accounts' passwords,
    /// which are keyed by account number.
    fn service() -> Option<String> {
        std::env::var("POSTNOVA_KEYRING_SERVICE")
            .ok()
            .filter(|s| !s.is_empty())
    }

    fn entry(account: AccountId) -> Result<keyring::Entry> {
        match Self::service() {
            Some(service) => Self::entry_in(&service, account),
            None => Self::entry_in(SERVICE, account),
        }
    }

    fn entry_in(service: &str, account: AccountId) -> Result<keyring::Entry> {
        keyring::Entry::new(service, &format!("account-{account}"))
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
        match Self::entry(account)?.get_password() {
            Err(keyring::Error::NoEntry) if Self::service().is_none() => {
                // Saved before the rename: copied to the new name (the old
                // entry stays, for the old version until it is replaced).
                let secret = Self::entry_in(OLD_SERVICE, account)?
                    .get_password()
                    .map_err(|e| Error::Secret(e.to_string()))?;
                let _ = self.set(account, &secret);
                Ok(secret)
            }
            result => result.map_err(|e| Error::Secret(e.to_string())),
        }
    }

    fn delete(&self, account: AccountId) -> Result<()> {
        let services = match Self::service() {
            Some(service) => vec![service],
            None => vec![SERVICE.to_owned(), OLD_SERVICE.to_owned()],
        };
        for service in &services {
            match Self::entry_in(service, account)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => {}
                Err(e) => return Err(Error::Secret(e.to_string())),
            }
        }
        Ok(())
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
