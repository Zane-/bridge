"""Typed Hub <-> Voice Worker protocol helpers and safety guards."""

from __future__ import annotations

import hmac
import json
import math
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Any, Literal
from urllib.parse import urlsplit

ParticipantKind = Literal["human", "agent", "worker"]
SpeechState = Literal["started", "finished", "interrupted", "failed"]
VendorHealth = Literal["ok", "down"]
UsageKind = Literal["stt", "tts", "router"]

MIN_WORKER_TOKEN_CHARS = 32


@dataclass(frozen=True)
class HubCallParticipant:
    """Participant entry inside a Hub ``Call`` payload."""

    handle: str
    kind: Literal["human", "agent"]
    joined_at: str
    left_at: str | None = None

    @property
    def is_present(self) -> bool:
        return self.left_at is None


@dataclass(frozen=True)
class HubCall:
    """Voice call snapshot matching ``bridge_core::Call``."""

    id: str
    project_slug: str
    title: str
    started_by: str
    started_at: str
    ended_at: str | None = None
    ended_by: str | None = None
    participants: tuple[HubCallParticipant, ...] = ()

    @property
    def is_active(self) -> bool:
        return self.ended_at is None

    @property
    def present_agents(self) -> tuple[str, ...]:
        return tuple(p.handle for p in self.participants if p.kind == "agent" and p.is_present)

    @property
    def present_humans(self) -> tuple[str, ...]:
        return tuple(p.handle for p in self.participants if p.kind == "human" and p.is_present)


@dataclass(frozen=True)
class HubTicket:
    """Short-lived LiveKit room token minted by the hub."""

    url: str
    identity: str
    token: str
    expires_at: str


@dataclass(frozen=True)
class SpeakEvent:
    """Hub -> Worker SSE ``speak`` payload (text is already masked)."""

    speech_id: str
    call_id: str
    agent_id: str
    text: str
    voice_id: str | None = None


@dataclass(frozen=True)
class PreviewVoiceEvent:
    """Hub -> Worker SSE ``preview_voice`` payload: a sample for Settings."""

    preview_id: str
    voice_id: str
    text: str


@dataclass(frozen=True)
class StopSpeechEvent:
    """Hub -> Worker SSE ``stop_speech`` payload."""

    speech_id: str


@dataclass(frozen=True)
class TranscriptPayload:
    """Worker -> Hub ``POST /api/voice/worker/calls/{id}/transcript`` payload."""

    identity: str
    utterance_id: str
    text: str
    final: bool
    started_at_ms: int

    def to_dict(self) -> dict[str, object]:
        return {
            "identity": self.identity,
            "utterance_id": self.utterance_id,
            "text": self.text,
            "final": self.final,
            "started_at_ms": max(0, int(self.started_at_ms)),
        }


@dataclass(frozen=True)
class SpeechReportPayload:
    """Worker -> Hub ``POST /api/voice/worker/calls/{id}/speech/{speech_id}`` payload."""

    state: SpeechState
    played_chars: int

    def to_dict(self) -> dict[str, object]:
        return {
            "state": self.state,
            "played_chars": max(0, int(self.played_chars)),
        }


@dataclass(frozen=True)
class VendorStatusPayload:
    """Worker -> Hub ``POST /api/voice/worker/calls/{id}/status`` payload."""

    stt: VendorHealth
    tts: VendorHealth

    def to_dict(self) -> dict[str, str]:
        return {
            "stt": self.stt,
            "tts": self.tts,
        }


@dataclass(frozen=True)
class UsagePayload:
    """Worker -> Hub ``POST /api/voice/worker/calls/{id}/usage`` payload."""

    kind: UsageKind
    audio_seconds: float = 0.0
    characters: int = 0
    input_tokens: int = 0
    output_tokens: int = 0
    cost_usd: float = 0.0

    def to_dict(self) -> dict[str, object]:
        audio_seconds = float(self.audio_seconds)
        cost_usd = float(self.cost_usd)
        return {
            "kind": self.kind,
            "audio_seconds": max(0.0, audio_seconds) if math.isfinite(audio_seconds) else 0.0,
            "characters": max(0, int(self.characters)),
            "input_tokens": max(0, int(self.input_tokens)),
            "output_tokens": max(0, int(self.output_tokens)),
            "cost_usd": max(0.0, cost_usd) if math.isfinite(cost_usd) else 0.0,
        }


