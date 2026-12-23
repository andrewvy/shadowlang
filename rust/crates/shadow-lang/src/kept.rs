//! What can be kept: a table's rows, a recipe's input and output, what jobs, workflows and signals
//! carry, and what a workflow gives. All of it is written down as data and read back later, maybe
//! on another server, so a function can't be in it, nor a value that only means something while the
//! program runs. Nor can a secret: whoever may read the data would read the secret with it.

use crate::core::builtin_typedef;
use crate::typecheck::tick;
use shadow_core::ast::{Type, TypeDef};
use std::collections::HashSet;
use std::sync::Arc;

/// Where a value is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// In a table.
    Row,
    /// By the key of a recipe (`Derived.of`).
    Recipe,
    /// With a job, a workflow or a signal, or as what a workflow gave.
    Message,
    /// On a page, for an island (`Island.of`).
    Browser,
}

impl Kept {
    /// Whether it takes values of a built-in type that is not a plain record or variant.
    fn takes(self, built_in: &str) -> bool {
        match self {
            Kept::Row => built_in == "Bytes",
            Kept::Recipe => matches!(built_in, "Bytes" | "Asset" | "Derived"),
            // Not markup: the events in it can hold functions.
            Kept::Browser => false,
            Kept::Message => matches!(built_in, "Bytes" | "Asset" | "Derived" | "Table" | "TableRef" | "Field"),
        }
    }
}

/// Whether this built-in function hands its last argument to a job, a workflow or a signal. Its
/// bound `Eq` keeps functions out of generic code; two of the values are never compared.
pub fn carries(name: &str) -> bool {
    matches!(name, "Jobs.enqueue" | "Jobs.enqueueAt" | "Jobs.enqueueOnce" | "Workflows.start" | "Workflows.signal")
}

/// How [unkept] names a secret.
pub const SECRET: &str = "a secret";

/// Why something that holds `bad` ([unkept]) can't go with a job, a workflow or a signal, and what
/// to keep instead.
pub fn why_not_sent(bad: &str) -> (&'static str, &'static str) {
    match bad {
        SECRET => (
            "it is written down as it is, so whoever can read the data could read the secret",
            "keep what the secret is found by, such as its name for `Secrets.get`, or the text that `Seal.seal` gives",
        ),
        "markup" => (
            "it is written down and read back later, maybe by another server, and what an event in markup sends may be a function",
            "keep the data the markup is made from, and make the markup from it there",
        ),
        _ => ("it is written down and read back later, maybe by another server", "keep the data it is made from"),
    }
}

/// What `t`, or a type it is made of, holds that can't be kept there, in words. None if there is
/// nothing: a type parameter is not looked at, since only its caller knows what it stands for.
pub fn unkept(t: &Type, kept: Kept, type_def: &dyn Fn(&str) -> Option<Arc<TypeDef>>) -> Option<String> {
    unkept_in(t, kept, type_def, &mut HashSet::new())
}

fn unkept_in(t: &Type, kept: Kept, type_def: &dyn Fn(&str) -> Option<Arc<TypeDef>>, seen: &mut HashSet<String>) -> Option<String> {
    match t {
        Type::Fn { .. } => Some("a function".into()),
        Type::Request => Some("a request".into()),
        Type::Response => Some("a response".into()),
        Type::List { a } | Type::Option { a } => unkept_in(a, kept, type_def, seen),
        // The type itself is being looked at already; its arguments may be others here.
        Type::SelfRef { args } => args.iter().flatten().find_map(|a| unkept_in(a, kept, type_def, seen)),
        Type::Named { h, args } => {
            let td = match builtin_typedef(h) {
                Some(td) if td.opaque.is_some() || (td.record.is_none() && td.variants.is_none()) => {
                    // Type arguments say what such a value stands for, not what is in it.
                    return (!kept.takes(h)).then(|| in_words(h));
                }
                Some(td) => td.clone(),
                None => type_def(h)?,
            };
            if let Some(found) = args.iter().flatten().find_map(|a| unkept_in(a, kept, type_def, seen)) {
                return Some(found);
            }
            if !seen.insert(h.clone()) {
                return None;
            }
            let fields = td.record.iter().flatten().map(|(_, t)| t).chain(td.variants.iter().flatten().flat_map(|(_, ts)| ts));
            fields.into_iter().find_map(|f| unkept_in(f, kept, type_def, seen))
        }
        _ => None,
    }
}

/// What `t` holds that whoever gets it as data must not see inside, or can't know, in words: an opaque type that this code may
/// not open itself (`opens` says so), or a type parameter, which may stand for one. Asks for more than [unkept], for what is
/// written where a reader sees it.
pub fn sealed(t: &Type, opens: &dyn Fn(&[String]) -> bool, type_def: &dyn Fn(&str) -> Option<Arc<TypeDef>>) -> Option<Sealed> {
    sealed_in(t, true, opens, type_def, &mut HashSet::new())
}

/// What [sealed] found.
pub enum Sealed {
    /// A type parameter.
    Any,
    /// An opaque type, by its hash.
    Type(String),
}

/// `ours`: not in a declaration, whose parameters are what the arguments say.
fn sealed_in(
    t: &Type,
    ours: bool,
    opens: &dyn Fn(&[String]) -> bool,
    type_def: &dyn Fn(&str) -> Option<Arc<TypeDef>>,
    seen: &mut HashSet<String>,
) -> Option<Sealed> {
    match t {
        Type::Param { .. } => ours.then_some(Sealed::Any),
        Type::List { a } | Type::Option { a } => sealed_in(a, ours, opens, type_def, seen),
        Type::SelfRef { args } => args.iter().flatten().find_map(|a| sealed_in(a, ours, opens, type_def, seen)),
        Type::Named { h, args } => {
            if let Some(found) = args.iter().flatten().find_map(|a| sealed_in(a, ours, opens, type_def, seen)) {
                return Some(found);
            }
            if !seen.insert(h.clone()) {
                return None;
            }
            let td = match builtin_typedef(h) {
                Some(td) => td.clone(),
                None => type_def(h)?,
            };
            if td.opaque.as_ref().is_some_and(|may| !opens(may)) {
                return Some(Sealed::Type(h.clone()));
            }
            let fields = td.record.iter().flatten().map(|(_, t)| t).chain(td.variants.iter().flatten().flat_map(|(_, ts)| ts));
            fields.into_iter().find_map(|f| sealed_in(f, false, opens, type_def, seen))
        }
        _ => None,
    }
}

fn in_words(built_in: &str) -> String {
    match built_in {
        "Secret" => SECRET.into(),
        "Table" => "a table".into(),
        "Field" => "a field path".into(),
        "Html" | "Attribute" => "markup".into(),
        "Asset" => "an asset".into(),
        "Derived" => "a recipe".into(),
        "Pixels" => "decoded pixels".into(),
        "Origin" => "an origin".into(),
        h => format!("a value of type {}", tick(h)),
    }
}
