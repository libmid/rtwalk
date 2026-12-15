use std::{collections::HashSet, convert::Infallible};

use async_stream::stream;
use axum::{
    extract::State,
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
    Json,
};
use bytes::Buf;
use futures::{Stream, StreamExt};
use rustis::{client::Client, commands::PubSubCommands};
use serde::Deserialize;
use tokio::sync::broadcast;
use tracing::{error, warn};

use crate::{
    error::RtwalkError,
    models::{RtEvent, RtEventType},
};

pub const CHANNEL_POST_CREATE: &str = "rte-post-create";
pub const CHANNEL_POST_UPDATE: &str = "rte-post-update";
pub const CHANNEL_COMMENT_CREATE: &str = "rte-comment-create";
pub const CHANNEL_COMMENT_UPDATE: &str = "rte-comment-update";

pub const ALL_CHANNELS: [&str; 4] = [
    CHANNEL_POST_CREATE,
    CHANNEL_POST_UPDATE,
    CHANNEL_COMMENT_CREATE,
    CHANNEL_COMMENT_UPDATE,
];

fn channel_to_event_type(channel: &str) -> Option<RtEventType> {
    match channel {
        CHANNEL_POST_CREATE => Some(RtEventType::PostCreate),
        CHANNEL_POST_UPDATE => Some(RtEventType::PostEdit),
        CHANNEL_COMMENT_CREATE => Some(RtEventType::CommentCreate),
        CHANNEL_COMMENT_UPDATE => Some(RtEventType::CommentEdit),
        _ => None,
    }
}

pub async fn spawn_rte_bridge(
    pubsub: Client,
    tx: broadcast::Sender<RtEvent>,
) -> Result<(), RtwalkError> {
    let mut sub_stream = pubsub.subscribe(ALL_CHANNELS.as_slice()).await?;

    tokio::spawn(async move {
        let _keep_client_alive = pubsub;
        while let Some(maybe_sub_msg) = sub_stream.next().await {
            match maybe_sub_msg {
                Ok(sub_msg) => match serde_json::from_reader::<_, RtEvent>(sub_msg.payload.reader())
                {
                    Ok(event) => {
                        let _ = tx.send(event);
                    }
                    Err(e) => {
                        error!("Failed to deserialize RTE payload: {:?}", e);
                    }
                },
                Err(e) => {
                    error!("Redis pub/sub stream error: {:?}", e);
                }
            }
        }
        warn!("Redis RTE pub/sub stream terminated");
    });

    Ok(())
}

#[derive(Deserialize)]
pub struct RtePayload {
    pub channels: Vec<String>,
}

pub async fn rte_sse_handler(
    State(state): State<crate::state::State>,
    Json(payload): Json<RtePayload>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, (StatusCode, &'static str)> {
    if payload.channels.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "At least one channel must be specified",
        ));
    }

    let mut allowed = HashSet::with_capacity(payload.channels.len());
    for channel in &payload.channels {
        let Some(ty) = channel_to_event_type(channel) else {
            return Err((StatusCode::BAD_REQUEST, "Invalid channel"));
        };
        allowed.insert(ty);
    }

    let mut rx = state.rte_tx.subscribe();

    let stream = stream! {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if allowed.contains(&event.ty) {
                        match Event::default().json_data(event) {
                            Ok(sse_event) => yield Ok(sse_event),
                            Err(e) => error!("Failed to serialize SSE event: {:?}", e),
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    warn!("SSE subscriber lagged, skipped {} events", skipped);
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    };

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}
