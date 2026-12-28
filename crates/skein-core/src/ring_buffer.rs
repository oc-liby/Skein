//! Bounded byte ring buffer for per-session terminal replay.

use std::collections::VecDeque;

use skein_types::{ErrorCode, SkeinError, SkeinResult};

#[derive(Debug, Clone)]
struct Segment {
    offset: u64,
    data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingStats {
    pub oldest_offset: u64,
    pub latest_offset: u64,
    pub buffered_bytes: usize,
    pub dropped_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingRead {
    pub offset: u64,
    pub next_offset: u64,
    pub bytes: Vec<u8>,
    pub stats: RingStats,
}

#[derive(Debug)]
pub struct RingBuffer {
    capacity: usize,
    segments: VecDeque<Segment>,
    buffered: usize,
    oldest_offset: u64,
    latest_offset: u64,
    dropped_bytes: u64,
}

impl RingBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            segments: VecDeque::new(),
            buffered: 0,
            oldest_offset: 0,
            latest_offset: 0,
            dropped_bytes: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn stats(&self) -> RingStats {
        RingStats {
            oldest_offset: self.oldest_offset,
            latest_offset: self.latest_offset,
            buffered_bytes: self.buffered,
            dropped_bytes: self.dropped_bytes,
        }
    }

    /// Appends bytes and returns the absolute offset where the input started.
    pub fn append(&mut self, data: &[u8]) -> u64 {
        let start_offset = self.latest_offset;
        if data.is_empty() {
            return start_offset;
        }
        self.latest_offset = self.latest_offset.saturating_add(data.len() as u64);

        let mut kept = data;
        if kept.len() > self.capacity {
            let drop_count = kept.len() - self.capacity;
            let retained_offset = start_offset.saturating_add(drop_count as u64);
            let dropped_from_existing = self.buffered as u64;
            self.segments.clear();
            self.buffered = 0;
            self.oldest_offset = retained_offset;
            self.dropped_bytes = self
                .dropped_bytes
                .saturating_add(dropped_from_existing)
                .saturating_add(drop_count as u64);
            kept = &kept[drop_count..];
        }

        let retained_offset = self.latest_offset.saturating_sub(kept.len() as u64);
        self.segments.push_back(Segment {
            offset: retained_offset,
            data: kept.to_vec(),
        });
        self.buffered += kept.len();

        while self.buffered > self.capacity {
            let overflow = self.buffered - self.capacity;
            let Some(front) = self.segments.front_mut() else {
                break;
            };
            if front.data.len() <= overflow {
                let removed = front.data.len();
                self.oldest_offset = front.offset.saturating_add(removed as u64);
                self.segments.pop_front();
                self.buffered -= removed;
                self.dropped_bytes = self.dropped_bytes.saturating_add(removed as u64);
            } else {
                front.data.drain(..overflow);
                front.offset = front.offset.saturating_add(overflow as u64);
                self.buffered -= overflow;
                self.dropped_bytes = self.dropped_bytes.saturating_add(overflow as u64);
                self.oldest_offset = front.offset;
            }
        }
        if self.segments.is_empty() {
            self.oldest_offset = self.latest_offset;
        }
        start_offset
    }

    pub fn read(&self, offset: Option<u64>, max_bytes: usize) -> SkeinResult<RingRead> {
        let start = offset.unwrap_or(self.oldest_offset);
        if start < self.oldest_offset {
            return Err(SkeinError::new(
                ErrorCode::Conflict,
                format!(
                    "requested output offset {start} is older than the retained window {}",
                    self.oldest_offset
                ),
            )
            .with_details(serde_json::json!({
                "oldest_offset": self.oldest_offset,
                "latest_offset": self.latest_offset,
            })));
        }
        if start > self.latest_offset {
            return Err(SkeinError::new(
                ErrorCode::Conflict,
                format!(
                    "requested output offset {start} is beyond the latest offset {}",
                    self.latest_offset
                ),
            )
            .with_details(serde_json::json!({
                "oldest_offset": self.oldest_offset,
                "latest_offset": self.latest_offset,
            })));
        }
        if start == self.latest_offset || max_bytes == 0 {
            return Ok(RingRead {
                offset: start,
                next_offset: start,
                bytes: Vec::new(),
                stats: self.stats(),
            });
        }

        let mut output = Vec::with_capacity(max_bytes.min(self.buffered));
        let mut started = false;
        for segment in &self.segments {
            let segment_end = segment.offset + segment.data.len() as u64;
            if !started {
                if start >= segment_end {
                    continue;
                }
                if start < segment.offset {
                    break;
                }
                started = true;
            }
            let begin = if start > segment.offset {
                (start - segment.offset) as usize
            } else {
                0
            };
            let available = segment.data.len().saturating_sub(begin);
            let take = available.min(max_bytes - output.len());
            output.extend_from_slice(&segment.data[begin..begin + take]);
            if output.len() >= max_bytes {
                break;
            }
        }
        let consumed = output.len();
        Ok(RingRead {
            offset: start,
            next_offset: start.saturating_add(consumed as u64),
            bytes: output,
            stats: self.stats(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_oldest_bytes_and_tracks_offsets() {
        let mut ring = RingBuffer::new(8);
        assert_eq!(ring.append(b"abcd"), 0);
        assert_eq!(ring.append(b"efgh"), 4);
        assert_eq!(ring.append(b"ij"), 8);
        let stats = ring.stats();
        assert_eq!(stats.oldest_offset, 2);
        assert_eq!(stats.latest_offset, 10);
        assert_eq!(stats.buffered_bytes, 8);
        assert_eq!(stats.dropped_bytes, 2);

        let read = ring.read(None, 16).unwrap();
        assert_eq!(read.bytes, b"cdefghij");
        assert_eq!(read.offset, 2);
        assert_eq!(read.next_offset, 10);
    }

    #[test]
    fn reads_paged_from_arbitrary_offsets() {
        let mut ring = RingBuffer::new(64);
        ring.append(b"0123456789");
        let page = ring.read(Some(3), 4).unwrap();
        assert_eq!(page.bytes, b"3456");
        assert_eq!(page.next_offset, 7);
        let empty = ring.read(Some(10), 4).unwrap();
        assert!(empty.bytes.is_empty());
    }

    #[test]
    fn expires_offsets_and_handles_oversized_append() {
        let mut ring = RingBuffer::new(4);
        ring.append(b"0123456789");
        assert_eq!(ring.stats().oldest_offset, 6);
        assert_eq!(ring.stats().latest_offset, 10);
        assert_eq!(ring.read(None, 10).unwrap().bytes, b"6789");
        let error = ring.read(Some(5), 10).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
    }
}
