//! Minimal etcd v3 HTTP/JSON gateway client for the weak-state contract.
//!
//! etcd exposes its gRPC gateway on the normal client port, so no gRPC stack
//! is required: records are stored as plain keys under
//! `{key_prefix}{collection}/{id}` and listed with prefix range requests.
//! Only HTTP/1.1 is spoken; HTTPS uses the configured CA bundle.

use std::collections::HashMap;
use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use skein_types::{ErrorCode, SkeinError, SkeinResult};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use super::{
    Backend, BoxIoStream, Collection, ExternalOptions, WorkerOperation, WorkerReply, call_worker,
    connect_stream, external_unavailable,
};

const MAX_LINE_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
struct EtcdEndpoint {
    tls: bool,
    host: String,
    port: u16,
    base_path: String,
}

fn parse_endpoint(url: &str) -> SkeinResult<EtcdEndpoint> {
    let parsed = url::Url::parse(url).map_err(|error| {
        SkeinError::validation(format!("invalid shared_state.url for etcd: {error}"))
    })?;
    let tls = match parsed.scheme() {
        "http" => false,
        "https" => true,
        other => {
            return Err(SkeinError::validation(format!(
                "etcd shared_state.url must use http:// or https://, got `{other}`"
            )));
        }
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(SkeinError::validation(
            "etcd shared_state.url must not embed credentials; use username/password_file",
        ));
    }
    let host = parsed
        .host_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| SkeinError::validation("etcd shared_state.url must include a host"))?
        .to_owned();
    let port = parsed.port().unwrap_or(2379);
    let base_path = parsed.path().trim_end_matches('/').to_owned();
    Ok(EtcdEndpoint {
        tls,
        host,
        port,
        base_path,
    })
}

pub struct EtcdBackend {
    tx: SyncSender<super::WorkerRequest>,
    wait: Duration,
}

impl EtcdBackend {
    pub fn spawn(options: &ExternalOptions) -> SkeinResult<Self> {
        let endpoint = parse_endpoint(&options.url)?;
        let wait = options.request_timeout;
        let (tx, rx) = mpsc::sync_channel::<super::WorkerRequest>(64);
        let worker_options = options.clone();
        std::thread::Builder::new()
            .name("skein-etcd-weak-state".to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(_) => return,
                };
                runtime.block_on(async move {
                    let mut connection: Option<HttpConnection> = None;
                    while let Ok(request) = rx.recv() {
                        let result = match tokio::time::timeout(
                            worker_options.request_timeout,
                            execute(
                                &endpoint,
                                &worker_options,
                                &mut connection,
                                &request.operation,
                            ),
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(_) => {
                                // Drop the connection so a partial HTTP response
                                // cannot corrupt the next request.
                                connection = None;
                                Err(super::worker_timeout("etcd"))
                            }
                        };
                        let _ = request.reply.send(result);
                    }
                });
            })
            .map_err(|error| {
                SkeinError::internal(format!("spawn etcd weak-state worker: {error}"))
            })?;
        Ok(Self { tx, wait })
    }

    fn call(&self, operation: WorkerOperation) -> SkeinResult<WorkerReply> {
        call_worker(&self.tx, operation, self.wait)
    }
}

impl Backend for EtcdBackend {
    fn ping(&self) -> SkeinResult<()> {
        self.call(WorkerOperation::Ping).map(|_| ())
    }

    fn get(&self, collection: Collection, id: &str) -> SkeinResult<Option<String>> {
        match self.call(WorkerOperation::Get {
            collection,
            id: id.to_owned(),
        })? {
            WorkerReply::Value(value) => Ok(value),
            _ => Err(SkeinError::internal("unexpected etcd reply")),
        }
    }

    fn get_all(&self, collection: Collection) -> SkeinResult<Vec<String>> {
        match self.call(WorkerOperation::GetAll { collection })? {
            WorkerReply::Values(values) => Ok(values),
            _ => Err(SkeinError::internal("unexpected etcd reply")),
        }
    }

    fn put(&self, collection: Collection, id: &str, value: &str) -> SkeinResult<()> {
        self.call(WorkerOperation::Put {
            collection,
            id: id.to_owned(),
            value: value.to_owned(),
        })
        .map(|_| ())
    }

    fn delete(&self, collection: Collection, id: &str) -> SkeinResult<()> {
        self.call(WorkerOperation::Delete {
            collection,
            id: id.to_owned(),
        })
        .map(|_| ())
    }

