#!/usr/bin/env python3
"""The router: the hub's question, the model call over loopback, and the answer sent back."""

from __future__ import annotations

import asyncio
import json
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from bridge_voice_worker.hub_client import HubClient, SseEvent  # noqa: E402
from bridge_voice_worker.protocol import RouteResponse, parse_route_event  # noqa: E402
from bridge_voice_worker.router import (  # noqa: E402
    OpenAiRouterProvider,
    RouterConfig,
    RouterError,
    parse_decision,
)
from bridge_voice_worker.runtime import VoiceWorkerConfig, VoiceWorkerRuntime  # noqa: E402
from bridge_voice_worker.vendors import FakeRouterProvider  # noqa: E402

TOKEN = "w" * 32
QUESTION = json.dumps(
    {
        "route_id": "r1",
        "call_id": "c1",
        "project_slug": "orbit",
        "lines": [{"speaker": "alex", "kind": "human", "text": "why is the build so slow"}],
        "agents": [{"agent_id": "claude-dev", "names": ["claude-dev", "Claude"]}],
        "raised_hands": ["gemini-dev"],
    }
)


class _Endpoint(BaseHTTPRequestHandler):
    status = 200
    answer: object = {}
    seen: list[tuple[str, str | None, dict]] = []

    def do_POST(self) -> None:  # noqa: N802 - http.server's name
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        type(self).seen.append((self.path, self.headers.get("Authorization"), body))
        payload = json.dumps(type(self).answer).encode("utf-8")
        self.send_response(type(self).status)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *args: object) -> None:
        del args


class OpenAiRouterTests(unittest.TestCase):
    def setUp(self) -> None:
        _Endpoint.status = 200
        _Endpoint.seen = []
        self.server = HTTPServer(("127.0.0.1", 0), _Endpoint)
        thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.provider = OpenAiRouterProvider(
            RouterConfig(
                url=f"http://127.0.0.1:{self.server.server_port}/v1",
                model="small",
                api_key="router-key",
                input_usd_per_mtok=1.0,
                output_usd_per_mtok=4.0,
            )
        )

    def test_asks_with_the_transcript_as_data_and_prices_the_answer(self) -> None:
        _Endpoint.answer = {
            "choices": [{"message": {"content": '```json\n{"wake": ["claude-dev"]}\n```'}}],
            "usage": {"prompt_tokens": 1000, "completion_tokens": 250},
        }
        answer = asyncio.run(self.provider.route(parse_route_event(QUESTION)))

        self.assertEqual(answer.wake, ("claude-dev",))
        self.assertEqual(answer.withdraw, ())
        self.assertEqual((answer.input_tokens, answer.output_tokens), (1000, 250))
        self.assertAlmostEqual(answer.cost_usd, 0.002)
        path, auth, body = _Endpoint.seen[0]
        self.assertEqual(path, "/v1/chat/completions")
        self.assertEqual(auth, "Bearer router-key")
        self.assertEqual(body["model"], "small")
        asked = json.loads(body["messages"][1]["content"])
        self.assertEqual(asked["transcript"][0]["text"], "why is the build so slow")
        self.assertEqual(asked["raised_hands"], ["gemini-dev"])

    def test_an_unreadable_answer_picks_nobody_and_still_reports_tokens(self) -> None:
        _Endpoint.answer = {
            "choices": [{"message": {"content": "nobody, I think"}}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 3},
        }
        answer = asyncio.run(self.provider.route(parse_route_event(QUESTION)))
        self.assertEqual(answer.wake, ())
        self.assertEqual(answer.input_tokens, 10)

    def test_a_refusal_raises_without_the_key_or_body(self) -> None:
        _Endpoint.status = 401
        _Endpoint.answer = {"error": "bad key router-key"}
        with self.assertRaises(RouterError) as raised:
            asyncio.run(self.provider.route(parse_route_event(QUESTION)))
        self.assertEqual(str(raised.exception), "router returned HTTP 401")


