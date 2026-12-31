//! The protobuf contract and textproto loading.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor};

/// Types generated from `context_test.proto`.
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/bridge.conformance.v1.rs"));
}

const DESCRIPTORS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/descriptors.bin"));

/// The checked-in corpus this crate tests against.
#[must_use]
pub fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/context")
}

pub(crate) fn descriptor(name: &str) -> Result<MessageDescriptor, String> {
    static POOL: LazyLock<Result<DescriptorPool, String>> =
        LazyLock::new(|| DescriptorPool::decode(DESCRIPTORS).map_err(|e| e.to_string()));
    POOL.as_ref()?
        .get_message_by_name(&format!("bridge.conformance.v1.{name}"))
        .ok_or_else(|| format!("contract has no message named {name}"))
}

/// Parses protobuf text format. Unknown fields and enum values are errors.
fn parse<T: Message + Default>(message: &str, text: &str) -> Result<T, String> {
    DynamicMessage::parse_text_format(descriptor(message)?, text)
        .map_err(|e| e.to_string())?
        .transcode_to::<T>()
        .map_err(|e| e.to_string())
}

fn read<T: Message + Default>(message: &str, path: &Path) -> Result<T, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(message, &text).map_err(|e| format!("{}: {e}", path.display()))
}

fn textproto_files(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.is_dir() {
            textproto_files(&path, found)?;
        } else if path.extension().is_some_and(|ext| ext == "textproto") {
            found.push(path);
        }
    }
    Ok(())
}

/// Loads every case under `dir`, rejecting any that could pass without
/// checking anything.
///
/// # Errors
/// On an unreadable or malformed file, an invalid case, or a duplicate name.
pub fn load_cases(dir: &Path) -> Result<Vec<pb::TestCase>, String> {
    let mut files = Vec::new();
    textproto_files(dir, &mut files)?;
    files.sort();

    let mut names = BTreeSet::new();
    let mut cases = Vec::new();
    for file in files {
        let suite: pb::TestSuite = read("TestSuite", &file)?;
        for case in suite.cases {
            validate(&case)
                .map_err(|e| format!("{}: case '{}': {e}", file.display(), case.name))?;
            if !names.insert(case.name.clone()) {
                return Err(format!("duplicate case name '{}'", case.name));
            }
            cases.push(case);
        }
    }
    if cases.is_empty() {
        return Err(format!("no test cases under {}", dir.display()));
    }
    Ok(cases)
}

fn validate(case: &pb::TestCase) -> Result<(), String> {
    use pb::{Injection, Interface, request::Op, response::Result as Reply, step::Action};

    if case.name.is_empty() {
        return Err("has no name".into());
    }
    if case.interface() == Interface::Unspecified {
        return Err("has no interface".into());
    }
    // The raw numbers, because the typed accessor silently drops unknown ones.
    if case.inject.iter().any(|&fault| {
        matches!(
            Injection::try_from(fault),
            Err(_) | Ok(Injection::Unspecified)
        )
    }) {
        return Err("injects an unknown fault".into());
    }
    let mut checks = 0;
    for (index, step) in case.steps.iter().enumerate() {
        match &step.action {
            None => return Err(format!("step {index} has no action")),
            Some(Action::AdvanceMs(_)) if step.expect.is_some() => {
                return Err(format!("step {index} expects a response without a call"));
            }
            Some(Action::AdvanceMs(_)) => {}
            Some(Action::Call(request)) => {
                let fits = match &request.op {
                    None => return Err(format!("step {index} calls nothing")),
                    Some(Op::CachePut(_) | Op::CacheGet(_) | Op::Restart(_)) => {
                        case.interface() == Interface::Cache
                    }
                    Some(Op::SelectSkills(_)) => case.interface() == Interface::SkillSelector,
                };
                if !fits {
                    return Err(format!("step {index} calls another interface's operation"));
                }
                if request.now_ms != 0 {
                    return Err(format!(
                        "step {index} sets now_ms, which the runner overwrites"
                    ));
                }
                // An unknown mode would be dropped, leaving a skill in every mode.
                if let Some(Op::SelectSkills(select)) = &request.op
                    && select
                        .skills
                        .iter()
                        .any(|s| s.modes().count() != s.modes.len())
                {
                    return Err(format!("step {index} has a skill with an unknown mode"));
                }
                if let Some(expect) = &step.expect {
                    match &expect.result {
                        None => return Err(format!("step {index} has an empty expect")),
                        Some(Reply::SelectedSkills(selected)) if !selected.prompt.is_empty() => {
                            return Err(format!(
                                "step {index} expects prompt text, which is never compared"
                            ));
                        }
                        Some(_) => checks += 1,
                    }
                }
            }
        }
    }
    if checks == 0 {
        return Err("never states an expected response".into());
    }
    Ok(())
}

/// Loads the out-of-process implementations declared in `subjects.textproto`.
///
/// # Errors
/// On an unreadable or malformed file.
pub fn load_external_subjects(corpus: &Path) -> Result<Vec<pb::ExternalSubject>, String> {
    let file: pb::ExternalSubjects = read("ExternalSubjects", &corpus.join("subjects.textproto"))?;
    Ok(file.subjects)
}

/// Loads every performance profile under `corpus/perf`.
///
/// # Errors
/// On an unreadable or malformed file, or if there are no profiles.
pub fn load_perf_profiles(corpus: &Path) -> Result<Vec<pb::PerfProfile>, String> {
    let mut files = Vec::new();
    textproto_files(&corpus.join("perf"), &mut files)?;
    files.sort();
    let mut profiles = Vec::new();
    for file in files {
        profiles.extend(read::<pb::PerfSuite>("PerfSuite", &file)?.profiles);
    }
    if profiles.is_empty() {
        return Err(format!(
            "no performance profiles under {}",
            corpus.display()
        ));
    }
    Ok(profiles)
}
