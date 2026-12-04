//! A local HTTP server that lets mpv seek in recordings that are still growing.
//!
//! The DVR serves a growing recording without a size, so mpv can't tell its duration or seek
//! in it. `pinned` presents the recording as a finished file of a given size, which mpv seeks
//! in normally. `follow` streams it from an offset for as long as it keeps growing.

use std::net::{Ipv4Addr, SocketAddr};

use anyhow::Result;
use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE},
    },
    response::{IntoResponse, Response},
    routing::get,
};
use futures::{StreamExt, future};
use tokio::net::TcpListener;
use url::Url;

use crate::api::{Client, FileId};

pub struct Proxy {
    addr: SocketAddr,
}

impl Proxy {
    pub async fn start(client: Client) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let app = Router::new()
            .route("/files/{file}/pinned/{size}", get(pinned))
            .route("/files/{file}/follow/{offset}", get(follow))
            .with_state(client);
        // serving fails only if accepting connections does, which would show up as mpv
        // failing to open the stream
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(Self { addr })
    }

    /// The recording as a finished file of `size` bytes.
    pub fn pinned_url(&self, file: &FileId, size: u64) -> Url {
        self.url(&format!("files/{file}/pinned/{size}"))
    }

    /// The recording from byte `offset`, until it stops growing.
    pub fn follow_url(&self, file: &FileId, offset: u64) -> Url {
        self.url(&format!("files/{file}/follow/{offset}"))
    }

    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("http://{}/{path}", self.addr)).expect("proxy URLs are valid")
    }
}

async fn pinned(
    State(client): State<Client>,
    Path((file, size)): Path<(FileId, u64)>,
    request: HeaderMap,
) -> Response {
    let range = request
        .get(RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_range);
    let (start, end) = range.unwrap_or((0, None));
    if start >= size {
        return (
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(CONTENT_RANGE, format!("bytes */{size}"))],
        )
            .into_response();
    }
    let end = end.map_or(size - 1, |end| end.min(size - 1));
    let length = end - start + 1;

    let upstream = match client.stream_from(&file, start).await {
        Ok(upstream) => upstream,
        Err(e) => return (StatusCode::BAD_GATEWAY, format!("{e:#}")).into_response(),
    };
    // the DVR ignores the end of a range, so stop after `length` bytes ourselves
    let body = upstream.bytes_stream().scan(length, |left, chunk| {
        future::ready((*left > 0).then(|| {
            chunk.map(|mut chunk| {
                chunk.truncate(chunk.len().min(*left as usize));
                *left -= chunk.len() as u64;
                chunk
            })
        }))
    });

    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(CONTENT_LENGTH, length.into());
    let status = match range {
        Some(_) => {
            let content_range = format!("bytes {start}-{end}/{size}");
            headers.insert(CONTENT_RANGE, content_range.parse().unwrap());
            StatusCode::PARTIAL_CONTENT
        }
        None => StatusCode::OK,
    };
    (status, headers, Body::from_stream(body)).into_response()
}

async fn follow(
    State(client): State<Client>,
    Path((file, offset)): Path<(FileId, u64)>,
) -> Response {
    // no ranges or length here, so mpv treats it as a live stream
    match client.stream_from(&file, offset).await {
        Ok(upstream) => (
            [(CONTENT_TYPE, "video/mp2t")],
            Body::from_stream(upstream.bytes_stream()),
        )
            .into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, format!("{e:#}")).into_response(),
    }
}

/// Parses `bytes=start-` or `bytes=start-end`, the only forms mpv sends.
fn parse_range(value: &str) -> Option<(u64, Option<u64>)> {
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    let end = match end {
        "" => None,
        end => Some(end.parse().ok()?),
    };
    Some((start.parse().ok()?, end))
}

#[cfg(test)]
mod tests {
    use super::parse_range;

    #[test]
    fn parses_ranges() {
        assert_eq!(parse_range("bytes=100-"), Some((100, None)));
        assert_eq!(parse_range("bytes=100-199"), Some((100, Some(199))));
        assert_eq!(parse_range("bytes=-500"), None);
        assert_eq!(parse_range("items=1-2"), None);
    }
}
