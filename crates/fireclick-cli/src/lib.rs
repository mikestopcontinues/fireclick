//! Fireclick CLI library: denies `expect`/`panic` outside tests alongside workspace zero-unwrap lints.
#![cfg_attr(not(test), deny(clippy::expect_used, clippy::panic))]

pub mod backend;
pub mod code_mode;
pub mod eval_replay;
pub mod fleet;
pub mod hooks;
pub mod mcp;
pub mod model_routing;
pub mod ops;
pub mod portfolio;
pub mod references;
pub mod registry;
pub mod runtime;
pub mod secretary;
pub mod serve;
pub mod ui;
pub mod update;
