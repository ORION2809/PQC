# What Nacre changed in vodozemac and the Matrix Rust SDK

Nacre Chat builds on two open-source libraries of the Matrix project and makes their encryption post-quantum. This page names
the exact versions it started from and every file that was changed. What the changes do:
[post-quantum encryption for Matrix](https://orion2809.github.io/PQC/post-quantum-matrix/). Matrix neither made nor endorsed them.

# Pinned upstream commits (23 December 2026)
matrix-org/matrix-rust-sdk 0b5a3e131fd3ea1ab707f39b9e39266ac6842e96
matrix-org/vodozemac       a2e272355c9dda8b0aaeb4fad8fa61f89e021f8d (0.12.0)
livekit/livekit            677b45f5edf8d9f6cb01a366b7536077b19371d3
livekit/rust-sdks          3e9c6ef26537d11623a56729ffb56f42cccfe2a0
element-hq/synapse         2c2045facfb70de89bbaf98ab8d7f46bd4e6151a

# What was changed

The Apache licence asks for changed files to be marked. These are all of them, changed for Nacre in
December 2026 and compared with the commits above. Everything else in `core/` is as it was upstream.

## `core/vodozemac`

Changed:

- `Cargo.toml`
- `benches/olm_benchmark.rs`
- `src/cipher/mod.rs`
- `src/lib.rs`
- `src/olm/account/fallback_keys.rs`
- `src/olm/account/mod.rs`
- `src/olm/account/one_time_keys.rs`
- `src/olm/messages/message.rs`
- `src/olm/messages/mod.rs`
- `src/olm/messages/pre_key.rs`
- `src/olm/mod.rs`
- `src/olm/session/double_ratchet.rs`
- `src/olm/session/message_key.rs`
- `src/olm/session/mod.rs`
- `src/olm/session/ratchet.rs`
- `src/olm/session/receiver_chain.rs`
- `src/olm/session/root_key.rs`
- `src/olm/session_config.rs`
- `src/olm/session_keys.rs`
- `src/olm/shared_secret.rs`
- `src/types/ed25519.rs`
- `src/types/mod.rs`

Added:

- `.cargo/config.toml`
- `afl/olm-v3-decryption/`
- `contrib/check_ml_dsa_vectors.py`
- `contrib/check_olm_v3_conversation.py`
- `contrib/check_olm_v3_vectors.py`
- `src/olm/hybrid_tests.rs`
- `src/olm/testdata/`
- `src/types/mldsa.rs`
- `src/types/mlkem.rs`
- `src/types/testdata/`

## `core/matrix-rust-sdk`

Changed:

- `Cargo.lock`
- `Cargo.toml`
- `bindings/matrix-sdk-crypto-ffi/src/lib.rs`
- `bindings/matrix-sdk-ffi/src/qr_code.rs`
- `crates/matrix-sdk-base/Cargo.toml`
- `crates/matrix-sdk-base/src/client.rs`
- `crates/matrix-sdk-base/src/event_cache/store/controlled_memory_store.rs`
- `crates/matrix-sdk-base/src/event_cache/store/integration_tests.rs`
- `crates/matrix-sdk-base/src/event_cache/store/traits.rs`
- `crates/matrix-sdk-base/src/media/mod.rs`
- `crates/matrix-sdk-base/src/media/store/integration_tests.rs`
- `crates/matrix-sdk-base/src/media/store/traits.rs`
- `crates/matrix-sdk-base/src/response_processors/changes.rs`
- `crates/matrix-sdk-base/src/response_processors/room/msc4186/mod.rs`
- `crates/matrix-sdk-base/src/response_processors/state_events.rs`
- `crates/matrix-sdk-base/src/room/members.rs`
- `crates/matrix-sdk-base/src/room/mod.rs`
- `crates/matrix-sdk-base/src/room/room_info.rs`
- `crates/matrix-sdk-base/src/sliding_sync.rs`
- `crates/matrix-sdk-base/src/store/migration_helpers.rs`
- `crates/matrix-sdk-base/src/store/mod.rs`
- `crates/matrix-sdk-base/src/store/send_queue.rs`
- `crates/matrix-sdk-common/src/deserialized_responses.rs`
- `crates/matrix-sdk-common/src/edit_validation.rs`
- `crates/matrix-sdk-common/src/linked_chunk/as_vector.rs`
- `crates/matrix-sdk-common/src/linked_chunk/order_tracker.rs`
- `crates/matrix-sdk-common/src/linked_chunk/relational.rs`
- `crates/matrix-sdk-common/src/linked_chunk/updates.rs`
- `crates/matrix-sdk-crypto/Cargo.toml`
- `crates/matrix-sdk-crypto/src/backups/mod.rs`
- `crates/matrix-sdk-crypto/src/error.rs`
- `crates/matrix-sdk-crypto/src/file_encryption/attachments.rs`
- `crates/matrix-sdk-crypto/src/file_encryption/mod.rs`
- `crates/matrix-sdk-crypto/src/gossiping/machine.rs`
- `crates/matrix-sdk-crypto/src/identities/device.rs`
- `crates/matrix-sdk-crypto/src/identities/manager.rs`
- `crates/matrix-sdk-crypto/src/identities/mod.rs`
- `crates/matrix-sdk-crypto/src/identities/user.rs`
- `crates/matrix-sdk-crypto/src/lib.rs`
- `crates/matrix-sdk-crypto/src/machine/mod.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/interactive_verification.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/mod.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/olm_encryption.rs`
- `crates/matrix-sdk-crypto/src/olm/account.rs`
- `crates/matrix-sdk-crypto/src/olm/group_sessions/inbound.rs`
- `crates/matrix-sdk-crypto/src/olm/group_sessions/mod.rs`
- `crates/matrix-sdk-crypto/src/olm/group_sessions/outbound.rs`
- `crates/matrix-sdk-crypto/src/olm/group_sessions/sender_data.rs`
- `crates/matrix-sdk-crypto/src/olm/group_sessions/sender_data_finder.rs`
- `crates/matrix-sdk-crypto/src/olm/mod.rs`
- `crates/matrix-sdk-crypto/src/olm/session.rs`
- `crates/matrix-sdk-crypto/src/olm/signing/mod.rs`
- `crates/matrix-sdk-crypto/src/olm/signing/pk_signing.rs`
- `crates/matrix-sdk-crypto/src/secret_storage.rs`
- `crates/matrix-sdk-crypto/src/session_manager/group_sessions/mod.rs`
- `crates/matrix-sdk-crypto/src/session_manager/group_sessions/share_strategy.rs`
- `crates/matrix-sdk-crypto/src/session_manager/sessions.rs`
- `crates/matrix-sdk-crypto/src/store/crypto_store_wrapper.rs`
- `crates/matrix-sdk-crypto/src/store/error.rs`
- `crates/matrix-sdk-crypto/src/store/integration_tests.rs`
- `crates/matrix-sdk-crypto/src/store/memorystore.rs`
- `crates/matrix-sdk-crypto/src/store/mod.rs`
- `crates/matrix-sdk-crypto/src/store/traits.rs`
- `crates/matrix-sdk-crypto/src/store/types.rs`
- `crates/matrix-sdk-crypto/src/types/device_keys.rs`
- `crates/matrix-sdk-crypto/src/types/events/room/encrypted.rs`
- `crates/matrix-sdk-crypto/src/types/mod.rs`
- `crates/matrix-sdk-crypto/src/types/one_time_keys.rs`
- `crates/matrix-sdk-crypto/src/types/signatures/mod.rs`
- `crates/matrix-sdk-crypto/src/verification/machine.rs`
- `crates/matrix-sdk-crypto/src/verification/mod.rs`
- `crates/matrix-sdk-crypto/src/verification/requests.rs`
- `crates/matrix-sdk-crypto/src/verification/sas/helpers.rs`
- `crates/matrix-sdk-crypto/src/verification/sas/inner_sas.rs`
- `crates/matrix-sdk-crypto/src/verification/sas/mod.rs`
- `crates/matrix-sdk-crypto/src/verification/sas/sas_state.rs`
- `crates/matrix-sdk-search/Cargo.toml`
- `crates/matrix-sdk-search/src/encrypted/encrypted_dir.rs`
- `crates/matrix-sdk-search/src/encrypted/encrypted_stream.rs`
- `crates/matrix-sdk-search/src/index/builder.rs`
- `crates/matrix-sdk-search/src/index/mod.rs`
- `crates/matrix-sdk-search/src/schema.rs`
- `crates/matrix-sdk-sqlite/src/crypto_store.rs`
- `crates/matrix-sdk-sqlite/src/error.rs`
- `crates/matrix-sdk-sqlite/src/event_cache_store.rs`
- `crates/matrix-sdk-sqlite/src/lib.rs`
- `crates/matrix-sdk-sqlite/src/media_store.rs`
- `crates/matrix-sdk-sqlite/src/state_store.rs`
- `crates/matrix-sdk-sqlite/src/utils.rs`
- `crates/matrix-sdk-store-encryption/src/lib.rs`
- `crates/matrix-sdk-ui/Cargo.toml`
- `crates/matrix-sdk-ui/src/room_list_service/mod.rs`
- `crates/matrix-sdk-ui/src/sync_service.rs`
- `crates/matrix-sdk-ui/src/timeline/builder.rs`
- `crates/matrix-sdk-ui/src/timeline/controller/aggregations.rs`
- `crates/matrix-sdk-ui/src/timeline/controller/metadata.rs`
- `crates/matrix-sdk-ui/src/timeline/controller/mod.rs`
- `crates/matrix-sdk-ui/src/timeline/controller/state.rs`
- `crates/matrix-sdk-ui/src/timeline/controller/state_transaction.rs`
- `crates/matrix-sdk-ui/src/timeline/event_handler.rs`
- `crates/matrix-sdk-ui/src/timeline/event_item/content/mod.rs`
- `crates/matrix-sdk-ui/src/timeline/event_item/content/reply.rs`
- `crates/matrix-sdk-ui/src/timeline/event_item/mod.rs`
- `crates/matrix-sdk-ui/src/timeline/futures.rs`
- `crates/matrix-sdk-ui/src/timeline/mod.rs`
- `crates/matrix-sdk-ui/src/timeline/tasks.rs`
- `crates/matrix-sdk-ui/src/timeline/tests/edit.rs`
- `crates/matrix-sdk-ui/src/timeline/tests/encryption.rs`
- `crates/matrix-sdk-ui/src/timeline/tests/reactions.rs`
- `crates/matrix-sdk-ui/tests/integration/sync_service.rs`
- `crates/matrix-sdk-ui/tests/integration/timeline/edit.rs`
- `crates/matrix-sdk-ui/tests/integration/timeline/mod.rs`
- `crates/matrix-sdk-ui/tests/integration/timeline/replies.rs`
- `crates/matrix-sdk-ui/tests/integration/timeline/send_controls.rs`
- `crates/matrix-sdk-ui/tests/integration/timeline/subscribe.rs`
- `crates/matrix-sdk/Cargo.toml`
- `crates/matrix-sdk/src/account.rs`
- `crates/matrix-sdk/src/authentication/matrix/mod.rs`
- `crates/matrix-sdk/src/authentication/mod.rs`
- `crates/matrix-sdk/src/authentication/oauth/qrcode/grant.rs`
- `crates/matrix-sdk/src/authentication/oauth/qrcode/login.rs`
- `crates/matrix-sdk/src/authentication/oauth/qrcode/mod.rs`
- `crates/matrix-sdk/src/authentication/oauth/qrcode/secure_channel/mod.rs`
- `crates/matrix-sdk/src/client/builder/mod.rs`
- `crates/matrix-sdk/src/client/futures.rs`
- `crates/matrix-sdk/src/client/mod.rs`
- `crates/matrix-sdk/src/encryption/backups/mod.rs`
- `crates/matrix-sdk/src/encryption/futures.rs`
- `crates/matrix-sdk/src/encryption/identities/devices.rs`
- `crates/matrix-sdk/src/encryption/identities/users.rs`
- `crates/matrix-sdk/src/encryption/mod.rs`
- `crates/matrix-sdk/src/encryption/secret_storage/mod.rs`
- `crates/matrix-sdk/src/encryption/secret_storage/secret_store.rs`
- `crates/matrix-sdk/src/encryption/verification/sas.rs`
- `crates/matrix-sdk/src/error.rs`
- `crates/matrix-sdk/src/event_cache/back_pagination_queue.rs`
- `crates/matrix-sdk/src/event_cache/caches/event_linked_chunk.rs`
- `crates/matrix-sdk/src/event_cache/caches/mod.rs`
- `crates/matrix-sdk/src/event_cache/caches/pagination.rs`
- `crates/matrix-sdk/src/event_cache/caches/pinned_events/mod.rs`
- `crates/matrix-sdk/src/event_cache/caches/read_receipts.rs`
- `crates/matrix-sdk/src/event_cache/caches/room/mod.rs`
- `crates/matrix-sdk/src/event_cache/caches/room/pagination.rs`
- `crates/matrix-sdk/src/event_cache/caches/room/state.rs`
- `crates/matrix-sdk/src/event_cache/caches/room/updates.rs`
- `crates/matrix-sdk/src/event_cache/caches/thread/state.rs`
- `crates/matrix-sdk/src/event_cache/mod.rs`
- `crates/matrix-sdk/src/event_cache/persistence.rs`
- `crates/matrix-sdk/src/event_cache/redecryptor.rs`
- `crates/matrix-sdk/src/event_cache/search_backfill.rs`
- `crates/matrix-sdk/src/event_cache/tasks.rs`
- `crates/matrix-sdk/src/http_client/mod.rs`
- `crates/matrix-sdk/src/http_client/native.rs`
- `crates/matrix-sdk/src/latest_events/latest_event/builder.rs`
- `crates/matrix-sdk/src/latest_events/latest_event/mod.rs`
- `crates/matrix-sdk/src/latest_events/mod.rs`
- `crates/matrix-sdk/src/latest_events/room_latest_events.rs`
- `crates/matrix-sdk/src/lib.rs`
- `crates/matrix-sdk/src/media.rs`
- `crates/matrix-sdk/src/message_search.rs`
- `crates/matrix-sdk/src/notification_settings/mod.rs`
- `crates/matrix-sdk/src/room/futures.rs`
- `crates/matrix-sdk/src/room/messages.rs`
- `crates/matrix-sdk/src/room/mod.rs`
- `crates/matrix-sdk/src/search_index/mod.rs`
- `crates/matrix-sdk/src/send_queue/mod.rs`
- `crates/matrix-sdk/src/send_queue/progress.rs`
- `crates/matrix-sdk/src/send_queue/upload.rs`
- `crates/matrix-sdk/src/sliding_sync/builder.rs`
- `crates/matrix-sdk/src/sliding_sync/list/mod.rs`
- `crates/matrix-sdk/src/sliding_sync/mod.rs`
- `crates/matrix-sdk/src/sync.rs`
- `crates/matrix-sdk/tests/integration/client.rs`
- `crates/matrix-sdk/tests/integration/encryption/cross_signing.rs`
- `crates/matrix-sdk/tests/integration/event_cache/mod.rs`
- `crates/matrix-sdk/tests/integration/event_cache/read_receipts.rs`
- `crates/matrix-sdk/tests/integration/event_cache/threads/mod.rs`
- `crates/matrix-sdk/tests/integration/latest_event.rs`
- `crates/matrix-sdk/tests/integration/media.rs`
- `crates/matrix-sdk/tests/integration/refresh_token.rs`
- `crates/matrix-sdk/tests/integration/room/common.rs`
- `crates/matrix-sdk/tests/integration/room/left.rs`
- `crates/matrix-sdk/tests/integration/send_queue.rs`

Added:

- `crates/matrix-sdk-crypto/contrib/check_certificate.py`
- `crates/matrix-sdk-crypto/src/backups/symmetric.rs`
- `crates/matrix-sdk-crypto/src/file_encryption/padding.rs`
- `crates/matrix-sdk-crypto/src/identities/certificate.rs`
- `crates/matrix-sdk-crypto/src/identities/testdata/`
- `crates/matrix-sdk-crypto/src/machine/checked_notes.rs`
- `crates/matrix-sdk-crypto/src/machine/deletions.rs`
- `crates/matrix-sdk-crypto/src/machine/kept.rs`
- `crates/matrix-sdk-crypto/src/machine/own_certificate.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/checked_notes.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/compared_keys.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/deletions.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/hybrid_identity.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/kept.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/own_certificate.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/remembered.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/signed_keys.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/signed_sessions.rs`
- `crates/matrix-sdk-crypto/src/machine/tests/words.rs`
- `crates/matrix-sdk-crypto/src/machine/waiting_messages.rs`
- `crates/matrix-sdk-crypto/src/machine/words.rs`
- `crates/matrix-sdk-crypto/src/olm/place.rs`
- `crates/matrix-sdk-crypto/src/olm/session_signature.rs`
- `crates/matrix-sdk-crypto/src/store/remembered.rs`
- `crates/matrix-sdk-crypto/src/verification/compared_keys.rs`
- `crates/matrix-sdk-search/src/index/words.rs`
- `crates/matrix-sdk-sqlite/migrations/crypto_store/020_keys_of_each_room.sql`
- `crates/matrix-sdk-sqlite/migrations/event_cache_store/022_events_of_each_room.sql`
- `crates/matrix-sdk-ui/tests/integration/timeline/order.rs`
- `crates/matrix-sdk/src/encryption/checked_notes.rs`
- `crates/matrix-sdk/src/encryption/symmetric_backup.rs`
- `crates/matrix-sdk/src/event_cache/edits.rs`
- `crates/matrix-sdk/src/event_cache/known_events.rs`
- `crates/matrix-sdk/src/event_cache/missed_changes.rs`
- `crates/matrix-sdk/src/server_clock.rs`
- `crates/matrix-sdk/src/sliding_sync/pace.rs`
- `crates/matrix-sdk/tests/integration/event_cache/order.rs`

## `core/tauri-plugin-notification`

This is version 2.8.1 as it's published on crates.io (tauri-apps/plugins-workspace), without its change log and its lock file.

Changed:

- `ios/Sources/Notification.swift`
- `ios/Sources/NotificationHandler.swift`
- `ios/Sources/NotificationPlugin.swift`