@dataclass(frozen=True)
class TranscriptDelta:
    """Caption emitted from a verified human participant audio track."""

    call_id: str
    speaker_id: str
    speaker_kind: ParticipantKind
    text: str
    is_final: bool
    seq: int
    onset_ms: float | None = None


@dataclass(frozen=True)
class RouteLine:
    """One transcript line in a router question."""

    speaker: str
    kind: str
    text: str


@dataclass(frozen=True)
class RouteAgent:
    """An agent the router may pick, and what people call it."""

    agent_id: str
    names: tuple[str, ...] = ()


@dataclass(frozen=True)
class RouteRequest:
    """Hub -> Worker SSE ``route`` payload (lines are already masked)."""

    route_id: str
    call_id: str
    lines: tuple[RouteLine, ...]
    agents: tuple[RouteAgent, ...]
    raised_hands: tuple[str, ...] = ()

    @property
    def agent_ids(self) -> tuple[str, ...]:
        return tuple(agent.agent_id for agent in self.agents)


@dataclass(frozen=True)
class RouteResponse:
    """Raw vendor triage decision returned from Worker -> Hub."""

    wake: tuple[str, ...]
    withdraw: tuple[str, ...]
    reason: str
    input_tokens: int = 0
    output_tokens: int = 0
    cost_usd: float = 0.0

    def to_dict(self) -> dict[str, object]:
        """Body of ``POST /api/voice/worker/calls/{id}/routes/{route_id}``."""
        cost_usd = float(self.cost_usd)
        return {
            "wake": list(self.wake),
            "withdraw": list(self.withdraw),
            "usage": {
                "input_tokens": max(0, int(self.input_tokens)),
                "output_tokens": max(0, int(self.output_tokens)),
            },
            "cost_usd": max(0.0, cost_usd) if math.isfinite(cost_usd) else 0.0,
        }


@dataclass(frozen=True)
class SpeakRequest:
    """Sent strictly when a human calls on an agent (never pre-synthesized on hand raise)."""

    call_id: str
    utterance_id: str
    agent_id: str
    voice_id: str
    masked_text: str


@dataclass(frozen=True)
class SpeakResult:
    """Completion or barge-in cutoff report returned after audio playout ends or cancels."""

    utterance_id: str
    agent_id: str
    spoken_text: str
    played_chars: int
    interrupted: bool
    played_ms: float
    unplayed_ms: float
    timing_source: Literal["word_aligned", "estimated"]
    chars_synthesized: int
    full_text: str

    def to_hub_speech_payload(self) -> dict[str, object]:
        """Serialize to ``POST /api/voice/worker/calls/{id}/speech/{speech_id}`` body."""
        return SpeechReportPayload(
            state="interrupted" if self.interrupted else "finished",
            played_chars=self.played_chars,
        ).to_dict()


def validate_worker_token_value(token: str) -> str:
    """Validate worker token length without ever quoting secret material in errors."""
    cleaned = token.strip()
    if len(cleaned) < MIN_WORKER_TOKEN_CHARS:
        raise ValueError(f"worker token must be at least {MIN_WORKER_TOKEN_CHARS} characters")
    return cleaned


def validate_hub_url(hub_url: str) -> str:
    """Validate hub base URL is http:// or https:// and strip any trailing slash."""
    cleaned = hub_url.strip().rstrip("/")
    parsed = urlsplit(cleaned)
    if parsed.scheme not in ("http", "https") or not parsed.netloc:
        raise ValueError("hub_url must be an http:// or https:// URL")
    return cleaned


