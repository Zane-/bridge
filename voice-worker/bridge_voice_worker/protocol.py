"""Typed Hub <-> Voice Worker protocol helpers and safety guards."""

from __future__ import annotations

import hmac
from dataclasses import dataclass, field
from typing import Literal

ParticipantKind = Literal["human", "agent", "worker"]


@dataclass(frozen=True)
class TranscriptDelta:
    """Caption emitted from a verified human participant audio track."""

    call_id: str
    speaker_id: str
    speaker_kind: ParticipantKind
    text: str
    is_final: bool
    seq: int


@dataclass(frozen=True)
class RouteRequest:
    """Masked, pre-framed batch sent from Hub -> Worker stateless route() call."""

    call_id: str
    masked_window: str
    allowed_agent_ids: tuple[str, ...]
    agent_specialties: dict[str, str] = field(default_factory=dict)
    raised_hand_agent_ids: tuple[str, ...] = ()


@dataclass(frozen=True)
class RouteResponse:
    """Raw vendor triage decision returned from Worker -> Hub."""

    wake: tuple[str, ...]
    withdraw: tuple[str, ...]
    reason: str
    input_tokens: int = 0
    output_tokens: int = 0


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
        return {
            "state": "interrupted" if self.interrupted else "finished",
            "played_chars": self.played_chars,
        }


def verify_worker_token(expected_token: str, auth_header: str | None) -> bool:
    """Constant-time bearer token check guarding Hub <-> Worker local RPC routes."""
    expected = expected_token.strip()
    if len(expected) < 32 or not auth_header:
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
    )
