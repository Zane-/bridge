"""Bridge Voice Huddles sidecar package (hermetic core + optional LiveKit adapter)."""

from .playback import PlaybackCutoffTracker, PlaybackReport, WordTiming
from .protocol import (
    RouteRequest,
    RouteResponse,
    SpeakRequest,
    SpeakResult,
    TranscriptDelta,
    should_transcribe_track,
    validate_route_response,
    verify_worker_token,
)
from .vendors import (
    FakeRouterProvider,
    FakeSttProvider,
    FakeTtsProvider,
    RouterProvider,
    SttProvider,
    TtsChunk,
    TtsProvider,
)

__all__ = [
    "FakeRouterProvider",
    "FakeSttProvider",
    "FakeTtsProvider",
    "PlaybackCutoffTracker",
    "PlaybackReport",
    "RouteRequest",
    "RouteResponse",
    "RouterProvider",
    "SpeakRequest",
    "SpeakResult",
    "SttProvider",
    "TranscriptDelta",
    "TtsChunk",
    "TtsProvider",
    "WordTiming",
    "should_transcribe_track",
    "validate_route_response",
    "verify_worker_token",
]
