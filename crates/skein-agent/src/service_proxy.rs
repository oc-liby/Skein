//! Target-node loopback service proxy.
//!
//! Each explicitly configured entry binds `virtual_ip:virtual_port` and
//! forwards to `127.0.0.1:loopback_port`. Traffic still enters through the
//! existing virtual interface and peer data path, so no extra adapter, route,
//! hole-punching, or relay is created.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::json;
use skein_types::{
    ErrorCode, ForwardProtocol, LoopbackProxyEvent, LoopbackProxyState, LoopbackProxyStatus,
    LoopbackServiceProxy, NetworkId, NodeId, SkeinError, SkeinResult,
    version::MAX_LOOPBACK_PROXY_CONNECTIONS,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::runtime::NodeEvent;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const UDP_SESSION_IDLE: Duration = Duration::from_secs(60);
const UDP_CLEANUP_INTERVAL: Duration = Duration::from_secs(10);
const COPY_BUFFER_BYTES: usize = 16 * 1024;
const EVENT_COALESCE_WINDOW: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoalesceAction {
    EmitNow,
    ScheduleFlush,
    Coalesced,
    ForceEmit,
}

#[derive(Debug, Default)]
struct EventCoalescer {
    last_emit: Option<Instant>,
    pending: bool,
    flush_scheduled: bool,
}

impl EventCoalescer {
    fn request(&mut self, now: Instant, interval: Duration) -> CoalesceAction {
        if self
            .last_emit
            .is_none_or(|last| now.saturating_duration_since(last) >= interval)
        {
            self.last_emit = Some(now);
            self.pending = false;
            CoalesceAction::EmitNow
        } else {
            self.pending = true;
            if self.flush_scheduled {
                CoalesceAction::Coalesced
            } else {
                self.flush_scheduled = true;
                CoalesceAction::ScheduleFlush
            }
        }
    }

    fn force(&mut self, now: Instant) -> CoalesceAction {
        self.last_emit = Some(now);
        self.pending = false;
        CoalesceAction::ForceEmit
    }

    fn begin_flush(&mut self) -> bool {
        self.flush_scheduled = false;
        let due = self.pending;
        self.pending = false;
        due
    }

    fn finish_flush(&mut self, now: Instant) {
        self.last_emit = Some(now);
    }
}

#[derive(Default)]
struct ProxyCounters {
    connections_active: AtomicU32,
    connections_total: AtomicU64,
    connections_rejected: AtomicU64,
    bytes_sent: AtomicU64,
    bytes_received: AtomicU64,
    datagrams_sent: AtomicU64,
    datagrams_received: AtomicU64,
}

struct ProxyRuntime {
    network_id: NetworkId,
    node_id: NodeId,
    protocol: ForwardProtocol,
    bind_address: String,
    virtual_port: u16,
    loopback_port: u16,
    state: Mutex<LoopbackProxyState>,
    last_error: Mutex<Option<SkeinError>>,
    last_error_log: Mutex<Option<Instant>>,
    events: Option<mpsc::UnboundedSender<NodeEvent>>,
    event_coalescer: Mutex<EventCoalescer>,
    counters: ProxyCounters,
}

impl ProxyRuntime {
    fn status(&self) -> LoopbackProxyStatus {
        LoopbackProxyStatus {
            network_id: self.network_id.clone(),
            node_id: self.node_id.clone(),
            protocol: self.protocol,
            bind_address: self.bind_address.clone(),
            virtual_port: self.virtual_port,
            loopback_port: self.loopback_port,
            state: self
                .state
                .lock()
                .map(|guard| *guard)
                .unwrap_or(LoopbackProxyState::Failed),
            connections_active: self.counters.connections_active.load(Ordering::Relaxed),
            connections_total: self.counters.connections_total.load(Ordering::Relaxed),
            connections_rejected: self.counters.connections_rejected.load(Ordering::Relaxed),
            bytes_sent: self.counters.bytes_sent.load(Ordering::Relaxed),
            bytes_received: self.counters.bytes_received.load(Ordering::Relaxed),
            datagrams_sent: self.counters.datagrams_sent.load(Ordering::Relaxed),
            datagrams_received: self.counters.datagrams_received.load(Ordering::Relaxed),
            last_error: self.last_error.lock().ok().and_then(|guard| guard.clone()),
            updated_at: Utc::now(),
        }
    }

    fn record_error(self: &Arc<Self>, message: impl Into<String>) {
        let message = message.into();
        let previous = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *guard == LoopbackProxyState::Stopped {
                return;
            }
            let previous = *guard;
            *guard = LoopbackProxyState::Failed;
            previous
        };
        let error = SkeinError::new(ErrorCode::Unavailable, message);
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = Some(error.clone());
        }
        let should_log = {
            let mut guard = self
                .last_error_log
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now = Instant::now();
            let due = previous != LoopbackProxyState::Failed
                || guard.is_none_or(|last| {
                    now.saturating_duration_since(last) >= Duration::from_secs(5)
                });
            if due {
                *guard = Some(now);
            }
            due
        };
        if should_log {
            tracing::warn!(
                protocol = self.protocol.as_str(),
                bind = %self.bind_address,
                loopback_port = self.loopback_port,
                error = %error.message,
                "loopback service proxy failed"
            );
        }
        self.publish_snapshot(false);
    }

    fn mark_listening(self: &Arc<Self>) {
        let recovered = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(
                *guard,
                LoopbackProxyState::Listening | LoopbackProxyState::Stopped
            ) {
                return;
            }
            *guard = LoopbackProxyState::Listening;
            true
        };
        if recovered {
            tracing::info!(
                protocol = self.protocol.as_str(),
                bind = %self.bind_address,
                loopback_port = self.loopback_port,
                "loopback service proxy recovered"
            );
            self.publish_snapshot(false);
        }
    }

    fn mark_stopped(self: &Arc<Self>) {
        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = LoopbackProxyState::Stopped;
        }
        tracing::info!(
            protocol = self.protocol.as_str(),
            bind = %self.bind_address,
            "loopback service proxy stopped"
        );
        self.publish_snapshot(true);
    }

    fn publish_snapshot(self: &Arc<Self>, force: bool) {
        let Some(events) = self.events.clone() else {
            return;
        };
        let now = Instant::now();
        let action = {
            let mut gate = self
                .event_coalescer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if force {
                gate.force(now)
            } else {
                gate.request(now, EVENT_COALESCE_WINDOW)
            }
        };
        match action {
            CoalesceAction::EmitNow | CoalesceAction::ForceEmit => {
                let _ = events.send(NodeEvent::ServiceProxy(self.event()));
            }
            CoalesceAction::ScheduleFlush => {
                let runtime = Arc::clone(self);
                tokio::spawn(async move {
                    tokio::time::sleep(EVENT_COALESCE_WINDOW).await;
                    runtime.flush_pending_event();
                });
            }
            CoalesceAction::Coalesced => {}
        }
    }

    fn flush_pending_event(self: &Arc<Self>) {
        let due = {
            let mut gate = self
                .event_coalescer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let due = gate.begin_flush();
            if due {
                gate.finish_flush(Instant::now());
            }
            due
        };
        if due && let Some(events) = &self.events {
            let _ = events.send(NodeEvent::ServiceProxy(self.event()));
        }
    }

    fn event(&self) -> LoopbackProxyEvent {
        let status = self.status();
        LoopbackProxyEvent {
            network_id: status.network_id.clone(),
            node_id: status.node_id.clone(),
            status,
            occurred_at: Utc::now(),
        }
    }
}

