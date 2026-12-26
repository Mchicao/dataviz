use rmcp::{
    RoleServer, Service, ServiceExt,
    service::ServerInitializeError,
    transport::async_rw::{AsyncRwTransport, DEFAULT_MAX_LINE_LENGTH},
};
use serde::de::IgnoredAny;
use std::{io, process::ExitCode, sync::Arc};
use tokio::{
    io::{
        AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, Stdin, Stdout,
        duplex,
    },
    sync::Mutex,
};

const PARSE_ERROR: &[u8] =
    b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"Parse error\"}}\n";

type Output = Arc<Mutex<Stdout>>;

async fn emit(output: &Output, line: &[u8]) -> io::Result<()> {
    let mut stdout = output.lock().await;
    stdout.write_all(line).await?;
    stdout.flush().await
}

async fn read_requests(stdin: Stdin, mut requests: DuplexStream, output: Output) -> io::Result<()> {
    let mut input = BufReader::new(stdin);
    let mut line = Vec::new();
    let mut discarding = false;
    loop {
        let chunk = input.fill_buf().await?;
        if chunk.is_empty() {
            return requests.shutdown().await;
        }
        let end = chunk.iter().position(|&byte| byte == b'\n');
        let count = end.unwrap_or(chunk.len());
        if !discarding {
            if line.len() + count > DEFAULT_MAX_LINE_LENGTH + 1 {
                discarding = true;
                emit(&output, PARSE_ERROR).await?;
            } else {
                line.extend_from_slice(&chunk[..count]);
            }
        }
        input.consume(count + usize::from(end.is_some()));
        if end.is_none() {
            continue;
        }
        if !discarding {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.len() > DEFAULT_MAX_LINE_LENGTH {
                emit(&output, PARSE_ERROR).await?;
            } else if !line.iter().all(u8::is_ascii_whitespace) {
                if std::str::from_utf8(&line).is_err()
                    || serde_json::from_slice::<IgnoredAny>(&line).is_err()
                {
                    emit(&output, PARSE_ERROR).await?;
                } else {
                    line.push(b'\n');
                    requests.write_all(&line).await?;
                }
            }
        }
        line.clear();
        discarding = false;
    }
}

async fn write_replies(replies: DuplexStream, output: Output) -> io::Result<()> {
    let mut reader = BufReader::new(replies);
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut bounded = (&mut reader).take((DEFAULT_MAX_LINE_LENGTH + 1) as u64);
        if bounded.read_until(b'\n', &mut line).await? == 0 {
            return output.lock().await.flush().await;
        }
        if !line.ends_with(b"\n") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid MCP reply frame",
            ));
        }
        emit(&output, &line).await?;
    }
}

pub async fn serve(
    server: impl Service<RoleServer>,
    transport_error: &str,
    runtime_error: &str,
) -> ExitCode {
    let (stdin, stdout) = rmcp::transport::stdio();
    let output = Arc::new(Mutex::new(stdout));
    let (requests, read) = duplex(64 * 1024);
    let (write, replies) = duplex(64 * 1024);
    let transport =
        AsyncRwTransport::new_server(read, write).with_max_line_length(DEFAULT_MAX_LINE_LENGTH + 1);
    let reader = tokio::spawn(read_requests(stdin, requests, output.clone()));
    let writer = tokio::spawn(write_replies(replies, output));
    let result = match server.serve(transport).await {
        Ok(running) => running
            .waiting()
            .await
            .map(|_| ())
            .map_err(|err| format!("{runtime_error}: {err}")),
        Err(ServerInitializeError::ConnectionClosed(_)) => Ok(()),
        Err(err) => Err(format!("{transport_error}: {err}")),
    };
    let written = writer.await;
    reader.abort();
    for task in [written, reader.await] {
        match task {
            Ok(Ok(())) => {}
            Err(err) if err.is_cancelled() => {}
            Ok(Err(err)) => {
                eprintln!("{transport_error}: {err}");
                return ExitCode::FAILURE;
            }
            Err(err) => {
                eprintln!("{runtime_error}: {err}");
                return ExitCode::FAILURE;
            }
        }
    }
    if let Err(message) = result {
        eprintln!("{message}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
