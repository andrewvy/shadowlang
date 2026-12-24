//! `shadow request ..`: the changes of a branch, offered for review. Without a number a command is
//! about the request of the branch that the folder is on.

use crate::edit_files::{fails, ok, run_in};
use crate::switch::{answer, project, read, write};
use serde_json::json;
use std::path::Path;

const APP: &str = "/// Says hello.
fn hello(name: Text): Text {
  \"Hello, ${name}!\"
}

fn bye(name: Text): Text {
  \"Bye, ${name}!\"
}

test hello.works {
  hello(\"Ada\") == \"Hello, Ada!\"
}
";

/// Offers `text` as the project's `app.shd` on a new branch, on which the folder stays.
fn offer(work: &Path, branch: &str, text: &str, intent: &str) {
    ok(work, &["switch", branch]);
    write(work, "app.shd", text);
    ok(work, &["save", "--intent", intent]);
    ok(work, &["request", "open"]);
}

fn ada(work: &Path, args: &[&str]) -> String {
    ok(work, &[args, &["--as", "human:ada"]].concat())
}

#[test]
fn a_command_is_about_the_request_of_the_branch() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    assert!(fails(w, &["request", "show"]).contains("error: there are no open requests\n"));
    ok(w, &["switch", "louder"]);
    assert!(fails(w, &["request", "merge"]).contains("louder has no open request\nhelp: `shadow request open` offers its changes\n"));
    write(w, "app.shd", &APP.replace("Hello, ", "HELLO, "));
    ok(w, &["save", "--intent", "Shout"]);
    assert_eq!(ok(w, &["request", "open"]), "✓ Opened #1  Shout\n  shadow request show\n");
    assert_eq!(ok(w, &["requests"]), "#1  Shout  louder  you  just now\n\nRead one: shadow request show 1\n");

    // What is saved later isn't in it until it is offered.
    write(w, "app.shd", &APP.replace("Hello, ", "HELLO, ").replace("Bye, ", "BYE, "));
    let said = ok(w, &["save", "--intent", "Shout goodbye too"]);
    assert!(said.ends_with("\n  ~ bye\n  ! #1 doesn't have this yet: shadow request revise\n"), "{said}");
    let shown = ok(w, &["request", "show"]);
    assert!(shown.contains("\n! louder has changes that aren't offered yet: shadow request revise\n"), "{shown}");
    let revised = ok(w, &["request", "revise"]);
    assert_eq!(revised, "✓ Revised #1  Shout\n  + Shout goodbye too\n  shadow request show\n");

    // From another branch its number names it, and so does its branch.
    ok(w, &["switch", "main"]);
    let e = fails(w, &["request", "merge"]);
    let which = "error: this folder is on main, so say which request\nhelp: `shadow request merge 1` is for louder: Shout\n";
    assert!(e.starts_with(which), "{e}");
    let all = ok(w, &["request", "show", "1"]);
    assert_eq!((ok(w, &["request", "1"]), ok(w, &["request", "show", "louder"])), (all.clone(), all.clone()));
    let head = "#1  Shout\nlouder into main, by you just now, revised just now\n\n  + Shout goodbye too\n  + Shout\n\n~ hello  +1 -1";
    assert!(all.starts_with(head) && all.ends_with("\n\nNext: shadow request merge 1\n"), "{all}");
    assert!(fails(w, &["request", "merge", "luoder"]).contains("no open request offers luoder"));
    assert!(fails(w, &["request", "merge", "7"]).contains("no request #7"));
    assert!(fails(w, &["request", "update", "1"]).contains("help: there is `shadow request revise`"));

    // One of its names, or several.
    let some = ok(w, &["request", "show", "louder", "bye"]);
    assert!(some.starts_with("~ bye  +1 -1, no test reaches it\n       1  fn bye(name: Text): Text {\n"), "{some}");
    let both = answer(w, &["request", "show", "1", "bye", "hello"]);
    assert_eq!(both.as_array().unwrap().len(), 2);
    assert!(fails(w, &["request", "show", "1", "hallo"]).contains("request #1 doesn't change hallo"));

    ok(w, &["switch", "louder"]);
    let merged = ok(w, &["request", "merge"]);
    assert!(merged.starts_with("✓ Merged #1  Shout\n  main is now ") && merged.ends_with("\n\nNext: shadow switch main\n"), "{merged}");
    assert!(ok(w, &["request", "show"]).ends_with("\n\n✓ Merged by you just now\n"));
    assert!(fails(w, &["request", "revise"]).contains("louder has no open request: #1 is merged\n"));
    assert_eq!(ok(w, &["requests"]), "No open requests\n");
    assert!(ok(w, &["request", "ls", "--state", "merged"]).starts_with("#1  Shout  louder  merged by you  just now\n"));
}

