// Copyright 2026 The PQC app contributors
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Getting this device's own certificate to the server, and back there when
//! it's gone.
//!
//! Nothing of this is stored. What counts is what the server shows: once in
//! each run, and whenever our own devices changed, the answer to a
//! `/keys/query` decides whether the certificate has to be uploaded. So it
//! doesn't matter where the app was stopped, and a server that went back to an
//! older state gets the certificate again. After an upload we look again, also if
//! the server doesn't tell us of a change.

use eyeball::Subscriber;
use ruma::{OwnedTransactionId, TransactionId, api::client::keys::upload_keys::v3::Request};
use tracing::{info, warn};

use super::OlmMachine;
use crate::{
    Account, OwnUserIdentityData, UserIdentityData,
    identities::certificate::{self, NotHybrid},
    olm::SignedJsonObject,
    store::Result as StoreResult,
    types::{DeviceKeys, UnsignedDeviceInfo},
};

/// How often one run of the app uploads the certificate. A server that keeps
/// dropping it gets no more than that.
const UPLOADS: u8 = 3;

/// How many requests may hold it. There are more of them than uploads, because
/// the app often stops before it has sent all that it asked for.
const REQUESTS: u8 = 20;

#[derive(Debug, Default)]
pub(super) struct OwnCertificate {
    /// Did this run already ask the server for our own keys?
    asked: bool,
    /// The server showed us our own keys, and we haven't looked at them yet or
    /// something was missing.
    look: bool,
    /// Our device keys with the certificate that we made. All uploads have the
    /// same one, so that a second upload changes nothing.
    made: Option<DeviceKeys>,
    /// How many requests held it, and which was the last one.
    requests: u8,
    last_request: Option<OwnedTransactionId>,
    /// How many of them were answered.
    uploads: u8,
}

impl OlmMachine {
    /// Have the server show us our own keys once, as soon as we could make a
    /// certificate.
    pub(super) async fn ask_for_own_keys_once(&self) -> StoreResult<()> {
        // Not while the cache is waited for: whoever has it may wait for this lock.
        let asked = self.inner.own_certificate.lock().await.asked;

        if !asked && self.can_certify().await {
            let cache = self.store().cache().await?;
            let key_query_manager = &self.inner.identity_manager.key_query_manager;
            key_query_manager.synced(&cache).await?.mark_user_as_changed(self.user_id()).await?;
            self.inner.own_certificate.lock().await.asked = true;
        }

        Ok(())
    }

    /// The server showed us our own keys.
    pub(super) async fn received_own_keys(&self) {
        self.inner.own_certificate.lock().await.look = true;
    }

    /// What the server showed of our own keys, if we have to look at it.
    pub(super) async fn shown_own_keys(
        &self,
    ) -> StoreResult<Option<(DeviceKeys, OwnUserIdentityData)>> {
        let look = self.inner.own_certificate.lock().await.look;
        if !look || !self.can_certify().await {
            return Ok(None);
        }

        let shown = self.store().get_own_device().await?.as_device_keys().clone();
        let identity = self.store().get_user_identity(self.user_id()).await?;

        Ok(identity.and_then(UserIdentityData::into_own).map(|identity| (shown, identity)))
    }