struct UdpSession {
    outbound: Arc<UdpSocket>,
    last_activity: u64,
    task: tokio::task::JoinHandle<()>,
}

pub struct RunningServiceProxies {
    runtimes: Vec<Arc<ProxyRuntime>>,
    stop_tx: watch::Sender<bool>,
    tasks: JoinSet<()>,
}

impl RunningServiceProxies {
    pub async fn start(
        network_id: NetworkId,
        node_id: NodeId,
        virtual_ip: Ipv4Addr,
        proxies: &[LoopbackServiceProxy],
        events: Option<mpsc::UnboundedSender<NodeEvent>>,
    ) -> SkeinResult<Self> {
        enum Bound {
            Tcp(LoopbackServiceProxy, TcpListener, SocketAddr),
            Udp(LoopbackServiceProxy, Arc<UdpSocket>, SocketAddr),
        }

        let mut bound = Vec::new();
        for proxy in proxies.iter().filter(|proxy| proxy.enabled) {
            proxy.validate()?;
            let address = SocketAddr::new(IpAddr::V4(virtual_ip), proxy.virtual_port);
            match proxy.protocol {
                ForwardProtocol::Tcp => match TcpListener::bind(address).await {
                    Ok(listener) => {
                        let local = listener.local_addr().map_err(|error| {
                            SkeinError::internal(format!(
                                "read service proxy TCP bind address: {error}"
                            ))
                        })?;
                        bound.push(Bound::Tcp(proxy.clone(), listener, local));
                    }
                    Err(error) => return Err(bind_error(proxy, address, error)),
                },
                ForwardProtocol::Udp => match UdpSocket::bind(address).await {
                    Ok(socket) => {
                        let local = socket.local_addr().map_err(|error| {
                            SkeinError::internal(format!(
                                "read service proxy UDP bind address: {error}"
                            ))
                        })?;
                        bound.push(Bound::Udp(proxy.clone(), Arc::new(socket), local));
                    }
                    Err(error) => return Err(bind_error(proxy, address, error)),
                },
            }
        }

        let (stop_tx, stop_rx) = watch::channel(false);
        let mut runtimes = Vec::with_capacity(bound.len());
        let mut tasks = JoinSet::new();
        for entry in bound {
            let (proxy, protocol, bind_address, tcp_listener, udp_socket) = match entry {
                Bound::Tcp(proxy, listener, address) => {
                    (proxy, ForwardProtocol::Tcp, address, Some(listener), None)
                }
                Bound::Udp(proxy, socket, address) => {
                    (proxy, ForwardProtocol::Udp, address, None, Some(socket))
                }
            };
            let runtime = Arc::new(ProxyRuntime {
                network_id: network_id.clone(),
                node_id: node_id.clone(),
                protocol,
                bind_address: bind_address.to_string(),
                virtual_port: proxy.virtual_port,
                loopback_port: proxy.loopback_port,
                state: Mutex::new(LoopbackProxyState::Listening),
                last_error: Mutex::new(None),
                last_error_log: Mutex::new(None),
                events: events.clone(),
                event_coalescer: Mutex::new(EventCoalescer::default()),
                counters: ProxyCounters::default(),
            });
            runtimes.push(Arc::clone(&runtime));
            tracing::info!(
                protocol = runtime.protocol.as_str(),
                bind = %runtime.bind_address,
                loopback_port = runtime.loopback_port,
                "loopback service proxy listening"
            );
            runtime.publish_snapshot(true);
            if let Some(listener) = tcp_listener {
                let stop = stop_rx.clone();
                tasks.spawn(async move {
                    run_tcp_listener(listener, runtime, stop).await;
                });
            } else if let Some(socket) = udp_socket {
                let stop = stop_rx.clone();
                tasks.spawn(async move {
                    run_udp_listener(socket, runtime, stop).await;
                });
            }
        }
        Ok(Self {
            runtimes,
            stop_tx,
            tasks,
        })
    }

