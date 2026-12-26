//! Deterministic queued [`CommandRunner`] for hermetic GitHub bridge tests.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use bridge_connectors::{CommandOutput, CommandRunner};
use bridge_core::{BridgeError, BridgeResult};

/// Recorded command invocation captured by [`FakeCommandRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<String>,
}

/// Scripted [`CommandRunner`] returning queued responses without touching live GitHub.
pub struct FakeCommandRunner {
    responses: Mutex<VecDeque<BridgeResult<CommandOutput>>>,
    calls: Mutex<Vec<RecordedCommand>>,
}

impl FakeCommandRunner {
    #[must_use]
    pub fn new(responses: Vec<BridgeResult<CommandOutput>>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            calls: Mutex::new(Vec::new()),
        })
    }

    pub fn calls(&self) -> Vec<RecordedCommand> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl CommandRunner for FakeCommandRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        stdin: Option<&str>,
    ) -> BridgeResult<CommandOutput> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(RecordedCommand {
                program: program.to_string(),
                args: args.to_vec(),
                stdin: stdin.map(str::to_string),
            });
        self.responses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or_else(|| {
                Err(BridgeError::Connector(
                    "FakeCommandRunner ran out of scripted responses".to_string(),
                ))
            })
    }
}
