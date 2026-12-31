//! One secret in the Secret Service of a Linux desktop, like GNOME's keyring or KWallet.
//!
//! The crate `keyring` did this before, and what it wrote has to be found again: the same names,
//! and the same places. Its version 3 asks over a D-Bus library with known weaknesses.

use std::collections::HashMap;

use secret_service::{
    EncryptionType, Error,
    blocking::{Item, SecretService},
};

/// The words that name one secret.
fn names<'a>(service: &'a str, user: &'a str) -> HashMap<&'a str, &'a str> {
    HashMap::from([("service", service), ("username", user)])
}

/// Nothing when there is none. Everything else that goes wrong is an error, because whoever hears
/// “there is none” makes a new one, and what the old one closed can't be opened any more.
pub fn get(
    service: &str,
    user: &str,
) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
    // The secret goes over the bus encrypted.
    let store = SecretService::connect(EncryptionType::Dh)?;
    let mut named = names(service, user);
    named.insert("target", "default");
    let found = store.search_items(named)?;
    let mut items: Vec<Item<'_>> = found.unlocked.into_iter().chain(found.locked).collect();
    // The very first versions wrote no target.
    let first;
    if items.is_empty() {
        first = match store.get_default_collection() {
            Ok(collection) => Some(collection),
            Err(Error::NoResult) => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(collection) = &first {
            items = collection.search_items(names(service, user))?;
        }
    }
    match items.as_slice() {
        [] => Ok(None),
        [item] => {
            // The system asks the person for their password if it has to.
            if item.is_locked()? {
                item.unlock()?;
            }
            Ok(Some(item.get_secret()?))
        }
        _ => Err("the key storage holds two secrets under the same name".into()),
    }
}

/// Whether this desktop has no key storage at all.
pub fn is_missing(error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    match error.downcast_ref::<Error>() {
        Some(Error::Unavailable) => true,
        // The bus is there, and knows nobody who keeps keys.
        Some(problem @ (Error::Zbus(_) | Error::ZbusFdo(_))) => {
            let words = problem.to_string();
            ["ServiceUnknown", "NameHasNoOwner"]
                .iter()
                .any(|one| words.contains(one))
        }
        _ => false,
    }
}

pub fn set(
    service: &str,
    user: &str,
    secret: &[u8],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let store = SecretService::connect(EncryptionType::Dh)?;
    let collection = match store.get_default_collection() {
        // Nobody has kept anything there yet, for example after signing in without a password. The
        // system asks for a new password then.
        Err(Error::NoResult) => store.create_collection("Default keyring", "default")?,
        found => found?,
    };
    if collection.is_locked()? {
        collection.unlock()?;
    }
    let mut named = names(service, user);
    named.insert("target", "default");
    named.insert("application", "rust-keyring");
    let label = format!("{user}@{service}:default");
    collection.create_item(&label, named, secret, true, "text/plain")?;
    Ok(())
}
