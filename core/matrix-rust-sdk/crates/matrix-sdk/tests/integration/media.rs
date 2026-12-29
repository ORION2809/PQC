use std::{fs, io::Read};

use eyeball::SharedObservable;
use matrix_sdk::{
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    test_utils::mocks::MatrixMockServer,
};
use matrix_sdk_base::{
    crypto::{AttachmentEncryptor, PaddedFile, padded_size},
    media::store::IgnoreMediaRetentionPolicy,
};
use matrix_sdk_test::async_test;
use ruma::{
    MxcUri,
    api::client::media::get_content_thumbnail::v3::Method,
    assign,
    events::room::{EncryptedFile, ImageInfo, MediaSource, message::ImageMessageEventContent},
    mxc_uri, owned_mxc_uri, uint,
};
use tempfile::tempdir;

#[async_test]
async fn test_get_media_content_no_auth() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;
    let expected_content = b"Hello, World!";

    server
        .mock_versions()
        .with_versions(vec!["v1.1"])
        .ok()
        .named("versions")
        .expect(1)
        .mount()
        .await;

    let media = client.media();

    let request = MediaRequestParameters {
        source: MediaSource::Plain(owned_mxc_uri!("mxc://localhost/textfile")),
        format: MediaFormat::File,
    };

    // First time, without the cache.
    {
        let _mock_guard = server
            .mock_media_download()
            .ok_plain_text()
            .named("get_file_no_cache")
            .expect(1)
            .mount_as_scoped()
            .await;

        assert_eq!(media.get_media_content(&request, false).await.unwrap(), expected_content);
    }

    // Second time, without the cache, error from the HTTP server.
    {
        let _mock_guard = server
            .mock_media_download()
            .error500()
            .named("get_file_no_cache_error")
            .expect(1)
            .mount_as_scoped()
            .await;

        assert!(media.get_media_content(&request, false).await.is_err());
    }

    // Third time, with the cache.
    {
        let _mock_guard = server
            .mock_media_download()
            .ok_plain_text()
            .named("get_file_with_cache")
            .expect(1)
            .mount_as_scoped()
            .await;

        assert_eq!(media.get_media_content(&request, true).await.unwrap(), expected_content);
    }

    // Third time, with the cache, the HTTP server isn't reached.
    {
        let _mock_guard = server
            .mock_media_download()
            .error500()
            .named("get_file_with_cache_error")
            .expect(0)
            .mount_as_scoped()
            .await;

        assert_eq!(
            client.media().get_media_content(&request, true).await.unwrap(),
            expected_content
        );
    }
}

#[async_test]
async fn test_get_cached_media_content() {
    // Given a client with an empty media cache.
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;
    let expected_content = b"Hello, World!";

    server.mock_versions().with_versions(vec!["v1.1"]).ok().named("versions").mount().await;

    let media = client.media();

    let source = MediaSource::Plain(owned_mxc_uri!("mxc://localhost/textfile"));
    let request = MediaRequestParameters { source: source.clone(), format: MediaFormat::File };

    {
        let _mock_guard = server
            .mock_media_download()
            .ok_plain_text()
            .named("get_file_not_cached")
            .expect(0)
            .mount_as_scoped()
            .await;

        // When getting the cached media content.
        let content = media.get_cached_media_content(&request).await.unwrap();

        // Then nothing is returned, and the server isn't contacted.
        assert!(content.is_none());
    }

    // Simulate the media content being cached.
    {
        let _mock_guard = server
            .mock_media_download()
            .ok_plain_text()
            .named("get_file_fill_cache")
            .expect(1)
            .mount_as_scoped()
            .await;

        media.get_media_content(&request, true).await.unwrap();
    }

    // When getting the cached media content.
    let content = media.get_cached_media_content(&request).await.unwrap();

    // Then the cached content is returned.
    assert_eq!(content.unwrap(), expected_content);

    // When getting the cached content for a thumbnail of the same source.
    let thumbnail_request = MediaRequestParameters {
        source,
        format: MediaFormat::Thumbnail(MediaThumbnailSettings::new(uint!(100), uint!(100))),
    };
    let content = media.get_cached_media_content(&thumbnail_request).await.unwrap();

    // Then nothing is returned, as only the file has been cached.
    assert!(content.is_none());
}

