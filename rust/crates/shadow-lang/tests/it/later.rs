//! `later_args` says which functions a built-in one keeps, to run them once the call has ended.

use shadow_core::ast::Type;
use shadow_lang::core::{later_args, tables};

/// The effects of the functions in a parameter of this type.
fn effects_in(t: &Type) -> Vec<&String> {
    match t {
        Type::Fn { eff, .. } => eff.iter().collect(),
        Type::List { a } | Type::Option { a } => effects_in(a),
        _ => vec![],
    }
}

/// A new built-in function that takes a function has to be put on one of the two lists. One that
/// keeps the function and doesn't say so would let its effects past the handlers around it.
#[test]
fn every_function_given_to_a_builtin_runs_at_once_or_is_known_to_be_kept() {
    const AT_ONCE: &[&str] = &[
        "List.map",
        "List.filter",
        "List.fold",
        "catch",
        "Task.both",
        "Task.all",
        "Task.map",
        "Task.mapUpTo",
        "Task.race",
        "Task.timeout",
        "Option.map",
        "Option.andThen",
        "Durable.all",
        "Table.atomic",
        "Table.atomic@1",
        "Table.attempt",
        "Field.update",
        "Http.readStream",
        "Http.sendStream",
        "Request.readStream",
        "Request.readForm",
        // The layer that it makes performs this, and says so in its type.
        "Layer.rateLimitBy",
        // Layers: this is the rest of the request.
        "Layer.requestId",
        "Layer.etag",
        // A recipe, which can only perform `Derive`: that has no handlers.
        "Derived.of",
    ];
    let mut unknown = vec![];
    for (name, b) in &tables().builtins {
        let Type::Fn { params, .. } = &b.sig else { continue };
        let kept = later_args(name);
        assert!(kept.iter().all(|&i| matches!(params.get(i), Some(Type::Fn { .. }))), "{name} takes no function there");
        let open = params.iter().enumerate().any(|(i, p)| !effects_in(p).is_empty() && !kept.contains(&i));
        if open && !AT_ONCE.contains(&name.as_str()) {
            unknown.push(name);
        }
    }
    assert!(unknown.is_empty(), "do these run the function they are given before they return? {unknown:?}");
}
