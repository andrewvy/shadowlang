//! What can be kept: a table's rows, a recipe's input and output, and what jobs, workflows and
//! signals carry. All of it is written down as data and read back later, maybe on another server,
//! so a function can't be in it, nor a value that only means something while the program runs.

use crate::core::builtin_typedef;
use crate::typecheck::tick;
use shadow_core::ast::{Type, TypeDef};
use std::collections::HashSet;

/// Where a value is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// In a table.
    Row,
    /// By the key of a recipe (`Derived.of`).
    Recipe,
    /// With a job, a workflow or a signal.
    Message,
}

impl Kept {
    /// Whether it takes values of a built-in type that is not a plain record or variant.
    fn takes(self, built_in: &str) -> bool {
        match self {
            Kept::Row => matches!(built_in, "Bytes" | "Secret"),
            Kept::Recipe => matches!(built_in, "Bytes" | "Asset" | "Derived"),
            // Not markup: the events in it can hold functions.
            Kept::Message => matches!(built_in, "Bytes" | "Secret" | "Asset" | "Derived" | "Table" | "TableRef" | "Field"),
        }
    }
}

/// What `t`, or a type it is made of, holds that can't be kept there, in words. None if there is
/// nothing: a type parameter is not looked at, since only its caller knows what it stands for.
pub fn unkept(t: &Type, kept: Kept, type_def: &dyn Fn(&str) -> Option<TypeDef>) -> Option<String> {
    unkept_in(t, kept, type_def, &mut HashSet::new())
}

fn unkept_in(t: &Type, kept: Kept, type_def: &dyn Fn(&str) -> Option<TypeDef>, seen: &mut HashSet<String>) -> Option<String> {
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
                    if !kept.takes(h) {
                        return Some(in_words(h));
                    }
                    // The type arguments of the others say what they stand for, not what is in them.
                    return if h == "Secret" { args.iter().flatten().find_map(|a| unkept_in(a, kept, type_def, seen)) } else { None };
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

fn in_words(built_in: &str) -> String {
    match built_in {
        "Secret" => "a secret".into(),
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
