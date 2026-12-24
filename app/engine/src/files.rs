//! Keeps the pictures, voice messages and files of a chat on the device.
//!
//! The server deletes them after a while, so whatever isn't here by then is gone.

use std::sync::Arc;

use matrix_sdk::{
    Room,
    deserialized_responses::EncryptionInfo,
    media::{MediaEventContent, MediaFormat, MediaRequestParameters, MediaRetentionPolicy},
    ruma::events::room::message::{MessageType, OriginalSyncRoomMessageEvent},
};
use tokio::sync::Semaphore;

use crate::{Active, Engine};

fn everything_in(message: &MessageType) -> Vec<matrix_sdk::ruma::events::room::MediaSource> {
    fn both(content: &impl MediaEventContent) -> Vec<matrix_sdk::ruma::events::room::MediaSource> {
        [content.thumbnail_source(), content.source()]
            .into_iter()
            .flatten()
            .collect()
    }
    match message {
        MessageType::Image(content) => both(content),
        MessageType::Video(content) => both(content),
        MessageType::Audio(content) => both(content),
        MessageType::File(content) => both(content),
        _ => Vec::new(),
    }
}

impl Engine {
    pub(crate) async fn watch_files(&self, active: &Arc<Active>) {
        // The library would forget files that nobody opened for two months, and large ones at once.
        if let Err(error) = active
            .client
            .media()
            .set_media_retention_policy(MediaRetentionPolicy::empty())
            .await
        {
            tracing::error!("Files may not stay on this device: {error}");
        }
        let (weak, turns) = (Arc::downgrade(active), Arc::new(Semaphore::new(2)));
        active.client.add_event_handler(
            move |event: OriginalSyncRoomMessageEvent, info: Option<EncryptionInfo>, _: Room| {
                let (weak, turns) = (weak.clone(), turns.clone());
                async move {
                    let (Some(active), Some(_)) = (weak.upgrade(), info) else {
                        return;
                    };
                    let sources = everything_in(&event.content.msgtype);
                    if sources.is_empty() {
                        return;
                    }
                    let media = active.client.media();
                    // Not here: messages wait until this function is through.
                    active.spawn(async move {
                        for source in sources {
                            let Ok(_turn) = turns.acquire().await else {
                                return;
                            };
                            let request = MediaRequestParameters {
                                source,
                                format: MediaFormat::File,
                            };
                            if let Err(error) = media.get_media_content(&request, true).await {
                                tracing::warn!("A file didn't get here: {error}");
                            }
                        }
                    });
                }
            },
        );
    }
}
