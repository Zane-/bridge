//! The registered implementations: two cache approaches to compare, the skill
//! selector that ships today, and the adapter for out-of-process subjects.

use std::{
    collections::{BTreeSet, HashMap},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use bridge_core::{ProjectSkill, SkillMode, SkillSource, select_skills_for_mode};
use prost::Message;
use prost_reflect::{DynamicMessage, SerializeOptions};

use crate::{
    contract::{
        descriptor,
        pb::{self, request::Op, response::Result as Reply},
    },
    registry::{Implementation, Subject},
};

const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const CACHE_FAULTS: [pb::Injection; 2] = [
    pb::Injection::SnapshotSaveFails,
    pb::Injection::SnapshotCorrupt,
];

pub(crate) fn builtin() -> Vec<Implementation> {
    vec![
        cache::<ScanCache>("cache/scan"),
        cache::<DeadlineCache>("cache/deadline-index"),
        Implementation {
            id: "skills/bridge-core".into(),
            interface: pb::Interface::SkillSelector,
            supports: Vec::new(),
            factory: Box::new(|_| Ok(Box::new(CoreSelector))),
        },
    ]
}

fn reply(result: Reply) -> pb::Response {
    pb::Response {
        result: Some(result),
    }
}

// Cache

#[derive(Clone)]
struct Entry {
    value: String,
    deadline_ms: u64,
}

/// What a cache approach has to provide; restarts are shared.
trait Entries: Default + 'static {
    fn insert(&mut self, key: String, entry: Entry, now_ms: u64);
    fn get(&mut self, key: &str, now_ms: u64) -> Option<String>;
    fn dump(&self) -> Vec<(String, Entry)>;
}

/// Keeps expired entries until something reads them.
#[derive(Default)]
struct ScanCache(HashMap<String, Entry>);

impl Entries for ScanCache {
    fn insert(&mut self, key: String, entry: Entry, _now_ms: u64) {
        self.0.insert(key, entry);
    }

    fn get(&mut self, key: &str, now_ms: u64) -> Option<String> {
        if self.0.get(key)?.deadline_ms <= now_ms {
            self.0.remove(key);
            return None;
        }
        self.0.get(key).map(|e| e.value.clone())
    }

    fn dump(&self) -> Vec<(String, Entry)> {
        self.0.iter().map(|(k, e)| (k.clone(), e.clone())).collect()
    }
}

/// Orders entries by deadline and purges expired ones on every call, so memory
/// holds only live entries.
#[derive(Default)]
struct DeadlineCache {
    entries: HashMap<String, Entry>,
    deadlines: BTreeSet<(u64, String)>,
}

impl DeadlineCache {
    fn purge(&mut self, now_ms: u64) {
        while let Some((deadline, key)) = self.deadlines.pop_first() {
            if deadline > now_ms {
                self.deadlines.insert((deadline, key));
                break;
            }
            self.entries.remove(&key);
        }
    }
}

impl Entries for DeadlineCache {
    fn insert(&mut self, key: String, entry: Entry, now_ms: u64) {
        if let Some(old) = self.entries.get(&key) {
            self.deadlines.remove(&(old.deadline_ms, key.clone()));
        }
        self.deadlines.insert((entry.deadline_ms, key.clone()));
        self.entries.insert(key, entry);
        self.purge(now_ms);
    }

    fn get(&mut self, key: &str, now_ms: u64) -> Option<String> {
        self.purge(now_ms);
        self.entries.get(key).map(|e| e.value.clone())
    }

    fn dump(&self) -> Vec<(String, Entry)> {
        self.entries
            .iter()
            .map(|(k, e)| (k.clone(), e.clone()))
            .collect()
    }
}

/// The dependency that faults are injected into.
struct SnapshotStore {
    faults: Vec<pb::Injection>,
    saved: Option<String>,
}

impl SnapshotStore {
    fn save(&mut self, entries: &[(String, Entry)]) {
        if self.faults.contains(&pb::Injection::SnapshotSaveFails) {
            return;
        }
        let rows: Vec<_> = entries
            .iter()
            .map(|(k, e)| (k, &e.value, e.deadline_ms))
            .collect();
        let mut text = serde_json::json!(rows).to_string();
        if self.faults.contains(&pb::Injection::SnapshotCorrupt) {
            text.pop();
        }
        self.saved = Some(text);
    }

    /// Takes the snapshot, so it can never be loaded twice.
    fn load(&mut self) -> Vec<(String, Entry)> {
        let Some(text) = self.saved.take() else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<(String, String, u64)>>(&text)
            .unwrap_or_default()
            .into_iter()
            .map(|(key, value, deadline_ms)| (key, Entry { value, deadline_ms }))
            .collect()
    }
}

struct Cache<E> {
    entries: E,
    store: SnapshotStore,
}

fn cache<E: Entries>(id: &str) -> Implementation {
    Implementation {
        id: id.into(),
        interface: pb::Interface::Cache,
        supports: CACHE_FAULTS.to_vec(),
        factory: Box::new(|faults| {
            Ok(Box::new(Cache {
                entries: E::default(),
                store: SnapshotStore {
                    faults: faults.to_vec(),
                    saved: None,
                },
            }))
        }),
    }
}

