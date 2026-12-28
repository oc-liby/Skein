import type {
  SessionOutputPayload,
  SessionReadResult,
} from "../api/types";

const DEFAULT_MAX_READ_BYTES = 256 * 1024;
const MAX_PAGES_PER_RECOVERY = 128;

export interface TrackerReadParams {
  id: string;
  offset?: number | null;
  max_bytes?: number;
}

export interface SessionOutputTrackerOptions {
  sessionId: string;
  write: (text: string) => void;
  read: (params: TrackerReadParams) => Promise<SessionReadResult>;
  maxReadBytes?: number;
  onError?: (error: unknown) => void;
}

export class SessionOutputTracker {
  readonly sessionId: string;
  private readonly write: (text: string) => void;
  private readonly read: (params: TrackerReadParams) => Promise<SessionReadResult>;
  private readonly maxReadBytes: number;
  private readonly onError?: (error: unknown) => void;
  private offset: number | null = null;
  private lastSeq = 0;
  private recovering = false;
  private disposed = false;
  private queue: SessionOutputPayload[] = [];

  constructor(options: SessionOutputTrackerOptions) {
    this.sessionId = options.sessionId;
    this.write = options.write;
    this.read = options.read;
    this.maxReadBytes = options.maxReadBytes ?? DEFAULT_MAX_READ_BYTES;
    this.onError = options.onError;
  }

  get currentOffset(): number | null {
    return this.offset;
  }

  get queuedEvents(): number {
    return this.queue.length;
  }

  get isRecovering(): boolean {
    return this.recovering;
  }

  markSeq(seq: number): void {
    this.lastSeq = Math.max(this.lastSeq, seq);
  }

  onOutput(payload: SessionOutputPayload): void {
    if (this.disposed) return;
    if (this.recovering || this.offset === null) {
      this.queue.push(payload);
      return;
    }
    this.processEvent(payload);
  }

  async recover(): Promise<void> {
    if (this.recovering || this.disposed) return;
    this.recovering = true;
    try {
      let pages = 0;
      while (pages < MAX_PAGES_PER_RECOVERY && !this.disposed) {
        pages += 1;
        let page: SessionReadResult;
        try {
          page = await this.read({
            id: this.sessionId,
            offset: this.offset,
            max_bytes: this.maxReadBytes,
          });
        } catch (error) {
          const recovered = this.recoverFromConflict(error);
          if (recovered) continue;
          this.onError?.(error);
          return;
        }
        if (this.disposed) return;

        if (page.oldest_offset > 0 && this.offset !== null && this.offset < page.oldest_offset) {
          this.writeTruncationNotice(page.oldest_offset - this.offset);
        }
        if (page.data) {
          this.write(page.data);
        }
        const previous = this.offset;
        this.offset = page.next_offset;
        if (!page.truncated) break;
        if (previous !== null && page.next_offset <= previous) break;
      }
    } finally {
      this.recovering = false;
    }

    while (!this.recovering && !this.disposed && this.queue.length > 0) {
      const next = this.queue.shift();
      if (next) {
        this.processEvent(next);
      }
    }
  }

  dispose(): void {
    this.disposed = true;
    this.queue = [];
  }

  private processEvent(payload: SessionOutputPayload): void {
    if (this.disposed) return;
    if (payload.seq <= this.lastSeq && this.offset !== null) {
      if (payload.offset + payload.bytes <= this.offset) {
        return;
      }
    }
    if (this.offset === null) {
      this.queue.push(payload);
      return;
    }
    if (payload.gap_bytes && payload.gap_bytes > 0) {
      this.queue.unshift(payload);
      void this.recover();
      return;
    }
    if (payload.offset > this.offset) {
      this.queue.unshift(payload);
      void this.recover();
      return;
    }
    if (payload.offset < this.offset) {
      return;
    }
    if (payload.data) {
      this.write(payload.data);
    }
    this.offset = payload.offset + payload.bytes;
    this.lastSeq = Math.max(this.lastSeq, payload.seq);
  }

  private recoverFromConflict(error: unknown): boolean {
    if (typeof error !== "object" || error === null) return false;
    const candidate = error as {
      code?: string;
      details?: { oldest_offset?: number; latest_offset?: number };
    };
    if (candidate.code !== "conflict" || !candidate.details) return false;
    const oldest = candidate.details.oldest_offset;
    const latest = candidate.details.latest_offset;
    if (typeof oldest === "number" && (this.offset === null || this.offset < oldest)) {
      if (this.offset !== null) {
        this.writeTruncationNotice(oldest - this.offset);
      }
      this.offset = oldest;
      return true;
    }
    if (typeof latest === "number" && this.offset !== null && this.offset > latest) {
      this.offset = latest;
      return true;
    }
    return false;
  }

  private writeTruncationNotice(skippedBytes: number): void {
    if (skippedBytes <= 0) return;
    this.write(
      `\r\n\u001b[33m[Skein] output buffer advanced by ${skippedBytes} bytes; reading retained output.\u001b[0m\r\n`,
    );
  }
}