class RouterConfigTests(unittest.TestCase):
    def test_off_unless_both_are_set(self) -> None:
        self.assertIsNone(RouterConfig.from_env({}))
        with self.assertRaises(ValueError):
            RouterConfig.from_env({"BRIDGE_ROUTER_MODEL": "small"})

    def test_names_the_model_and_host(self) -> None:
        config = RouterConfig.from_env(
            {
                "BRIDGE_ROUTER_URL": "https://api.example.com/v1/",
                "BRIDGE_ROUTER_MODEL": "small",
                "BRIDGE_ROUTER_API_KEY": "router-key",
            }
        )
        assert config is not None
        self.assertEqual(config.label, "small at api.example.com")
        self.assertNotIn("router-key", repr(config))

    def test_the_transcript_leaves_this_machine_only_over_https(self) -> None:
        with self.assertRaises(ValueError):
            RouterConfig(url="http://api.example.com/v1", model="small")
        RouterConfig(url="http://localhost:11434/v1", model="small")

    def test_parse_decision_keeps_only_strings(self) -> None:
        self.assertEqual(parse_decision('{"wake": ["a", 1], "withdraw": "b"}'), (("a",), ()))
        self.assertIsNone(parse_decision("[]"))


class _Hub:
    def __init__(self) -> None:
        self.posted: list[tuple[str, str, dict]] = []

    async def post_route(self, call_id: str, route_id: str, body: dict) -> None:
        self.posted.append((call_id, route_id, body))


class RuntimeRouteTests(unittest.TestCase):
    def _run(self, router: object) -> _Hub:
        async def scenario() -> _Hub:
            hub = _Hub()
            runtime = VoiceWorkerRuntime(
                VoiceWorkerConfig(hub_url="http://127.0.0.1:1", worker_token=TOKEN),
                hub,  # type: ignore[arg-type]
                None,  # type: ignore[arg-type]
                None,  # type: ignore[arg-type]
                None,  # type: ignore[arg-type]
                router=router,  # type: ignore[arg-type]
            )
            await runtime._handle_sse_event(SseEvent(event="route", data=QUESTION))
            await asyncio.gather(*runtime._bg_tasks)
            return hub

        return asyncio.run(scenario())

    def test_the_answer_goes_back_with_usage_and_only_agents_that_were_offered(self) -> None:
        class Eager:
            label = "eager"

            async def route(self, req: object) -> RouteResponse:
                del req
                return RouteResponse(
                    wake=("claude-dev", "stranger"),
                    withdraw=("gemini-dev",),
                    reason="",
                    input_tokens=5,
                    output_tokens=2,
                )

        (posted,) = self._run(Eager()).posted
        self.assertEqual(posted[:2], ("c1", "r1"))
        self.assertEqual(
            posted[2],
            {
                "wake": ["claude-dev"],
                "withdraw": ["gemini-dev"],
                "usage": {"input_tokens": 5, "output_tokens": 2},
                "cost_usd": 0.0,
            },
        )

    def test_a_router_outage_posts_nothing(self) -> None:
        class Broken:
            label = "broken"

            async def route(self, req: object) -> RouteResponse:
                raise RouterError("router returned HTTP 500")

        self.assertEqual(self._run(Broken()).posted, [])

    def test_the_stand_in_router_matches_names_in_what_people_said(self) -> None:
        question = parse_route_event(QUESTION.replace("why is the build so slow", "claude would know"))
        answer = asyncio.run(FakeRouterProvider().route(question))
        self.assertEqual(answer.wake, ("claude-dev",))


class EventsQueryTests(unittest.TestCase):
    def test_the_hub_is_told_the_router_only_when_there_is_one(self) -> None:
        bare = HubClient("http://127.0.0.1:1", TOKEN, speech_engine="local")
        self.assertEqual(bare._events_query(), "?speech=local")
        routed = HubClient(
            "http://127.0.0.1:1", TOKEN, speech_engine="local", router_label="small at localhost"
        )
        self.assertEqual(routed._events_query(), "?speech=local&router=small%20at%20localhost")


if __name__ == "__main__":
    unittest.main()
