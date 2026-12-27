//! Minimal Redis RESP2 client for the weak-state contract.
//!
//! Only the commands needed by [`crate::cluster::WeakState`] are implemented
//! (PING/AUTH/SELECT/HGET/HSET/HDEL/HGETALL). Records are stored as JSON
//! fields in four hashes under `shared_state.key_prefix`. The worker keeps a
//! single connection, reconnects on I/O failure, and never logs credentials.

use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use vela_types::{ErrorCode, VelaError, VelaResult};

use super::{
    Backend, BoxIoStream, Collection, ExternalOptions, WorkerOperation, WorkerReply, call_worker,
    connect_stream, external_unavailable,
};

const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_ARRAY_ITEMS: usize = 100_000;

#[derive(Debug, Clone)]
struct RedisEndpoint {
    tls: bool,
    host: String,
    port: u16,
    db: u32,
}

fn parse_endpoint(url: &str) -> VelaResult<RedisEndpoint> {
    let parsed = url::Url::parse(url).map_err(|error| {
        VelaError::validation(format!("invalid shared_state.url for Redis: {error}"))
    })?;
    let tls = match parsed.scheme() {
        "redis" => false,
        "rediss" => true,
        other => {
            return Err(VelaError::validation(format!(
                "Redis shared_state.url must use redis:// or rediss://, got `{other}`"
            )));
        }
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(VelaError::validation(
            "Redis shared_state.url must not embed credentials; use username/password_file",
        ));
    }
    let host = parsed
        .host_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| VelaError::validation("Redis shared_state.url must include a host"))?
        .to_owned();
    let port = parsed.port().unwrap_or(6379);
    let db = match parsed.path().trim_matches('/') {
        "" => 0,
        value => value.parse::<u32>().map_err(|_| {
            VelaError::validation(
                "Redis shared_state.url database path must be an unsigned integer",
            )
        })?,
    };
    Ok(RedisEndpoint {
        tls,
        host,
        port,
        db,
    })
}

pub struct RedisBackend {
    tx: SyncSender<super::WorkerRequest>,
    wait: Duration,
}

impl RedisBackend {
    pub fn spawn(options: &ExternalOptions) -> VelaResult<Self> {
        let endpoint = parse_endpoint(&options.url)?;
        let wait = options.request_timeout + options.connect_timeout + Duration::from_millis(500);
        let (tx, rx) = mpsc::sync_channel::<super::WorkerRequest>(64);
        let worker_options = options.clone();
        std::thread::Builder::new()
            .name("vela-redis-weak-state".to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(_) => return,
                };
                runtime.block_on(async move {
                    let mut connection: Option<RedisConnection> = None;
                    while let Ok(request) = rx.recv() {
                        let result = execute(
                            &endpoint,
                            &worker_options,
                            &mut connection,
                            &request.operation,
                        )
                        .await;
                        let _ = request.reply.send(result);
                    }
                });
            })
            .map_err(|error| {
                VelaError::internal(format!("spawn Redis weak-state worker: {error}"))
            })?;
        Ok(Self { tx, wait })
    }

    fn call(&self, operation: WorkerOperation) -> VelaResult<WorkerReply> {
        call_worker(&self.tx, operation, self.wait)
    }
}

impl Backend for RedisBackend {
    fn ping(&self) -> VelaResult<()> {
        self.call(WorkerOperation::Ping).map(|_| ())
    }

    fn get(&self, collection: Collection, id: &str) -> VelaResult<Option<String>> {
        match self.call(WorkerOperation::Get {
            collection,
            id: id.to_owned(),
        })? {
            WorkerReply::Value(value) => Ok(value),
            _ => Err(VelaError::internal("unexpected Redis reply")),
        }
    }

    fn get_all(&self, collection: Collection) -> VelaResult<Vec<String>> {
        match self.call(WorkerOperation::GetAll { collection })? {
            WorkerReply::Values(values) => Ok(values),
            _ => Err(VelaError::internal("unexpected Redis reply")),
        }
    }