/// Once a request is over, it says what to do about its branch.
#[test]
fn a_finished_request_leads_to_its_branch() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    let shows = |n: &str| ok(w, &["request", "show", n]).rsplit_once("\n\n").unwrap().1.to_string();
    offer(w, "louder", &APP.replace("Hello, ", "HELLO, "), "Shout");
    ok(w, &["switch", "main"]);
    let merged = ok(w, &["request", "merge", "1"]);
    assert!(merged.ends_with("\n  shadow branch rm louder deletes louder, main has all of it\n\nNext: shadow pull\n"), "{merged}");
    assert_eq!(shows("1"), "✓ Merged by you just now\n  shadow branch rm louder deletes its branch\n");
    ok(w, &["switch", "louder"]);
    write(w, "app.shd", &APP.replace("Hello, ", "HELLO, ").replace("Bye, ", "BYE, "));
    ok(w, &["save", "--intent", "Shout goodbye too"]);
    assert_eq!(shows("1"), "✓ Merged by you just now\n");
    ok(w, &["switch", "main"]);
    assert_eq!(shows("1"), "✓ Merged by you just now\n! louder has 1 change since: shadow request open louder\n");

    // One that wasn't merged is the way back to what was deleted.
    ok(w, &["request", "open", "louder"]);
    ok(w, &["request", "close", "2"]);
    let closed = "Closed by you just now\n  To open it again: shadow reopen 2\n";
    assert_eq!(shows("2"), closed);
    ok(w, &["branch", "rm", "louder"]);
    assert_eq!(shows("2"), format!("{closed}  louder was deleted just now: shadow branch restore louder\n"));
    assert_eq!(shows("1"), "✓ Merged by you just now\n");
}

#[test]
fn a_branch_can_be_offered_to_several() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["fork", "main", "next"]);
    offer(w, "louder", &APP.replace("Hello, ", "HELLO, "), "Shout");
    ok(w, &["request", "open", "--into", "next"]);
    let e = fails(w, &["request", "merge"]);
    let each = "help: `shadow request merge 2` is for the one into next\nhelp: `shadow request merge 1` is for the one into main\n";
    assert!(e.starts_with("error: louder is offered 2 times, so say which request\n") && e.contains(each), "{e}");
    assert!(ok(w, &["requests"]).contains("  louder → next  "));
    ok(w, &["request", "merge", "2"]);
    ok(w, &["request", "merge"]);
}

/// What people say stands below the line that it is about, also once that is another one.
#[test]
fn comments_stand_beside_the_code() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    let first = APP.replace("  \"Hello, ${name}!\"", "  let whom = Text.trim(name);\n  \"Hello, ${whom}!\"");
    offer(w, "trim", &first, "Trim the name");
    ada(w, &["request", "comment", "1", "What about an empty name?", "--about", "hello:4"]);
    ada(w, &["request", "ask", "1", "Say why", "--about", "hello"]);
    ada(w, &["request", "comment", "trim", "Good idea"]);
    let shown = ok(w, &["request", "show"]);
    let said = "
~ hello  +2 -1
       1  /// Says hello.
       2  fn hello(name: Text): Text {
  -    3    \"Hello, ${name}!\"
  +    3    let whom = Text.trim(name);
  +    4    \"Hello, ${whom}!\"
       >  ada just now: What about an empty name?
       5  }
       >  ada asked for changes just now: Say why

hello.works uses the new version, unedited

ada just now
  Good idea

✓ It checks with main as it is now, and 1 test passes
! ada asked for changes

Next: change trim, then shadow request revise
";
    assert!(shown.ends_with(said), "{shown}");

    // The line moves, and then it says something else.
    let second = first.replace("  \"Hello, ${whom}!\"", "  let hi = \"Hello, \";\n  hi ++ whom ++ \"!\"");
    write(w, "app.shd", &second);
    ok(w, &["save", "--intent", "More"]);
    ok(w, &["request", "revise"]);
    let shown = ok(w, &["request", "show"]);
    let apart = "  }\n       >  ada just now, where it said `\"Hello, ${whom}!\"`: What about an empty name?\n";
    assert!(shown.contains(apart), "{shown}");
    assert!(shown.contains("\n! Revised since ada asked for changes\n"), "{shown}");
    let hers = ada(w, &["request", "show", "1"]);
    assert!(hers.ends_with("\n! Revised since you asked for changes\n\nNext: shadow request looks-good\n"), "{hers}");
    assert_eq!(ada(w, &["request", "looks-good", "Fine by me"]), "✓ Looks good to you: #1  Trim the name\n");
    let shown = ok(w, &["request", "show"]);
    assert!(shown.contains("\n\nada just now\n  Fine by me\n\n") && shown.contains("\n✓ Looks good to ada\n\nNext: shadow request merge\n"), "{shown}");

    // Closed with a word about it, and opened again.
    assert_eq!(ok(w, &["request", "close", "Not now"]), "✓ Closed #1  Trim the name\n  To open it again: shadow reopen 1\n");
    let shown = ok(w, &["request", "show"]);
    assert!(shown.contains("\n\nyou just now\n  Not now\n\nClosed by you just now\n"), "{shown}");
    assert!(fails(w, &["request", "close", "trin"]).contains("no open request offers trin"));
    assert_eq!(ok(w, &["reopen"]), "✓ Opened again: #1  Trim the name\n");
    assert_eq!(ada(w, &["reject", "trim", "Too clever"]), "✓ Rejected #1  Trim the name\n  To open it again: shadow reopen 1\n");
    assert!(fails(w, &["request", "revise"]).contains("trim has no open request: #1 was rejected\n"));
}

