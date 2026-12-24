//! shadow-lang's integration tests in one binary, so a change links one test program instead of
//! 3. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

mod both;
mod comments;
mod foreign;
mod labels;
mod later;
mod lint_spans;
mod mark;
mod markers;
mod nesting;
mod numbers;
mod parse;
mod reads_back;
mod render;
mod sources;
mod typed;
mod unseen;
