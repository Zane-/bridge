//! The floor of a call: who may speak, when a draft goes stale and what the router may pick.

use bridge_core::{
    AgentCallUsage, BridgeError, BridgeStore, Call, CallHand, HandReason, HandReply, HandState,
    HeardLine, MAX_UNPROMPTED_DRAFTS, ParticipantKind, RouteAsk, RouteDecision, Speech,
    SpeechCommand, SpeechReport, SpeechState, UpsertProject,
};
use rusqlite::params;
use tokio::sync::broadcast::Receiver;

use super::ago;
use crate::SqliteStore;

struct Room {
    store: SqliteStore,
    worker: Receiver<SpeechCommand>,
    call: String,
}

/// A call with one person and the agents `builder` and `scout`.
async fn room() -> Room {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .upsert_project(UpsertProject {
            slug: "alpha".to_string(),
            name: "alpha".to_string(),
            repo: None,
            default_branch: None,
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .unwrap();
    let worker = store.subscribe_speech();
    let (call, _) = store.start_call("alpha", "", "owner").await.unwrap();
    for (handle, kind) in [
        ("owner", ParticipantKind::Human),
        ("builder", ParticipantKind::Agent),
        ("scout", ParticipantKind::Agent),
    ] {
        store.join_call(&call.id, handle, kind).await.unwrap();
    }
    Room {
        store,
        worker,
        call: call.id,
    }
}

impl Room {
    async fn says(&self, text: &str) {
        self.store
            .heard_call_line(
                &self.call,
                HeardLine {
                    speaker: "owner".to_string(),
                    utterance_id: uuid::Uuid::new_v4().to_string(),
                    text: text.to_string(),
                    is_final: true,
                    started_at_ms: 0,
                },
            )
            .await
            .unwrap();
    }

    async fn now(&self) -> Call {
        self.store.get_call(&self.call).await.unwrap().unwrap()
    }

    async fn hand(&self, agent: &str) -> Option<CallHand> {
        self.now()
            .await
            .hands
            .into_iter()
            .find(|h| h.agent_id == agent)
    }

    async fn submit(&self, agent: &str, preview: &str, text: Option<&str>) {
        let request_id = self.hand(agent).await.unwrap().request_id;
        let reply = HandReply {
            request_id,
            preview: preview.to_string(),
            text: text.map(ToString::to_string),
        };
        self.store
            .submit_call_hand(&self.call, agent, reply)
            .await
            .unwrap();
    }

    async fn report(&self, speech: &Speech, state: SpeechState, played: Option<usize>) {
        let report = SpeechReport {
            state,
            played_chars: played,
        };
        self.store
            .report_speech(&self.call, &speech.speech_id, report)
            .await
            .unwrap();
    }

    async fn sql(&self, statement: &'static str, value: String) {
        self.store
            .with_conn(move |conn| {
                conn.execute(statement, params![value]).unwrap();
                Ok(())
            })
            .await
            .unwrap();
    }

    /// Puts up `builder`'s hand with a draft, the way the router's pick does.
    async fn raise(&self) {
        let call = self.call.clone();
        self.store
            .with_conn(move |conn| super::request_draft(conn, &call, "builder"))
            .await
            .unwrap();
        self.submit("builder", "About the build", Some("It is green."))
            .await;
    }

    /// What the worker has been sent since the last look.
    fn sent(&mut self) -> Vec<SpeechCommand> {
        std::iter::from_fn(|| self.worker.try_recv().ok()).collect()
    }

    fn spoken(&mut self) -> Vec<Speech> {
        self.sent()
            .into_iter()
            .filter_map(|command| match command {
                SpeechCommand::Speak(speech) => Some(speech),
                _ => None,
            })
            .collect()
    }

    /// Lets the pause and the gap between questions pass, then ticks.
    async fn pause(&mut self) -> Option<RouteAsk> {
        self.sql("UPDATE call_routing SET heard_at = ?1", ago(5))
            .await;
        self.sql("UPDATE call_routing SET asked_at = ?1", ago(15))
            .await;
        self.store.tick_voice_floors().await.unwrap();
        self.sent().into_iter().find_map(|command| match command {
            SpeechCommand::Route(ask) => Some(ask),
            _ => None,
        })
    }
}

#[tokio::test]
async fn a_raised_hand_is_silent_until_called_on() {
    let mut room = room().await;
    room.raise().await;
    let hand = room.hand("builder").await.unwrap();
    assert_eq!(hand.state, HandState::Raised);
    assert_eq!(hand.preview.as_deref(), Some("About the build"));
    assert!(hand.ready);
    assert!(room.spoken().is_empty(), "nobody called on it");
    assert!(
        room.store
            .request_speech(&room.call, "builder", "Let me in.", None)
            .await
            .is_err()
    );

    room.store
        .call_on_agent(&room.call, "builder")
        .await
        .unwrap();
    let spoken = room.spoken();
    assert_eq!(spoken.len(), 1);
    assert_eq!(spoken[0].text, "It is green.");
    assert_eq!(room.hand("builder").await, None);
    assert_eq!(room.now().await.speaking.as_deref(), Some("builder"));

    room.report(&spoken[0], SpeechState::Started, None).await;
    let latency = room.now().await.latency.unwrap();
    assert_eq!(latency.prepared_starts, 1);
    assert_eq!(latency.over_target, 0);
}

#[tokio::test]
async fn a_passing_mention_does_not_give_the_floor() {
    let room = room().await;
    room.says("I asked the builder about this yesterday").await;
    assert_eq!(room.hand("builder").await, None);

    room.says("Builder, is the build green?").await;
    let hand = room.hand("builder").await.unwrap();
    assert_eq!(hand.state, HandState::Called);
    assert_eq!(hand.reason, HandReason::Addressed);
    assert_eq!(room.hand("scout").await, None);
}

#[tokio::test]
async fn one_agent_speaks_at_a_time() {
    let mut room = room().await;
    for agent in ["builder", "scout"] {
        room.store.call_on_agent(&room.call, agent).await.unwrap();
    }
    for (agent, text) in [("builder", "First."), ("scout", "Second.")] {
        room.store
            .request_speech(&room.call, agent, text, None)
            .await
            .unwrap();
    }
    let first = room.spoken();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].text, "First.");

    room.report(&first[0], SpeechState::Finished, None).await;
    let second = room.spoken();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].text, "Second.");
}

