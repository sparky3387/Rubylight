//! Streaming file downloads for Native API `/files/content` and `/folders/{id}/content`.
use super::{CHUNK, DownloadSlot, PACE_CHECK, QUEUE, Recheck};
use crate::native_api::Failure;
use axum::{
    body::{Body, Bytes, HttpBody},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use butterpollo_stream::state::Shared;
use hyper::body::Frame;
use std::{
    fs::File,
    io::{self, Read},
    pin::Pin,
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

async fn pace_wait(
    wait: Duration,
    recheck: &mut Recheck,
    tx: &mpsc::Sender<Bytes>,
) -> io::Result<bool> {
    let refused =
        |refusal: Failure| io::Error::new(io::ErrorKind::PermissionDenied, refusal.message);
    if tx.is_closed() {
        return Ok(false);
    }
    if wait.is_zero() {
        recheck.check().map_err(refused)?;
        return Ok(true);
    }
    let until = tokio::time::Instant::now() + wait;
    loop {
        recheck.check().map_err(refused)?;
        let now = tokio::time::Instant::now();
        if now >= until {
            return Ok(true);
        }
        let step = (until - now).min(PACE_CHECK);
        tokio::select! {
            biased;
            () = tx.closed() => return Ok(false),
            () = tokio::time::sleep(step) => {}
        }
    }
}

/// Answers with the `length` bytes of `file`, read on a blocking thread
/// through the pacer while `recheck` holds. The slot frees once the file is
/// closed.
pub(in crate::native_api) fn send_file(
    h: Shared,
    slot: DownloadSlot,
    file: File,
    length: u64,
    mut recheck: Recheck,
) -> Response {
    let (tx, rx) = mpsc::channel(QUEUE);
    let (fail, failed) = oneshot::channel();
    let runtime = tokio::runtime::Handle::current();
    let idle = h.file_transfers.limits().idle;
    tokio::task::spawn_blocking(move || {
        // Dropped after the file, so the slot frees once it is closed.
        let _slot = slot;
        let mut file = file;
        let refused =
            |refusal: Failure| io::Error::new(io::ErrorKind::PermissionDenied, refusal.message);
        let sent = read_exactly(&mut file, length, |chunk| {
            let wait = h.file_transfers.pace(&h, chunk.len() as u64);
            if !runtime.block_on(pace_wait(wait, &mut recheck, &tx))? {
                return Ok(false);
            }
            let stalled = Instant::now() + idle;
            let permit = loop {
                match runtime.block_on(tokio::time::timeout(PACE_CHECK, tx.reserve())) {
                    Ok(Ok(permit)) => break permit,
                    // The client went away.
                    Ok(Err(_)) => return Ok(false),
                    Err(_) if Instant::now() >= stalled => {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("the device took nothing for {} s", idle.as_secs()),
                        ));
                    }
                    Err(_) => recheck.check().map_err(refused)?,
                }
            };
            permit.send(chunk);
            Ok(true)
        });
        if let Err(error) = sent {
            tracing::warn!("File transfer stopped a download: {error}");
            // Sent before `tx` drops, so the body ends with it after the queued chunks.
            let _ = fail.send(error);
        }
        drop(tx);
    });
    let body = Body::new(Chunks {
        rx,
        failed,
        done: false,
    });
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, length.to_string()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        body,
    )
        .into_response()
}

/// Hands `length` bytes of `file` to `send`, and fails if the file holds
/// fewer or more. The last chunk waits until the end of the file is seen.
/// Stops quietly when `send` reports that the client went away (`false`),
/// and with `send`'s error.
pub(super) fn read_exactly(
    file: &mut impl Read,
    length: u64,
    mut send: impl FnMut(Bytes) -> io::Result<bool>,
) -> io::Result<()> {
    let changed = |how: &str| io::Error::other(format!("the file {how} while it was sent"));
    let mut left = length;
    let mut buffer = vec![0; CHUNK];
    loop {
        let read = match file.read(&mut buffer) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if read == 0 {
            return if left == 0 {
                Ok(())
            } else {
                Err(changed("shrank"))
            };
        }
        if read as u64 > left {
            return Err(changed("grew"));
        }
        left -= read as u64;
        if left == 0 {
            let mut probe = [0; 1];
            let more = loop {
                match file.read(&mut probe) {
                    Ok(more) => break more,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            };
            if more != 0 {
                return Err(changed("grew"));
            }
        }
        if !send(Bytes::copy_from_slice(&buffer[..read]))? || left == 0 {
            return Ok(());
        }
    }
}

/// The download's chunks as a direct HTTP body. A download that failed ends the
/// body with its error once the chunks queued are read.
struct Chunks {
    rx: mpsc::Receiver<Bytes>,
    failed: oneshot::Receiver<io::Error>,
    done: bool,
}

impl HttpBody for Chunks {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        match std::task::ready!(this.rx.poll_recv(cx)) {
            Some(chunk) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            None => {
                this.done = true;
                match this.failed.try_recv() {
                    Ok(error) => Poll::Ready(Some(Err(error))),
                    Err(_) => Poll::Ready(None),
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::poll_fn;

    #[tokio::test]
    async fn chunks_stream_bytes_zero_copy_and_deliver_trailing_error() {
        let (tx, rx) = mpsc::channel(4);
        let (fail, failed) = oneshot::channel();
        let chunk = Bytes::from_static(b"hello-download");
        let ptr = chunk.as_ptr();
        tx.send(chunk).await.unwrap();
        fail.send(io::Error::new(io::ErrorKind::TimedOut, "stalled"))
            .unwrap();
        drop(tx);

        let mut body = Chunks {
            rx,
            failed,
            done: false,
        };
        let first = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx))
            .await
            .unwrap()
            .unwrap();
        let data = first.into_data().unwrap();
        assert_eq!(&data[..], b"hello-download");
        assert_eq!(data.as_ptr(), ptr);

        let second = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx))
            .await
            .unwrap();
        assert_eq!(second.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(body.is_end_stream());
        assert!(
            poll_fn(|cx| Pin::new(&mut body).poll_frame(cx))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn pace_wait_returns_false_immediately_when_client_disconnects() {
        let (tx, rx) = mpsc::channel(1);
        let mut recheck = Recheck::with(|| Ok(()));
        let handle =
            tokio::spawn(async move { pace_wait(Duration::from_secs(5), &mut recheck, &tx).await });
        tokio::task::yield_now().await;
        drop(rx);
        let result = tokio::time::timeout(Duration::from_millis(250), handle)
            .await
            .expect("pace_wait must wake immediately when rx drops")
            .unwrap()
            .unwrap();
        assert!(!result);
    }
}
