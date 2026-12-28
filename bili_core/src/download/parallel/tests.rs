use super::*;
use std::future::Future;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
};

const DATA: &[u8] = b"0123456789abcdef";
const TAG: &str = "\"test-asset\"";

async fn listener() -> (TcpListener, ResolvedLocator) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let locator = ResolvedLocator {
        url: format!("http://{}/asset", listener.local_addr().unwrap())
            .parse()
            .unwrap(),
        referer: "https://www.bilibili.com/".into(),
        identity: "test representation".into(),
        expected_size: None,
        duration_ms: None,
        allowed_origins: Vec::new(),
    };
    (listener, locator)
}

struct Request {
    socket: TcpStream,
    range: Option<(usize, usize)>,
    validator: Option<String>,
}

async fn accept(listener: &TcpListener) -> Request {
    let mut socket = BufReader::new(listener.accept().await.unwrap().0);
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    assert_eq!(line.trim_end(), "GET /asset HTTP/1.1");
    let mut range = None;
    let mut validator = None;
    loop {
        line.clear();
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim_end().split_once(':').unwrap();
        if name.eq_ignore_ascii_case("range") {
            let (start, end) = value
                .trim()
                .strip_prefix("bytes=")
                .unwrap()
                .split_once('-')
                .unwrap();
            range = Some((start.parse().unwrap(), end.parse().unwrap()));
        }
        if name.eq_ignore_ascii_case("if-range") {
            validator = Some(value.trim().to_owned());
        }
    }
    Request {
        socket: socket.into_inner(),
        range,
        validator,
    }
}

impl Request {
    fn bounds(&self, validator: Option<&str>) -> (usize, usize) {
        assert_eq!(self.validator.as_deref(), validator);
        self.range.unwrap()
    }

    async fn headers(mut self, status: &str, fields: &str, length: usize) -> TcpStream {
        let head = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n{fields}\r\n"
        );
        self.socket.write_all(head.as_bytes()).await.unwrap();
        self.socket
    }

    async fn range_headers(self, start: usize, end: usize, tag: &str) -> TcpStream {
        let fields = format!(
            "ETag: {tag}\r\nContent-Range: bytes {start}-{end}/{}\r\n",
            DATA.len()
        );
        self.headers("206 Partial Content", &fields, end - start + 1)
            .await
    }

    async fn range_body(self, start: usize, end: usize, tag: &str) {
        let mut socket = self.range_headers(start, end, tag).await;
        socket.write_all(&DATA[start..=end]).await.unwrap();
    }
}

async fn download(
    locator: &ResolvedLocator,
    path: &Path,
    checkpoint: &mut ResourceCheckpoint,
    connections: &Semaphore,
    cancel: &CancellationToken,
    progress: impl Fn((u64, Option<u64>)) + Send + Sync,
) -> Result<()> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    prepare_resource(locator, path, checkpoint, cancel)
        .await?
        .transfer(
            &client,
            locator,
            TransferOptions {
                cancel,
                rate_limit: None,
                budget: None,
            },
            &RetryPolicy {
                attempts: 1,
                base_delay: Duration::ZERO,
            },
            Some(TransferConcurrency {
                connections,
                threads: 4,
            }),
            progress,
        )
        .await
}

async fn drive<T>(download: impl Future<Output = T>, server: impl Future<Output = ()>) -> T {
    tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(download, server).0
    })
    .await
    .expect("loopback requests did not complete")
}

async fn probe(listener: &TcpListener, start: usize, previous_tag: Option<&str>) {
    let request = accept(listener).await;
    assert_eq!(request.bounds(previous_tag), (start, start));
    request.range_body(start, start, TAG).await;
}

#[tokio::test]
async fn overlaps_ranges_without_exceeding_shared_connections() {
    let (listener, locator) = listener().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream");
    let mut checkpoint = ResourceCheckpoint::default();
    let connections = Semaphore::new(3);
    let _other_transfer = connections.acquire().await.unwrap();
    let server = async {
        probe(&listener, 0, None).await;
        for start in [0, 8] {
            // Both headers arrive before either response body is released.
            let first = accept(&listener).await;
            let second = accept(&listener).await;
            let mut pair = [first, second];
            pair.sort_by_key(|request| request.range);
            let [low, high] = pair;
            assert_eq!(low.bounds(Some(TAG)), (start, start + 3));
            assert_eq!(high.bounds(Some(TAG)), (start + 4, start + 7));
            let mut low = low.range_headers(start, start + 3, TAG).await;
            let mut high = high.range_headers(start + 4, start + 7, TAG).await;
            assert!(
                tokio::time::timeout(Duration::from_millis(50), listener.accept())
                    .await
                    .is_err()
            );
            assert_eq!(connections.available_permits(), 0);
            // Complete out of order; only the writer gets to publish bytes.
            high.write_all(&DATA[start + 4..start + 8]).await.unwrap();
            drop(high);
            low.write_all(&DATA[start..start + 4]).await.unwrap();
        }
    };
    drive(
        download(
            &locator,
            &path,
            &mut checkpoint,
            &connections,
            &CancellationToken::new(),
            |_| {},
        ),
        server,
    )
    .await
    .unwrap();
    assert_eq!(tokio::fs::read(&path).await.unwrap(), DATA);
    assert_eq!(
        completed_resource(&path, &CancellationToken::new())
            .await
            .unwrap(),
        Some(DATA.len() as u64)
    );
    assert_eq!(connections.available_permits(), 2);
}

