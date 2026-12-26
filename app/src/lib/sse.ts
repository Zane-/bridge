import type { HubEvent } from '@/types/bridge';

export interface SseFrame {
  event: string;
  data: string;
  id: string | null;
}

export class SseParser {
  private buffer = '';
  private eventName = '';
  private dataLines: string[] = [];
  private lastEventId = '';
  private readonly onFrame: (frame: SseFrame) => void;

  constructor(onFrame: (frame: SseFrame) => void) {
    this.onFrame = onFrame;
  }

  feed(chunk: string): void {
    this.buffer += chunk;
    const lines = this.buffer.split(/\r?\n/);
    this.buffer = lines.pop() ?? '';
    for (const line of lines) {
      this.processLine(line);
    }
  }

  flush(): void {
    if (this.buffer) {
      this.processLine(this.buffer);
      this.buffer = '';
    }
    this.dispatch();
  }

  private processLine(line: string): void {
    if (line === '') {
      this.dispatch();
      return;
    }
    if (line.startsWith(':')) {
      return;
    }
    const colonIdx = line.indexOf(':');
    const field = colonIdx === -1 ? line : line.slice(0, colonIdx);
    let value = colonIdx === -1 ? '' : line.slice(colonIdx + 1);
    if (value.startsWith(' ')) value = value.slice(1);

    if (field === 'event') {
      this.eventName = value;
    } else if (field === 'data') {
      this.dataLines.push(value);
    } else if (field === 'id') {
      this.lastEventId = value;
    }
  }

  private dispatch(): void {
    if (this.dataLines.length === 0) {
      this.eventName = '';
      return;
    }
    const rawData = this.dataLines.join('\n');
    const event = this.eventName || 'message';
    const id = this.lastEventId || null;
    this.eventName = '';
    this.dataLines = [];
    this.onFrame({ event, data: rawData, id });
  }
}

export function normalizeHubEvent(frame: SseFrame): HubEvent | null {
  if (!frame.data) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(frame.data);
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== 'object') return null;
  const obj = parsed as Record<string, unknown>;

  if (typeof obj.type === 'string' && 'data' in obj) {
    return obj as unknown as HubEvent;
  }
  if (frame.event && frame.event !== 'message') {
    return { type: frame.event, data: parsed } as unknown as HubEvent;
  }
  return null;
}

export function computeReconnectDelay(attempt: number): number {
  const base = Math.min(15000, 1000 * 2 ** Math.max(0, attempt));
  const jitter = Math.round(base * 0.2 * Math.random());
  return base + jitter;
}

export interface WebSseController {
  stop: () => void;
}

export function startWebSseStream(opts: {
  serverUrl: string;
  projectSlug: string;
  getLatestSeq: () => number;
  onStatus: (status: 'live' | 'connecting' | 'reconnecting' | 'offline') => void;
  onEvent: (event: HubEvent) => void;
  onUnauthorized: () => void;
}): WebSseController {
  let stopped = false;
  let attempt = 0;
  let abortController: AbortController | null = null;
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null;

  const scheduleReconnect = () => {
    if (stopped) return;
    opts.onStatus('reconnecting');
    const delay = computeReconnectDelay(attempt);
    attempt += 1;
    reconnectTimer = setTimeout(() => {
      void connect();
    }, delay);
  };

  const connect = async () => {
    if (stopped) return;
    abortController?.abort();
    abortController = new AbortController();
    opts.onStatus(attempt === 0 ? 'connecting' : 'reconnecting');

    const base = opts.serverUrl.trim().replace(/\/+$/, '');
    const search = new URLSearchParams();
    if (opts.projectSlug) search.set('project', opts.projectSlug);
    const seq = opts.getLatestSeq();
    if (seq > 0) search.set('since', String(seq));
    const url = `${base}/api/events${search.toString() ? `?${search.toString()}` : ''}`;

    try {
      const res = await fetch(url, {
        method: 'GET',
        headers: { Accept: 'text/event-stream' },
        credentials: 'include',
        signal: abortController.signal,
      });

      if (res.status === 401) {
        opts.onStatus('offline');
        opts.onUnauthorized();
        return;
      }

      if (!res.ok || !res.body) {
        scheduleReconnect();
        return;
      }

      attempt = 0;
      opts.onStatus('live');

      const reader = res.body.getReader();
      const decoder = new TextDecoder();
      const parser = new SseParser((frame) => {
        const ev = normalizeHubEvent(frame);
        if (ev) opts.onEvent(ev);
      });

      while (!stopped) {
        const { done, value } = await reader.read();
        if (done) break;
        if (value) {
          parser.feed(decoder.decode(value, { stream: true }));
        }
      }
      parser.flush();

      if (!stopped) {
        scheduleReconnect();
      }
    } catch (err) {
      if (stopped) return;
      if (err instanceof Error && err.name === 'AbortError') return;
      scheduleReconnect();
    }
  };

  void connect();

  return {
    stop: () => {
      stopped = true;
      if (reconnectTimer) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      abortController?.abort();
      abortController = null;
    },
  };
}