#[async_test]
async fn test_get_media_file() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;

    server.mock_versions().with_versions(vec!["v1.1"]).ok().named("versions").mount().await;
    server.mock_media_download().ok_plain_text().named("get_file").expect(2).mount().await;

    let request = MediaRequestParameters {
        source: MediaSource::Plain(owned_mxc_uri!("mxc://localhost/textfile")),
        format: MediaFormat::File,
    };
    let temp_dir = tempdir().unwrap();

    let handle = client
        .media()
        .get_media_file(
            &request,
            Some("hello.txt".to_owned()),
            &mime::TEXT_PLAIN,
            false,
            Some(temp_dir.path().to_str().unwrap().to_owned()),
        )
        .await
        .unwrap();

    assert_eq!(handle.path().file_name().unwrap(), "hello.txt");
    assert_eq!(fs::read(handle.path()).unwrap(), b"Hello, World!");

    // The persisted file can be read without seeking back to its start first.
    let mut file = handle.persist(&temp_dir.path().join("persisted.txt")).unwrap();
    let mut content = String::new();
    file.read_to_string(&mut content).unwrap();
    assert_eq!(content, "Hello, World!");

    // Test doing it with download progress updates:
    let observer = SharedObservable::default();
    let handle = client
        .media()
        .get_media_file(
            &request,
            Some("hello2.txt".to_owned()),
            &mime::TEXT_PLAIN,
            false,
            Some(temp_dir.path().to_str().unwrap().to_owned()),
        )
        .with_recv_progress_observable(observer.clone())
        .await
        .unwrap();

    assert_eq!(handle.path().file_name().unwrap(), "hello2.txt");
    assert_eq!(fs::read(handle.path()).unwrap(), b"Hello, World!");

    let progress = observer.get();
    assert_eq!(progress.current, b"Hello, World!".len());
    assert_eq!(progress.total, b"Hello, World!".len());
}

#[async_test]
async fn test_get_media_file_no_auth() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;

    server
        .mock_versions()
        .with_versions(vec!["v1.1"])
        .ok()
        .named("versions")
        .expect(1)
        .mount()
        .await;

    let event_content = ImageMessageEventContent::plain(
        "filename.jpg".into(),
        owned_mxc_uri!("mxc://example.org/image"),
    )
    .info(Box::new(assign!(ImageInfo::new(), {
        height: Some(uint!(398)),
        width: Some(uint!(394)),
        mimetype: Some("image/jpeg".into()),
        size: Some(uint!(31037)),
    })));

    // Get the file.
    server.mock_media_download().ok_image().named("get_file").expect(1).mount().await;

    client.media().get_file(&event_content, false).await.unwrap();

    // Get a thumbnail, not animated.
    server
        .mock_media_thumbnail(Method::Scale, 100, 100, false)
        .ok()
        .expect(1)
        .named("get_thumbnail_no_animated")
        .mount()
        .await;

    client
        .media()
        .get_thumbnail(
            &event_content,
            MediaThumbnailSettings::with_method(Method::Scale, uint!(100), uint!(100)),
            true,
        )
        .await
        .unwrap();

    // Get a thumbnail, animated.
    server
        .mock_media_thumbnail(Method::Crop, 100, 100, true)
        .ok()
        .expect(1)
        .named("get_thumbnail_animated_true")
        .mount()
        .await;

    let settings = MediaThumbnailSettings {
        method: Method::Crop,
        width: uint!(100),
        height: uint!(100),
        animated: true,
    };
    client.media().get_thumbnail(&event_content, settings, true).await.unwrap();
}

