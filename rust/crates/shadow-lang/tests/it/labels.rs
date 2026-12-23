//! What becomes of a secret that a built-in operation is given.

use shadow_core::ast::Type;
use shadow_lang::core::tables;
use shadow_lang::labels::takes_secret;

/// A new operation has to say what it does with each argument, or go on this list. Otherwise a
/// secret could decide what it does, or be kept or sent without its label.
#[test]
fn every_argument_of_an_operation_is_accounted_for() {
    const ANSWERS: &[(&str, &[usize])] = &[
        // What comes out is as secret as what goes in.
        ("Table.get", &[1]),
        ("Table.getMany", &[1]),
        ("Table.query", &[1]),
        ("Table.queryCount", &[1]),
        ("Asset.text", &[0]),
        ("Image.decode@1", &[0]),
        ("Seal.seal", &[1]),
        ("Seal.open", &[1]),
        ("Secrets.matches", &[0, 1]),
        ("Secrets.hmac", &[0, 1, 2]),
        ("Secrets.hmacSha256", &[0, 1]),
        // The body of a request can be read once.
        ("Request.readStream", &[0, 1]),
        ("Request.readForm", &[0, 1]),
        // The functions in there say what each of them does.
        ("Durable.all", &[0]),
        // A run goes on with the code that it began with, and that is checked with this.
        ("Workflows.start", &[1]),
        // How long something takes is not checked.
        ("Task.timeout", &[0]),
        // Only tests have it.
        ("Router.handle", &[0, 1]),
    ];
    let mut unknown = vec![];
    for (name, b) in &tables().builtins {
        let Type::Fn { params, eff, .. } = &b.sig else { continue };
        let does = eff.iter().any(|e| !e.starts_with(['$', '#']) && e != "Declassify");
        let answers = ANSWERS.iter().find(|(of, _)| of == name).map_or(&[][..], |(_, at)| at);
        for (n, t) in params.iter().enumerate() {
            let open = does && !matches!(t, Type::Fn { .. }) && takes_secret(name, n);
            if open != answers.contains(&n) {
                unknown.push(format!("{name} {n}"));
            }
        }
    }
    assert!(unknown.is_empty(), "what do these do with a secret? {unknown:?}");
}
