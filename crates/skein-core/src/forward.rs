use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use skein_types::{ErrorCode, ForwardProtocol, ForwardStats, SkeinError, SkeinResult};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

#[derive(Debug, Clone)]
pub struct ForwardRuntimeConfig {
    pub protocol: ForwardProtocol,
    pub bind_address: String,
    pub local_port: u16,
    pub target_address: String,
    pub target_port: u16,
    pub max_connections: u32,
    pub idle_timeout_ms: u64,
    pub connect_timeout_ms: u64,
}

impl ForwardRuntimeConfig {
    fn bind_socket_addr(&self) -> SkeinResult<SocketAddr> {
        let ip: IpAddr = self.bind_address.parse().map_err(|_| {
            SkeinError::validation(format!("invalid bind_address `{}`", self.bind_address))
        })?;
        Ok(SocketAddr::new(ip, self.local_port))
    }

    fn target_socket_addr(&self) -> SkeinResult<SocketAddr> {
        let ip: IpAddr = self.target_address.parse().map_err(|_| {
            SkeinError::validation(format!("invalid target address `{}`", self.target_address))
        })?;
        Ok(SocketAddr::new(ip, self.target_port))
    }
}

#[derive(Debug, Default)]
struct ForwardCounters {
    connections_active: AtomicU32,
    connections_total: AtomicU64,
    connections_rejected: AtomicU64,
    bytes_sent: AtomicU64,
    bytes_received: AtomicU64,
    datagrams_sent: AtomicU64,
    datagrams_received: AtomicU64,
    last_connect_latency_us: AtomicU64,
    has_connect_latency: AtomicBool,
    last_error: StdMutex<Option<String>>,
}

impl ForwardCounters {
    fn snapshot(&self) -> ForwardStats {
        let last_error = self.last_error.lock().ok().and_then(|guard| guard.clone());
        let latency = self
            .has_connect_latency
            .load(Ordering::Relaxed)
            .then(|| self.last_connect_latency_us.load(Ordering::Relaxed) as f64 / 1_000.0);
        ForwardStats {
            connections_active: self.connections_active.load(Ordering::Relaxed),
            connections_total: self.connections_total.load(Ordering::Relaxed),
            connections_rejected: self.connections_rejected.load(Ordering::Relaxed),
            bytes_sent: self.bytes_sent.load(Ordering::Relaxed),
            bytes_received: self.bytes_received.load(Ordering::Relaxed),
            datagrams_sent: self.datagrams_sent.load(Ordering::Relaxed),
            datagrams_received: self.datagrams_received.load(Ordering::Relaxed),
            last_connect_latency_ms: latency,
            last_error,
            updated_at: Utc::now(),
        }
    }

    fn record_error(&self, message: String) {
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = Some(message);
        }
    }

    fn clear_error(&self) {
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = None;
        }
    }
}

struct ActiveGuard(Arc<ForwardCounters>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.connections_active.fetch_sub(1, Ordering::Relaxed);
    }
}

fn acquire_connection(
    counters: &Arc<ForwardCounters>,
    max_connections: u32,
) -> Option<ActiveGuard> {
    loop {
        let current = counters.connections_active.load(Ordering::Relaxed);
        if current >= max_connections {
            counters
                .connections_rejected
                .fetch_add(1, Ordering::Relaxed);
            return None;
        }
        if counters
            .connections_active
            .compare_exchange_weak(current, current + 1, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            counters.connections_total.fetch_add(1, Ordering::Relaxed);
            return Some(ActiveGuard(Arc::clone(counters)));
        }
    }
}