#[async_test]
async fn test_get_media_file_with_auth_matrix_1_11() {
    // The server must advertise support for v1.11 or newer for authenticated
    // media support, so we make the request instead of assuming.
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;

    server
        .mock_versions()
        .with_versions(vec!["v1.11"])
        .ok()
        .expect(1)
        .named("versions")
        .mount()
        .await;

    // Build event content.
    let event_content = ImageMessageEventContent::plain(
        "filename.jpg".into(),
        owned_mxc_uri!("mxc://example.org/image"),
    )
    .info(Box::new(assign!(ImageInfo::new(), {
        height: Some(uint!(398)),
        width: Some(uint!(394)),
        mimetype: Some("image/jpeg".into()),
        size: Some(uint!(31037)),
    })));

    // Get the full file.
    server.mock_authed_media_download().ok_image().named("get_file").expect(1).mount().await;

    client.media().get_file(&event_content, false).await.unwrap();

    // Get a thumbnail, not animated.
    server
        .mock_authed_media_thumbnail(Method::Scale, 100, 100, false)
        .ok()
        .expect(1)
        .named("get_thumbnail_no_animated")
        .mount()
        .await;

    client
        .media()
        .get_thumbnail(
            &event_content,
            MediaThumbnailSettings::with_method(Method::Scale, uint!(100), uint!(100)),
            true,
        )
        .await
        .unwrap();

    // Get a thumbnail, animated.
    server
        .mock_authed_media_thumbnail(Method::Crop, 100, 100, true)
        .ok()
        .expect(1)
        .named("get_thumbnail_animated_true")
        .mount()
        .await;

    let settings = MediaThumbnailSettings {
        method: Method::Crop,
        width: uint!(100),
        height: uint!(100),
        animated: true,
    };
    client.media().get_thumbnail(&event_content, settings, true).await.unwrap();
}

#[async_test]
async fn test_get_media_file_with_auth_matrix_stable_feature() {
    // The server must advertise support for the stable feature for
    // authenticated media support, so we make the request instead of assuming.
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;

    server
        .mock_versions()
        .with_versions(vec!["v1.7", "v1.8", "v1.9", "v1.10"])
        .with_feature("org.matrix.msc3916.stable", true)
        .ok()
        .named("versions")
        .expect(1)
        .mount()
        .await;

    // Build event content.
    let event_content = ImageMessageEventContent::plain(
        "filename.jpg".into(),
        owned_mxc_uri!("mxc://example.org/image"),
    )
    .info(Box::new(assign!(ImageInfo::new(), {
        height: Some(uint!(398)),
        width: Some(uint!(394)),
        mimetype: Some("image/jpeg".into()),
        size: Some(uint!(31037)),
    })));

    // Get the full file.
    server.mock_authed_media_download().ok_image().named("get_file").expect(1).mount().await;

    client.media().get_file(&event_content, false).await.unwrap();

    // Get a thumbnail, not animated.
    server
        .mock_authed_media_thumbnail(Method::Scale, 100, 100, false)
        .ok()
        .expect(1)
        .named("get_thumbnail_no_animated")
        .mount()
        .await;

    client
        .media()
        .get_thumbnail(
            &event_content,
            MediaThumbnailSettings::with_method(Method::Scale, uint!(100), uint!(100)),
            true,
        )
        .await
        .unwrap();

    // Get a thumbnail, animated.
    server
        .mock_authed_media_thumbnail(Method::Crop, 100, 100, true)
        .ok()
        .expect(1)
        .named("get_thumbnail_animated_true")
        .mount()
        .await;

    let settings = MediaThumbnailSettings {
        method: Method::Crop,
        width: uint!(100),
        height: uint!(100),
        animated: true,
    };
    client.media().get_thumbnail(&event_content, settings, true).await.unwrap();
}

#[async_test]
async fn test_async_media_upload() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;

    // Declare Matrix version v1.7.
    server.mock_versions().with_versions(vec!["v1.7"]).ok().expect(1).mount().await;

    server.mock_media_allocate().ok().expect(1).mount().await;

    server
        .mock_media_allocated_upload("example.com", "AQwafuaFswefuhsfAFAgsw")
        .ok()
        .expect(1)
        .mount()
        .await;

    let mxc_uri = client.media().create_content_uri().await.unwrap();

    assert_eq!(mxc_uri.uri, "mxc://example.com/AQwafuaFswefuhsfAFAgsw");

    client
        .media()
        .upload_preallocated(mxc_uri, &mime::IMAGE_JPEG, b"hello world".to_vec())
        .await
        .unwrap();
}

