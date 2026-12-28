//! Full-duplex peer data link carrying length-prefixed IP packets plus
//! lightweight ping/pong probes for latency, loss, and throughput metrics.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use skein_network::protocol::{
    IP_FRAME_KIND_DATA, IP_FRAME_KIND_PING, IP_FRAME_KIND_PONG, decode_data_frame, read_data_frame,
    write_data_frame,
};
use skein_types::NodeId;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

pub struct HalfStream {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
}

#[async_trait]
pub trait PacketSink: Send + Sync {
    async fn deliver_packet(&self, from: NodeId, packet: Vec<u8>);
}

#[derive(Debug)]
pub enum LinkFrame {
    Data(Vec<u8>),
    Ping(u64),
    Pong(u64),
}

#[derive(Debug)]
pub enum LinkSignal {
    Pong(u64),
    Closed,
}

#[derive(Debug, Default)]
pub struct LinkStats {
    pub bytes_tx: AtomicU64,
    pub bytes_rx: AtomicU64,
    pub frames_tx: AtomicU64,
    pub frames_rx: AtomicU64,
}

impl LinkStats {
    pub fn snapshot(&self) -> (u64, u64, u64, u64) {
        (
            self.bytes_tx.load(Ordering::Relaxed),
            self.bytes_rx.load(Ordering::Relaxed),
            self.frames_tx.load(Ordering::Relaxed),
            self.frames_rx.load(Ordering::Relaxed),
        )
    }
}

pub struct LinkHandle {
    pub outbound: mpsc::Sender<LinkFrame>,
    pub signals: mpsc::Receiver<LinkSignal>,
    pub closed: watch::Receiver<bool>,
    pub stats: Arc<LinkStats>,
    pub active: Arc<AtomicBool>,
    close_tx: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    connection: Option<quinn::Connection>,
}

