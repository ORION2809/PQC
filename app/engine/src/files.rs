//! Keeps the pictures, voice messages and files of a chat on the device.
//!
//! The server deletes them after a while, so whatever isn't here by then is gone.

use std::{sync::Arc, time::Duration};

use matrix_sdk::{
    BoxFuture, Client, Error, Room, SharedObservable, TransmissionProgress,
    config::RequestConfig,
    deserialized_responses::EncryptionInfo,
    media::{
        DefaultMediaFetcher, MediaEventContent, MediaFetcher, MediaFormat, MediaRequestParameters,
        MediaRetentionPolicy,
    },
    ruma::events::room::message::{MessageType, OriginalSyncRoomMessageEvent},
};
use tokio::sync::Semaphore;

use crate::{Active, Engine};

/// How long a file may take without a single new byte. A whole file has no limit, since nobody
/// knows how big it is or how slow the line. But a connection can die without a word, and then a
/// picture was never there until the app started again.
const SILENCE: Duration = Duration::from_secs(45);
/// When a file didn't get here by itself, it's asked for again after these many seconds.
const AGAIN: [u64; 4] = [0, 20, 120, 900];

#[derive(Debug)]
pub(crate) struct Fetcher;

impl MediaFetcher for Fetcher {
    fn fetch_media_content<'a>(
        &'a self,
        client: &'a Client,
        request: &'a MediaRequestParameters,
        progress: Option<SharedObservable<TransmissionProgress>>,
    ) -> BoxFuture<'a, Result<Vec<u8>, Error>> {
        let config = client.request_config().timeout(Some(Duration::MAX));
        self.fetch_media_content_with_config(client, request, config, progress)
    }

    fn fetch_media_content_with_config<'a>(
        &'a self,
        client: &'a Client,
        request: &'a MediaRequestParameters,
        config: RequestConfig,
        progress: Option<SharedObservable<TransmissionProgress>>,
    ) -> BoxFuture<'a, Result<Vec<u8>, Error>> {
        Box::pin(async move {
            let progress = progress.unwrap_or_default();
            let mut news = progress.subscribe();
            let get = DefaultMediaFetcher.fetch_media_content_with_config(
                client,
                request,
                config,
                Some(progress),
            );
            tokio::pin!(get);
            loop {
                tokio::select! {
                    file = &mut get => return file,
                    more = tokio::time::timeout(SILENCE, news.next()) => match more {
                        Ok(Some(_)) => (),
                        // Everything is here and only has to be opened.
                        Ok(None) => return get.await,
                        // The interface hears "offline", and asks again later.
                        Err(_) => return Err(Error::ConcurrentRequestFailed),
                    },
                }
            }
        })
    }
}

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
        active.client.set_media_fetcher(Arc::new(Fetcher)).await;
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
                            let request = MediaRequestParameters {
                                source,
                                format: MediaFormat::File,
                            };
                            for wait in AGAIN {
                                tokio::time::sleep(Duration::from_secs(wait)).await;
                                let Ok(_turn) = turns.acquire().await else {
                                    return;
                                };
                                match media.get_media_content(&request, true).await {
                                    Ok(_) => break,
                                    Err(error) => {
                                        tracing::warn!("A file didn't get here: {error}")
                                    }
                                }
                            }
                        }
                    });
                }
            },
        );
    }
}
