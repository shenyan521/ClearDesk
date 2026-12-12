use clipboardx_model::{SecretStore, StorageError};
use keyring::Entry;
use rand::Rng;
use zeroize::Zeroizing;

const KEYRING_SERVICE: &str = "io.cleardesk.clipboardx";
const MASTER_KEY_ACCOUNT: &str = "master_key_v1";

/// Production `SecretStore` backed by the OS credential store
/// (Windows Credential Manager, macOS Keychain, or Linux Secret Service).
#[derive(Debug)]
pub struct OsSecretStore {
    history_db_exists: bool,
}

impl OsSecretStore {
    pub const fn new(history_db_exists: bool) -> Self {
        Self { history_db_exists }
    }

    fn entry(account: &str) -> Result<Entry, StorageError> {
        Entry::new(KEYRING_SERVICE, account)
            .map_err(|err| StorageError::Keyring(format!("create keyring entry failed: {err}")))
    }
}

impl SecretStore for OsSecretStore {
    fn get_or_create_master_key(&self) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        let entry = Self::entry(MASTER_KEY_ACCOUNT)?;
        match entry.get_secret() {
            Ok(secret) if secret.len() == 32 => Ok(Zeroizing::new(secret)),
            Ok(secret) if !secret.is_empty() => {
                // Decode hex-encoded keys stored by legacy or string-only keyring backends.
                if let Ok(decoded) = hex::decode(&secret)
                    && decoded.len() == 32
                {
                    return Ok(Zeroizing::new(decoded));
                }
                Err(StorageError::Keyring(
                    "stored master key has unexpected length".to_owned(),
                ))
            }
            Ok(_) | Err(keyring::Error::NoEntry) => {
                if self.history_db_exists {
                    return Err(StorageError::Keyring(
                        "clipboard history database exists but its master key is missing".to_owned(),
                    ));
                }
                let mut key = Zeroizing::new(vec![0u8; 32]);
                rand::rng().fill_bytes(&mut key);
                entry.set_secret(&key).map_err(|err| {
                    StorageError::Keyring(format!("persist master key failed: {err}"))
                })?;
                Ok(key)
            }
            Err(err) => Err(StorageError::Keyring(format!(
                "read master key failed: {err}"
            ))),
        }
    }
}
