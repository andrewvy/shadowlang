//! Shadowlang's front end: lexer, parser, resolver, typechecker, lints and diagnostics.
//!
//! The surface syntax tree serializes to stable JSON, and errors carry stable codes, text and
//! spans, which the frozen corpus checks input by input (`tests/it/parse.rs`).

pub mod attributes;
pub mod both;
pub mod column;
pub mod comments;
pub mod core;
mod cover;
pub mod defaults;
pub mod diagnostics;
pub mod fits;
pub mod flows;
pub mod foreign;
pub mod kept;
pub mod labels;
pub mod later;
pub mod lexer;
pub mod lint;
pub mod mark;
pub mod markers;
pub mod parser;
pub mod print;
pub mod reach;
pub mod regions;
pub mod resolve;
pub mod stdtext;
pub mod surface;
pub mod typecheck;
mod unseen;
pub mod uses;
pub mod why;

pub use parser::{Sources, Typed, goes_on, is_name, parse_file, parse_program, parse_program_docs, parse_program_imports, parse_type, parse_typed};