#[tokio::test]
async fn cancellation_drops_pending_ranges_and_resumes_durable_prefix() {
    let (listener, locator) = listener().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream");
    let mut checkpoint = ResourceCheckpoint::default();
    let connections = Semaphore::new(4);
    let cancel = CancellationToken::new();
    let returned = CancellationToken::new();
    let server = async {
        probe(&listener, 0, None).await;
        let mut requests = Vec::new();
        for _ in 0..4 {
            requests.push(accept(&listener).await);
        }
        let first = requests
            .iter()
            .position(|request| request.bounds(Some(TAG)) == (0, 3))
            .unwrap();
        requests.swap_remove(first).range_body(0, 3, TAG).await;
        // Pending requests never get a response, even as the local writer syncs.
        returned.cancelled().await;
        drop(requests);
    };
    let operation = async {
        let result = download(
            &locator,
            &path,
            &mut checkpoint,
            &connections,
            &cancel,
            |(bytes, _)| {
                if bytes == 4 {
                    cancel.cancel();
                }
            },
        )
        .await;
        returned.cancel();
        result
    };
    assert_eq!(
        drive(operation, server).await.unwrap_err().code,
        ErrorCode::Cancelled
    );
    assert_eq!(connections.available_permits(), 4);
    assert_eq!(tokio::fs::read(&path).await.unwrap(), &DATA[..4]);
    let mut checkpoint = load_checkpoint(&path).unwrap();
    assert!(!checkpoint.complete);
    assert_eq!(checkpoint.durable_bytes, 4);
    assert_eq!(checkpoint.expected_total, Some(DATA.len() as u64));
    assert_eq!(checkpoint.strong_etag.as_deref(), Some(TAG));

    let server = async {
        probe(&listener, 4, Some(TAG)).await;
        let mut ranges = Vec::new();
        for _ in 0..4 {
            let request = accept(&listener).await;
            let (first, last) = request.bounds(Some(TAG));
            request.range_body(first, last, TAG).await;
            ranges.push((first, last));
        }
        ranges.sort_unstable();
        assert_eq!(ranges, [(4, 6), (7, 9), (10, 12), (13, 15)]);
    };
    drive(
        download(
            &locator,
            &path,
            &mut checkpoint,
            &connections,
            &CancellationToken::new(),
            |_| {},
        ),
        server,
    )
    .await
    .unwrap();
    assert_eq!(tokio::fs::read(&path).await.unwrap(), DATA);
}

#[tokio::test]
async fn ignored_probe_range_uses_the_full_response() {
    let (listener, locator) = listener().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream");
    let server = async {
        let request = accept(&listener).await;
        assert_eq!(request.bounds(None), (0, 0));
        let mut socket = request.headers("200 OK", "", DATA.len()).await;
        socket.write_all(DATA).await.unwrap();
    };
    drive(
        download(
            &locator,
            &path,
            &mut ResourceCheckpoint::default(),
            &Semaphore::new(1),
            &CancellationToken::new(),
            |_| {},
        ),
        server,
    )
    .await
    .unwrap();
    assert_eq!(tokio::fs::read(&path).await.unwrap(), DATA);
}

#[tokio::test]
async fn malformed_probe_does_not_fall_back() {
    let (listener, locator) = listener().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream");
    let server = async {
        let request = accept(&listener).await;
        assert_eq!(request.bounds(None), (0, 0));
        let _socket = request.range_headers(0, 1, TAG).await;
    };
    let error = drive(
        download(
            &locator,
            &path,
            &mut ResourceCheckpoint::default(),
            &Semaphore::new(4),
            &CancellationToken::new(),
            |_| {},
        ),
        server,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::Transport);
    assert!(!path.exists());
}

#[tokio::test]
async fn later_validator_change_stops_pending_ranges_without_serial_fallback() {
    let (listener, locator) = listener().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stream");
    let returned = CancellationToken::new();
    let server = async {
        probe(&listener, 0, None).await;
        let mut requests = [accept(&listener).await, accept(&listener).await];
        requests.sort_by_key(|request| request.range);
        let [low, high] = requests;
        assert_eq!(low.bounds(Some(TAG)), (0, 3));
        assert_eq!(high.bounds(Some(TAG)), (4, 7));
        // The second range fails while the first is still waiting on response headers.
        let _high = high.range_headers(4, 7, "\"different\"").await;
        returned.cancelled().await;
        drop(low);
    };
    let operation = async {
        let result = download(
            &locator,
            &path,
            &mut ResourceCheckpoint::default(),
            &Semaphore::new(2),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
        returned.cancel();
        result
    };
    assert_eq!(
        drive(operation, server).await.unwrap_err().code,
        ErrorCode::RepresentationChanged
    );
    assert_eq!(tokio::fs::metadata(&path).await.unwrap().len(), 0);
}
