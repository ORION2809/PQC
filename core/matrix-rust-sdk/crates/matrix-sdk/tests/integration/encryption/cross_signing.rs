// Copyright 2024 The Matrix.org Foundation C.I.C.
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

use std::{sync::Arc, time::Duration};

use matrix_sdk::{encryption::CrossSigningResetAuthType, test_utils::mocks::MatrixMockServer};
use matrix_sdk_test::async_test;
use ruma::api::{
    client::{keys::upload_signing_keys, uiaa},
    error::{ErrorKind, StandardErrorBody},
};
use ruma::{device_id, user_id};
use serde_json::Value;
use similar_asserts::assert_eq;
use strass::assert_let;
use wiremock::ResponseTemplate;

#[async_test]
async fn test_reset_legacy_auth() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let user_id = client.user_id().expect("We should be able to access the user ID by now");

    assert!(
        !client.encryption().cross_signing_status().await.unwrap().is_complete(),
        "Initially we shouldn't have any cross-signin keys",
    );

    server.mock_upload_keys().ok().mock_once().mount().await;

    let reset_handle = {
        let _guard = server
            .mock_upload_cross_signing_keys()
            .error_uiaa_password()
            .expect(1)
            .mount_as_scoped()
            .await;

        client
            .encryption()
            .reset_cross_signing()
            .await
            .unwrap()
            .expect("We should have received a reset handle")
    };

    server.mock_upload_cross_signing_keys().ok().expect(1).mount().await;
    server.mock_upload_cross_signing_signatures().ok().expect(1).mount().await;

    assert_let!(CrossSigningResetAuthType::Uiaa(uiaa_info) = reset_handle.auth_type());

    reset_handle
        .auth(uiaa_info.as_password_auth_data(user_id.to_owned().into(), "1234".to_owned()))
        .await
        .expect("We should be able to reset the cross-signing keys using the reset handle");

    assert!(
        client.encryption().cross_signing_status().await.unwrap().is_complete(),
        "After the reset we have the cross-signing available.",
    );
}

/// The server takes the new identity, but the answer never comes. The device has
/// to go on with that identity, because nobody else has its private keys.
#[async_test]
async fn test_a_reset_goes_on_when_the_answer_got_lost() {
    let server = MatrixMockServer::new().await;
    server.mock_crypto_endpoints_preset().await;
    let alice = user_id!("@alice:localhost");
    let client =
        server.client_builder_for_crypto_end_to_end(alice, device_id!("PHONE")).build().await;
    let user_id = client.user_id().unwrap();
    let encryption = client.encryption();
    server.mock_sync().ok_and_run(&client, |_| {}).await;
    encryption.bootstrap_cross_signing(None).await.unwrap();
    let identity = async || {
        encryption.request_user_identity(user_id).await.unwrap();
        encryption.get_user_identity(user_id).await.unwrap().unwrap().master_key().clone()
    };
    let before = identity().await;
    assert!(!encryption.resume_cross_signing_reset().await.unwrap());

    server
        .mock_upload_cross_signing_keys()
        .expect_any_access_token()
        .error_uiaa_password()
        .with_priority(1)
        .mock_once()
        .mount()
        .await;
    let reset = encryption.reset_cross_signing().await.unwrap().unwrap();
    server
        .mock_upload_cross_signing_keys()
        .expect_any_access_token()
        .respond_with(ResponseTemplate::new(400))
        .with_priority(1)
        .mock_once()
        .mount()
        .await;
    assert_let!(CrossSigningResetAuthType::Uiaa(info) = reset.auth_type());
    let auth = info.as_password_auth_data(user_id.to_owned().into(), "1234".to_owned());
    reset.auth(auth).await.unwrap_err();

    // The server still has the old identity.
    assert!(!encryption.resume_cross_signing_reset().await.unwrap());
    assert!(!encryption.has_unfinished_cross_signing_reset().await.unwrap());
    assert_eq!(identity().await, before);

    // Now it has the new one.
    let uploads = server.received_requests().await.unwrap();
    let upload = uploads.iter().rfind(|one| one.url.path().ends_with("device_signing/upload"));
    let keys: Value = upload.unwrap().body_json().unwrap();
    let mut again = upload_signing_keys::v3::Request::new();
    again.master_key = serde_json::from_value(keys["master_key"].clone()).unwrap();
    again.self_signing_key = serde_json::from_value(keys["self_signing_key"].clone()).unwrap();
    again.user_signing_key = serde_json::from_value(keys["user_signing_key"].clone()).unwrap();
    client.send(again).await.unwrap();

    assert!(encryption.resume_cross_signing_reset().await.unwrap());
    assert!(encryption.has_unfinished_cross_signing_reset().await.unwrap());
    assert_ne!(identity().await, before);
    assert!(encryption.cross_signing_status().await.unwrap().is_complete());
    assert!(encryption.get_own_device().await.unwrap().unwrap().is_cross_signed_by_owner());

    encryption.forget_cross_signing_reset().await.unwrap();
    assert!(!encryption.resume_cross_signing_reset().await.unwrap());
}