def verify_worker_token(expected_token: str, auth_header: str | None) -> bool:
    """Constant-time bearer token check guarding Hub <-> Worker local RPC routes."""
    expected = expected_token.strip()
    if len(expected) < MIN_WORKER_TOKEN_CHARS or not auth_header:
        return False
    prefix = "Bearer "
    if not auth_header.startswith(prefix):
        return False
    presented = auth_header[len(prefix) :].strip()
    if not presented:
        return False
    return hmac.compare_digest(expected.encode("utf-8"), presented.encode("utf-8"))


def should_transcribe_track(participant_identity: str, participant_kind: str, own_identity: str) -> bool:
    """Transcribe strictly remote ``user:*`` tracks (per ``docs/voice-protocol.md``)."""
    if not participant_identity or participant_identity == own_identity:
        return False
    if not participant_identity.startswith("user:"):
        return False
    return participant_kind == "human"


def extract_human_handle(participant_identity: str) -> str | None:
    """Extract the handle from a verified ``user:<handle>`` room identity."""
    if not participant_identity.startswith("user:"):
        return None
    handle = participant_identity[len("user:") :].strip()
    return handle or None


def validate_route_response(resp: RouteResponse, allowed_agent_ids: set[str]) -> RouteResponse:
    """Strip any agent IDs not in the hub-authorized call roster."""
    wake = tuple(dict.fromkeys(aid for aid in resp.wake if aid in allowed_agent_ids))
    withdraw = tuple(dict.fromkeys(aid for aid in resp.withdraw if aid in allowed_agent_ids))
    return RouteResponse(
        wake=wake,
        withdraw=withdraw,
        reason=resp.reason[:240],
        input_tokens=max(0, resp.input_tokens),
        output_tokens=max(0, resp.output_tokens),
        cost_usd=resp.cost_usd,
    )


def _require_str(obj: dict[str, Any], key: str, *, allow_empty: bool = False) -> str:
    value = obj.get(key)
    if not isinstance(value, str):
        raise ValueError(f"expected string field {key!r}")
    if not allow_empty and not value:
        raise ValueError(f"field {key!r} must not be empty")
    return value


def _optional_str(obj: dict[str, Any], key: str) -> str | None:
    value = obj.get(key)
    if value is None:
        return None
    if not isinstance(value, str):
        raise ValueError(f"expected string or null field {key!r}")
    return value


def parse_call(data: dict[str, Any]) -> HubCall:
    """Parse a serialized ``bridge_core::Call`` JSON object."""
    raw_participants = data.get("participants", [])
    if not isinstance(raw_participants, list):
        raise ValueError("expected list field 'participants'")
    participants: list[HubCallParticipant] = []
    for entry in raw_participants:
        if not isinstance(entry, dict):
            raise ValueError("expected participant object")
        raw_kind = _require_str(entry, "kind")
        if raw_kind not in ("human", "agent"):
            raise ValueError(f"unexpected participant kind {raw_kind!r}")
        participants.append(
            HubCallParticipant(
                handle=_require_str(entry, "handle"),
                kind=raw_kind,  # type: ignore[arg-type]
                joined_at=_require_str(entry, "joined_at", allow_empty=True),
                left_at=_optional_str(entry, "left_at"),
            )
        )
    return HubCall(
        id=_require_str(data, "id"),
        project_slug=_require_str(data, "project_slug"),
        title=_require_str(data, "title", allow_empty=True),
        started_by=_require_str(data, "started_by", allow_empty=True),
        started_at=_require_str(data, "started_at", allow_empty=True),
        ended_at=_optional_str(data, "ended_at"),
        ended_by=_optional_str(data, "ended_by"),
        participants=tuple(participants),
    )


def parse_snapshot_event(raw: str) -> tuple[HubCall, ...]:
    payload = json.loads(raw)
    if not isinstance(payload, dict) or not isinstance(payload.get("calls"), list):
        raise ValueError("snapshot event must contain a 'calls' list")
    return tuple(parse_call(item) for item in payload["calls"])


def parse_call_updated_event(raw: str) -> HubCall:
    payload = json.loads(raw)
    if not isinstance(payload, dict) or not isinstance(payload.get("call"), dict):
        raise ValueError("call_updated event must contain a 'call' object")
    return parse_call(payload["call"])


