//! Plays one case against one implementation.

use crate::{
    contract::pb::{self, response::Result as Reply, step::Action},
    registry::{Implementation, Subject},
};

/// Where the fake clock starts.
const EPOCH_MS: u64 = 1_700_000_000_000;

/// How a case went for one implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    /// The implementation cannot simulate a fault the case injects.
    Skipped(String),
    Failed(String),
}

/// Runs `case` against a fresh instance of `implementation`.
#[must_use]
pub fn run_case(case: &pb::TestCase, implementation: &Implementation) -> Outcome {
    let faults: Vec<pb::Injection> = case.inject().collect();
    if let Some(missing) = faults.iter().find(|f| !implementation.supports.contains(f)) {
        return Outcome::Skipped(format!("cannot simulate {}", missing.as_str_name()));
    }
    let outcome =
        (implementation.factory)(&faults).and_then(|mut subject| play(case, &mut *subject));
    match outcome {
        Ok(()) => Outcome::Passed,
        Err(reason) => Outcome::Failed(reason),
    }
}

fn play(case: &pb::TestCase, subject: &mut dyn Subject) -> Result<(), String> {
    let mut now_ms = EPOCH_MS;
    for (index, step) in case.steps.iter().enumerate() {
        match &step.action {
            Some(Action::AdvanceMs(ms)) => now_ms = now_ms.saturating_add(*ms),
            Some(Action::Call(call)) => {
                let mut request = call.clone();
                request.now_ms = now_ms;
                let response = subject
                    .call(&request)
                    .map_err(|e| format!("step {index}: {e}"))?;
                check(&request, step.expect.as_ref(), response)
                    .map_err(|e| format!("step {index}: {e}"))?;
            }
            None => return Err(format!("step {index} has no action")),
        }
    }
    Ok(())
}

pub(crate) fn check(
    request: &pb::Request,
    expected: Option<&pb::Response>,
    mut actual: pb::Response,
) -> Result<(), String> {
    check_invariants(request, &actual)?;
    if let Some(Reply::SelectedSkills(selected)) = &mut actual.result {
        selected.prompt.clear();
    }
    match expected {
        Some(expected) if *expected != actual => Err(format!(
            "expected {:?}, got {:?}",
            expected.result, actual.result
        )),
        None if matches!(actual.result, None | Some(Reply::Failure(_))) => {
            Err(format!("call failed: {:?}", actual.result))
        }
        _ => Ok(()),
    }
}

/// Rules that hold for every response, whatever a case expects.
fn check_invariants(request: &pb::Request, response: &pb::Response) -> Result<(), String> {
    let (Some(pb::request::Op::SelectSkills(select)), Some(Reply::SelectedSkills(selected))) =
        (&request.op, &response.result)
    else {
        return Ok(());
    };
    let chars = selected.prompt.chars().count();
    if chars > select.char_budget as usize {
        return Err(format!(
            "prompt is {chars} characters, over the budget of {}",
            select.char_budget
        ));
    }
    if selected.names.is_empty() != selected.prompt.is_empty() {
        return Err("prompt text and selected names disagree".into());
    }
    Ok(())
}