/// A large one is an outline first.
#[test]
fn a_large_request_starts_with_an_outline() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    let body: String = (1..=30).map(|k| format!("  let b{k} = x + {k};\n")).collect();
    let part = |n: usize| format!("fn part{n:02}(x: Int): Int {{\n{body}  x + {n}\n}}\n\n");
    offer(w, "parts", &(APP.replace("Bye, ", "See you, ") + "\n" + &(1..=15).map(part).collect::<String>()), "Add 15 parts");
    let shown = ok(w, &["request", "show"]);
    let (start, end) = ("~ bye     +1 -1, no test reaches it\n+ part01  33 lines, no test reaches it\n", "\n+ part15  33 lines, no test reaches it\n");
    let how = "\nRead one of the diffs: shadow request show bye\nRead all of them: shadow request show --all\n";
    assert!(shown.contains(start) && shown.contains(&format!("{end}{how}")) && !shown.contains("let b"), "{shown}");
    let all = ok(w, &["request", "show", "--all"]);
    assert!(all.contains("  +    1  fn part15(x: Int): Int {\n") && !all.contains("Read one"), "{all}");
}

/// Both sides changed a name: the merge shows what the other one did to it, and saving the file by
/// its name settles it.
#[test]
fn a_conflict_shows_what_the_other_side_did() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    offer(w, "kinder", &APP.replace("Bye, ", "Take care, "), "Say goodbye kindly");
    ok(w, &["switch", "main"]);
    write(w, "app.shd", &APP.replace("Bye, ", "See you, ").replace("/// Says hello.", "/// Greets somebody."));
    ok(w, &["save", "--intent", "Less final"]);
    ok(w, &["switch", "kinder"]);

    let o = run_in(w, ".", &["request", "merge"]);
    let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let stands = "#1  Say goodbye kindly can't merge yet

✗ kinder and main both changed bye

Next:
  shadow merge main
  write bye as it should be
  shadow save
  shadow request revise
";
    assert_eq!((o.status.code(), &*out, &*err), (Some(1), "", stands));
    let e = run_in(w, ".", &["request", "merge", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&e.stderr).or_else(|_| serde_json::from_slice(&e.stdout)).unwrap();
    assert_eq!(v["error"]["code"], json!("conflict"), "{v}");
    assert!(ok(w, &["request", "show"]).contains("\n~ bye  +1 -1, main changed it too, no test reaches it\n"));

    // From here on the folder has other files, so that they aren't asked.
    let app = read(w, "app.shd");
    ok(w, &["switch", "main"]);
    let o = run_in(w, ".", &["merge", "main", "kinder"]);
    let said = String::from_utf8_lossy(&o.stdout);
    let both = "
! kinder and main both changed bye. What main did:

~ bye  Less final, you just now
       1  fn bye(name: Text): Text {
  -    2    \"Bye, ${name}!\"
  +    2    \"See you, ${name}!\"
       3  }

Next:
  shadow switch kinder
  shadow pull app.shd
  write bye in app.shd as it should be
  shadow save app.shd
";
    // What came besides has a line of its own.
    assert!(said.starts_with("✓ kinder is now ") && said.contains("\n  ~ docs of hello\n") && said.ends_with(both), "{said}");
    assert_eq!(o.status.code(), Some(1));

    // It is told for as long as it is open.
    let open = "  ! bye still has two versions on kinder: \"Say goodbye kindly\" by you and \"Less final\" by you
    shadow pull app.shd writes both into the file, shadow save app.shd keeps the one that it has
";
    assert!(ok(w, &["switch", "kinder"]).ends_with(open));
    assert_eq!(read(w, "app.shd"), app.replace("/// Says hello.", "/// Greets somebody."));
    assert!(ok(w, &["pull"]).ends_with(open) && ok(w, &["save"]).ends_with(open));
    write(w, "app.shd", &read(w, "app.shd").replace("Take care, ${name}!", "See you, ${name}, take care!"));
    let said = ok(w, &["save", "app.shd", "--intent", "Both"]);
    assert!(said.ends_with("\n  ~ bye\n  ! #1 doesn't have this yet: shadow request revise\n"), "{said}");
    assert!(!ok(w, &["save"]).contains("two versions"));
    ok(w, &["request", "revise"]);
    ok(w, &["request", "merge"]);
    assert_eq!(ok(w, &["run", "bye", "Ada", "--on", "main"]), "See you, Ada, take care!\n");
}