impl<E: Entries> Subject for Cache<E> {
    fn call(&mut self, request: &pb::Request) -> Result<pb::Response, String> {
        let now = request.now_ms;
        Ok(match &request.op {
            Some(Op::CachePut(put)) => {
                let entry = Entry {
                    value: put.value.clone(),
                    deadline_ms: now.saturating_add(put.ttl_ms),
                };
                self.entries.insert(put.key.clone(), entry, now);
                reply(Reply::Done(pb::Done {}))
            }
            Some(Op::CacheGet(get)) => reply(Reply::CacheValue(pb::CacheValue {
                value: self.entries.get(&get.key, now),
            })),
            Some(Op::Restart(restart)) => {
                if restart.graceful {
                    self.store.save(&self.entries.dump());
                }
                self.entries = E::default();
                for (key, entry) in self.store.load() {
                    self.entries.insert(key, entry, now);
                }
                reply(Reply::Done(pb::Done {}))
            }
            _ => return Err("not a cache operation".into()),
        })
    }
}

// Skill selection

/// `select_skills_for_mode` as dispatch uses it today.
struct CoreSelector;

fn mode(mode: pb::Mode) -> Result<SkillMode, String> {
    match mode {
        pb::Mode::Build => Ok(SkillMode::Build),
        pb::Mode::Review => Ok(SkillMode::Review),
        pb::Mode::Plan => Ok(SkillMode::Plan),
        pb::Mode::HealthCheck => Ok(SkillMode::HealthCheck),
        pb::Mode::Unspecified => Err("mode is unspecified".into()),
    }
}

impl Subject for CoreSelector {
    fn call(&mut self, request: &pb::Request) -> Result<pb::Response, String> {
        let Some(Op::SelectSkills(select)) = &request.op else {
            return Err("not a skill selector operation".into());
        };
        let skills = select
            .skills
            .iter()
            .enumerate()
            .map(|(index, skill)| {
                Ok(ProjectSkill {
                    id: format!("{index:05}"),
                    project_slug: "conformance".into(),
                    name: skill.name.clone(),
                    description: String::new(),
                    modes: skill.modes().map(mode).collect::<Result<_, _>>()?,
                    body: skill.body.clone(),
                    enabled: !skill.disabled,
                    source: match skill.origin() {
                        pb::Origin::Admin => SkillSource::Admin,
                        pb::Origin::Repo => SkillSource::Repo,
                    },
                    path: None,
                    created_by: None,
                    created_at: None,
                    updated_at: None,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let selected =
            select_skills_for_mode(&skills, mode(select.mode())?, select.char_budget as usize);
        Ok(reply(Reply::SelectedSkills(pb::SelectedSkills {
            names: selected.active_names,
            truncated: selected.truncated_names,
            dropped: u32::try_from(selected.dropped_count).map_err(|e| e.to_string())?,
            prompt: selected.prompt_section,
        })))
    }
}

// Out-of-process subjects

/// Speaks one JSON message per line with a child process.
struct Process {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
}

fn to_json(message: &str, value: &impl Message) -> Result<String, String> {
    let mut dynamic = DynamicMessage::new(descriptor(message)?);
    dynamic.transcode_from(value).map_err(|e| e.to_string())?;
    let options = SerializeOptions::new()
        .use_proto_field_name(true)
        .stringify_64_bit_integers(false);
    let mut serializer = serde_json::Serializer::new(Vec::new());
    dynamic
        .serialize_with_options(&mut serializer, &options)
        .map_err(|e| e.to_string())?;
    String::from_utf8(serializer.into_inner()).map_err(|e| e.to_string())
}

fn response_from_json(line: &str) -> Result<pb::Response, String> {
    let mut deserializer = serde_json::Deserializer::from_str(line);
    let dynamic = DynamicMessage::deserialize(descriptor("Response")?, &mut deserializer)
        .map_err(|e| format!("bad response '{line}': {e}"))?;
    deserializer.end().map_err(|e| e.to_string())?;
    dynamic.transcode_to().map_err(|e| e.to_string())
}

impl Process {
    fn spawn(dir: &Path, command: &[String], setup: &pb::Setup) -> Result<Self, String> {
        let (program, args) = command.split_first().ok_or("empty command")?;
        let mut child = Command::new(program)
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start {program}: {e}"))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("child has no pipes".into());
        };
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut process = Self {
            child,
            stdin,
            lines,
        };
        process.send(&to_json("Setup", setup)?)?;
        Ok(process)
    }

    fn send(&mut self, line: &str) -> Result<(), String> {
        writeln!(self.stdin, "{line}")
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("subject stopped reading: {e}"))
    }
}

impl Subject for Process {
    fn call(&mut self, request: &pb::Request) -> Result<pb::Response, String> {
        self.send(&to_json("Request", request)?)?;
        let line = self
            .lines
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|e| format!("no reply from subject: {e}"))?;
        response_from_json(&line)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // The child may already have exited; either way it must not outlive the case.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn process(
    corpus: &Path,
    external: pb::ExternalSubject,
) -> Result<Implementation, String> {
    let interface = external.interface();
    if external.id.is_empty() || external.command.is_empty() {
        return Err("an external subject needs an id and a command".into());
    }
    if interface == pb::Interface::Unspecified {
        return Err(format!("{}: has no interface", external.id));
    }
    let dir: PathBuf = corpus.to_path_buf();
    let supports: Vec<pb::Injection> = external.supports().collect();
    let command = external.command;
    Ok(Implementation {
        id: external.id,
        interface,
        supports,
        factory: Box::new(move |faults| {
            let setup = pb::Setup {
                interface: interface.into(),
                inject: faults.iter().map(|&f| f.into()).collect(),
            };
            Ok(Box::new(Process::spawn(&dir, &command, &setup)?))
        }),
    })
}