    /// Put our device keys with a certificate into the request, if the server
    /// has `shown` none that is valid.
    ///
    /// The caller holds the account, so nothing here may wait for the store.
    pub(super) async fn add_own_certificate(
        &self,
        account: &Account,
        (shown, identity): (DeviceKeys, OwnUserIdentityData),
        request_id: &TransactionId,
        request: &mut Option<Request>,
    ) {
        let mut own = self.inner.own_certificate.lock().await;

        // Before the first upload there's nothing to look at. That upload holds a certificate
        // already if we can make one.
        //
        // The certificate says that our one-time keys have two signatures, so those come first.
        if !own.look || !account.shared() || !account.signs_keys_twice() {
            return;
        }

        // The signatures that approve this device come first, and our private keys have to belong
        // to the identity that others see.
        let private_identity = self.store().private_identity();
        let private_identity = private_identity.lock().await;
        if identity.self_signing_key().verify_device_keys(&shown).is_err()
            || !private_identity.get_public_identity_diff(&identity).await.none_differ()
        {
            return;
        }

        let Some(key) = account.ml_dsa_65_key() else {
            return;
        };
        let fingerprint = private_identity.fingerprint().await;
        let check = |device_keys: &DeviceKeys| {
            let (master, self_signing) = (identity.master_key(), identity.self_signing_key());
            match certificate::check(device_keys, master, self_signing) {
                // A valid certificate can still be someone else's.
                Ok(device)
                    if &device.ml_dsa_key != key.public_key()
                        || Some(device.fingerprint) != fingerprint =>
                {
                    Err(NotHybrid::WrongIdentity)
                }
                Ok(device) if !device.signs_keys => Err(NotHybrid::FirstVersion),
                Ok(_) => Ok(()),
                Err(reason) => Err(reason),
            }
        };

        let refused = &self.inner.own_certificate_refused;
        let Err(reason) = check(&shown) else {
            own.look = false;
            refused.set_if_not_eq(false);
            return;
        };

        if own.uploads >= UPLOADS || own.requests >= REQUESTS {
            warn!(%reason, "The server doesn't keep this device's certificate");
            own.look = false;
            if own.uploads >= UPLOADS {
                refused.set_if_not_eq(true);
            }
            return;
        }

        // The certificate vouches for all the device says of itself, so that has to come from here
        // and not from the server.
        if shown.to_canonical_json().ok() != account.unsigned_device_keys().to_canonical_json().ok()
        {
            warn!("The server shows other keys for this device than it has");
            own.look = false;
            refused.set_if_not_eq(true);
            return;
        }

        if own.made.as_ref().is_none_or(|made| check(made).is_err()) {
            let mut device_keys = shown;
            device_keys.unsigned = UnsignedDeviceInfo::new();
            if let Err(error) = private_identity.certify_device(&mut device_keys, &key).await {
                warn!("Couldn't make this device's certificate: {error}");
                own.look = false;
                return;
            }
            own.made = Some(device_keys);
        }

        info!(%reason, "Uploading this device's certificate");
        request.get_or_insert_default().device_keys = own.made.as_ref().map(DeviceKeys::to_raw);
        own.requests += 1;
        own.last_request = Some(request_id.to_owned());
    }

    /// Our device keys with the signature that approves this device and with the certificate, for the
    /// moment when the private keys of the identity come here. Nothing before the first upload:
    /// that one holds both.
    pub async fn approved_device_keys(&self) -> StoreResult<Option<Request>> {
        if !self.can_certify().await {
            return Ok(None);
        }
        let (mut device_keys, key) = {
            let cache = self.store().cache().await?;
            let account = cache.account().await?;
            match account.ml_dsa_65_key() {
                Some(key) if account.shared() && account.signs_keys_twice() => {
                    (account.device_keys(), key)
                }
                _ => return Ok(None),
            }
        };
        {
            let private_identity = self.store().private_identity();
            let private_identity = private_identity.lock().await;
            if let Err(error) = private_identity.sign_device_keys(&mut device_keys).await {
                warn!("Couldn't sign this device: {error}");
                return Ok(None);
            }
            if let Err(error) = private_identity.certify_device(&mut device_keys, &key).await {
                warn!("Couldn't make this device's certificate: {error}");
                return Ok(None);
            }
        }
        let mut request = Request::new();
        request.device_keys = Some(device_keys.to_raw());
        // If the server drops it, the next upload is the same.
        self.inner.own_certificate.lock().await.made = Some(device_keys);
        Ok(Some(request))
    }

    /// The server took the keys we uploaded. Now we have to see whether the
    /// certificate is there.
    pub(super) async fn uploaded_own_keys(&self, request_id: &TransactionId) {
        let mut own = self.inner.own_certificate.lock().await;

        if own.last_request.take_if(|request| request == request_id).is_some() {
            own.uploads += 1;
            own.look = false;
            own.asked = false;
        }
    }

    /// Whether the server shows no certificate for this device, although it got
    /// one several times, or shows other keys for it than it has. New contacts
    /// can't write to us then.
    pub fn own_certificate_refused(&self) -> Subscriber<bool> {
        self.inner.own_certificate_refused.subscribe_reset()
    }

    async fn can_certify(&self) -> bool {
        let status = self.store().private_identity().lock().await.status().await;
        status.has_master && status.has_self_signing
    }
}
