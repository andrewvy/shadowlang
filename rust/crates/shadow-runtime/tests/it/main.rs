//! shadow-runtime's integration tests in one binary, so a change links one test program instead of
//! 9. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

mod atomic;
mod compiled;
mod durable;
mod early;
mod fields;
mod joins;
mod labels;
mod later;
mod live_js;
mod net;
mod places;
mod postgres;
mod recipes;
mod regions;
mod resources;
mod rules;
mod runtime;
mod saved_before;
mod shapes;
mod streams;
mod tasks;
mod versions;
