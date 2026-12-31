"""Stdlib-only async HTTP and Server-Sent Events client for the Bridge hub worker routes."""

from __future__ import annotations

import asyncio
import http.client
import json
import socket
import ssl
import threading
from collections.abc import AsyncIterator, Iterable, Iterator
from dataclasses import dataclass
from typing import Any
from urllib.parse import quote, urlencode, urlsplit

from .protocol import (
    HubTicket,
    SpeechReportPayload,
    TranscriptPayload,
    UsagePayload,
    VendorStatusPayload,
    parse_ticket,
    validate_hub_url,
    validate_worker_token_value,
)


class HubHttpError(RuntimeError):
    """Non-2xx response from a Bridge hub worker route (never contains bearer secrets)."""

    def __init__(self, status: int, body: str = "") -> None:
        self.status = status
        self.body = body[:512]
        super().__init__(f"hub returned HTTP {status}")


@dataclass(frozen=True)
class SseEvent:
    """One parsed Server-Sent Events message."""

    event: str
    data: str


def parse_sse_lines(lines: Iterable[str]) -> Iterator[SseEvent]:
    """Parse SSE frames strictly following the line-delimited ``event`` / ``data`` spec."""
    event_name: str | None = None
    data_lines: list[str] = []

    for raw_line in lines:
        line = raw_line.rstrip("\r\n")
        if line == "":
            if data_lines:
                yield SseEvent(event=event_name or "message", data="\n".join(data_lines))
            event_name = None
            data_lines = []
            continue
        if line.startswith(":"):
            continue
        field, sep, value = line.partition(":")
        if not sep:
            value = ""
        elif value.startswith(" "):
            value = value[1:]
        if field == "event":
            event_name = value
        elif field == "data":
            data_lines.append(value)

    if data_lines:
        yield SseEvent(event=event_name or "message", data="\n".join(data_lines))


def _make_connection(
    base_url: str, timeout_secs: float
) -> tuple[http.client.HTTPConnection | http.client.HTTPSConnection, str]:
    parsed = urlsplit(base_url)
    host = parsed.hostname
    if not host:
        raise ValueError("hub_url must include a host")
    port = parsed.port
    base_path = parsed.path.rstrip("/")
    if parsed.scheme == "https":
        conn: http.client.HTTPConnection | http.client.HTTPSConnection = http.client.HTTPSConnection(
            host, port or 443, timeout=timeout_secs, context=ssl.create_default_context()
        )
    else:
        conn = http.client.HTTPConnection(host, port or 80, timeout=timeout_secs)
    return conn, base_path