#[tokio::test]
async fn an_interrupt_stops_the_speaker_and_holds_the_queue() {
    let mut room = room().await;
    for agent in ["builder", "scout"] {
        room.store.call_on_agent(&room.call, agent).await.unwrap();
        room.store
            .request_speech(&room.call, agent, "Something.", None)
            .await
            .unwrap();
    }
    let speaking = room.spoken().remove(0);
    room.store.interrupt_call(&room.call).await.unwrap();
    assert_eq!(
        room.sent(),
        [SpeechCommand::Stop {
            speech_id: speaking.speech_id.clone()
        }]
    );
    room.report(&speaking, SpeechState::Interrupted, Some(3))
        .await;
    assert!(room.spoken().is_empty(), "the queue is held");
    let held = room.hand("scout").await.unwrap();
    assert_eq!(held.state, HandState::Raised);
    assert_eq!(room.hand("builder").await, None);
}

#[tokio::test]
async fn a_reply_cut_off_before_it_was_heard_goes_back_up() {
    let mut room = room().await;
    room.raise().await;
    room.store
        .call_on_agent(&room.call, "builder")
        .await
        .unwrap();
    let speech = room.spoken().remove(0);
    room.report(&speech, SpeechState::Interrupted, Some(0))
        .await;
    let hand = room.hand("builder").await.unwrap();
    assert_eq!(hand.state, HandState::Raised);
    assert!(hand.ready);
}

#[tokio::test]
async fn a_draft_the_talk_moved_past_is_redrafted_only_if_called_on() {
    let mut room = room().await;
    room.raise().await;
    let drafted = room.hand("builder").await.unwrap();
    for line in ["So", "next the release", "who is on it", "I can take that"] {
        room.says(line).await;
    }
    let stale = room.hand("builder").await.unwrap();
    assert!(stale.stale);
    assert_eq!(stale.request_id, drafted.request_id);

    room.store
        .call_on_agent(&room.call, "builder")
        .await
        .unwrap();
    assert!(room.spoken().is_empty(), "the old draft is not said");
    let asked = room.hand("builder").await.unwrap();
    assert_eq!(asked.state, HandState::Called);
    assert!(!asked.ready);
    assert_ne!(asked.request_id, drafted.request_id);
}

