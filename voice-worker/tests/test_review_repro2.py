"""Second-round reproductions for PR #227 (8c0b6c38). Each test states the correct behaviour."""

from __future__ import annotations

import asyncio
import unittest

from test_review_repro import LINE, GatedTts, config, fake_rtc
from test_runtime_e2e import _FakeAgentPublisher, _InProcessHub, _make_call_dict, _wait_until

from bridge_voice_worker.room import LiveKitCallRoomFactory
from bridge_voice_worker.runtime import VoiceWorkerRuntime
from bridge_voice_worker.vendors import FakeSttProvider


class Server:
    """One LiveKit room: a second `worker` connection disconnects the first."""

    def __init__(self, *, fail_first=0, join_secs=0.0, agent_secs=0.0):
        self.fail, self.join_secs, self.agent_secs = fail_first, join_secs, agent_secs
        self.opens, self.current, self.rooms = 0, None, []

    async def open_call_room(self, call, ticket):
        self.opens += 1
        room = Room(self, fail=self.opens <= self.fail)
        self.rooms.append(room)
        return room


class Room:
    def __init__(self, server, fail):
        self.server, self.fail = server, fail
        self.closed = self.live = False
        self.agents = []

    async def start(self, on_human_track, on_human_left, on_disconnected=None):
        self.on_left, self.on_disconnected = on_human_left, on_disconnected
        await asyncio.sleep(self.server.join_secs)
        if self.fail:
            raise RuntimeError("livekit restarting")
        previous, self.server.current, self.live = self.server.current, self, True
        if previous is not None and previous.live:
            previous.drop()

    def drop(self):
        self.live = False
        if self.server.current is self:
            self.server.current = None
        if self.on_disconnected and not self.closed:
            self.on_disconnected()

    def has_remote_identity(self, identity):
        return False

    async def connect_agent(self, agent_id, ticket):
        await asyncio.sleep(self.server.agent_secs)
        pub = _FakeAgentPublisher(agent_id)
        self.agents.append(pub)
        return pub

    async def disconnect_agent(self, agent_id):
        pass

    async def close(self):
        self.closed, self.live = True, False
        for pub in self.agents:
            await pub.close()


class ReviewRepro2(unittest.TestCase):
    def drive(self, body, *, rooms, tts=None, cfg=None):
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1", humans=("zane", "kim"))])

        async def _run():
            rt = VoiceWorkerRuntime(cfg or config(), hub, rooms, FakeSttProvider(), tts or GatedTts())
            stop = asyncio.Event()
            task = asyncio.create_task(rt.run(stop))
            try:
                await _wait_until(lambda: bool(hub.status_reports))
                await body(rt, hub)
            finally:
                stop.set()
                await asyncio.wait_for(asyncio.gather(task, return_exceptions=True), 5)

        asyncio.run(_run())

    def test_a_call_update_during_a_retry_joins_once(self):
        rooms = Server(fail_first=1, join_secs=0.1)

        async def body(rt, hub):
            await _wait_until(lambda: rooms.opens == 2)  # the retry is now joining
            hub.push_event("call_updated", {"call": _make_call_dict("call-1", humans=("zane", "kim", "lee"))})
            await asyncio.sleep(1.0)
            early = rooms.opens
            await asyncio.sleep(2.0)
            live = [r for r in rooms.rooms if r.live]
            print(f"\n[a] joins after 1s: {early}, after 3s: {rooms.opens}, live: {len(live)}")
            self.assertEqual(rooms.opens, early, "the worker keeps rejoining")
            self.assertLessEqual(rooms.opens, 3)

        self.drive(body, rooms=rooms)

    def test_b_drop_while_agents_connect_is_retried(self):
        rooms = Server(fail_first=1, agent_secs=0.2)

        async def body(rt, hub):
            await _wait_until(lambda: rooms.current is not None)
            await asyncio.sleep(0.05)  # the retry task is connecting agents
            rooms.current.drop()
            await asyncio.sleep(1.5)
            print("\n[b] joins:", rooms.opens, "connected:", rooms.current is not None, hub.status_reports[-1][1])
            self.assertIsNotNone(rooms.current)

        self.drive(body, rooms=rooms)

    def test_c_dropped_room_and_its_agents_are_closed(self):
        rooms = Server()

        async def body(rt, hub):
            await _wait_until(lambda: len(rooms.rooms[0].agents) == 2)
            await asyncio.sleep(0.05)
            old = rooms.rooms[0]
            old.drop()
            await _wait_until(lambda: rooms.opens == 2)
            await asyncio.sleep(0.2)
            print("\n[c] old agent connections closed:", [p.closed for p in old.agents])
            self.assertTrue(all(p.closed for p in old.agents))

        self.drive(body, rooms=rooms)

    def test_d_failed_speech_leaves_no_audio_playing(self):
        sources = []
        rooms = LiveKitCallRoomFactory(fake_rtc(sources))

        async def body(rt, hub):
            hub.push_event("speak", {"speech_id": "s1", "call_id": "call-1", "agent_id": "neon-mac", "text": LINE})
            await _wait_until(lambda: any(r["state"] == "failed" for _, _, r in hub.speech_reports))
            await asyncio.sleep(0.05)
            hub.push_event("stop_speech", {"speech_id": "s1"})
            await asyncio.sleep(0.1)
            print("\n[d] after failed + stop, still queued (s):", sources[0].queued_duration)
            self.assertEqual(sources[0].queued, 0)

        self.drive(body, rooms=rooms, tts=GatedTts(stall_after=3), cfg=config(tts_chunk_timeout_secs=0.1))

    def test_e_no_left_report_while_the_worker_cannot_see_the_room(self):
        rooms = Server()

        async def body(rt, hub):
            await _wait_until(lambda: rooms.current is not None)
            room = rooms.current
            rooms.fail = 99  # LiveKit is down, so the worker cannot rejoin
            room.on_left("zane")
            room.on_left("kim")
            room.drop()
            await asyncio.sleep(0.6)
            print("\n[e] left reports while disconnected:", hub.left_reports)
            self.assertEqual(hub.left_reports, [])

        self.drive(body, rooms=rooms, cfg=config(participant_left_grace_secs=0.2))


if __name__ == "__main__":
    unittest.main()