#[async_test]
async fn test_reset_legacy_auth_invalid_password() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let user_id = client.user_id().expect("We should be able to access the user ID by now");

    assert!(
        !client.encryption().cross_signing_status().await.unwrap().is_complete(),
        "Initially we shouldn't have any cross-signin keys",
    );

    server.mock_upload_keys().ok().expect(0).mount().await;

    let reset_handle = {
        let _guard = server
            .mock_upload_cross_signing_keys()
            .error_uiaa_password()
            .expect(1)
            .mount_as_scoped()
            .await;

        client
            .encryption()
            .reset_cross_signing()
            .await
            .unwrap()
            .expect("We should have received a reset handle")
    };

    server.mock_upload_cross_signing_keys().uiaa_invalid_password().expect(1).mount().await;

    assert_let!(CrossSigningResetAuthType::Uiaa(uiaa_info) = reset_handle.auth_type());

    reset_handle
        .auth(
            uiaa_info.as_password_auth_data(user_id.to_owned().into(), "wrong-password".to_owned()),
        )
        .await
        .expect_err("Resetting with the wrong password should return the error");

    assert!(!client.encryption().has_kept_cross_signing_reset().await.unwrap());
}

#[async_test]
async fn test_reset_unstable_oauth() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().logged_in_with_oauth().build().await;

    assert!(
        !client.encryption().cross_signing_status().await.unwrap().is_complete(),
        "Initially we shouldn't have any cross-signing keys",
    );

    server.mock_upload_keys().ok().expect(1).named("Initial device keys upload").mount().await;

    // Return the UIAA response 5 times.
    server
        .mock_upload_cross_signing_keys()
        .uiaa_unstable_oauth()
        .up_to_n_times(5)
        .expect(5)
        .named("Trying to upload the cross-signing keys with UIAA response")
        .mount()
        .await;

    // And finally succeed. This works because the first mocked endpoint that
    // matches the path is used until it is invalidated by `up_to_n_times`.
    server
        .mock_upload_cross_signing_keys()
        .ok()
        .expect(1)
        .named("Succeeding to upload the cross-signing keys")
        .mount()
        .await;

    server
        .mock_upload_cross_signing_signatures()
        .ok()
        .expect(1)
        .named("Final signatures upload")
        .mount()
        .await;

    // First requests gives us a reset handle.
    let reset_handle = client
        .encryption()
        .reset_cross_signing()
        .await
        .unwrap()
        .expect("We should have received a reset handle");

    assert_let!(CrossSigningResetAuthType::OAuth(oauth_info) = reset_handle.auth_type());
    assert_eq!(
        oauth_info.approval_url.as_str(),
        format!("{}/account/?action=org.matrix.cross_signing_reset", server.uri())
    );

    // Then it retries until it succeeds.
    reset_handle.auth(oauth_info.as_auth_data()).await.expect("We should be able to reset the cross-signing keys after some attempts, waiting for the auth issue to allow us to upload");

    assert!(
        client.encryption().cross_signing_status().await.unwrap().is_complete(),
        "After the reset we have the cross-signing available.",
    );
}