pub struct RunningForward {
    pub local_addr: SocketAddr,
    pub protocol: ForwardProtocol,
    counters: Arc<ForwardCounters>,
    stop_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl RunningForward {
    pub fn stats(&self) -> ForwardStats {
        self.counters.snapshot()
    }

    pub async fn stop(mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(mut task) = self.task.take()
            && timeout(Duration::from_secs(2), &mut task).await.is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for RunningForward {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

pub fn check_local_port_available(
    protocol: ForwardProtocol,
    bind_address: &str,
    local_port: u16,
) -> SkeinResult<()> {
    let ip: IpAddr = bind_address
        .parse()
        .map_err(|_| SkeinError::validation(format!("invalid bind_address `{bind_address}`")))?;
    let address = SocketAddr::new(ip, local_port);
    let result = match protocol {
        ForwardProtocol::Tcp => std::net::TcpListener::bind(address).map(|_| ()),
        ForwardProtocol::Udp => std::net::UdpSocket::bind(address).map(|_| ()),
    };
    result.map_err(|error| bind_error(protocol, address, error))
}

pub async fn start_forward(config: ForwardRuntimeConfig) -> SkeinResult<RunningForward> {
    let bind_addr = config.bind_socket_addr()?;
    let target_addr = config.target_socket_addr()?;
    if config.max_connections == 0 {
        return Err(SkeinError::validation(
            "max_connections must be greater than zero",
        ));
    }
    if config.idle_timeout_ms == 0 {
        return Err(SkeinError::validation(
            "idle_timeout_ms must be greater than zero",
        ));
    }
    let counters = Arc::new(ForwardCounters::default());
    let (stop_tx, stop_rx) = watch::channel(false);
    let task = match config.protocol {
        ForwardProtocol::Tcp => {
            let listener = TcpListener::bind(bind_addr)
                .await
                .map_err(|error| bind_error(config.protocol, bind_addr, error))?;
            let local_addr = listener.local_addr().unwrap_or(bind_addr);
            let task_counters = Arc::clone(&counters);
            let task_config = config.clone();
            let task = tokio::spawn(async move {
                run_tcp_listener(listener, target_addr, task_config, task_counters, stop_rx).await;
            });
            return Ok(RunningForward {
                local_addr,
                protocol: config.protocol,
                counters,
                stop_tx,
                task: Some(task),
            });
        }
        ForwardProtocol::Udp => {
            let socket = UdpSocket::bind(bind_addr)
                .await
                .map_err(|error| bind_error(config.protocol, bind_addr, error))?;
            let local_addr = socket.local_addr().unwrap_or(bind_addr);
            let task_counters = Arc::clone(&counters);
            let task_config = config.clone();
            let task = tokio::spawn(async move {
                run_udp_listener(socket, target_addr, task_config, task_counters, stop_rx).await;
            });
            RunningForward {
                local_addr,
                protocol: config.protocol,
                counters,
                stop_tx,
                task: Some(task),
            }
        }
    };
    Ok(task)
}

fn bind_error(protocol: ForwardProtocol, address: SocketAddr, error: std::io::Error) -> SkeinError {
    let details = serde_json::json!({
        "reason": "local_port_in_use",
        "protocol": protocol.as_str(),
        "bind_address": address.ip().to_string(),
        "local_port": address.port(),
    });
    match error.kind() {
        std::io::ErrorKind::AddrInUse => SkeinError::conflict(format!(
            "{} local port {} is already in use on {}",
            protocol.as_str(),
            address.port(),
            address.ip()
        ))
        .with_details(details),
        std::io::ErrorKind::PermissionDenied => SkeinError::new(
            ErrorCode::PermissionDenied,
            format!(
                "permission denied binding {} local port {} on {}",
                protocol.as_str(),
                address.port(),
                address.ip()
            ),
        )
        .with_details(serde_json::json!({
            "reason": "bind_permission_denied",
            "protocol": protocol.as_str(),
            "bind_address": address.ip().to_string(),
            "local_port": address.port(),
        })),
        _ => SkeinError::unavailable(format!(
            "cannot bind {} local port {} on {}: {error}",
            protocol.as_str(),
            address.port(),
            address.ip()
        ))
        .with_details(details),
    }
}

async fn run_tcp_listener(
    listener: TcpListener,
    target: SocketAddr,
    config: ForwardRuntimeConfig,
    counters: Arc<ForwardCounters>,
    mut stop_rx: watch::Receiver<bool>,
) {
    loop {
        let accepted = tokio::select! {
            _ = stop_rx.changed() => break,
            result = listener.accept() => result,
        };
        let (client, _) = match accepted {
            Ok(value) => value,
            Err(error) => {
                if *stop_rx.borrow() {
                    break;
                }
                counters.record_error(format!("accept failed: {error}"));
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Some(guard) = acquire_connection(&counters, config.max_connections) else {
            drop(client);
            continue;
        };
        let connection_counters = Arc::clone(&counters);
        let connection_config = config.clone();
        let connection_stop = stop_rx.clone();
        tokio::spawn(async move {
            let _guard = guard;
            handle_tcp_connection(
                client,
                target,
                connection_config,
                connection_counters,
                connection_stop,
            )
            .await;
        });
    }
}

async fn handle_tcp_connection(
    client: TcpStream,
    target: SocketAddr,
    config: ForwardRuntimeConfig,
    counters: Arc<ForwardCounters>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let _ = client.set_nodelay(true);
    let connect_timeout = Duration::from_millis(config.connect_timeout_ms.max(1));
    let started = Instant::now();
    let backend = tokio::select! {
        _ = stop_rx.changed() => return,
        result = timeout(connect_timeout, TcpStream::connect(target)) => result,
    };
    let backend = match backend {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            counters.record_error(format!("connect to {target} failed: {error}"));
            return;
        }
        Err(_) => {
            counters.record_error(format!("connect to {target} timed out"));
            return;
        }
    };
    let _ = backend.set_nodelay(true);
    counters.last_connect_latency_us.store(
        started.elapsed().as_micros().min(u64::MAX as u128) as u64,
        Ordering::Relaxed,
    );
    counters.has_connect_latency.store(true, Ordering::Relaxed);
    counters.clear_error();

    let idle_timeout = Duration::from_millis(config.idle_timeout_ms);
    let activity = Arc::new(StdMutex::new(Instant::now()));
    let (mut client_read, mut client_write) = client.into_split();
    let (mut backend_read, mut backend_write) = backend.into_split();
    let client_to_backend = pump_stream(
        &mut client_read,
        &mut backend_write,
        &counters.bytes_sent,
        &activity,
        idle_timeout,
        stop_rx.clone(),
    );
    let backend_to_client = pump_stream(
        &mut backend_read,
        &mut client_write,
        &counters.bytes_received,
        &activity,
        idle_timeout,
        stop_rx.clone(),
    );
    let _ = stop_rx;
    tokio::join!(client_to_backend, backend_to_client);
}

async fn pump_stream<R, W>(
    reader: &mut R,
    writer: &mut W,
    counter: &AtomicU64,
    activity: &StdMutex<Instant>,
    idle_timeout: Duration,
    mut stop_rx: watch::Receiver<bool>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = vec![0_u8; 16 * 1024];
    let poll_interval = idle_timeout
        .min(Duration::from_secs(1))
        .max(Duration::from_millis(50));
    loop {
        if *stop_rx.borrow() {
            break;
        }
        let read = tokio::select! {
            _ = stop_rx.changed() => break,
            result = timeout(poll_interval, reader.read(&mut buffer)) => result,
        };
        match read {
            Ok(Ok(0)) => break,
            Ok(Ok(count)) => {
                if let Ok(mut guard) = activity.lock() {
                    *guard = Instant::now();
                }
                if writer.write_all(&buffer[..count]).await.is_err() {
                    break;
                }
                counter.fetch_add(count as u64, Ordering::Relaxed);
            }
            Ok(Err(_)) => break,
            Err(_) => {
                let idle = activity
                    .lock()
                    .map(|guard| guard.elapsed() >= idle_timeout)
                    .unwrap_or(true);
                if idle {
                    break;
                }
            }
        }
    }
    let _ = writer.shutdown().await;
}

struct UdpClientEntry {
    outbound: Arc<UdpSocket>,
    last_active: Instant,
    responder: JoinHandle<()>,
}

enum UdpEvent {
    Response(Vec<u8>, SocketAddr),
}

async fn run_udp_listener(
    socket: UdpSocket,
    target: SocketAddr,
    config: ForwardRuntimeConfig,
    counters: Arc<ForwardCounters>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let socket = Arc::new(socket);
    let (event_tx, mut event_rx) = mpsc::channel::<UdpEvent>(512);
    let mut clients: HashMap<SocketAddr, UdpClientEntry> = HashMap::new();
    let idle_timeout = Duration::from_millis(config.idle_timeout_ms);
    let mut buffer = vec![0_u8; 65_535];
    let mut reaper = tokio::time::interval(Duration::from_millis(500));

    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            received = socket.recv_from(&mut buffer) => {
                let Ok((count, client_addr)) = received else {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                };
                if !clients.contains_key(&client_addr) {
                    if clients.len() >= config.max_connections as usize {
                        counters.connections_rejected.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    let outbound = match UdpSocket::bind("0.0.0.0:0").await {
                        Ok(outbound) => Arc::new(outbound),
                        Err(error) => {
                            counters.record_error(format!("bind UDP outbound socket failed: {error}"));
                            continue;
                        }
                    };
                    if let Err(error) = outbound.connect(target).await {
                        counters.record_error(format!("connect UDP target {target} failed: {error}"));
                        continue;
                    }
                    let response_socket = Arc::clone(&outbound);
                    let response_tx = event_tx.clone();
                    let mut response_stop = stop_rx.clone();
                    let responder = tokio::spawn(async move {
                        let mut response = vec![0_u8; 65_535];
                        loop {
                            let read = tokio::select! {
                                _ = response_stop.changed() => break,
                                result = response_socket.recv(&mut response) => result,
                            };
                            match read {
                                Ok(count) if count > 0 => {
                                    if response_tx
                                        .send(UdpEvent::Response(response[..count].to_vec(), client_addr))
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Ok(_) => {}
                                Err(_) => break,
                            }
                        }
                    });
                    counters.connections_active.fetch_add(1, Ordering::Relaxed);
                    counters.connections_total.fetch_add(1, Ordering::Relaxed);
                    clients.insert(
                        client_addr,
                        UdpClientEntry {
                            outbound,
                            last_active: Instant::now(),
                            responder,
                        },
                    );
                }
                let Some(entry) = clients.get_mut(&client_addr) else {
                    continue;
                };
                entry.last_active = Instant::now();
                match entry.outbound.send(&buffer[..count]).await {
                    Ok(sent) => {
                        counters.bytes_sent.fetch_add(sent as u64, Ordering::Relaxed);
                        counters.datagrams_sent.fetch_add(1, Ordering::Relaxed);
                        counters.clear_error();
                    }
                    Err(error) => {
                        counters.record_error(format!("UDP send to {target} failed: {error}"));
                    }
                }
            }
            event = event_rx.recv() => {
                let Some(UdpEvent::Response(payload, client_addr)) = event else {
                    continue;
                };
                let Some(entry) = clients.get_mut(&client_addr) else {
                    continue;
                };
                match socket.send_to(&payload, client_addr).await {
                    Ok(sent) => {
                        entry.last_active = Instant::now();
                        counters.bytes_received.fetch_add(sent as u64, Ordering::Relaxed);
                        counters.datagrams_received.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) => {
                        counters.record_error(format!("UDP reply to {client_addr} failed: {error}"));
                    }
                }
            }
            _ = reaper.tick() => {
                let expired: Vec<SocketAddr> = clients
                    .iter()
                    .filter(|(_, entry)| entry.last_active.elapsed() >= idle_timeout)
                    .map(|(address, _)| *address)
                    .collect();
                for address in expired {
                    if let Some(entry) = clients.remove(&address) {
                        entry.responder.abort();
                        counters.connections_active.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    for (_, entry) in clients {
        entry.responder.abort();
    }
    counters.connections_active.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn tcp_echo_server() -> (SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buffer = vec![0_u8; 4096];
                    while let Ok(count) = stream.read(&mut buffer).await {
                        if count == 0 {
                            break;
                        }
                        if stream.write_all(&buffer[..count]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (address, task)
    }

    fn free_tcp_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    #[tokio::test]
    async fn tcp_forward_round_trip_and_conflict() {
        let (target, target_task) = tcp_echo_server().await;
        let local_port = free_tcp_port();
        check_local_port_available(ForwardProtocol::Tcp, "127.0.0.1", local_port).unwrap();
        let running = start_forward(ForwardRuntimeConfig {
            protocol: ForwardProtocol::Tcp,
            bind_address: "127.0.0.1".to_owned(),
            local_port,
            target_address: target.ip().to_string(),
            target_port: target.port(),
            max_connections: 4,
            idle_timeout_ms: 5_000,
            connect_timeout_ms: 2_000,
        })
        .await
        .unwrap();
        let conflict =
            check_local_port_available(ForwardProtocol::Tcp, "127.0.0.1", local_port).unwrap_err();
        assert_eq!(conflict.code, ErrorCode::Conflict);

        let mut client = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
        let payload = b"skein-forward-tcp";
        client.write_all(payload).await.unwrap();
        let mut response = vec![0_u8; payload.len()];
        client.read_exact(&mut response).await.unwrap();
        assert_eq!(&response, payload);
        let stats = running.stats();
        assert!(stats.connections_total >= 1);
        assert!(stats.bytes_sent >= 16);
        assert!(stats.bytes_received >= 16);
        assert!(stats.last_connect_latency_ms.is_some());

        running.stop().await;
        check_local_port_available(ForwardProtocol::Tcp, "127.0.0.1", local_port).unwrap();
        target_task.abort();
    }

    #[tokio::test]
    async fn udp_forward_round_trip_and_idle_cleanup() {
        let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let echo_task = tokio::spawn(async move {
            let mut buffer = vec![0_u8; 4096];
            while let Ok((count, from)) = target.recv_from(&mut buffer).await {
                let _ = target.send_to(&buffer[..count], from).await;
            }
        });
        let local_port = {
            let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.local_addr().unwrap().port()
        };
        let running = start_forward(ForwardRuntimeConfig {
            protocol: ForwardProtocol::Udp,
            bind_address: "127.0.0.1".to_owned(),
            local_port,
            target_address: target_addr.ip().to_string(),
            target_port: target_addr.port(),
            max_connections: 2,
            idle_timeout_ms: 1_000,
            connect_timeout_ms: 2_000,
        })
        .await
        .unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client.connect(("127.0.0.1", local_port)).await.unwrap();
        client.send(b"skein-forward-udp").await.unwrap();
        let mut response = vec![0_u8; 32];
        let count = timeout(Duration::from_secs(2), client.recv(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&response[..count], b"skein-forward-udp");
        let stats = running.stats();
        assert_eq!(stats.connections_active, 1);
        assert!(stats.datagrams_sent >= 1);
        assert!(stats.datagrams_received >= 1);

        tokio::time::sleep(Duration::from_millis(1_300)).await;
        assert_eq!(running.stats().connections_active, 0);
        running.stop().await;
        echo_task.abort();
    }
}
