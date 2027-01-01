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

/// All that have this name. There are two if the person has chosen another keyring as their usual one since, and
/// the system wrote the secret there once more.
fn items<'a>(
    store: &'a SecretService,
    service: &str,
    user: &str,
) -> Result<Vec<Item<'a>>, Box<dyn std::error::Error + Send + Sync>> {
    let mut named = names(service, user);
    named.insert("target", "default");
    let found = store.search_items(named)?;
    let items: Vec<Item<'_>> = found.unlocked.into_iter().chain(found.locked).collect();
    if !items.is_empty() {
        return Ok(items);
    }
    // The very first versions wrote no target.
    let found = store.search_items(names(service, user))?;
    let mut items = Vec::new();
    for item in found.unlocked.into_iter().chain(found.locked) {
        if !item.get_attributes()?.contains_key("target") {
            items.push(item);
        }
    }
    Ok(items)
}

/// Nothing when there is none. Everything else that goes wrong is an error, because whoever hears
/// “there is none” makes a new one, and what the old one closed can't be opened any more.
///
/// If there are several, they come one after the other, and the engine finds out which one fits.
pub fn get(
    service: &str,
    user: &str,
) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
    // The secret goes over the bus encrypted.
    let store = SecretService::connect(EncryptionType::Dh)?;
    let (mut all, mut problem) = (Vec::new(), None);
    for item in items(&store, service, user)? {
        // The system asks the person for their password if it has to.
        // One that can't be had doesn't matter if there is another one.
        match read(&item) {
            Ok(secret) => all.push(secret),
            Err(error) => problem = Some(error),
        }
    }
    if let Some(problem) = problem.filter(|_| all.is_empty()) {
        return Err(problem.into());
    }
    Ok((!all.is_empty()).then(|| each_once(&all)))
}

fn read(item: &Item<'_>) -> Result<Vec<u8>, Error> {
    if item.is_locked()? {
        item.unlock()?;
    }
    item.get_secret()
}

/// Each secret once. One of 32 bytes has its place in it, whatever stands before it.
fn each_once(all: &[Vec<u8>]) -> Vec<u8> {
    let mut once: Vec<&[u8]> = Vec::new();
    for one in all.iter().flat_map(|all| all.chunks(32)) {
        if !once.contains(&one) {
            once.push(one);
        }
    }
    once.concat()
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
    // Where it was before. A second one in another place would stay as it is when this one changes.
    let known = items(&store, service, user)?;
    if !known.is_empty() {
        for item in known {
            if item.is_locked()? {
                item.unlock()?;
            }
            item.set_secret(secret, "text/plain")?;
        }
        return Ok(());
    }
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

#[cfg(test)]
mod tests {
    use super::each_once;

    #[test]
    fn a_secret_that_is_in_two_places_comes_once() {
        let (old, new) = (vec![1; 32], vec![2; 32]);
        let both = [old.clone(), new.clone()].concat();
        assert_eq!(each_once(&[both.clone(), both.clone()]), both);
        assert_eq!(each_once(&[old.clone(), both.clone()]), both);
        assert_eq!(each_once(&[old.clone()]), old);
        assert_eq!(each_once(&[vec![1; 31]]).len(), 31);
    }
}