#[async_test]
async fn test_get_media_preview_no_auth() {
    // A homeserver that predates Matrix 1.11 must be served by the deprecated
    // unauthenticated endpoint.
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;

    server.mock_versions().with_versions(vec!["v1.1"]).ok().named("versions").mount().await;

    let _guard = server
        .mock_media_preview()
        .ok()
        .named("get_media_preview_no_auth")
        .expect(1)
        .mount_as_scoped()
        .await;

    let data = client
        .media()
        .get_media_preview("https://matrix.org", None)
        .await
        .unwrap()
        .expect("the homeserver returned preview data");

    let json: serde_json::Value = serde_json::from_str(data.get()).unwrap();
    assert_eq!(json["og:title"], "Matrix Blog Post");
    assert_eq!(json["matrix:image:size"], 102_400);
}

#[async_test]
async fn test_get_media_preview_with_auth() {
    // A homeserver supporting Matrix 1.11 must be served by the authenticated
    // endpoint instead. The mock asserts the access token is sent.
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;

    server.mock_versions().with_versions(vec!["v1.11"]).ok().named("versions").mount().await;

    let _guard = server
        .mock_authed_media_preview()
        .ok()
        .named("get_media_preview_with_auth")
        .expect(1)
        .mount_as_scoped()
        .await;

    let data = client
        .media()
        .get_media_preview("https://matrix.org", None)
        .await
        .unwrap()
        .expect("the homeserver returned preview data");

    let json: serde_json::Value = serde_json::from_str(data.get()).unwrap();
    assert_eq!(json["og:title"], "Matrix Blog Post");
}

#[async_test]
async fn test_get_media_preview_empty_response() {
    // Homeservers return an empty object when no metadata could be extracted;
    // that is a success, not an error.
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;

    server.mock_versions().with_versions(vec!["v1.11"]).ok().named("versions").mount().await;

    let _guard = server
        .mock_authed_media_preview()
        .ok_empty()
        .named("get_media_preview_empty")
        .expect(1)
        .mount_as_scoped()
        .await;

    let data = client.media().get_media_preview("https://matrix.org", None).await.unwrap();

    let json: serde_json::Value = serde_json::from_str(data.expect("some data").get()).unwrap();
    assert_eq!(json, serde_json::json!({}));
}

#[async_test]
async fn test_get_media_preview_empty_response_no_auth() {
    // Same empty-metadata case as above, but served by the deprecated endpoint
    // on a pre-1.11 homeserver.
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;

    server.mock_versions().with_versions(vec!["v1.1"]).ok().named("versions").mount().await;

    let _guard = server
        .mock_media_preview()
        .ok_empty()
        .named("get_media_preview_empty_no_auth")
        .expect(1)
        .mount_as_scoped()
        .await;

    let data = client.media().get_media_preview("https://matrix.org", None).await.unwrap();

    let json: serde_json::Value = serde_json::from_str(data.expect("some data").get()).unwrap();
    assert_eq!(json, serde_json::json!({}));
}

#[async_test]
async fn test_get_media_preview_disabled_by_server() {
    // Homeservers may disable URL previews entirely, in which case the endpoint
    // is not routed at all and answers `M_UNRECOGNIZED`. That must surface as
    // an error rather than being mistaken for "no preview available".
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().no_server_versions().build().await;

    server.mock_versions().with_versions(vec!["v1.11"]).ok().named("versions").mount().await;

    let _guard = server
        .mock_authed_media_preview()
        .error_unrecognized()
        .named("get_media_preview_unrecognized")
        .expect(1)
        .mount_as_scoped()
        .await;

    assert!(client.media().get_media_preview("https://matrix.org", None).await.is_err());
}

/// Encrypt a file, as the sender of a message does before uploading it.
fn encrypt(uri: &MxcUri, content: &[u8]) -> (Vec<u8>, MediaSource) {
    let mut reader = content;
    let mut encryptor = AttachmentEncryptor::new(&mut reader);
    let mut encrypted = Vec::new();
    encryptor.read_to_end(&mut encrypted).unwrap();
    let info = encryptor.finish();

    let file = EncryptedFile::new(uri.to_owned(), info.encryption_info, info.hashes);
    (encrypted, MediaSource::Encrypted(Box::new(file)))
}

