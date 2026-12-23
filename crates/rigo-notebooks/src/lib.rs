//! The MCP server of Google NotebookLM. It acts as the person whose browser
//! brought cookies, through a Chrome of its own.
//!
//! Ported from `mcp-servers/notebooklm` in Doable (MIT, (c) 2026 Doable Works LLC).

pub mod browser;
pub mod http;
pub mod jobs;
pub mod limits;
pub mod pipe;
pub mod people;
pub mod tools;
pub mod words;
pub mod work;
