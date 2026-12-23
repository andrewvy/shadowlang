//! What a project's folder says of itself: `.shadow/config.json`.

use serde_json::{Map, Value, json};
use std::path::Path;

/// The branch that a folder works on, which is what a command is about when it names none:
/// `main`, until somebody switches to another.
pub fn branch(config: &Map<String, Value>) -> &str {
    config.get("branch").and_then(Value::as_str).filter(|b| !b.is_empty()).unwrap_or("main")
}

/// Have it work on this one from now on.
pub fn set_branch(config: &mut Map<String, Value>, branch: &str) {
    match branch {
        "main" => _ = config.shift_remove("branch"),
        _ => _ = config.insert("branch".into(), json!(branch)),
    }
}

/// The branch that a folder works on as the file says it right now: somebody may switch while a
/// program runs. `root` is the `.shadow` folder.
pub fn branch_now(root: &Path) -> String {
    let text = std::fs::read_to_string(root.join("config.json")).unwrap_or_default();
    branch(&serde_json::from_str(&text).unwrap_or_default()).into()
}

/// The branch that an environment gets when nobody names one: `dev` has what the folder works on,
/// and any other has main.
pub fn branch_for(root: &Path, env: &str) -> String {
    if env == "dev" { branch_now(root) } else { "main".into() }
}
