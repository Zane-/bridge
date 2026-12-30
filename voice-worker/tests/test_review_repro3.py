"""Third-round reproductions for PR #227 (f6247e46). Each test states the correct behaviour."""

from __future__ import annotations

import asyncio
import unittest
from datetime import datetime, timezone

from test_review_repro import LINE, GatedTts, config
from test_review_repro2 import Room, Server
from test_runtime_e2e import _InProcessHub, _make_call_dict, _wait_until

from bridge_voice_worker.runtime import VoiceWorkerRuntime
from bridge_voice_worker.vendors import FakeSttProvider


def fresh_call(*, humans=("zane",), agents=()):
    now = datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")
    call = _make_call_dict("call-1", humans=humans, agents=agents)
    call["started_at"] = now
    for participant in call["participants"]:
        participant["joined_at"] = now
    return call


class ReviewRepro3(unittest.TestCase):
    def drive(self, body, *, rooms, cfg=None, call=None):
        hub = _InProcessHub()
        hub.set_snapshot([call or fresh_call()])

        async def _run():
            rt = VoiceWorkerRuntime(cfg or config(), hub, rooms, FakeSttProvider(), GatedTts())
            stop = asyncio.Event()
            task = asyncio.create_task(rt.run(stop))
            try:
                await body(rt, hub)
            finally:
                stop.set()
                await asyncio.wait_for(asyncio.gather(task, return_exceptions=True), 5)

        asyncio.run(_run())

    def test_f_someone_still_connecting_to_a_new_call_is_not_reported_left(self):
        # Default settings: the person joined on the hub just now and needs 3 s to reach LiveKit.
        rooms = Server()

        async def body(rt, hub):
            await _wait_until(lambda: rooms.current is not None)
            await asyncio.sleep(3.0)
            print("\n[f] left reports in the first 3 s of a call:", hub.left_reports)
            self.assertEqual(hub.left_reports, [])

        self.drive(body, rooms=rooms)

    def test_g_speak_while_agents_connect_uses_one_connection(self):
        rooms = Server(agent_secs=0.2)

        async def body(rt, hub):
            await _wait_until(lambda: rooms.current is not None)
            await asyncio.sleep(0.05)  # the connection task is connecting the agent
            hub.push_event(
                "speak", {"speech_id": "s1", "call_id": "call-1", "agent_id": "neon-mac", "text": LINE}
            )
            await _wait_until(lambda: any(r["state"] == "finished" for _, _, r in hub.speech_reports))
            await asyncio.sleep(0.2)
            count = len(rooms.current.agents)
            print("\n[g] connections opened for agent:neon-mac:", count)
            self.assertEqual(count, 1)

        self.drive(body, rooms=rooms, call=fresh_call(agents=("neon-mac",)))

    def test_h_speak_while_the_worker_joins_is_not_failed(self):
        rooms = Server(join_secs=0.2)

        async def body(rt, hub):
            await _wait_until(lambda: rooms.opens == 1)
            hub.push_event(
                "speak", {"speech_id": "s1", "call_id": "call-1", "agent_id": "neon-mac", "text": LINE}
            )
            await asyncio.sleep(0.8)
            states = [r["state"] for _, _, r in hub.speech_reports]
            print("\n[h] speech states:", states)
            self.assertNotIn("failed", states)

        self.drive(body, rooms=rooms, call=fresh_call(agents=("neon-mac",)))

    def test_i_call_ending_during_a_join_leaves_no_open_room(self):
        rooms = Server(join_secs=0.2)

        async def body(rt, hub):
            await _wait_until(lambda: rooms.opens == 1)
            await asyncio.sleep(0.05)
            ended = fresh_call()
            ended["ended_at"] = ended["started_at"]
            hub.push_event("call_updated", {"call": ended})
            await asyncio.sleep(0.5)
            room: Room = rooms.rooms[0]
            print("\n[i] sessions:", set(rt.active_call_ids), "room closed:", room.closed)
            self.assertTrue(room.closed)

        self.drive(body, rooms=rooms)


if __name__ == "__main__":
    unittest.main()
