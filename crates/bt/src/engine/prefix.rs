use anime_core::danmaku::{FileHasher, HASH_BYTES};
use anyhow::Result;
use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

pub(super) async fn danmaku_hash<R: AsyncRead + Unpin>(open: impl Future<Output = Result<R>>, timeout: Duration) -> Result<String> {
    let hash = read_into(open, HASH_BYTES, timeout, FileHasher::default(), FileHasher::update).await?;
    Ok(hash.finish())
}

/// Keep the stream and accumulator inside one deadline, including the wait
/// for the first piece. Only EOF or the byte limit can return the accumulator.
pub(super) async fn read_into<R: AsyncRead + Unpin, T>(
    open: impl Future<Output = Result<R>>,
    limit: u64,
    timeout: Duration,
    mut out: T,
    append: impl Fn(&mut T, &[u8]),
) -> Result<T> {
    tokio::time::timeout(timeout, async move {
        let mut reader = open.await?.take(limit);
        let mut buf = vec![0; 64 * 1024];
        loop {
            let n = reader.read(&mut buf).await?;
            if n == 0 {
                return Ok(out);
            }
            append(&mut out, &buf[..n]);
            // Cached pieces may be ready every poll. Let the runtime cancel long reads.
            tokio::task::consume_budget().await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("{} 秒內沒下載到檔頭", timeout.as_secs()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use anime_core::danmaku::hash_bytes;
    use std::future::{pending, ready};
    use std::io::{self, ErrorKind};
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::{duplex, AsyncWriteExt, ReadBuf};

    const TIMEOUT: Duration = Duration::from_secs(30);

    struct Pieces<'a> {
        bytes: &'a [u8],
        chunk: usize,
        reset_at_end: bool,
    }

    impl AsyncRead for Pieces<'_> {
        fn poll_read(mut self: Pin<&mut Self>, _: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            assert!(buf.remaining() <= 64 * 1024);
            if self.bytes.is_empty() && self.reset_at_end {
                return Poll::Ready(Err(ErrorKind::ConnectionReset.into()));
            }
            let n = self.chunk.min(buf.remaining()).min(self.bytes.len());
            buf.put_slice(&self.bytes[..n]);
            self.bytes = &self.bytes[n..];
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn hash_matches_disk_for_short_reads_and_eof() {
        let bytes: Vec<_> = (0..=250u8).cycle().take(131_073).collect();
        let expected = hash_bytes(&bytes);
        for chunk in [1, 4093, 16_384, 65_536, 100_000] {
            let stream = Pieces { bytes: &bytes, chunk, reset_at_end: false };
            assert_eq!(danmaku_hash(ready(Ok(stream)), TIMEOUT).await.unwrap(), expected);
        }
        assert_eq!(danmaku_hash(ready(Ok(tokio::io::empty())), TIMEOUT).await.unwrap(), hash_bytes(b""));
    }

    #[tokio::test]
    async fn stops_exactly_at_hash_limit_without_an_extra_read() {
        let bytes = vec![73; HASH_BYTES as usize];
        let expected = hash_bytes(&bytes);
        let stream = Pieces { bytes: &bytes, chunk: 16_381, reset_at_end: true };
        assert_eq!(danmaku_hash(ready(Ok(stream)), TIMEOUT).await.unwrap(), expected);
        let mut source = bytes.as_slice().chain(&b"tail"[..]);
        assert_eq!(danmaku_hash(ready(Ok(&mut source)), TIMEOUT).await.unwrap(), expected);
        assert_eq!(*source.get_ref().1, b"tail");
    }

    #[tokio::test]
    async fn byte_prefix_preserves_limit_and_early_eof() {
        for limit in [0, 3, 10] {
            let mut source = &b"abcdef"[..];
            let bytes = read_into(ready(Ok(&mut source)), limit, TIMEOUT, Vec::new(), Vec::extend_from_slice).await.unwrap();
            let (prefix, rest) = b"abcdef".split_at((limit as usize).min(6));
            assert_eq!(bytes, prefix);
            assert_eq!(source, rest);
        }
    }

    #[tokio::test]
    async fn resumes_between_pieces_until_peer_closes() {
        let (mut peer, stream) = duplex(2);
        let send = async move {
            peer.write_all(b"first").await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
            peer.write_all(b"last").await.unwrap();
        };
        let ((), hash) = tokio::join!(send, danmaku_hash(ready(Ok(stream)), TIMEOUT));
        assert_eq!(hash.unwrap(), hash_bytes(b"firstlast"));
    }

    #[tokio::test]
    async fn reset_after_data_is_an_error() {
        let stream = Pieces { bytes: b"partial", chunk: 3, reset_at_end: true };
        let err = danmaku_hash(ready(Ok(stream)), TIMEOUT).await.unwrap_err();
        assert_eq!(err.downcast_ref::<io::Error>().unwrap().kind(), ErrorKind::ConnectionReset);
    }

    #[tokio::test]
    async fn timeout_covers_open_and_stalled_reads_and_drops_stream() {
        let short = Duration::from_millis(10);
        let opening = pending::<Result<tokio::io::Empty>>();
        let err = tokio::time::timeout(TIMEOUT, danmaku_hash(opening, short)).await.unwrap().unwrap_err();
        assert_eq!(err.to_string(), "0 秒內沒下載到檔頭");

        let (mut peer, stream) = duplex(16);
        peer.write_all(b"partial").await.unwrap();
        let stalled = tokio::time::timeout(TIMEOUT, danmaku_hash(ready(Ok(stream)), short)).await.unwrap().unwrap_err();
        assert_eq!(stalled.to_string(), err.to_string());
        assert_eq!(peer.write(b"x").await.unwrap_err().kind(), ErrorKind::BrokenPipe);
    }

    #[tokio::test]
    async fn cancelling_a_pending_read_releases_the_stream() {
        let (mut peer, stream) = duplex(16);
        tokio::select! {
            biased;
            _ = danmaku_hash(ready(Ok(stream)), TIMEOUT) => panic!("reader should be waiting for data"),
            _ = ready(()) => {}
        }
        assert_eq!(peer.write(b"x").await.unwrap_err().kind(), ErrorKind::BrokenPipe);
    }
}
