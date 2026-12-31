//! Runs the language-neutral context test cases in `conformance/context/`
//! against every registered implementation.

mod contract;
mod perf;
mod registry;
mod runner;
mod subjects;

pub use contract::{corpus_dir, load_cases, load_external_subjects, load_perf_profiles, pb};
pub use perf::{PerfRow, render_perf, run_profile};
pub use registry::{Factory, Implementation, Registry, Subject};
pub use runner::{Outcome, run_case};