    fn add_usage(
        &self,
        node_id: &str,
        period: &str,
        bytes_in: u64,
        bytes_out: u64,
    ) -> SkeinResult<()> {
        self.call(WorkerOperation::AddUsage {
            node_id: node_id.to_owned(),
            period: period.to_owned(),
            bytes_in,
            bytes_out,
        })
        .map(|_| ())
    }

    fn get_usage(&self, node_id: &str, period: &str) -> SkeinResult<(u64, u64)> {
        match self.call(WorkerOperation::GetUsage {
            node_id: node_id.to_owned(),
            period: period.to_owned(),
        })? {
            WorkerReply::Usage {
                bytes_in,
                bytes_out,
            } => Ok((bytes_in, bytes_out)),
            _ => Err(SkeinError::internal("unexpected etcd usage reply")),
        }
    }
}

fn collection_prefix(options: &ExternalOptions, collection: Collection) -> String {
    format!("{}{}/", options.key_prefix, collection.name())
}

fn usage_key(options: &ExternalOptions, node_id: &str, period: &str) -> String {
    format!("{}node_usage/{node_id}/{period}", options.key_prefix)
}

fn range_end(prefix: &str) -> String {
    let mut bytes = prefix.as_bytes().to_vec();
    while let Some(last) = bytes.last_mut() {
        if *last < 0xff {
            *last += 1;
            break;
        }
        bytes.pop();
    }
    BASE64.encode(bytes)
}

