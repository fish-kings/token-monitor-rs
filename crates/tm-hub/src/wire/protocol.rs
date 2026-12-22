//! Hub stream/response negotiation — the server half of upstream
//! `src/shared/hubProtocol.js`.

use serde_json::{Value, json};

use super::patch::stats_patch;

pub use tm_sync::delta::{MAX_JSON_BODY_BYTES, UPLOAD_HEADER, UPLOAD_VERSION};
pub use tm_sync::protocol::{
    HUB_RESPONSE_HEADER, HUB_STREAM_HEADER, SSE_BACKLOG_LIMIT_BYTES, accepts_encoding, encode_sse_event,
    freshness_event, hub_stats_content_key, wants_delta_events, wants_freshness_events, wants_minimal_response,
};

pub const JSON_COMPRESSION_MIN_BYTES: usize = 1024;

#[derive(Debug, Default, Clone, Copy)]
pub struct ClientKinds {
    pub has_freshness_clients: bool,
    pub has_legacy_clients: bool,
    pub has_delta_clients: bool,
}

/// The frames one fan-out shares among its subscribers.
#[derive(Debug, Default, Clone)]
pub struct Frames {
    pub content_key: String,
    pub unchanged: bool,
    pub stats: String,
    pub freshness: String,
    pub delta: String,
    pub base_revision: i64,
    pub revision: i64,
}

pub struct FanoutInput<'a> {
    pub reason: &'a str,
    pub stats: &'a Value,
    pub at: &'a str,
    pub last_content_key: &'a str,
    pub kinds: ClientKinds,
    pub allow_freshness: bool,
    pub previous_stats: Option<&'a Value>,
    pub revision: i64,
}

/// `prepareSseFanout`: one encode per distinct frame.
pub fn prepare_sse_fanout(input: FanoutInput<'_>) -> Frames {
    let next_key = hub_stats_content_key(input.stats);
    let unchanged = !input.last_content_key.is_empty() && next_key == input.last_content_key;
    let use_freshness = input.allow_freshness && unchanged;
    let kinds = input.kinds;
    let mut frames = Frames { content_key: next_key, unchanged: use_freshness, ..Default::default() };
    if !use_freshness || kinds.has_legacy_clients || kinds.has_delta_clients {
        let mut data = json!({"type": "stats", "reason": input.reason, "stats": input.stats, "at": input.at});
        if kinds.has_delta_clients {
            data["revision"] = json!(input.revision);
        }
        frames.stats = encode_sse_event("stats", &data);
    }
    if use_freshness && kinds.has_freshness_clients {
        frames.freshness = encode_sse_event("freshness", &freshness_event(input.stats, input.reason, input.at));
    }
    if kinds.has_delta_clients {
        frames.base_revision = input.revision - 1;
        frames.revision = input.revision;
        if let Some(previous) = input.previous_stats {
            if use_freshness {
                let mut event = freshness_event(input.stats, input.reason, input.at);
                event["baseRevision"] = json!(input.revision - 1);
                event["revision"] = json!(input.revision);
                frames.delta = encode_sse_event("freshness", &event);
            } else if input.allow_freshness {
                let delta = encode_sse_event(
                    "delta",
                    &json!({
                        "type": "delta", "reason": input.reason, "baseRevision": input.revision - 1,
                        "revision": input.revision, "patch": stats_patch(previous, input.stats), "at": input.at
                    }),
                );
                if delta.len() < frames.stats.len() {
                    frames.delta = delta;
                }
            }
        }
    }
    frames
}

/// `sseFrameForClient`
pub fn sse_frame_for_client(
    frames: &Frames,
    delta_events: bool,
    freshness_events: bool,
    stream_revision: Option<i64>,
) -> &str {
    if delta_events {
        return if !frames.delta.is_empty() && stream_revision == Some(frames.base_revision) {
            &frames.delta
        } else {
            &frames.stats
        };
    }
    if frames.unchanged && freshness_events {
        return &frames.freshness;
    }
    &frames.stats
}