impl LinkHandle {
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Relaxed);
    }

    pub fn close(&mut self) {
        let _ = self.close_tx.send(true);
        if let Some(connection) = &self.connection {
            connection.close(quinn::VarInt::from_u32(0), b"link closed");
        }
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

impl Drop for LinkHandle {
    fn drop(&mut self) {
        self.close();
    }
}

pub fn spawn_link(
    half: HalfStream,
    peer_id: NodeId,
    sink: Arc<dyn PacketSink>,
    connection: Option<quinn::Connection>,
    active: bool,
) -> LinkHandle {
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<LinkFrame>(512);
    let (signal_tx, signal_rx) = mpsc::channel::<LinkSignal>(64);
    let (closed_tx, closed_rx) = watch::channel(false);
    let (close_tx, close_rx) = watch::channel(false);
    let stats = Arc::new(LinkStats::default());
    let active_flag = Arc::new(AtomicBool::new(active));

    let HalfStream {
        mut reader,
        mut writer,
    } = half;
    let writer_stats = Arc::clone(&stats);
    let mut writer_close = close_rx.clone();
    let writer_closed_tx = closed_tx.clone();
    let writer_task = tokio::spawn(async move {
        loop {
            let frame = tokio::select! {
                _ = writer_close.changed() => break,
                frame = outbound_rx.recv() => match frame {
                    Some(frame) => frame,
                    None => break,
                },
            };
            let result = match frame {
                LinkFrame::Data(payload) => {
                    let len = payload.len() as u64;
                    let result = write_data_frame(&mut writer, IP_FRAME_KIND_DATA, &payload).await;
                    if result.is_ok() {
                        writer_stats.bytes_tx.fetch_add(len, Ordering::Relaxed);
                    }
                    result
                }
                LinkFrame::Ping(nonce) => {
                    write_data_frame(&mut writer, IP_FRAME_KIND_PING, &nonce.to_be_bytes()).await
                }
                LinkFrame::Pong(nonce) => {
                    write_data_frame(&mut writer, IP_FRAME_KIND_PONG, &nonce.to_be_bytes()).await
                }
            };
            if result.is_ok() {
                writer_stats.frames_tx.fetch_add(1, Ordering::Relaxed);
            } else {
                break;
            }
        }
        let _ = writer_closed_tx.send(true);
    });

    let reader_stats = Arc::clone(&stats);
    let reader_active = Arc::clone(&active_flag);
    let reader_outbound = outbound_tx.clone();
    let reader_signal_tx = signal_tx.clone();
    let reader_closed_tx = closed_tx.clone();
    let reader_task = tokio::spawn(async move {
        loop {
            match read_data_frame(&mut reader).await {
                Ok(Some((kind, payload))) => {
                    reader_stats.frames_rx.fetch_add(1, Ordering::Relaxed);
                    reader_stats
                        .bytes_rx
                        .fetch_add(payload.len() as u64, Ordering::Relaxed);
                    match kind {
                        IP_FRAME_KIND_DATA => {
                            if reader_active.load(Ordering::Relaxed) {
                                sink.deliver_packet(peer_id.clone(), payload).await;
                            }
                        }
                        IP_FRAME_KIND_PING => {
                            if payload.len() >= 8 {
                                let mut bytes = [0_u8; 8];
                                bytes.copy_from_slice(&payload[..8]);
                                let nonce = u64::from_be_bytes(bytes);
                                let _ = reader_outbound.try_send(LinkFrame::Pong(nonce));
                            }
                        }
                        IP_FRAME_KIND_PONG if payload.len() >= 8 => {
                            let mut bytes = [0_u8; 8];
                            bytes.copy_from_slice(&payload[..8]);
                            let nonce = u64::from_be_bytes(bytes);
                            let _ = reader_signal_tx.send(LinkSignal::Pong(nonce)).await;
                        }
                        IP_FRAME_KIND_PONG => {}
                        _ => {}
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::debug!(code = %error.code, "peer link read ended");
                    break;
                }
            }
        }
        let _ = reader_signal_tx.send(LinkSignal::Closed).await;
        let _ = reader_closed_tx.send(true);
    });

    // Keep compiler aware of decode helper availability for tests/diagnostics.
    let _ = decode_data_frame;
    LinkHandle {
        outbound: outbound_tx,
        signals: signal_rx,
        closed: closed_rx,
        stats,
        active: active_flag,
        close_tx,
        tasks: vec![writer_task, reader_task],
        connection,
    }
}

/// Measures RTT/jitter/packet-loss from ping/pong exchanges. Used by the peer
/// path manager to update `PathMetrics` without sending application payloads.
#[derive(Debug, Default)]
pub struct ProbeTracker {
    pending: HashMap<u64, std::time::Instant>,
    next_nonce: u64,
    last_rtt_ms: Option<f64>,
    jitter_ms: Option<f64>,
    pings_sent: u32,
    pongs_received: u32,
}

impl ProbeTracker {
    pub fn arm(&mut self) -> u64 {
        self.next_nonce = self.next_nonce.wrapping_add(1);
        let nonce = self.next_nonce;
        self.pending.insert(nonce, std::time::Instant::now());
        self.pings_sent = self.pings_sent.saturating_add(1);
        nonce
    }

    pub fn observe_pong(&mut self, nonce: u64) -> Option<f64> {
        let sent = self.pending.remove(&nonce)?;
        let rtt_ms = sent.elapsed().as_secs_f64() * 1000.0;
        if let Some(previous) = self.last_rtt_ms {
            let jitter = (rtt_ms - previous).abs();
            self.jitter_ms = Some(match self.jitter_ms {
                Some(current) => current * 0.8 + jitter * 0.2,
                None => jitter,
            });
        }
        self.last_rtt_ms = Some(rtt_ms);
        self.pongs_received = self.pongs_received.saturating_add(1);
        if self.pending.len() > 64 {
            let cutoff = std::time::Instant::now() - Duration::from_secs(30);
            self.pending.retain(|_, sent_at| *sent_at > cutoff);
        }
        Some(rtt_ms)
    }

    pub fn rtt_ms(&self) -> Option<f64> {
        self.last_rtt_ms
    }

    pub fn jitter_ms(&self) -> Option<f64> {
        self.jitter_ms
    }

    pub fn loss_pct(&self) -> Option<f32> {
        if self.pings_sent == 0 {
            return None;
        }
        let lost = self.pings_sent.saturating_sub(self.pongs_received);
        Some((lost as f32 / self.pings_sent as f32) * 100.0)
    }

    pub fn reset_window(&mut self) -> Option<f32> {
        let loss = self.loss_pct();
        if self.pings_sent >= 5 {
            self.pings_sent = 0;
            self.pongs_received = 0;
        }
        loss
    }
}

/// Small helper used by tests to check that a relay path payload never leaks
/// when the observer receives raw forwarded bytes.
pub fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}