    pub fn statuses(&self) -> Vec<LoopbackProxyStatus> {
        self.runtimes
            .iter()
            .map(|runtime| runtime.status())
            .collect()
    }

    pub async fn shutdown(mut self) {
        let _ = self.stop_tx.send(true);
        let join_all = async {
            while let Some(result) = self.tasks.join_next().await {
                if let Err(error) = result
                    && !error.is_cancelled()
                {
                    tracing::debug!(%error, "service proxy task ended with error");
                }
            }
        };
        if tokio::time::timeout(Duration::from_secs(5), join_all)
            .await
            .is_err()
        {
            self.tasks.abort_all();
        }
        for runtime in &self.runtimes {
            runtime.mark_stopped();
        }
    }
}

impl Drop for RunningServiceProxies {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        self.tasks.abort_all();
    }
}

fn bind_error(
    proxy: &LoopbackServiceProxy,
    address: SocketAddr,
    error: std::io::Error,
) -> SkeinError {
    SkeinError::new(
        ErrorCode::Unavailable,
        format!(
            "cannot bind loopback service proxy {} on {address}: {error}",
            proxy.protocol.as_str()
        ),
    )
    .with_details(json!({
        "reason": "service_proxy_bind_failed",
        "protocol": proxy.protocol.as_str(),
        "virtual_port": proxy.virtual_port,
        "loopback_port": proxy.loopback_port,
        "bind_address": address.to_string(),
    }))
}

