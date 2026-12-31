//! Every case against every registered implementation.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    path::PathBuf,
};

use bridge_conformance::{
    Implementation, Outcome, Registry, Subject, corpus_dir, load_cases, load_perf_profiles, pb,
    render_perf, run_case, run_profile,
};

#[test]
fn every_implementation_passes_every_case() -> Result<(), String> {
    let cases = load_cases(&corpus_dir().join("cases"))?;
    let registry = Registry::standard(&corpus_dir())?;
    let mut failures = Vec::new();
    let mut table = String::from("| Case | Implementation | Result |\n|---|---|---|\n");
    let mut exercised = HashSet::new();

    for case in &cases {
        let mut ran = 0;
        for implementation in registry.of(case.interface()) {
            let outcome = run_case(case, implementation);
            // Writing to a String cannot fail.
            let _ = writeln!(
                table,
                "| {} | {} | {outcome:?} |",
                case.name, implementation.id
            );
            if !matches!(outcome, Outcome::Skipped(_)) {
                ran += 1;
                exercised.insert(implementation.id.as_str());
            }
            if let Outcome::Failed(reason) = outcome {
                failures.push(format!("{} on {}: {reason}", case.name, implementation.id));
            }
        }
        if ran == 0 {
            failures.push(format!("{}: no implementation ran it", case.name));
        }
    }
    for implementation in registry.all() {
        if !exercised.contains(implementation.id.as_str()) {
            failures.push(format!("{}: no case ran it", implementation.id));
        }
    }

    println!("{table}");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

/// A cache that forgets about TTLs and restarts: the runner has to notice.
struct NeverExpires(HashMap<String, String>);

impl Subject for NeverExpires {
    fn call(&mut self, request: &pb::Request) -> Result<pb::Response, String> {
        use pb::{request::Op, response::Result as Reply};
        let result = match &request.op {
            Some(Op::CachePut(put)) => {
                self.0.insert(put.key.clone(), put.value.clone());
                Reply::Done(pb::Done {})
            }
            Some(Op::CacheGet(get)) => Reply::CacheValue(pb::CacheValue {
                value: self.0.get(&get.key).cloned(),
            }),
            _ => Reply::Done(pb::Done {}),
        };
        Ok(pb::Response {
            result: Some(result),
        })
    }
}

#[test]
fn a_broken_implementation_is_caught() -> Result<(), String> {
    let broken = Implementation {
        id: "cache/never-expires".into(),
        interface: pb::Interface::Cache,
        supports: Vec::new(),
        factory: Box::new(|_| Ok(Box::new(NeverExpires(HashMap::new())))),
    };
    let failed: Vec<String> = load_cases(&corpus_dir().join("cases"))?
        .iter()
        .filter(|case| matches!(run_case(case, &broken), Outcome::Failed(_)))
        .map(|case| case.name.clone())
        .collect();

    for name in [
        "cache.hit_until_the_ttl_elapses",
        "cache.zero_ttl_is_already_expired",
        "cache.crash_starts_empty",
    ] {
        assert!(
            failed.iter().any(|f| f == name),
            "{name} passed a broken cache"
        );
    }
    Ok(())
}

/// An empty scratch directory for a deliberately bad corpus.
fn scratch_dir(label: &str) -> Result<PathBuf, String> {
    let dir =
        std::env::temp_dir().join(format!("bridge-conformance-{}-{label}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// An implementation that answers nothing.
struct Mute;

impl Subject for Mute {
    fn call(&mut self, _request: &pb::Request) -> Result<pb::Response, String> {
        Ok(pb::Response { result: None })
    }
}

#[test]
fn workloads_that_could_pass_vacuously_are_rejected() -> Result<(), String> {
    let corpus = scratch_dir("perf")?;
    std::fs::create_dir_all(corpus.join("perf")).map_err(|e| e.to_string())?;
    let loaded = load_perf_profiles(&corpus);
    std::fs::remove_dir_all(&corpus).map_err(|e| e.to_string())?;
    assert!(loaded.is_err(), "accepted a corpus with no profiles");

    let mut registry = Registry::default();
    registry.register(Implementation {
        id: "cache/mute".into(),
        interface: pb::Interface::Cache,
        supports: Vec::new(),
        factory: Box::new(|_| Ok(Box::new(Mute))),
    })?;
    let workload = pb::CacheWorkload {
        keys: 1,
        value_bytes: 1,
        read_percent: 50,
        ttl_ms: 1,
    };
    for (operations, reason) in [(0, "runs no operations"), (1, "call failed")] {
        let profile = pb::PerfProfile {
            name: "p".into(),
            seed: 1,
            operations,
            workload: Some(pb::perf_profile::Workload::Cache(workload)),
        };
        let error = run_profile(&profile, &registry).err().unwrap_or_default();
        assert!(error.contains(reason), "{operations} operations: {error:?}");
    }
    Ok(())
}

#[test]
fn cases_that_could_pass_vacuously_are_rejected() -> Result<(), String> {
    let bad = [
        // Misspelled field.
        r#"cases { name: "a" interfase: INTERFACE_CACHE }"#,
        // Never checks anything.
        r#"cases { name: "a" interface: INTERFACE_CACHE steps { call { cache_get {} } } }"#,
        // Another interface's operation.
        r#"cases { name: "a" interface: INTERFACE_CACHE
             steps { call { select_skills {} } expect { done {} } } }"#,
        // An expectation that names no result.
        r#"cases { name: "a" interface: INTERFACE_CACHE
             steps { call { cache_get {} } expect {} } }"#,
        // A time the runner would overwrite.
        r#"cases { name: "a" interface: INTERFACE_CACHE
             steps { call { now_ms: 5 cache_get {} } expect { cache_value {} } } }"#,
        // Prompt text is never compared.
        r#"cases { name: "a" interface: INTERFACE_SKILL_SELECTOR
             steps { call { select_skills {} } expect { selected_skills { prompt: "x" } } } }"#,
        // Faults no implementation has heard of.
        r#"cases { name: "a" interface: INTERFACE_CACHE inject: INJECTION_UNSPECIFIED
             steps { call { cache_get {} } expect { cache_value {} } } }"#,
        r#"cases { name: "a" interface: INTERFACE_CACHE inject: 99
             steps { call { cache_get {} } expect { cache_value {} } } }"#,
        // A mode that would be dropped.
        r#"cases { name: "a" interface: INTERFACE_SKILL_SELECTOR
             steps { call { select_skills { skills { modes: 99 } } }
                     expect { selected_skills {} } } }"#,
    ];
    for (index, text) in bad.iter().enumerate() {
        let dir = scratch_dir(&index.to_string())?;
        std::fs::write(dir.join("bad.textproto"), text).map_err(|e| e.to_string())?;
        let loaded = load_cases(&dir);
        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
        assert!(loaded.is_err(), "accepted: {text}");
    }
    Ok(())
}

/// Run with `--release -- --nocapture` for numbers worth comparing. Timings are
/// reported, not asserted; agreement between implementations is asserted.
#[test]
fn implementations_agree_on_generated_workloads() -> Result<(), String> {
    let registry = Registry::standard(&corpus_dir())?;
    let mut rows = Vec::new();
    for profile in load_perf_profiles(&corpus_dir())? {
        rows.extend(run_profile(&profile, &registry)?);
    }
    println!("{}", render_perf(&rows));
    Ok(())
}
