//! The voices the voice worker offers, and samples of them it makes for Settings.
//!
//! Both are held in memory: the worker says which voices it has each time it connects.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bridge_core::VoiceCatalog;
use tokio::sync::{broadcast, oneshot};
use uuid::Uuid;

/// Most samples being made at once.
const MAX_WAITING: usize = 4;

/// A sample for the worker to say.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PreviewRequest {
    /// What the worker answers to.
    pub preview_id: String,
    /// Voice to say it in.
    pub voice_id: String,
    /// What to say.
    pub text: String,
}

type Waiting = HashMap<String, oneshot::Sender<Vec<u8>>>;

/// The worker's voices and the samples being waited for.
#[derive(Debug)]
pub struct VoiceDirectory {
    catalog: Mutex<VoiceCatalog>,
    previews: broadcast::Sender<PreviewRequest>,
    waiting: Arc<Mutex<Waiting>>,
}

impl Default for VoiceDirectory {
    fn default() -> Self {
        Self {
            catalog: Mutex::default(),
            previews: broadcast::channel(MAX_WAITING).0,
            waiting: Arc::default(),
        }
    }
}

// Nothing is left half-written by a panic, so a poisoned lock is still good.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A sample asked for. Dropping it stops waiting.
pub struct Preview {
    id: String,
    /// The sample. Empty when the worker could not make it.
    pub audio: oneshot::Receiver<Vec<u8>>,
    waiting: Arc<Mutex<Waiting>>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        lock(&self.waiting).remove(&self.id);
    }
}

/// Why a sample could not be asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewRefused {
    /// No worker is listening.
    NoWorker,
    /// Too many are being made.
    Busy,
}

impl VoiceDirectory {
    /// What the worker last said it offers.
    #[must_use]
    pub fn catalog(&self) -> VoiceCatalog {
        lock(&self.catalog).clone()
    }

    /// Replaces what the worker offers.
    pub fn set_catalog(&self, catalog: VoiceCatalog) {
        *lock(&self.catalog) = catalog;
    }

    /// The samples to make, for the worker's events stream.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<PreviewRequest> {
        self.previews.subscribe()
    }

    /// Asks the worker for a sample.
    ///
    /// # Errors
    /// Returns why it was not asked.
    pub fn ask(&self, voice_id: &str, text: &str) -> Result<Preview, PreviewRefused> {
        let id = Uuid::new_v4().to_string();
        let (send, audio) = oneshot::channel();
        {
            let mut waiting = lock(&self.waiting);
            if waiting.len() >= MAX_WAITING {
                return Err(PreviewRefused::Busy);
            }
            waiting.insert(id.clone(), send);
        }
        let preview = Preview {
            id: id.clone(),
            audio,
            waiting: Arc::clone(&self.waiting),
        };
        self.previews
            .send(PreviewRequest {
                preview_id: id,
                voice_id: voice_id.to_string(),
                text: text.to_string(),
            })
            .map_err(|_| PreviewRefused::NoWorker)?;
        Ok(preview)
    }

    /// Hands a sample to whoever asked. `false` when nobody is waiting for it.
    #[must_use]
    pub fn answer(&self, preview_id: &str, audio: Vec<u8>) -> bool {
        lock(&self.waiting)
            .remove(preview_id)
            .is_some_and(|send| send.send(audio).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_needs_a_worker_and_is_answered_once() {
        let voices = VoiceDirectory::default();
        assert_eq!(
            voices.ask("a", "hello").err(),
            Some(PreviewRefused::NoWorker)
        );
        let mut worker = voices.subscribe();
        let mut preview = voices.ask("a", "hello").ok();
        let asked = worker.try_recv().into_iter();
        let id: String = asked.map(|asked| asked.preview_id).collect();
        assert!(voices.answer(&id, vec![1]));
        assert!(!voices.answer(&id, vec![2]));
        let heard = preview.as_mut().and_then(|p| p.audio.try_recv().ok());
        assert_eq!(heard, Some(vec![1]));
    }

    #[test]
    fn only_a_few_samples_are_made_at_once_and_giving_up_makes_room() {
        let voices = VoiceDirectory::default();
        let _worker = voices.subscribe();
        let mut asked: Vec<_> = (0..MAX_WAITING)
            .filter_map(|_| voices.ask("a", "hi").ok())
            .collect();
        assert_eq!(voices.ask("a", "hi").err(), Some(PreviewRefused::Busy));
        asked.pop();
        assert!(voices.ask("a", "hi").is_ok());
    }
}