#[tokio::test]
async fn an_old_draft_goes_stale_with_time() {
    let room = room().await;
    room.raise().await;
    room.sql("UPDATE call_hands SET raised_at = ?1", ago(600))
        .await;
    room.store.tick_voice_floors().await.unwrap();
    assert!(room.hand("builder").await.unwrap().stale);
}

#[tokio::test]
async fn a_dismissed_request_takes_no_reply() {
    let room = room().await;
    room.store
        .call_on_agent(&room.call, "builder")
        .await
        .unwrap();
    let request_id = room.hand("builder").await.unwrap().request_id;
    room.store
        .dismiss_call_hand(&room.call, "builder")
        .await
        .unwrap();
    let late = room
        .store
        .request_speech(&room.call, "builder", "Too late.", Some(&request_id))
        .await;
    assert!(matches!(late, Err(BridgeError::Conflict(_))), "{late:?}");
}

/// Spends `builder`'s reply budget without its runner recording usage.
async fn spend(room: &Room) {
    room.sql(
        "UPDATE call_participants SET replies_used = reply_budget WHERE agent_id = ?1",
        "builder".to_string(),
    )
    .await;
}

fn usage(replies_used: u32) -> AgentCallUsage {
    AgentCallUsage {
        session_id: "s1".to_string(),
        session_cost_usd: None,
        replies_used,
        reply_budget: 1,
    }
}

#[tokio::test]
async fn an_agent_with_no_reply_left_cannot_speak_through_its_hand() {
    let mut room = room().await;
    room.store
        .call_on_agent(&room.call, "builder")
        .await
        .unwrap();
    spend(&room).await;
    let reply = HandReply {
        request_id: room.hand("builder").await.unwrap().request_id,
        preview: String::new(),
        text: Some("One more.".to_string()),
    };
    let sent = room
        .store
        .submit_call_hand(&room.call, "builder", reply.clone())
        .await;
    assert!(matches!(sent, Err(BridgeError::Conflict(_))), "{sent:?}");
    assert!(room.spoken().is_empty(), "nothing was released");

    // Passing takes the hand down instead of asking again.
    let pass = HandReply {
        text: None,
        ..reply
    };
    room.store
        .submit_call_hand(&room.call, "builder", pass)
        .await
        .unwrap();
    assert_eq!(room.hand("builder").await, None);
}

#[tokio::test]
async fn calling_on_a_stale_hand_with_no_reply_left_says_why() {
    let room = room().await;
    room.raise().await;
    room.sql("UPDATE call_hands SET raised_at = ?1", ago(600))
        .await;
    room.store.tick_voice_floors().await.unwrap();
    spend(&room).await;
    let called = room.store.call_on_agent(&room.call, "builder").await;
    assert!(
        matches!(called, Err(BridgeError::Conflict(_))),
        "{called:?}"
    );
}

#[tokio::test]
async fn recording_the_last_reply_takes_down_a_hand_nothing_will_answer() {
    let room = room().await;
    room.raise().await;
    room.store
        .record_agent_call_usage(&room.call, "builder", usage(1))
        .await
        .unwrap();
    // A draft already paid for stays, and can still be called on.
    assert!(room.hand("builder").await.unwrap().ready);

    // Called on mid-draft, then passing before its usage is recorded, asks once more.
    let call = room.call.clone();
    room.store
        .with_conn(move |conn| super::request_draft(conn, &call, "scout"))
        .await
        .unwrap();
    room.store.call_on_agent(&room.call, "scout").await.unwrap();
    room.submit("scout", "", None).await;
    assert!(!room.hand("scout").await.unwrap().ready);
    room.store
        .record_agent_call_usage(&room.call, "scout", usage(1))
        .await
        .unwrap();
    assert_eq!(room.hand("scout").await, None);
}

