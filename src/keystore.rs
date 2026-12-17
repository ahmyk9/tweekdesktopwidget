//! The Tweek API key, kept in Windows Credential Manager (never in the config file).

const SERVICE: &str = "TweekNotes";
const ACCOUNT: &str = "tweek-api-key";

fn entry() -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, ACCOUNT)
}

pub fn load() -> Option<String> {
    entry().ok()?.get_password().ok().filter(|k| !k.trim().is_empty())
}

pub fn store(key: &str) -> Result<(), String> {
    entry().and_then(|e| e.set_password(key.trim())).map_err(|e| e.to_string())
}

pub fn clear() -> Result<(), String> {
    match entry().and_then(|e| e.delete_credential()) {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}
