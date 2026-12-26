use super::S3Objects;
use dataviz_service_core::ObjectBackend;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    time::Duration,
};

#[test]
fn endpoint_validation_requires_explicit_transport_and_no_url_identity() {
    for url in [
        "http://localhost",
        "file:///tmp/datasets",
        "https://someone@example.test",
        "https://example.test/path?query=1",
        "https://example.test/#value",
    ] {
        assert!(S3Objects::new("bucket", url, "test", "test", "us-east-1", false).is_err())
    }
}
#[tokio::test]
async fn competing_multipart_upload_is_conditional_at_completion_and_aborted() {
    let socket = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = format!("http://{}", socket.local_addr().unwrap());
    let backend = S3Objects::new("bucket", &endpoint, "test", "test", "us-east-1", true).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source");
    let bytes = 8 * 1024 * 1024;
    std::fs::File::create(&path)
        .unwrap()
        .set_len(bytes)
        .unwrap();
    let server = tokio::task::spawn_blocking(move || {
        socket.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        for step in 0..4 {
            let mut stream = loop {
                match socket.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(_) => return false,
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut input = BufReader::new(&stream);
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            assert!(line.contains(" /bucket/key?"));
            let mut length = 0u64;
            let mut conditional = false;
            loop {
                let mut header = String::new();
                assert!(input.read_line(&mut header).unwrap() > 0);
                if header == "\r\n" {
                    break;
                }
                let header = header.to_ascii_lowercase();
                if let Some(s) = header.strip_prefix("content-length:") {
                    length = s.trim().parse().unwrap()
                }
                if let Some(s) = header.strip_prefix("if-none-match:") {
                    conditional = s.trim() == "*"
                }
            }
            assert_eq!(
                std::io::copy(&mut input.take(length), &mut std::io::sink()).unwrap(),
                length
            );
            let (status, body) = match step {
                0 => {
                    assert!(line.starts_with("POST ") && line.contains("uploads"));
                    (
                        "200 OK",
                        "<InitiateMultipartUploadResult><UploadId>job</UploadId></InitiateMultipartUploadResult>",
                    )
                }
                1 => {
                    assert!(line.starts_with("PUT ") && line.contains("partNumber=1"));
                    assert_eq!(length, bytes);
                    ("200 OK", "")
                }
                2 => {
                    assert!(
                        conditional && line.starts_with("POST ") && line.contains("uploadId=job")
                    );
                    (
                        "412 Precondition Failed",
                        "<Error><Code>PreconditionFailed</Code></Error>",
                    )
                }
                _ => {
                    assert!(line.starts_with("DELETE ") && line.contains("uploadId=job"));
                    ("204 No Content", "")
                }
            };
            write!(stream,"HTTP/1.1 {status}\r\nConnection: close\r\nETag: \"part\"\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        }
        true
    });
    let outcome = backend.put_file_if_absent("key", &path, bytes).await;
    assert!(server.await.unwrap());
    assert!(!outcome.unwrap())
}