#[async_test]
async fn test_reset_stable_oauth() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().logged_in_with_oauth().build().await;

    assert!(
        !client.encryption().cross_signing_status().await.unwrap().is_complete(),
        "Initially we shouldn't have any cross-signing keys",
    );

    let session = "oauth_session";
    let mut expected_oauth = uiaa::OAuth::new();
    expected_oauth.session = Some(session.to_owned());
    let expected_auth_data = uiaa::AuthData::OAuth(expected_oauth);

    server.mock_upload_keys().ok().expect(1).named("Initial device keys upload").mount().await;

    // First, return the UIAA response without expecting the UIAA auth data in
    // the request.
    server
        .mock_upload_cross_signing_keys()
        .uiaa_stable_oauth(session, None)
        .mock_once()
        .named("Trying to upload the cross-signing keys with UIAA response without auth data")
        .mount()
        .await;

    // Then return the UIAA response 5 times while expecting the UIAA auth data
    // in the request.
    let extra_error =
        StandardErrorBody::new(ErrorKind::Forbidden, "Stage not completed".to_owned());
    server
        .mock_upload_cross_signing_keys()
        .expect_uiaa_auth_data(&expected_auth_data)
        .uiaa_stable_oauth(session, Some(&extra_error))
        .up_to_n_times(5)
        .expect(5)
        .named("Trying to upload the cross-signing keys with UIAA response and auth data")
        .mount()
        .await;

    // And finally succeed. This works because the first mocked endpoint that
    // matches the path is used until it is invalidated by `up_to_n_times`.
    server
        .mock_upload_cross_signing_keys()
        .expect_uiaa_auth_data(&expected_auth_data)
        .ok()
        .expect(1)
        .named("Succeeding to upload the cross-signing keys")
        .mount()
        .await;

    server
        .mock_upload_cross_signing_signatures()
        .ok()
        .expect(1)
        .named("Final signatures upload")
        .mount()
        .await;

    // First requests gives us a reset handle.
    let reset_handle = client
        .encryption()
        .reset_cross_signing()
        .await
        .unwrap()
        .expect("We should have received a reset handle");

    assert_let!(CrossSigningResetAuthType::OAuth(oauth_info) = reset_handle.auth_type());
    assert_eq!(
        oauth_info.approval_url.as_str(),
        format!("{}/account/?action=org.matrix.cross_signing_reset", server.uri())
    );

    // Then it retries until it succeeds.
    reset_handle.auth(oauth_info.as_auth_data()).await.expect("We should be able to reset the cross-signing keys after some attempts, waiting for the auth issue to allow us to upload");

    assert!(
        client.encryption().cross_signing_status().await.unwrap().is_complete(),
        "After the reset we have the cross-signing available.",
    );
}

#[async_test]
async fn test_reset_cancel_during_auth_does_not_commit() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let user_id = client.user_id().unwrap();

    // Mock a UIAA response for the cross-signing keys upload, which will get us
    // a reset handle.
    server.mock_upload_cross_signing_keys().error_uiaa_password().mount().await;

    // Assert that nothing may be committed or uploaded after cancellation.
    server.mock_upload_cross_signing_signatures().ok().expect(0).mount().await;
    server.mock_upload_keys().ok().expect(0).mount().await;

    let reset_handle = client
        .encryption()
        .reset_cross_signing()
        .await
        .unwrap()
        .expect("We should have received a reset handle");

    assert_let!(CrossSigningResetAuthType::Uiaa(uiaa_info) = reset_handle.auth_type());
    let auth_data = uiaa_info.as_password_auth_data(user_id.to_owned().into(), "1234".to_owned());

    // Spawn a task that will try to authenticate and reset the cross-signing
    // keys.
    let reset_handle = Arc::new(reset_handle);
    let auth_task = tokio::spawn({
        let handle = reset_handle.clone();
        async move { handle.auth(auth_data).await }
    });

    // Wait a bit and then cancel the reset handle.
    tokio::time::sleep(Duration::from_millis(500)).await;
    reset_handle.cancel().await;

    auth_task.await.unwrap().expect("A cancelled reset should return Ok without committing");

    // Assert that the store was not updated with the new cross-signing keys.
    assert!(
        !client.encryption().cross_signing_status().await.unwrap().is_complete(),
        "A cancelled reset must not commit the new identity to the store",
    );
}