#[tokio::test]
async fn an_unsettled_speech_does_not_keep_interrupt_from_stopping_writers() {
    let mut room = room().await;
    room.store
        .call_on_agent(&room.call, "builder")
        .await
        .unwrap();
    room.store
        .request_speech(&room.call, "builder", "Stuck.", None)
        .await
        .unwrap();
    let stuck = room.spoken().remove(0);
    room.sql("UPDATE call_speeches SET created_at = ?1", ago(600))
        .await;
    room.store.call_on_agent(&room.call, "scout").await.unwrap();

    room.store.interrupt_call(&room.call).await.unwrap();
    assert_eq!(room.hand("scout").await, None);
    // It may only be very long, so it is still told to stop.
    assert_eq!(
        room.sent(),
        [SpeechCommand::Stop {
            speech_id: stuck.speech_id
        }]
    );
}

#[tokio::test]
async fn the_router_is_asked_only_at_a_pause_and_held_to_the_limits() {
    let mut room = room().await;
    let line = "we should look at why the nightly release keeps failing on the mac runner";
    room.says(line).await;
    assert_eq!(room.pause().await, None, "no router is connected");

    let _worker = room.store.connect_voice_worker(None);
    room.store.set_voice_router(Some("acme".to_string()));
    assert_eq!(room.now().await.router.as_deref(), Some("acme"));
    room.sql("UPDATE call_routing SET heard_at = ?1", ago(0))
        .await;
    room.store.tick_voice_floors().await.unwrap();
    assert!(room.sent().is_empty(), "still talking");

    let ask = room.pause().await.unwrap();
    assert_eq!(ask.lines.len(), 1);
    assert_eq!(ask.agents.len(), 2);
    assert_eq!(room.pause().await, None, "nothing new was said");

    let decision = RouteDecision {
        wake: vec!["builder".to_string(), "stranger".to_string()],
        withdraw: Vec::new(),
    };
    room.store
        .answer_call_route(&room.call, &ask.route_id, decision.clone())
        .await
        .unwrap();
    let hand = room.hand("builder").await.unwrap();
    assert_eq!(hand.state, HandState::Drafting);
    assert_eq!(hand.reason, HandReason::Router);
    assert_eq!(room.now().await.hands.len(), 1);
    let again = room
        .store
        .answer_call_route(&room.call, &ask.route_id, decision)
        .await;
    assert!(matches!(again, Err(BridgeError::Conflict(_))), "{again:?}");

    // A dismissed agent cools down, so only the other one is offered.
    room.store
        .dismiss_call_hand(&room.call, "builder")
        .await
        .unwrap();
    room.says(line).await;
    let ask = room.pause().await.unwrap();
    let offered: Vec<_> = ask.agents.iter().map(|a| a.agent_id.as_str()).collect();
    assert_eq!(offered, ["scout"]);

    room.sql(
        "UPDATE call_routing SET route_id = NULL, unprompted = ?1",
        MAX_UNPROMPTED_DRAFTS.to_string(),
    )
    .await;
    room.says(line).await;
    assert_eq!(room.pause().await, None, "the call's cap is spent");
}

#[tokio::test]
async fn a_line_that_addresses_an_agent_never_reaches_the_router() {
    let mut room = room().await;
    let _worker = room.store.connect_voice_worker(None);
    room.store.set_voice_router(Some("acme".to_string()));
    room.says("Builder, can you tell us why the nightly release keeps failing?")
        .await;
    assert_eq!(room.pause().await, None);
}

#[tokio::test]
async fn the_router_leaves_an_agent_alone_after_it_has_spoken() {
    let line = "we should look at why the nightly release keeps failing on the mac runner";
    let offered = |ask: RouteAsk| {
        ask.agents
            .into_iter()
            .map(|a| a.agent_id)
            .collect::<Vec<_>>()
    };
    let mut room = room().await;
    let _worker = room.store.connect_voice_worker(None);
    room.store.set_voice_router(Some("acme".to_string()));
    room.raise().await;
    room.store
        .call_on_agent(&room.call, "builder")
        .await
        .unwrap();
    let speech = room.spoken().remove(0);
    room.report(&speech, SpeechState::Finished, None).await;

    room.says(line).await;
    assert_eq!(offered(room.pause().await.unwrap()), ["scout"]);

    // Once the cooldown is over it can be picked again.
    room.sql("UPDATE call_participants SET cooled_at = ?1", ago(60))
        .await;
    room.sql(
        "UPDATE call_routing SET route_id = NULL, asked_at = ?1",
        ago(60),
    )
    .await;
    room.says(line).await;
    assert_eq!(offered(room.pause().await.unwrap()), ["builder", "scout"]);
}
