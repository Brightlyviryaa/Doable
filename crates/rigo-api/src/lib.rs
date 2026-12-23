//! The API. Programs in Node only run what is made for it: npm packages of
//! services, PGlite, and the projects of users.
//!
//! Ported from `services/api` in Doable (MIT, (c) 2026 Doable Works LLC).
//! Bounds on memory are listed in [`limits`].

pub mod actions;
pub mod activity;
pub mod apart;
pub mod apps;
pub mod audit;
pub mod auth;
pub mod bundle;
pub mod cloudflare;
pub mod context;
pub mod credits;
pub mod database;
pub mod db;
pub mod deploy;
pub mod engine;
pub mod files;
pub mod gemini;
pub mod git;
pub mod github;
pub mod http;
pub mod imported;
pub mod integrations;
pub mod limits;
pub mod live;
pub mod mail;
pub mod mcp;
pub mod migrate;
pub mod newcomers;
pub mod plans;
pub mod pictures;
pub mod preset;
pub mod preview;
pub mod providers;
pub mod published;
pub mod rate;
pub mod redact;
pub mod routes;
pub mod run;
pub mod sandbox;
pub mod scan;
pub mod sites;
pub mod social;
pub mod spans;
pub mod stripe;
pub mod supabase;
pub mod tailwind;
pub mod templates;
pub mod thinking;
pub mod totp;
pub mod turn;
pub mod vault;
pub mod visual;
pub mod zod;

use std::sync::Arc;

pub struct App {
    pub db: db::Db,
    pub tokens: rigo_common::auth::Tokens,
    /// Of what runs in a preview, for the connectors and database of its project.
    pub project_tokens: rigo_common::auth::Tokens,
    pub internal_secret: String,
    pub live: live::Live,
    pub cors: http::Cors,
    pub limiter: Option<rate::Limiter>,
    /// Of what apps call.
    pub calls: rate::Limiter,
    pub vault: vault::Vault,
    pub sandbox: sandbox::Sandbox,
    pub production: bool,
    /// Where the files of projects are, each in a folder named after its id.
    pub projects: std::path::PathBuf,
    /// Files that services made, such as sounds.
    pub made: std::path::PathBuf,
    /// Where skills are kept for the AI.
    pub skills: std::path::PathBuf,
    /// This program, for work in a process of its own.
    pub program: String,
    /// Files that the AI made in chats, for a day.
    pub artifacts: std::path::PathBuf,
    /// Where the pictures of projects are.
    pub thumbnails: std::path::PathBuf,
    pub sites: sites::Sites,
    pub cloudflare: cloudflare::Cloudflare,
    pub integrations: integrations::Integrations,
    pub actions: actions::Actions,
    pub spans: spans::Spans,
    pub mcp: mcp::Mcp,
    pub notebooks: routes::Notebooks,
    pub ai: providers::Ai,
    pub gemini: gemini::Gemini,
    pub turns: turn::Turns,
    pub previews: Arc<preview::Previews>,
    pub databases: database::Databases,
    pub pictures: pictures::Pictures,
    pub chats: routes::Chats,
    pub mail: mail::Mail,
    pub auth: auth::Auth,
    pub builtins: Vec<newcomers::Builtin>,
    /// Without it, plans and credits are free.
    pub stripe: Option<stripe::Stripe>,
}

pub type Shared = Arc<App>;
