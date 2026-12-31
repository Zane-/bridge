//! The list of implementations under test.

use std::path::Path;

use crate::{contract::pb, subjects};

/// One running instance of an implementation, fresh for each case.
pub trait Subject {
    /// Answers one request. A behavior the contract can describe belongs in the
    /// response; `Err` means the subject itself broke.
    ///
    /// # Errors
    /// When the subject cannot answer at all.
    fn call(&mut self, request: &pb::Request) -> Result<pb::Response, String>;
}

/// Builds a fresh subject with the given faults wired into its dependencies.
pub type Factory = Box<dyn Fn(&[pb::Injection]) -> Result<Box<dyn Subject>, String>>;

/// A named implementation of one interface.
pub struct Implementation {
    pub id: String,
    pub interface: pb::Interface,
    /// Faults this implementation can simulate.
    pub supports: Vec<pb::Injection>,
    pub factory: Factory,
}

/// Every implementation the corpus runs against.
#[derive(Default)]
pub struct Registry {
    implementations: Vec<Implementation>,
}

impl Registry {
    /// The in-process implementations plus those in `subjects.textproto`.
    ///
    /// # Errors
    /// On an invalid `subjects.textproto` or a repeated id.
    pub fn standard(corpus: &Path) -> Result<Self, String> {
        let mut registry = Self::default();
        for implementation in subjects::builtin() {
            registry.register(implementation)?;
        }
        for external in crate::load_external_subjects(corpus)? {
            registry.register(subjects::process(corpus, external)?)?;
        }
        Ok(registry)
    }

    /// Adds an implementation.
    ///
    /// # Errors
    /// When the id is already taken.
    pub fn register(&mut self, implementation: Implementation) -> Result<(), String> {
        if self
            .implementations
            .iter()
            .any(|i| i.id == implementation.id)
        {
            return Err(format!(
                "implementation '{}' is registered twice",
                implementation.id
            ));
        }
        self.implementations.push(implementation);
        Ok(())
    }

    /// Implementations of one interface, in registration order.
    pub fn of(&self, interface: pb::Interface) -> impl Iterator<Item = &Implementation> {
        self.implementations
            .iter()
            .filter(move |i| i.interface == interface)
    }

    /// All implementations.
    pub fn all(&self) -> impl Iterator<Item = &Implementation> {
        self.implementations.iter()
    }
}