async fn execute(
    endpoint: &EtcdEndpoint,
    options: &ExternalOptions,
    connection: &mut Option<HttpConnection>,
    operation: &WorkerOperation,
) -> SkeinResult<WorkerReply> {
    let mut last_error = None;
    for attempt in 0..2 {
        if connection.is_none() {
            match HttpConnection::connect(endpoint, options).await {
                Ok(client) => *connection = Some(client),
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            }
        }
        let Some(client) = connection.as_mut() else {
            continue;
        };
        let result = match operation {
            WorkerOperation::Ping => {
                let probe = format!("{}_probe", options.key_prefix);
                client
                    .post(
                        "/v3/kv/range",
                        &json!({ "key": BASE64.encode(probe.as_bytes()) }),
                    )
                    .await
                    .map(|_| WorkerReply::Empty)
            }
            WorkerOperation::Get { collection, id } => {
                let key = format!("{}{}", collection_prefix(options, *collection), id);
                client
                    .post(
                        "/v3/kv/range",
                        &json!({ "key": BASE64.encode(key.as_bytes()) }),
                    )
                    .await
                    .and_then(|value| {
                        let kvs = value
                            .get("kvs")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        match kvs.first() {
                            Some(kv) => {
                                let raw =
                                    kv.get("value").and_then(Value::as_str).unwrap_or_default();
                                let decoded = BASE64.decode(raw).map_err(|error| {
                                    SkeinError::internal(format!(
                                        "etcd returned invalid base64 value: {error}"
                                    ))
                                })?;
                                String::from_utf8(decoded).map(Some).map_err(|_| {
                                    SkeinError::internal("etcd returned invalid UTF-8 value")
                                })
                            }
                            None => Ok(None),
                        }
                    })
                    .map(WorkerReply::Value)
            }
            WorkerOperation::GetAll { collection } => {
                let prefix = collection_prefix(options, *collection);
                client
                    .post(
                        "/v3/kv/range",
                        &json!({
                            "key": BASE64.encode(prefix.as_bytes()),
                            "range_end": range_end(&prefix),
                        }),
                    )
                    .await
                    .and_then(|value| {
                        let mut values = Vec::new();
                        for kv in value
                            .get("kvs")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            let raw = kv.get("value").and_then(Value::as_str).unwrap_or_default();
                            let decoded = BASE64.decode(raw).map_err(|error| {
                                SkeinError::internal(format!(
                                    "etcd returned invalid base64 value: {error}"
                                ))
                            })?;
                            values.push(String::from_utf8(decoded).map_err(|_| {
                                SkeinError::internal("etcd returned invalid UTF-8 value")
                            })?);
                        }
                        Ok(WorkerReply::Values(values))
                    })
            }
            WorkerOperation::Put {
                collection,
                id,
                value,
            } => {
                let key = format!("{}{}", collection_prefix(options, *collection), id);
                client
                    .post(
                        "/v3/kv/put",
                        &json!({
                            "key": BASE64.encode(key.as_bytes()),
                            "value": BASE64.encode(value.as_bytes()),
                        }),
                    )
                    .await
                    .map(|_| WorkerReply::Empty)
            }
            WorkerOperation::Delete { collection, id } => {
                let key = format!("{}{}", collection_prefix(options, *collection), id);
                client
                    .post(
                        "/v3/kv/deleterange",
                        &json!({ "key": BASE64.encode(key.as_bytes()) }),
                    )
                    .await
                    .map(|_| WorkerReply::Empty)
            }
            WorkerOperation::AddUsage {
                node_id,
                period,
                bytes_in,
                bytes_out,
            } => {
                let key = usage_key(options, node_id, period);
                client
                    .add_usage(&key, *bytes_in, *bytes_out)
                    .await
                    .map(|_| WorkerReply::Empty)
            }
            WorkerOperation::GetUsage { node_id, period } => {
                let key = usage_key(options, node_id, period);
                client
                    .get_usage(&key)
                    .await
                    .map(|(bytes_in, bytes_out)| WorkerReply::Usage {
                        bytes_in,
                        bytes_out,
                    })
            }
        };
        if connection.as_ref().is_some_and(|client| client.closed) {
            *connection = None;
        }
        match result {
            Ok(reply) => return Ok(reply),
            Err(error) => {
                *connection = None;
                last_error = Some(error);
                if attempt == 1 {
                    break;
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| external_unavailable("etcd", "etcd operation failed")))
}

struct HttpConnection {
    reader: BufReader<tokio::io::ReadHalf<BoxIoStream>>,
    writer: tokio::io::WriteHalf<BoxIoStream>,
    host_header: String,
    authorization: Option<String>,
    base_path: String,
    timeout: Duration,
    closed: bool,
}

impl HttpConnection {
    async fn connect(endpoint: &EtcdEndpoint, options: &ExternalOptions) -> SkeinResult<Self> {
        let stream = connect_stream(
            endpoint.tls,
            &endpoint.host,
            endpoint.port,
            options.ca_pem.as_deref(),
            options.connect_timeout,
        )
        .await
        .map_err(|error| external_unavailable("etcd", error.message))?;
        let (reader, writer) = tokio::io::split(stream);
        let host_header = if endpoint.port == 80 || endpoint.port == 443 {
            endpoint.host.clone()
        } else {
            format!("{}:{}", endpoint.host, endpoint.port)
        };
        let authorization = options.password.as_ref().map(|password| {
            let username = options.username.as_deref().unwrap_or_default();
            format!(
                "Basic {}",
                BASE64.encode(format!("{username}:{password}").as_bytes())
            )
        });
        Ok(Self {
            reader: BufReader::new(reader),
            writer,
            host_header,
            authorization,
            base_path: endpoint.base_path.clone(),
            timeout: options.request_timeout,
            closed: false,
        })
    }

    async fn post(&mut self, path: &str, body: &Value) -> SkeinResult<Value> {
        let payload = serde_json::to_string(body)
            .map_err(|error| SkeinError::internal(format!("serialize etcd request: {error}")))?;
        let mut request = format!(
            "POST {}{} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n",
            self.base_path,
            path,
            self.host_header,
            payload.len()
        );
        if let Some(authorization) = &self.authorization {
            request.push_str(&format!("Authorization: {authorization}\r\n"));
        }
        request.push_str("\r\n");
        request.push_str(&payload);
        let future = async {
            self.writer
                .write_all(request.as_bytes())
                .await
                .map_err(http_io_error)?;
            self.writer.flush().await.map_err(http_io_error)?;
            let (status, headers, body) = read_response(&mut self.reader).await?;
            if !(200..300).contains(&status) {
                let message = serde_json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("message")
                            .or_else(|| value.get("error"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
                return Err(SkeinError::new(
                    ErrorCode::Unavailable,
                    format!("etcd HTTP {status}: {message}"),
                ));
            }
            if headers
                .get("connection")
                .is_some_and(|value| value.eq_ignore_ascii_case("close"))
            {
                self.closed = true;
            }
            serde_json::from_slice::<Value>(&body).map_err(|error| {
                SkeinError::internal(format!("invalid etcd JSON response: {error}"))
            })
        };
        tokio::time::timeout(self.timeout, future)
            .await
            .map_err(|_| SkeinError::new(ErrorCode::Timeout, "etcd request timed out"))?
    }

    async fn lookup_usage(&mut self, key: &str) -> SkeinResult<Option<(u64, u64, i64)>> {
        let value = self
            .post(
                "/v3/kv/range",
                &json!({ "key": BASE64.encode(key.as_bytes()) }),
            )
            .await?;
        let Some(kv) = value
            .get("kvs")
            .and_then(Value::as_array)
            .and_then(|kvs| kvs.first())
        else {
            return Ok(None);
        };
        let raw = kv.get("value").and_then(Value::as_str).unwrap_or_default();
        let decoded = BASE64.decode(raw).map_err(|error| {
            SkeinError::internal(format!("etcd returned invalid base64 usage value: {error}"))
        })?;
        let stored: Value = serde_json::from_slice(&decoded).map_err(|error| {
            SkeinError::internal(format!("etcd returned invalid usage JSON: {error}"))
        })?;
        let bytes_in = stored.get("bytes_in").and_then(Value::as_u64).unwrap_or(0);
        let bytes_out = stored.get("bytes_out").and_then(Value::as_u64).unwrap_or(0);
        let version = kv
            .get("version")
            .and_then(|value| {
                value
                    .as_i64()
                    .or_else(|| value.as_str().and_then(|text| text.parse::<i64>().ok()))
            })
            .unwrap_or(0);
        Ok(Some((bytes_in, bytes_out, version)))
    }

    async fn get_usage(&mut self, key: &str) -> SkeinResult<(u64, u64)> {
        Ok(self
            .lookup_usage(key)
            .await?
            .map(|(bytes_in, bytes_out, _)| (bytes_in, bytes_out))
            .unwrap_or((0, 0)))
    }

    async fn add_usage(&mut self, key: &str, bytes_in: u64, bytes_out: u64) -> SkeinResult<()> {
        if bytes_in == 0 && bytes_out == 0 {
            return Ok(());
        }
        for _ in 0..8 {
            let (base_in, base_out, version) = self.lookup_usage(key).await?.unwrap_or((0, 0, 0));
            let next_in = base_in.saturating_add(bytes_in);
            let next_out = base_out.saturating_add(bytes_out);
            let payload = serde_json::to_string(&json!({
                "bytes_in": next_in,
                "bytes_out": next_out,
            }))
            .map_err(|error| SkeinError::internal(format!("serialize etcd usage: {error}")))?;
            let encoded_key = BASE64.encode(key.as_bytes());
            let txn = json!({
                "compare": [{
                    "key": encoded_key,
                    "target": "VERSION",
                    "result": "EQUAL",
                    "version": version.to_string(),
                }],
                "success": [{
                    "request_put": {
                        "key": encoded_key,
                        "value": BASE64.encode(payload.as_bytes()),
                    }
                }],
                "failure": [],
            });
            let response = self.post("/v3/kv/txn", &txn).await?;
            if response
                .get("succeeded")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                return Ok(());
            }
        }
        Err(
            SkeinError::unavailable("etcd usage counter contended too many times")
                .with_retryable(true),
        )
    }
}

fn http_io_error(error: std::io::Error) -> SkeinError {
    SkeinError::new(ErrorCode::Unavailable, format!("etcd I/O error: {error}"))
}

async fn read_crlf_line(
    reader: &mut BufReader<tokio::io::ReadHalf<BoxIoStream>>,
) -> SkeinResult<String> {
    let mut buffer = Vec::new();
    let read = reader
        .read_until(b'\n', &mut buffer)
        .await
        .map_err(http_io_error)?;
    if read == 0 {
        return Err(SkeinError::new(
            ErrorCode::Unavailable,
            "etcd connection closed",
        ));
    }
    if buffer.len() > MAX_LINE_BYTES {
        return Err(SkeinError::new(
            ErrorCode::Unavailable,
            "etcd response line exceeded limit",
        ));
    }
    while matches!(buffer.last(), Some(b'\n' | b'\r')) {
        buffer.pop();
    }
    String::from_utf8(buffer)
        .map_err(|_| SkeinError::new(ErrorCode::Unavailable, "etcd returned invalid UTF-8 header"))
}

async fn read_response(
    reader: &mut BufReader<tokio::io::ReadHalf<BoxIoStream>>,
) -> SkeinResult<(u16, HashMap<String, String>, Vec<u8>)> {
    let status_line = read_crlf_line(reader).await?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| {
            SkeinError::new(
                ErrorCode::Unavailable,
                format!("invalid etcd HTTP status line: {status_line}"),
            )
        })?;
    let mut headers = HashMap::new();
    loop {
        let line = read_crlf_line(reader).await?;
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let chunked = headers
        .get("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"));
    let mut body = Vec::new();
    if chunked {
        loop {
            let size_line = read_crlf_line(reader).await?;
            let size_text = size_line.split(';').next().unwrap_or_default().trim();
            let size = usize::from_str_radix(size_text, 16)
                .map_err(|_| SkeinError::new(ErrorCode::Unavailable, "invalid etcd chunk size"))?;
            if size == 0 {
                loop {
                    let trailer = read_crlf_line(reader).await?;
                    if trailer.is_empty() {
                        break;
                    }
                }
                break;
            }
            if body.len().saturating_add(size) > MAX_BODY_BYTES {
                return Err(SkeinError::new(
                    ErrorCode::Unavailable,
                    "etcd response body exceeded limit",
                ));
            }
            let start = body.len();
            body.resize(start + size + 2, 0);
            reader
                .read_exact(&mut body[start..start + size + 2])
                .await
                .map_err(http_io_error)?;
            body.truncate(start + size);
        }
    } else if let Some(length) = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
    {
        if length > MAX_BODY_BYTES {
            return Err(SkeinError::new(
                ErrorCode::Unavailable,
                "etcd response body exceeded limit",
            ));
        }
        body.resize(length, 0);
        reader.read_exact(&mut body).await.map_err(http_io_error)?;
    } else {
        reader.read_to_end(&mut body).await.map_err(http_io_error)?;
        if body.len() > MAX_BODY_BYTES {
            return Err(SkeinError::new(
                ErrorCode::Unavailable,
                "etcd response body exceeded limit",
            ));
        }
    }
    Ok((status, headers, body))
}

/// In-memory etcd v3 HTTP/JSON gateway used by unit tests.
#[cfg(test)]
pub(crate) mod fake {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    #[derive(Default)]
    pub(crate) struct FakeEtcdState {
        pub keys: BTreeMap<Vec<u8>, Vec<u8>>,
        pub versions: BTreeMap<Vec<u8>, i64>,
        pub requests: usize,
        pub expected_authorization: Option<String>,
        pub fail_after: Option<usize>,
        pub stall: bool,
    }

    pub(crate) struct FakeEtcd {
        pub url: String,
        pub state: Arc<Mutex<FakeEtcdState>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeEtcd {
        pub(crate) async fn start() -> Self {
            Self::start_with(Arc::new(Mutex::new(FakeEtcdState::default()))).await
        }

        pub(crate) async fn start_with(state: Arc<Mutex<FakeEtcdState>>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let shared = Arc::clone(&state);
            let task = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let state = Arc::clone(&shared);
                    tokio::spawn(async move {
                        let (reader, mut writer) = tokio::io::split(stream);
                        let mut reader = BufReader::new(reader);
                        loop {
                            let Some((method, path, headers, body)) =
                                read_request(&mut reader).await
                            else {
                                break;
                            };
                            let (status, payload) = {
                                let mut guard = state.lock().await;
                                guard.requests += 1;
                                if guard.fail_after.is_some_and(|limit| guard.requests > limit) {
                                    drop(guard);
                                    break;
                                }
                                if guard.stall {
                                    drop(guard);
                                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                                    continue;
                                }
                                if let Some(expected) = &guard.expected_authorization
                                    && headers.get("authorization") != Some(expected)
                                {
                                    (
                                        401,
                                        json!({ "error": "invalid auth", "code": 16 }).to_string(),
                                    )
                                } else {
                                    (200, dispatch(&mut guard, &method, &path, &body))
                                }
                            };
                            let response = format!(
                                "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                                if status == 200 { "OK" } else { "Unauthorized" },
                                payload.len(),
                                payload
                            );
                            if writer.write_all(response.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });
            Self {
                url: format!("http://{address}"),
                state,
                task,
            }
        }
    }

    impl Drop for FakeEtcd {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn dispatch(state: &mut FakeEtcdState, method: &str, path: &str, body: &[u8]) -> String {
        if method != "POST" {
            return json!({ "error": "method not allowed" }).to_string();
        }
        let Ok(request) = serde_json::from_slice::<Value>(body) else {
            return json!({ "error": "invalid json" }).to_string();
        };
        let decode = |value: &str| BASE64.decode(value).unwrap_or_default();
        match path {
            "/v3/kv/put" => {
                let key = decode(request["key"].as_str().unwrap_or_default());
                let value = decode(request["value"].as_str().unwrap_or_default());
                let next_version = state.versions.get(&key).copied().unwrap_or(0) + 1;
                state.versions.insert(key.clone(), next_version);
                state.keys.insert(key, value);
                json!({ "header": { "revision": "1" } }).to_string()
            }
            "/v3/kv/range" => {
                let key = decode(request["key"].as_str().unwrap_or_default());
                let range_end = request.get("range_end").and_then(Value::as_str).map(decode);
                let mut kvs = Vec::new();
                for (stored_key, stored_value) in &state.keys {
                    let matched = match &range_end {
                        Some(end) if !end.is_empty() => {
                            stored_key.as_slice() >= key.as_slice()
                                && stored_key.as_slice() < end.as_slice()
                        }
                        _ => stored_key == &key,
                    };
                    if matched {
                        kvs.push(json!({
                            "key": BASE64.encode(stored_key),
                            "value": BASE64.encode(stored_value),
                            "version": state.versions.get(stored_key).copied().unwrap_or(0).to_string(),
                        }));
                    }
                }
                json!({ "header": { "revision": "1" }, "kvs": kvs, "count": kvs.len().to_string() })
                    .to_string()
            }
            "/v3/kv/deleterange" => {
                let key = decode(request["key"].as_str().unwrap_or_default());
                let range_end = request.get("range_end").and_then(Value::as_str).map(decode);
                let before = state.keys.len();
                state.keys.retain(|stored_key, _| match &range_end {
                    Some(end) if !end.is_empty() => {
                        !(stored_key.as_slice() >= key.as_slice()
                            && stored_key.as_slice() < end.as_slice())
                    }
                    _ => stored_key != &key,
                });
                state
                    .versions
                    .retain(|stored_key, _| state.keys.contains_key(stored_key));
                json!({ "header": { "revision": "1" }, "deleted": (before - state.keys.len()).to_string() })
                    .to_string()
            }
            "/v3/kv/txn" => {
                let compare_ok = request
                    .get("compare")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .all(|compare| {
                        let key = decode(compare["key"].as_str().unwrap_or_default());
                        let target = compare["target"].as_str().unwrap_or_default();
                        let result = compare["result"].as_str().unwrap_or_default();
                        let expected = compare["version"]
                            .as_i64()
                            .or_else(|| {
                                compare["version"]
                                    .as_str()
                                    .and_then(|value| value.parse::<i64>().ok())
                            })
                            .unwrap_or(0);
                        let actual = state.versions.get(&key).copied().unwrap_or(0);
                        target.eq_ignore_ascii_case("VERSION")
                            && result.eq_ignore_ascii_case("EQUAL")
                            && actual == expected
                    });
                if compare_ok {
                    for operation in request
                        .get("success")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if let Some(put) = operation.get("request_put") {
                            let key = decode(put["key"].as_str().unwrap_or_default());
                            let value = decode(put["value"].as_str().unwrap_or_default());
                            let next_version = state.versions.get(&key).copied().unwrap_or(0) + 1;
                            state.versions.insert(key.clone(), next_version);
                            state.keys.insert(key, value);
                        }
                    }
                }
                json!({
                    "header": { "revision": "1" },
                    "succeeded": compare_ok,
                })
                .to_string()
            }
            _ => json!({ "error": "unsupported path", "code": 12 }).to_string(),
        }
    }

    async fn read_request(
        reader: &mut BufReader<tokio::io::ReadHalf<tokio::net::TcpStream>>,
    ) -> Option<(
        String,
        String,
        std::collections::HashMap<String, String>,
        Vec<u8>,
    )> {
        let mut line = String::new();
        if reader.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        let mut parts = line.split_whitespace();
        let method = parts.next()?.to_owned();
        let path = parts.next()?.to_owned();
        let mut headers = std::collections::HashMap::new();
        loop {
            line.clear();
            reader.read_line(&mut line).await.ok()?;
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((name, value)) = trimmed.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        let length = headers
            .get("content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = vec![0_u8; length];
        if length > 0 {
            reader.read_exact(&mut body).await.ok()?;
        }
        Some((method, path, headers, body))
    }
}