async fn run_tcp_listener(
    listener: TcpListener,
    runtime: Arc<ProxyRuntime>,
    mut stop_rx: watch::Receiver<bool>,
) {
    loop {
        let accepted = tokio::select! {
            _ = stop_rx.changed() => break,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, _peer)) => {
                let active = runtime
                    .counters
                    .connections_active
                    .fetch_add(1, Ordering::Relaxed)
                    + 1;
                runtime
                    .counters
                    .connections_total
                    .fetch_add(1, Ordering::Relaxed);
                if active > MAX_LOOPBACK_PROXY_CONNECTIONS {
                    runtime
                        .counters
                        .connections_active
                        .fetch_sub(1, Ordering::Relaxed);
                    runtime
                        .counters
                        .connections_rejected
                        .fetch_add(1, Ordering::Relaxed);
                    drop(stream);
                    continue;
                }
                let connection_runtime = Arc::clone(&runtime);
                let connection_stop = stop_rx.clone();
                tokio::spawn(async move {
                    bridge_tcp_connection(stream, connection_runtime, connection_stop).await;
                });
            }
            Err(error) => {
                runtime.record_error(format!(
                    "accept service proxy TCP connection failed: {error}"
                ));
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

async fn bridge_tcp_connection(
    client: TcpStream,
    runtime: Arc<ProxyRuntime>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let target_address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), runtime.loopback_port);
    let target = tokio::select! {
        _ = stop_rx.changed() => {
            runtime.counters.connections_active.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        result = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target_address)) => {
            match result {
                Ok(Ok(stream)) => {
                    runtime.mark_listening();
                    stream
                }
                Ok(Err(error)) => {
                    runtime.record_error(format!(
                        "connect 127.0.0.1:{} failed: {error}",
                        runtime.loopback_port
                    ));
                    runtime.counters.connections_active.fetch_sub(1, Ordering::Relaxed);
                    return;
                }
                Err(_) => {
                    runtime.record_error(format!(
                        "connect 127.0.0.1:{} timed out",
                        runtime.loopback_port
                    ));
                    runtime.counters.connections_active.fetch_sub(1, Ordering::Relaxed);
                    return;
                }
            }
        }
    };
    let (mut client_reader, mut client_writer) = client.into_split();
    let (mut target_reader, mut target_writer) = target.into_split();
    let mut stop_a = stop_rx.clone();
    let mut stop_b = stop_rx;
    let rt_a = Arc::clone(&runtime);
    let rt_b = Arc::clone(&runtime);
    let client_to_target = tokio::spawn(async move {
        copy_with_counter(
            &mut client_reader,
            &mut target_writer,
            &rt_a.counters.bytes_sent,
            &mut stop_a,
        )
        .await
    });
    let target_to_client = tokio::spawn(async move {
        copy_with_counter(
            &mut target_reader,
            &mut client_writer,
            &rt_b.counters.bytes_received,
            &mut stop_b,
        )
        .await
    });
    let result_a = client_to_target.await;
    let result_b = target_to_client.await;
    for result in [result_a, result_b] {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) if error.kind() != std::io::ErrorKind::BrokenPipe => {
                runtime.record_error(format!("service proxy TCP stream failed: {error}"));
            }
            Ok(Err(_)) => {}
            Err(error) => {
                runtime.record_error(format!("service proxy TCP task failed: {error}"));
            }
        }
    }
    runtime
        .counters
        .connections_active
        .fetch_sub(1, Ordering::Relaxed);
}