#[async_test]
async fn test_encrypted_file_is_not_taken_from_unencrypted_media() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let media = client.media();

    let uri = mxc_uri!("mxc://localhost/file");
    let (encrypted, source) = encrypt(uri, b"the real file");
    let (_, other_source) = encrypt(uri, b"another file");
    let file = MediaRequestParameters { source, format: MediaFormat::File };
    let other_file = MediaRequestParameters { source: other_source, format: MediaFormat::File };
    let picture = MediaRequestParameters {
        source: MediaSource::Plain(uri.to_owned()),
        format: MediaFormat::File,
    };

    // First, the address is somebody's profile picture. It's either something else …
    for bytes in [b"something else".to_vec(), encrypted.clone()] {
        media.remove_media_content_for_uri(uri).await.unwrap();
        {
            let _guard = server
                .mock_authed_media_download()
                .ok_bytes(bytes.clone())
                .expect(1)
                .mount_as_scoped()
                .await;
            assert_eq!(media.get_media_content(&picture, true).await.unwrap(), bytes);
        }

        // … or the encrypted file itself. The message's file is decrypted and checked
        // either way.
        assert_eq!(media.get_cached_media_content(&file).await.unwrap(), None);
        {
            let _guard = server
                .mock_authed_media_download()
                .ok_bytes(encrypted.clone())
                .expect(1)
                .mount_as_scoped()
                .await;
            assert_eq!(media.get_media_content(&file, true).await.unwrap(), b"the real file");
        }

        // Each keeps its own.
        assert_eq!(media.get_media_content(&file, true).await.unwrap(), b"the real file");
        assert_eq!(media.get_media_content(&picture, true).await.unwrap(), bytes);

        // Another encrypted file that claims the same address doesn't get either.
        assert_eq!(media.get_cached_media_content(&other_file).await.unwrap(), None);
    }
}

/// The sender's app made its size a round one.
#[async_test]
async fn test_a_file_with_a_rounded_size_comes_out_as_it_went_in() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let uri = mxc_uri!("mxc://localhost/file");
    let mut padded = Vec::new();
    PaddedFile::new(&b"the real file"[..]).read_to_end(&mut padded).unwrap();
    let (encrypted, source) = encrypt(uri, &padded);
    assert_eq!(encrypted.len(), padded_size(13));
    server.mock_authed_media_download().ok_bytes(encrypted).expect(1).mount().await;

    let file = MediaRequestParameters { source, format: MediaFormat::File };
    for _ in 0..2 {
        let content = client.media().get_media_content(&file, true).await.unwrap();
        assert_eq!(content, b"the real file");
    }
}

#[async_test]
async fn test_encrypted_file_cached_by_address_only_is_checked() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let media = client.media();

    // The server doesn't have the files any more.
    let _guard = server.mock_authed_media_download().error500().mount_as_scoped().await;

    let uri = mxc_uri!("mxc://localhost/file");
    let (_, source) = encrypt(uri, b"the real file");
    let thumbnail = MediaFormat::Thumbnail(MediaThumbnailSettings::new(uint!(100), uint!(100)));

    for format in [MediaFormat::File, thumbnail] {
        let file = MediaRequestParameters { source: source.clone(), format: format.clone() };
        let address_only =
            MediaRequestParameters { source: MediaSource::Plain(uri.to_owned()), format };

        // Something else was kept under the address.
        client
            .media_store()
            .lock()
            .await
            .unwrap()
            .add_media_content(
                &address_only,
                b"something else".to_vec(),
                IgnoreMediaRetentionPolicy::No,
            )
            .await
            .unwrap();
        assert_eq!(media.get_cached_media_content(&file).await.unwrap(), None);
        media.get_media_content(&file, true).await.unwrap_err();

        // It was the decrypted file. From now on it's kept under its own key.
        client
            .media_store()
            .lock()
            .await
            .unwrap()
            .add_media_content(
                &address_only,
                b"the real file".to_vec(),
                IgnoreMediaRetentionPolicy::No,
            )
            .await
            .unwrap();
        for _ in 0..2 {
            assert_eq!(media.get_media_content(&file, true).await.unwrap(), b"the real file");
        }
        assert_eq!(media.get_cached_media_content(&address_only).await.unwrap(), None);
    }
}
