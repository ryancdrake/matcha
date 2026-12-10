// matcha: local, daemon-free, evidence-bearing memory layer for coding agents.
// The library exposes the db, embedding, findings, page, query, retry, hook and commands
// modules. The binary in main.rs is a thin CLI wrapper.

pub mod commands;
pub mod agent;
pub mod db;
pub mod embed;
pub mod eval;
pub mod finding;
pub mod hook;
pub mod page;
pub mod query;
pub mod render;
pub mod retry;
pub mod row;

pub mod capsule;
pub mod chunk;
pub mod cli_meta;
pub mod config;
pub mod import;
pub mod mcp;
pub mod ts_lang;
pub mod ts_parse;
pub mod index;
pub mod seed;
pub mod sidecar;
pub mod skill;