def parse_speak_event(raw: str) -> SpeakEvent:
    payload = json.loads(raw)
    if not isinstance(payload, dict):
        raise ValueError("speak event must be a JSON object")
    return SpeakEvent(
        speech_id=_require_str(payload, "speech_id"),
        call_id=_require_str(payload, "call_id"),
        agent_id=_require_str(payload, "agent_id"),
        text=_require_str(payload, "text", allow_empty=True),
        voice_id=_optional_str(payload, "voice_id"),
    )


def parse_preview_voice_event(raw: str) -> PreviewVoiceEvent:
    payload = json.loads(raw)
    if not isinstance(payload, dict):
        raise ValueError("preview_voice event must be a JSON object")
    return PreviewVoiceEvent(
        preview_id=_require_str(payload, "preview_id"),
        voice_id=_require_str(payload, "voice_id"),
        text=_require_str(payload, "text"),
    )


def parse_stop_speech_event(raw: str) -> StopSpeechEvent:
    payload = json.loads(raw)
    if not isinstance(payload, dict):
        raise ValueError("stop_speech event must be a JSON object")
    return StopSpeechEvent(speech_id=_require_str(payload, "speech_id"))


def _require_list(obj: dict[str, Any], key: str) -> list[Any]:
    value = obj.get(key)
    if not isinstance(value, list):
        raise ValueError(f"expected list field {key!r}")
    return value


def parse_route_event(raw: str) -> RouteRequest:
    payload = json.loads(raw)
    if not isinstance(payload, dict):
        raise ValueError("route event must be a JSON object")
    lines: list[RouteLine] = []
    for entry in _require_list(payload, "lines"):
        if not isinstance(entry, dict):
            raise ValueError("expected line object")
        lines.append(
            RouteLine(
                speaker=_require_str(entry, "speaker"),
                kind=_require_str(entry, "kind"),
                text=_require_str(entry, "text", allow_empty=True),
            )
        )
    agents: list[RouteAgent] = []
    for entry in _require_list(payload, "agents"):
        if not isinstance(entry, dict):
            raise ValueError("expected agent object")
        names = _require_list(entry, "names")
        agents.append(
            RouteAgent(
                agent_id=_require_str(entry, "agent_id"),
                names=tuple(name for name in names if isinstance(name, str)),
            )
        )
    return RouteRequest(
        route_id=_require_str(payload, "route_id"),
        call_id=_require_str(payload, "call_id"),
        lines=tuple(lines),
        agents=tuple(agents),
        raised_hands=tuple(h for h in _require_list(payload, "raised_hands") if isinstance(h, str)),
    )


def parse_ticket(data: dict[str, Any]) -> HubTicket:
    return HubTicket(
        url=_require_str(data, "url"),
        identity=_require_str(data, "identity"),
        token=_require_str(data, "token"),
        expires_at=_require_str(data, "expires_at", allow_empty=True),
    )


def parse_rfc3339(value: str) -> datetime | None:
    cleaned = value.strip()
    if not cleaned:
        return None
    if cleaned.endswith("Z"):
        cleaned = cleaned[:-1] + "+00:00"
    try:
        parsed = datetime.fromisoformat(cleaned)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        return parsed.replace(tzinfo=timezone.utc)
    return parsed


def is_ticket_valid(
    ticket: HubTicket,
    *,
    now: datetime | None = None,
    margin_secs: float = 30.0,
) -> bool:
    """Return True if ``ticket`` has no expiry timestamp or remains valid past ``margin_secs``."""
    expires = parse_rfc3339(ticket.expires_at)
    if expires is None:
        return bool(ticket.token)
    current = now if now is not None else datetime.now(timezone.utc)
    return (expires - current).total_seconds() > margin_secs


def call_started_epoch_ms(started_at: str) -> int | None:
    parsed = parse_rfc3339(started_at)
    if parsed is None:
        return None
    return int(parsed.timestamp() * 1000.0)