    fn put(&self, collection: Collection, id: &str, value: &str) -> VelaResult<()> {
        self.call(WorkerOperation::Put {
            collection,
            id: id.to_owned(),
            value: value.to_owned(),
        })
        .map(|_| ())
    }

    fn delete(&self, collection: Collection, id: &str) -> VelaResult<()> {
        self.call(WorkerOperation::Delete {
            collection,
            id: id.to_owned(),
        })
        .map(|_| ())
    }
}

async fn execute(
    endpoint: &RedisEndpoint,
    options: &ExternalOptions,
    connection: &mut Option<RedisConnection>,
    operation: &WorkerOperation,
) -> VelaResult<WorkerReply> {
    let hash = |collection: Collection| format!("{}{}", options.key_prefix, collection.name());
    let mut last_error = None;
    for attempt in 0..2 {
        if connection.is_none() {
            match RedisConnection::connect(endpoint, options).await {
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
        let command = match operation {
            WorkerOperation::Ping => vec!["PING".to_owned()],
            WorkerOperation::Get { collection, id } => {
                vec!["HGET".to_owned(), hash(*collection), id.clone()]
            }
            WorkerOperation::GetAll { collection } => {
                vec!["HGETALL".to_owned(), hash(*collection)]
            }
            WorkerOperation::Put {
                collection,
                id,
                value,
            } => vec![
                "HSET".to_owned(),
                hash(*collection),
                id.clone(),
                value.clone(),
            ],
            WorkerOperation::Delete { collection, id } => {
                vec!["HDEL".to_owned(), hash(*collection), id.clone()]
            }
        };
        match client.command(&command).await {
            Ok(reply) => {
                return match operation {
                    WorkerOperation::Ping => match reply {
                        RedisReply::Status(status) if status.eq_ignore_ascii_case("PONG") => {
                            Ok(WorkerReply::Empty)
                        }
                        other => Err(VelaError::unavailable(format!(
                            "unexpected Redis PING reply: {}",
                            other.describe()
                        ))),
                    },
                    WorkerOperation::Get { .. } => match reply {
                        RedisReply::Bulk(value) => Ok(WorkerReply::Value(value)),
                        other => Err(VelaError::unavailable(format!(
                            "unexpected Redis HGET reply: {}",
                            other.describe()
                        ))),
                    },
                    WorkerOperation::GetAll { .. } => match reply {
                        RedisReply::Array(items) => {
                            let mut values = Vec::new();
                            let mut items = items.into_iter();
                            while let Some(_field) = items.next() {
                                let Some(RedisReply::Bulk(Some(value))) = items.next() else {
                                    break;
                                };
                                values.push(value);
                            }
                            Ok(WorkerReply::Values(values))
                        }
                        other => Err(VelaError::unavailable(format!(
                            "unexpected Redis HGETALL reply: {}",
                            other.describe()
                        ))),
                    },
                    WorkerOperation::Put { .. } | WorkerOperation::Delete { .. } => match reply {
                        RedisReply::Integer(_) => Ok(WorkerReply::Empty),
                        other => Err(VelaError::unavailable(format!(
                            "unexpected Redis write reply: {}",
                            other.describe()
                        ))),
                    },
                };
            }
            Err(error) => {
                *connection = None;
                last_error = Some(error);
                if attempt == 1 {
                    break;
                }
            }
        }
    }
    Err(last_error
        .unwrap_or_else(|| external_unavailable("redis", "Redis operation failed without error")))
}

struct RedisConnection {
    reader: BufReader<tokio::io::ReadHalf<BoxIoStream>>,
    writer: tokio::io::WriteHalf<BoxIoStream>,
}

impl RedisConnection {
    async fn connect(endpoint: &RedisEndpoint, options: &ExternalOptions) -> VelaResult<Self> {
        let stream = connect_stream(
            endpoint.tls,
            &endpoint.host,
            endpoint.port,
            options.ca_pem.as_deref(),
            options.connect_timeout,
        )
        .await
        .map_err(|error| external_unavailable("redis", error.message))?;
        let (reader, writer) = tokio::io::split(stream);
        let mut connection = Self {
            reader: BufReader::new(reader),
            writer,
        };
        if let Some(password) = &options.password {
            let reply = match &options.username {
                Some(username) => connection
                    .send(&["AUTH", username, password])
                    .await
                    .map_err(|error| external_unavailable("redis", error.message))?,
                None => connection
                    .send(&["AUTH", password])
                    .await
                    .map_err(|error| external_unavailable("redis", error.message))?,
            };
            if !matches!(&reply, RedisReply::Status(status) if status.eq_ignore_ascii_case("OK")) {
                return Err(external_unavailable(
                    "redis",
                    format!("Redis AUTH rejected: {}", reply.describe()),
                ));
            }
        }
        if endpoint.db != 0 {
            let db = endpoint.db.to_string();
            let reply = connection
                .send(&["SELECT", &db])
                .await
                .map_err(|error| external_unavailable("redis", error.message))?;
            if !matches!(&reply, RedisReply::Status(status) if status.eq_ignore_ascii_case("OK")) {
                return Err(external_unavailable(
                    "redis",
                    format!("Redis SELECT rejected: {}", reply.describe()),
                ));
            }
        }
        Ok(connection)
    }

    async fn send(&mut self, args: &[&str]) -> VelaResult<RedisReply> {
        let owned = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        self.command_owned(&owned).await
    }

    async fn command(&mut self, args: &[String]) -> VelaResult<RedisReply> {
        self.command_owned(args).await
    }

    async fn command_owned(&mut self, args: &[String]) -> VelaResult<RedisReply> {
        let mut payload = Vec::new();
        payload.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
        for arg in args {
            payload.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            payload.extend_from_slice(arg.as_bytes());
            payload.extend_from_slice(b"\r\n");
        }
        tokio::time::timeout(Duration::from_secs(30), async {
            self.writer.write_all(&payload).await.map_err(io_error)?;
            self.writer.flush().await.map_err(io_error)?;
            read_reply(&mut self.reader).await
        })
        .await
        .map_err(|_| VelaError::new(ErrorCode::Timeout, "Redis request timed out"))?
    }
}

fn io_error(error: std::io::Error) -> VelaError {
    VelaError::new(ErrorCode::Unavailable, format!("Redis I/O error: {error}"))
}

#[derive(Debug, Clone)]
enum RedisReply {
    Status(String),
    Integer(i64),
    Bulk(Option<String>),
    Array(Vec<RedisReply>),
}

impl RedisReply {
    fn describe(&self) -> String {
        match self {
            Self::Status(value) => format!("status `{value}`"),
            Self::Integer(value) => format!("integer {value}"),
            Self::Bulk(Some(value)) if value.len() <= 64 => format!("bulk `{value}`"),
            Self::Bulk(Some(value)) => format!("bulk ({} bytes)", value.len()),
            Self::Bulk(None) => "nil".to_owned(),
            Self::Array(items) => format!("array ({} items)", items.len()),
        }
    }
}

async fn read_line(reader: &mut BufReader<tokio::io::ReadHalf<BoxIoStream>>) -> VelaResult<String> {
    let mut buffer = Vec::new();
    let read = reader
        .read_until(b'\n', &mut buffer)
        .await
        .map_err(io_error)?;
    if read == 0 {
        return Err(VelaError::new(
            ErrorCode::Unavailable,
            "Redis connection closed",
        ));
    }
    if buffer.len() > MAX_LINE_BYTES {
        return Err(VelaError::new(
            ErrorCode::Unavailable,
            "Redis line exceeded frame limit",
        ));
    }
    while matches!(buffer.last(), Some(b'\n' | b'\r')) {
        buffer.pop();
    }
    String::from_utf8(buffer)
        .map_err(|_| VelaError::new(ErrorCode::Unavailable, "Redis returned invalid UTF-8"))
}

async fn read_reply(
    reader: &mut BufReader<tokio::io::ReadHalf<BoxIoStream>>,
) -> VelaResult<RedisReply> {
    let line = read_line(reader).await?;
    let (prefix, rest) = line.split_at(line.len().min(1));
    match prefix {
        "+" => Ok(RedisReply::Status(rest.to_owned())),
        "-" => Err(VelaError::new(
            ErrorCode::Unavailable,
            format!("Redis error: {rest}"),
        )),
        ":" => rest
            .parse::<i64>()
            .map(RedisReply::Integer)
            .map_err(|_| VelaError::new(ErrorCode::Unavailable, "invalid Redis integer reply")),
        "$" => read_bulk(reader, rest).await.map(RedisReply::Bulk),
        "*" => {
            let count = rest.parse::<i64>().map_err(|_| {
                VelaError::new(ErrorCode::Unavailable, "invalid Redis array length")
            })?;
            if count < 0 {
                return Ok(RedisReply::Array(Vec::new()));
            }
            let count = usize::try_from(count).map_err(|_| {
                VelaError::new(ErrorCode::Unavailable, "Redis array length overflow")
            })?;
            if count > MAX_ARRAY_ITEMS {
                return Err(VelaError::new(
                    ErrorCode::Unavailable,
                    "Redis array reply exceeded limit",
                ));
            }
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                let line = read_line(reader).await?;
                let (prefix, rest) = line.split_at(line.len().min(1));
                let item = match prefix {
                    "$" => RedisReply::Bulk(read_bulk(reader, rest).await?),
                    ":" => RedisReply::Integer(rest.parse::<i64>().map_err(|_| {
                        VelaError::new(ErrorCode::Unavailable, "invalid Redis integer reply")
                    })?),
                    "+" => RedisReply::Status(rest.to_owned()),
                    "-" => {
                        return Err(VelaError::new(
                            ErrorCode::Unavailable,
                            format!("Redis error: {rest}"),
                        ));
                    }
                    _ => {
                        return Err(VelaError::new(
                            ErrorCode::Unavailable,
                            "unsupported nested Redis reply",
                        ));
                    }
                };
                items.push(item);
            }
            Ok(RedisReply::Array(items))
        }
        _ => Err(VelaError::new(
            ErrorCode::Unavailable,
            "unknown Redis reply prefix",
        )),
    }
}

async fn read_bulk(
    reader: &mut BufReader<tokio::io::ReadHalf<BoxIoStream>>,
    length: &str,
) -> VelaResult<Option<String>> {
    let length = length
        .parse::<i64>()
        .map_err(|_| VelaError::new(ErrorCode::Unavailable, "invalid Redis bulk length"))?;
    if length < 0 {
        return Ok(None);
    }
    let length = usize::try_from(length)
        .map_err(|_| VelaError::new(ErrorCode::Unavailable, "Redis bulk length overflow"))?;
    if length > 16 * 1024 * 1024 {
        return Err(VelaError::new(
            ErrorCode::Unavailable,
            "Redis bulk reply exceeded limit",
        ));
    }
    let mut data = vec![0_u8; length + 2];
    reader.read_exact(&mut data).await.map_err(io_error)?;
    data.truncate(length);
    String::from_utf8(data)
        .map(Some)
        .map_err(|_| VelaError::new(ErrorCode::Unavailable, "Redis returned invalid UTF-8"))
}

/// In-memory RESP2 server used by unit tests; it implements the subset of
/// commands used by [`RedisBackend`] and records AUTH credentials so tests
/// can assert password handling without a real Redis instance.
#[cfg(test)]
pub(crate) mod fake {
    use std::sync::Arc;

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    #[derive(Default)]
    pub(crate) struct FakeRedisState {
        pub hashes: std::collections::HashMap<String, std::collections::HashMap<String, String>>,
        pub auth_commands: Vec<Vec<String>>,
        pub fail_after: Option<usize>,
        pub commands: usize,
    }

    pub(crate) struct FakeRedis {
        pub address: std::net::SocketAddr,
        pub state: Arc<Mutex<FakeRedisState>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeRedis {
        pub(crate) async fn start() -> Self {
            Self::start_with(Arc::new(Mutex::new(FakeRedisState::default()))).await
        }

        pub(crate) async fn start_with(state: Arc<Mutex<FakeRedisState>>) -> Self {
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
                            let Some(args) = read_command(&mut reader).await else {
                                break;
                            };
                            let response = {
                                let mut guard = state.lock().await;
                                guard.commands += 1;
                                if guard.fail_after.is_some_and(|limit| guard.commands > limit) {
                                    drop(guard);
                                    break;
                                }
                                handle(&mut guard, &args)
                            };
                            if writer.write_all(&response).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });
            Self {
                address,
                state,
                task,
            }
        }
    }

    impl Drop for FakeRedis {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn handle(state: &mut FakeRedisState, args: &[String]) -> Vec<u8> {
        let Some(command) = args.first().map(|value| value.to_ascii_uppercase()) else {
            return b"-ERR empty command\r\n".to_vec();
        };
        match command.as_str() {
            "PING" => b"+PONG\r\n".to_vec(),
            "AUTH" | "SELECT" => {
                state.auth_commands.push(args.to_vec());
                b"+OK\r\n".to_vec()
            }
            "HGET" => {
                let value = state
                    .hashes
                    .get(&args[1])
                    .and_then(|hash| hash.get(&args[2]));
                match value {
                    Some(value) => bulk(Some(value)),
                    None => b"$-1\r\n".to_vec(),
                }
            }
            "HSET" => {
                state
                    .hashes
                    .entry(args[1].clone())
                    .or_default()
                    .insert(args[2].clone(), args[3].clone());
                b":1\r\n".to_vec()
            }
            "HDEL" => {
                let removed = state
                    .hashes
                    .get_mut(&args[1])
                    .and_then(|hash| hash.remove(&args[2]))
                    .is_some();
                format!(":{}\r\n", i64::from(removed)).into_bytes()
            }
            "HGETALL" => {
                let hash = state.hashes.get(&args[1]);
                let count = hash.map(|hash| hash.len() * 2).unwrap_or(0);
                let mut output = format!("*{count}\r\n").into_bytes();
                if let Some(hash) = hash {
                    for (field, value) in hash {
                        output.extend_from_slice(&bulk(Some(field)));
                        output.extend_from_slice(&bulk(Some(value)));
                    }
                }
                output
            }
            _ => b"-ERR unknown command\r\n".to_vec(),
        }
    }

    fn bulk(value: Option<&str>) -> Vec<u8> {
        match value {
            Some(value) => {
                let mut output = format!("${}\r\n", value.len()).into_bytes();
                output.extend_from_slice(value.as_bytes());
                output.extend_from_slice(b"\r\n");
                output
            }
            None => b"$-1\r\n".to_vec(),
        }
    }

    async fn read_command(
        reader: &mut BufReader<tokio::io::ReadHalf<tokio::net::TcpStream>>,
    ) -> Option<Vec<String>> {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line).await.ok()? == 0 {
            return None;
        }
        let count = std::str::from_utf8(&line)
            .ok()?
            .trim()
            .strip_prefix('*')?
            .parse::<usize>()
            .ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            line.clear();
            reader.read_until(b'\n', &mut line).await.ok()?;
            let length = std::str::from_utf8(&line)
                .ok()?
                .trim()
                .strip_prefix('$')?
                .parse::<usize>()
                .ok()?;
            let mut data = vec![0_u8; length + 2];
            reader.read_exact(&mut data).await.ok()?;
            data.truncate(length);
            args.push(String::from_utf8(data).ok()?);
        }
        Some(args)
    }
}