async fn copy_with_counter<R, W>(
    reader: &mut R,
    writer: &mut W,
    counter: &AtomicU64,
    stop_rx: &mut watch::Receiver<bool>,
) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = vec![0_u8; COPY_BUFFER_BYTES];
    loop {
        let read = tokio::select! {
            _ = stop_rx.changed() => return Ok(()),
            read = reader.read(&mut buffer) => read?,
        };
        if read == 0 {
            let _ = writer.shutdown().await;
            return Ok(());
        }
        writer.write_all(&buffer[..read]).await?;
        counter.fetch_add(read as u64, Ordering::Relaxed);
    }
}

async fn run_udp_listener(
    socket: Arc<UdpSocket>,
    runtime: Arc<ProxyRuntime>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let sessions: Arc<Mutex<HashMap<SocketAddr, UdpSession>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let started = Instant::now();
    let mut cleanup = tokio::time::interval(UDP_CLEANUP_INTERVAL);
    cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut buffer = vec![0_u8; 65_535];
    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            _ = cleanup.tick() => {
                cleanup_udp_sessions(&sessions, started);
            }
            received = socket.recv_from(&mut buffer) => {
                let (count, client_addr) = match received {
                    Ok(value) => value,
                    Err(error) => {
                        runtime.record_error(format!("receive service proxy UDP datagram failed: {error}"));
                        continue;
                    }
                };
                let session_stop = stop_rx.clone();
                let outbound = match get_or_create_udp_session(
                    &sessions,
                    socket.clone(),
                    &runtime,
                    client_addr,
                    started,
                    session_stop,
                )
                .await
                {
                    Some(socket) => socket,
                    None => continue,
                };
                if let Err(error) = outbound.send(&buffer[..count]).await {
                    runtime.record_error(format!(
                        "send UDP datagram to 127.0.0.1:{} failed: {error}",
                        runtime.loopback_port
                    ));
                    if let Ok(mut guard) = sessions.lock()
                        && let Some(session) = guard.remove(&client_addr)
                    {
                        session.task.abort();
                    }
                    continue;
                }
                runtime.counters.datagrams_sent.fetch_add(1, Ordering::Relaxed);
                runtime
                    .counters
                    .bytes_sent
                    .fetch_add(count as u64, Ordering::Relaxed);
                runtime.mark_listening();
            }
        }
    }
    if let Ok(mut guard) = sessions.lock() {
        for (_, session) in guard.drain() {
            session.task.abort();
        }
    }
}

async fn get_or_create_udp_session(
    sessions: &Arc<Mutex<HashMap<SocketAddr, UdpSession>>>,
    inbound: Arc<UdpSocket>,
    runtime: &Arc<ProxyRuntime>,
    client_addr: SocketAddr,
    started: Instant,
    stop_rx: watch::Receiver<bool>,
) -> Option<Arc<UdpSocket>> {
    let now = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    {
        let mut guard = sessions.lock().ok()?;
        if let Some(session) = guard.get_mut(&client_addr) {
            if !session.task.is_finished() {
                session.last_activity = now;
                return Some(Arc::clone(&session.outbound));
            }
            if let Some(stale) = guard.remove(&client_addr) {
                stale.task.abort();
            }
        }
        if guard.len() >= MAX_LOOPBACK_PROXY_CONNECTIONS as usize {
            runtime
                .counters
                .connections_rejected
                .fetch_add(1, Ordering::Relaxed);
            return None;
        }
    }
    let outbound = match UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await {
        Ok(socket) => Arc::new(socket),
        Err(error) => {
            runtime.record_error(format!("bind UDP session socket failed: {error}"));
            return None;
        }
    };
    let target = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), runtime.loopback_port);
    if let Err(error) = outbound.connect(target).await {
        runtime.record_error(format!(
            "connect UDP target 127.0.0.1:{} failed: {error}",
            runtime.loopback_port
        ));
        return None;
    }
    let session_socket = Arc::clone(&outbound);
    let session_runtime = Arc::clone(runtime);
    let task = tokio::spawn(async move {
        run_udp_session(
            session_socket,
            inbound,
            client_addr,
            session_runtime,
            stop_rx,
        )
        .await;
    });
    let mut guard = sessions.lock().ok()?;
    if let Some(existing) = guard.remove(&client_addr) {
        existing.task.abort();
    }
    guard.insert(
        client_addr,
        UdpSession {
            outbound: Arc::clone(&outbound),
            last_activity: now,
            task,
        },
    );
    drop(guard);
    runtime
        .counters
        .connections_total
        .fetch_add(1, Ordering::Relaxed);
    runtime
        .counters
        .connections_active
        .fetch_add(1, Ordering::Relaxed);
    Some(outbound)
}