/// Both sides changed a definition, each another spot of it: the merge keeps both changes.
#[test]
fn a_merge_keeps_both_changes_to_a_definition() {
    let app = "fn ago(minutes: Int): Text {\n  if minutes < 60 { \"${minutes} minutes ago\" } else { \"yesterday\" }\n}\n";
    let dir = project(&[("app.shd", app)]);
    let w = dir.path();
    offer(w, "shorter", &app.replace(" minutes ago", " min ago"), "Shorter times");
    ok(w, &["switch", "main"]);
    write(w, "app.shd", &app.replace("yesterday", "a day ago"));
    ok(w, &["save", "--intent", "It may be longer ago"]);
    ok(w, &["switch", "shorter"]);

    let shown = ok(w, &["request", "show"]);
    let diff = "
~ ago  +1 -1, main changed it too, and both changes are kept, no test reaches it
       1  fn ago(minutes: Int): Text {
  -    2    if minutes < 60 { \"${minutes} minutes ago\" } else { \"a day ago\" }
  +    2    if minutes < 60 { \"${minutes} min ago\" } else { \"a day ago\" }
       3  }

✓ It checks with main as it is now. There are no tests

Next: shadow request merge
";
    assert!(shown.ends_with(diff), "{shown}");

    let said = ok(w, &["merge", "main"]);
    let says = "\n  ~ ago\n  ✓ kept both changes to ago\n✓ app.shd has it too\n  ! #1 doesn't have this yet: shadow request revise\n";
    assert!(said.starts_with("✓ shorter is now ") && said.ends_with(says), "{said}");
    let of: Vec<String> = ok(w, &["changes"]).lines().filter(|l| !l.starts_with(' ')).map(|l| l[10..].split("  ").next().unwrap().to_string()).collect();
    assert_eq!(of[..3], ["Keep both changes to ago", "It may be longer ago", "Shorter times"]);
    assert!(read(w, "app.shd").contains(" min ago\" } else { \"a day ago\" }"));
    ok(w, &["request", "revise"]);
    ok(w, &["request", "merge"]);
    assert_eq!(ok(w, &["run", "ago", "99", "--on", "main"]), "a day ago\n");

    // Merging the request does it as well.
    ok(w, &["switch", "main"]);
    ok(w, &["pull"]);
    let app = read(w, "app.shd");
    offer(w, "older", &app.replace("a day ago", "long ago"), "Say long ago");
    ok(w, &["switch", "main"]);
    write(w, "app.shd", &app.replace(" min ago", " min"));
    ok(w, &["save", "--intent", "Only the minutes"]);
    let said = ok(w, &["request", "merge", "older"]);
    assert!(said.starts_with("✓ Merged #2  Say long ago\n  main is now ") && said.contains("\n  ~ ago\n  ✓ kept both changes to ago\n"), "{said}");
    assert_eq!([ok(w, &["run", "ago", "5"]), ok(w, &["run", "ago", "99"])], ["5 min\n", "long ago\n"]);
}

/// The other way round the change that came first stays the branch's own until it is settled, and
/// that is what the file has.
#[test]
fn a_file_settles_a_conflict_as_it_is() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    let on = |branch: &str, bye: &str| {
        write(w, "app.shd", &APP.replace("Bye, ", bye));
        ok(w, &["save", "--intent", &format!("Say {}", bye.trim_end_matches(", "))]);
        ok(w, &["changes", branch, "--limit", "1"]).split(' ').next().unwrap().to_string()
    };
    ok(w, &["switch", "side"]);
    let theirs = on("side", "Ciao, ");
    ok(w, &["switch", "main"]);
    on("main", "Cheers, ");
    // Nothing else came, so the branch is told of nothing new.
    let o = run_in(w, ".", &["pick", &theirs]);
    let said = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.code() == Some(1) && said.starts_with("! 1 conflict, marked in app.shd:\n"), "{said}");
    write(w, "app.shd", &APP.replace("Bye, ", "Cheers, "));
    ok(w, &["save", "app.shd"]);
    assert_eq!(ok(w, &["run", "bye", "Ada"]), "Cheers, Ada!\n");
    assert_eq!(answer(w, &["changes"])["held"], json!([]));
    // Piped code settles it too.
    let again = on("main", "So long, ");
    assert!(ok(w, &["back-out", &again]).contains("\n  ~ bye\n"));
}
