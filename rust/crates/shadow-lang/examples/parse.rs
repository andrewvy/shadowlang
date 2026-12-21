//! Parse a file (or stdin) and print the syntax tree or the error as JSON.
//!
//!   cargo run -p shadow-lang --example parse -- path/to/file.shd

use std::io::Read;

fn main() {
    let mut src = String::new();
    match std::env::args().nth(1) {
        Some(p) if p != "-" => src = std::fs::read_to_string(p).expect("read"),
        _ => {
            std::io::stdin().read_to_string(&mut src).expect("stdin");
        }
    }
    match shadow_lang::lexer::lex(&src) {
        Ok(toks) if std::env::var_os("LEX").is_some() => {
            for t in toks {
                println!("{:?} {:?} {}:{}", t.t, t.v, t.pos.line, t.pos.col);
            }
            return;
        }
        Err(e) if std::env::var_os("LEX").is_some() => {
            println!("{}", e.to_json());
            return;
        }
        _ => {}
    }
    match shadow_lang::parse_program(&src) {
        Ok(d) => println!("{}", serde_json::to_string_pretty(&d).unwrap()),
        Err(e) => println!("{}", serde_json::to_string_pretty(&e.to_json()).unwrap()),
    }
}