async fn run_udp_session(
    outbound: Arc<UdpSocket>,
    inbound: Arc<UdpSocket>,
    client_addr: SocketAddr,
    runtime: Arc<ProxyRuntime>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut buffer = vec![0_u8; 65_535];
    loop {
        let received = tokio::select! {
            _ = stop_rx.changed() => break,
            result = tokio::time::timeout(UDP_SESSION_IDLE, outbound.recv(&mut buffer)) => {
                match result {
                    Ok(Ok(count)) => count,
                    Ok(Err(error)) => {
                        runtime.record_error(format!("receive UDP target response failed: {error}"));
                        break;
                    }
                    Err(_) => break,
                }
            }
        };
        if let Err(error) = inbound.send_to(&buffer[..received], client_addr).await {
            runtime.record_error(format!(
                "send UDP response to {client_addr} failed: {error}"
            ));
            break;
        }
        runtime.mark_listening();
        runtime
            .counters
            .datagrams_received
            .fetch_add(1, Ordering::Relaxed);
        runtime
            .counters
            .bytes_received
            .fetch_add(received as u64, Ordering::Relaxed);
    }
    runtime
        .counters
        .connections_active
        .fetch_sub(1, Ordering::Relaxed);
}

fn cleanup_udp_sessions(sessions: &Arc<Mutex<HashMap<SocketAddr, UdpSession>>>, started: Instant) {
    let now = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    let idle_ms = UDP_SESSION_IDLE.as_millis() as u64;
    if let Ok(mut guard) = sessions.lock() {
        let expired: Vec<SocketAddr> = guard
            .iter()
            .filter(|(_, session)| now.saturating_sub(session.last_activity) >= idle_ms)
            .map(|(address, _)| *address)
            .collect();
        for address in expired {
            if let Some(session) = guard.remove(&address) {
                session.task.abort();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn tcp_echo() -> (SocketAddr, JoinSet<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (mut reader, mut writer) = stream.split();
                    let _ = tokio::io::copy(&mut reader, &mut writer).await;
                });
            }
        });
        (address, tasks)
    }

    async fn udp_echo() -> (SocketAddr, JoinSet<()>) {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = socket.local_addr().unwrap();
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            let mut buffer = vec![0_u8; 2048];
            while let Ok((count, from)) = socket.recv_from(&mut buffer).await {
                let _ = socket.send_to(&buffer[..count], from).await;
            }
        });
        (address, tasks)
    }

    fn free_port(protocol: ForwardProtocol) -> u16 {
        match protocol {
            ForwardProtocol::Tcp => {
                let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
                listener.local_addr().unwrap().port()
            }
            ForwardProtocol::Udp => {
                let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
                socket.local_addr().unwrap().port()
            }
        }
    }

    async fn wait_status<F>(running: &RunningServiceProxies, predicate: F) -> LoopbackProxyStatus
    where
        F: Fn(&LoopbackProxyStatus) -> bool,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(status) = running
                .statuses()
                .into_iter()
                .find(|status| predicate(status))
            {
                return status;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!(
                    "timed out waiting for proxy status; last={:?}",
                    running.statuses()
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn wait_event<F>(
        receiver: &mut mpsc::UnboundedReceiver<NodeEvent>,
        predicate: F,
    ) -> LoopbackProxyStatus
    where
        F: Fn(&LoopbackProxyStatus) -> bool,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let event = tokio::time::timeout(remaining, receiver.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for service proxy event"))
                .expect("service proxy event channel closed");
            if let NodeEvent::ServiceProxy(event) = event
                && predicate(&event.status)
            {
                return event.status;
            }
        }
    }

    #[test]
    fn coalesces_high_frequency_state_events() {
        let start = Instant::now();
        let interval = Duration::from_millis(100);
        let mut gate = EventCoalescer::default();
        assert_eq!(gate.request(start, interval), CoalesceAction::EmitNow);
        assert_eq!(
            gate.request(start + Duration::from_millis(10), interval),
            CoalesceAction::ScheduleFlush
        );
        assert_eq!(
            gate.request(start + Duration::from_millis(20), interval),
            CoalesceAction::Coalesced
        );
        assert_eq!(
            gate.request(start + Duration::from_millis(30), interval),
            CoalesceAction::Coalesced
        );
        assert!(gate.begin_flush());
        gate.finish_flush(start + Duration::from_millis(100));
        assert_eq!(
            gate.request(start + Duration::from_millis(200), interval),
            CoalesceAction::EmitNow
        );
    }

    #[tokio::test]
    async fn forwards_tcp_and_udp_to_loopback_and_cleans_up() {
        let (tcp_target, mut tcp_tasks) = tcp_echo().await;
        let (udp_target, mut udp_tasks) = udp_echo().await;
        let tcp_virtual_port = free_port(ForwardProtocol::Tcp);
        let udp_virtual_port = free_port(ForwardProtocol::Udp);
        let network_id = NetworkId::parse("net_00000000000000000000000000000001").unwrap();
        let node_id = NodeId::parse("node_00000000000000000000000000000001").unwrap();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let proxies = vec![
            LoopbackServiceProxy {
                protocol: ForwardProtocol::Tcp,
                virtual_port: tcp_virtual_port,
                loopback_port: tcp_target.port(),
                enabled: true,
            },
            LoopbackServiceProxy {
                protocol: ForwardProtocol::Udp,
                virtual_port: udp_virtual_port,
                loopback_port: udp_target.port(),
                enabled: true,
            },
        ];
        let running = RunningServiceProxies::start(
            network_id,
            node_id,
            Ipv4Addr::LOCALHOST,
            &proxies,
            Some(event_tx),
        )
        .await
        .unwrap();
        let statuses = running.statuses();
        assert_eq!(statuses.len(), 2);
        assert!(
            statuses
                .iter()
                .all(|status| status.state == LoopbackProxyState::Listening)
        );
        assert!(
            std::iter::from_fn(|| event_rx.try_recv().ok()).any(|event| {
                matches!(
                    event,
                    NodeEvent::ServiceProxy(proxy) if proxy.status.state == LoopbackProxyState::Listening
                )
            })
        );

        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, tcp_virtual_port))
            .await
            .unwrap();
        stream.write_all(b"skein-loopback-tcp").await.unwrap();
        let mut echo = vec![0_u8; b"skein-loopback-tcp".len()];
        stream.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, b"skein-loopback-tcp");
        drop(stream);

        let udp_client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        udp_client
            .send_to(
                b"skein-loopback-udp",
                (Ipv4Addr::LOCALHOST, udp_virtual_port),
            )
            .await
            .unwrap();
        let mut udp_buffer = vec![0_u8; 64];
        let (received, _) = tokio::time::timeout(
            Duration::from_secs(2),
            udp_client.recv_from(&mut udp_buffer),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&udp_buffer[..received], b"skein-loopback-udp");
        tokio::time::sleep(Duration::from_millis(50)).await;

        let statuses = running.statuses();
        let tcp_status = &statuses[0];
        assert!(tcp_status.connections_total >= 1);
        assert!(tcp_status.bytes_sent >= b"skein-loopback-tcp".len() as u64);
        assert!(tcp_status.bytes_received >= b"skein-loopback-tcp".len() as u64);
        let udp_status = &statuses[1];
        assert!(udp_status.datagrams_sent >= 1);
        assert!(udp_status.datagrams_received >= 1);
        assert!(udp_status.bytes_sent >= b"skein-loopback-udp".len() as u64);
        assert!(udp_status.bytes_received >= b"skein-loopback-udp".len() as u64);

        running.shutdown().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            TcpListener::bind((Ipv4Addr::LOCALHOST, tcp_virtual_port))
                .await
                .is_ok()
        );
        assert!(
            UdpSocket::bind((Ipv4Addr::LOCALHOST, udp_virtual_port))
                .await
                .is_ok()
        );
        tcp_tasks.abort_all();
        udp_tasks.abort_all();
    }

    #[tokio::test]
    async fn publishes_failed_recovery_and_stopped_state_events() {
        let network_id = NetworkId::parse("net_00000000000000000000000000000001").unwrap();
        let node_id = NodeId::parse("node_00000000000000000000000000000001").unwrap();
        let virtual_port = free_port(ForwardProtocol::Tcp);
        let closed = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let loopback_port = closed.local_addr().unwrap().port();
        drop(closed);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let proxies = vec![LoopbackServiceProxy {
            protocol: ForwardProtocol::Tcp,
            virtual_port,
            loopback_port,
            enabled: true,
        }];
        let running = RunningServiceProxies::start(
            network_id,
            node_id,
            Ipv4Addr::LOCALHOST,
            &proxies,
            Some(event_tx),
        )
        .await
        .unwrap();
        let listening = wait_event(&mut event_rx, |status| {
            status.state == LoopbackProxyState::Listening && status.last_error.is_none()
        })
        .await;
        assert_eq!(listening.protocol, ForwardProtocol::Tcp);
        assert_eq!(listening.virtual_port, virtual_port);
        assert_eq!(listening.loopback_port, loopback_port);
        assert_eq!(
            wait_status(&running, |status| {
                status.state == LoopbackProxyState::Listening
            })
            .await
            .state,
            LoopbackProxyState::Listening
        );

        let _failed_client = TcpStream::connect((Ipv4Addr::LOCALHOST, virtual_port))
            .await
            .unwrap();
        let failed_status = wait_status(&running, |status| {
            status.state == LoopbackProxyState::Failed && status.last_error.is_some()
        })
        .await;
        assert!(
            failed_status
                .last_error
                .as_ref()
                .is_some_and(|error| error.message.contains("connect 127.0.0.1"))
        );
        assert!(failed_status.connections_total >= 1);
        let failed_event = wait_event(&mut event_rx, |status| {
            status.state == LoopbackProxyState::Failed && status.last_error.is_some()
        })
        .await;
        assert!(failed_event.connections_total >= 1);
        assert!(failed_event.last_error.is_some());

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, loopback_port))
            .await
            .unwrap();
        let mut echo_tasks = JoinSet::new();
        echo_tasks.spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (mut reader, mut writer) = stream.split();
                    let _ = tokio::io::copy(&mut reader, &mut writer).await;
                });
            }
        });
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, virtual_port))
            .await
            .unwrap();
        client.write_all(b"recovered").await.unwrap();
        let mut echoed = [0_u8; 9];
        client.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"recovered");
        let recovered = wait_status(&running, |status| {
            status.state == LoopbackProxyState::Listening && status.last_error.is_some()
        })
        .await;
        assert!(recovered.connections_total >= 2);
        assert!(recovered.bytes_sent >= b"recovered".len() as u64);
        let recovered_event = wait_event(&mut event_rx, |status| {
            status.state == LoopbackProxyState::Listening && status.last_error.is_some()
        })
        .await;
        assert!(recovered_event.connections_total >= 2);
        assert!(recovered_event.last_error.is_some());
        drop(client);

        running.shutdown().await;
        let stopped = wait_event(&mut event_rx, |status| {
            status.state == LoopbackProxyState::Stopped
        })
        .await;
        assert!(stopped.last_error.is_some());
        assert!(
            TcpListener::bind((Ipv4Addr::LOCALHOST, virtual_port))
                .await
                .is_ok()
        );
        echo_tasks.abort_all();
    }
}