class HubClient:
    """Talks to ``/api/voice/worker/*`` using ``Authorization: Bearer <worker_token>``."""

    def __init__(
        self,
        hub_url: str,
        worker_token: str,
        *,
        timeout_secs: float = 10.0,
        sse_read_timeout_secs: float = 45.0,
        speech_engine: str | None = None,
        router_label: str | None = None,
    ) -> None:
        """``speech_engine`` is ``"local"`` or ``"stand_ins"``, told to the hub on connect.

        ``router_label`` names the router, when there is one. The hub asks only a worker that
        sent it, and shows it in the call's disclosure.
        """
        self.speech_engine = speech_engine
        self.router_label = router_label
        self.hub_url = validate_hub_url(hub_url)
        self._worker_token = validate_worker_token_value(worker_token)
        self.timeout_secs = timeout_secs
        self.sse_read_timeout_secs = sse_read_timeout_secs

    def __repr__(self) -> str:
        return f"HubClient(hub_url={self.hub_url!r})"

    def _auth_headers(self, *, content_type: str | None = None, accept: str | None = None) -> dict[str, str]:
        headers = {"Authorization": f"Bearer {self._worker_token}"}
        if content_type:
            headers["Content-Type"] = content_type
        if accept:
            headers["Accept"] = accept
        return headers

    def _post_json_sync(self, path: str, body: dict[str, object]) -> dict[str, Any]:
        return self._post_sync(path, json.dumps(body).encode("utf-8"), "application/json")

    def _post_sync(self, path: str, payload: bytes, content_type: str) -> dict[str, Any]:
        conn, base_path = _make_connection(self.hub_url, self.timeout_secs)
        try:
            conn.request(
                "POST",
                f"{base_path}{path}",
                body=payload,
                headers=self._auth_headers(content_type=content_type, accept="application/json"),
            )
            resp = conn.getresponse()
            raw = resp.read().decode("utf-8", errors="replace")
            if resp.status < 200 or resp.status >= 300:
                raise HubHttpError(resp.status, raw)
            if not raw.strip():
                return {}
            parsed = json.loads(raw)
            return parsed if isinstance(parsed, dict) else {}
        finally:
            conn.close()

    async def fetch_token(self, call_id: str, identity: str) -> HubTicket:
        encoded_call = quote(call_id, safe="")
        data = await asyncio.to_thread(
            self._post_json_sync,
            f"/api/voice/worker/calls/{encoded_call}/token",
            {"identity": identity},
        )
        return parse_ticket(data)

    async def report_participant_left(self, call_id: str, handle: str) -> None:
        encoded_call = quote(call_id, safe="")
        encoded_handle = quote(handle, safe="")
        await asyncio.to_thread(
            self._post_json_sync,
            f"/api/voice/worker/calls/{encoded_call}/participants/{encoded_handle}/left",
            {},
        )

    async def post_transcript(self, call_id: str, payload: TranscriptPayload) -> None:
        encoded_call = quote(call_id, safe="")
        await asyncio.to_thread(
            self._post_json_sync,
            f"/api/voice/worker/calls/{encoded_call}/transcript",
            payload.to_dict(),
        )

    async def post_speech_report(
        self, call_id: str, speech_id: str, payload: SpeechReportPayload
    ) -> None:
        encoded_call = quote(call_id, safe="")
        encoded_speech = quote(speech_id, safe="")
        await asyncio.to_thread(
            self._post_json_sync,
            f"/api/voice/worker/calls/{encoded_call}/speech/{encoded_speech}",
            payload.to_dict(),
        )

    async def post_status(self, call_id: str, payload: VendorStatusPayload) -> None:
        encoded_call = quote(call_id, safe="")
        await asyncio.to_thread(
            self._post_json_sync,
            f"/api/voice/worker/calls/{encoded_call}/status",
            payload.to_dict(),
        )

    async def post_usage(self, call_id: str, payload: UsagePayload) -> None:
        encoded_call = quote(call_id, safe="")
        await asyncio.to_thread(
            self._post_json_sync,
            f"/api/voice/worker/calls/{encoded_call}/usage",
            payload.to_dict(),
        )

    async def post_route(self, call_id: str, route_id: str, body: dict[str, object]) -> None:
        encoded_call = quote(call_id, safe="")
        encoded_route = quote(route_id, safe="")
        await asyncio.to_thread(
            self._post_json_sync,
            f"/api/voice/worker/calls/{encoded_call}/routes/{encoded_route}",
            body,
        )

    def _events_query(self) -> str:
        params = {"speech": self.speech_engine, "router": self.router_label}
        query = urlencode({key: value for key, value in params.items() if value}, quote_via=quote)
        return f"?{query}" if query else ""

    async def post_voices(self, catalog: dict[str, object]) -> None:
        await asyncio.to_thread(self._post_json_sync, "/api/voice/worker/voices", catalog)

    async def post_preview(self, preview_id: str, wav: bytes) -> None:
        """An empty ``wav`` tells the hub the sample could not be made."""
        encoded = quote(preview_id, safe="")
        await asyncio.to_thread(
            self._post_sync, f"/api/voice/worker/previews/{encoded}", wav, "audio/wav"
        )

    async def iter_events(self, stop_event: asyncio.Event) -> AsyncIterator[SseEvent]:
        """Yield parsed SSE events from ``GET /api/voice/worker/events`` until EOF or stop."""
        loop = asyncio.get_running_loop()
        queue: asyncio.Queue[SseEvent | BaseException | None] = asyncio.Queue()
        closed = threading.Event()
        active_conn: list[http.client.HTTPConnection | http.client.HTTPSConnection] = []
        conn_lock = threading.Lock()

        def _enqueue(item: SseEvent | BaseException | None) -> None:
            loop.call_soon_threadsafe(queue.put_nowait, item)

        def _close_conn() -> None:
            closed.set()
            with conn_lock:
                for conn in active_conn:
                    sock = getattr(conn, "sock", None)
                    if sock is not None:
                        try:
                            sock.shutdown(socket.SHUT_RDWR)
                        except OSError:
                            pass
                    try:
                        conn.close()
                    except OSError:
                        pass
                active_conn.clear()

        def _reader() -> None:
            conn: http.client.HTTPConnection | http.client.HTTPSConnection | None = None
            try:
                conn, base_path = _make_connection(self.hub_url, self.sse_read_timeout_secs)
                with conn_lock:
                    if closed.is_set():
                        conn.close()
                        return
                    active_conn.append(conn)
                conn.request(
                    "GET",
                    f"{base_path}/api/voice/worker/events{self._events_query()}",
                    headers={
                        **self._auth_headers(accept="text/event-stream"),
                        "Cache-Control": "no-cache",
                    },
                )
                resp = conn.getresponse()
                if resp.status != 200:
                    body = resp.read().decode("utf-8", errors="replace")
                    _enqueue(HubHttpError(resp.status, body))
                    return

                def _line_iter() -> Iterator[str]:
                    while not closed.is_set():
                        raw = resp.readline()
                        if not raw:
                            break
                        yield raw.decode("utf-8", errors="replace")

                for event in parse_sse_lines(_line_iter()):
                    if closed.is_set():
                        break
                    _enqueue(event)
            except BaseException as exc:  # noqa: BLE001 - propagate errors cleanly to async consumer
                if not closed.is_set():
                    _enqueue(exc)
            finally:
                with conn_lock:
                    if conn in active_conn:
                        active_conn.remove(conn)
                if conn is not None:
                    try:
                        conn.close()
                    except OSError:
                        pass
                _enqueue(None)

        thread = threading.Thread(target=_reader, name="bridge-voice-sse", daemon=True)
        thread.start()
        stop_task = asyncio.create_task(stop_event.wait())
        try:
            while True:
                get_task = asyncio.create_task(queue.get())
                done, pending = await asyncio.wait(
                    {get_task, stop_task}, return_when=asyncio.FIRST_COMPLETED
                )
                if stop_task in done:
                    get_task.cancel()
                    try:
                        await get_task
                    except asyncio.CancelledError:
                        pass
                    return
                item = get_task.result()
                if item is None:
                    return
                if isinstance(item, BaseException):
                    raise item
                yield item
        finally:
            stop_task.cancel()
            try:
                await stop_task
            except asyncio.CancelledError:
                pass
            _close_conn()
            thread.join(timeout=1.0)
