//! The ported routes. A path or method that is not here goes to Node.

use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware::from_fn_with_state,
    routing::{any, MethodRouter, delete, get, patch, post, put},
};

use rigo_common::db::{Access, project_access};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    Shared,
    auth::Which,
    http::{self, Failure, fail},
    limits::{MAX_BODY, MAX_BUNDLE, MAX_PUSH_EVENT},
    params,
    zod,
};

mod admin_ai;
mod admin_email;
mod admin_mfa;
mod admin_plans;
mod admin_projects;
mod admin_tools;
mod admin_users;
mod ai_extras;
mod ai_providers;
mod ai_settings;
mod analytics;
mod api_keys;
mod app_accounts;
pub(crate) mod app_ai;
pub(crate) mod app_calls;
mod app_data;
pub mod artifacts;
mod audit;
mod auth;
mod billing;
mod chat;
mod community;
mod connectors;
mod context;
mod design_comments;
mod env_vars;
mod deploy;
mod dns;
mod domains;
pub(crate) mod environments;
mod features;
mod folders;
mod frameworks;
mod health;
mod inspectors;
mod integrations;
mod github;
mod log_filters;
mod marketplace;
mod moderation;
mod mfa;
mod notebooks;
mod notifications;
mod plans;
pub(crate) mod previews;
mod project_ai;
pub(crate) mod project_files;
pub(crate) mod projects;
mod runtime;
mod sandbox;
mod security;
mod setup;
mod signups;
mod skills;
mod social;
mod speed;
mod team_chat;
mod templates;
mod thumbnails;
mod trace_levels;
mod traces;
mod turns;
mod usage;
mod versions;
mod workspaces;
mod xray;

pub(crate) use admin_ai::copy_ai;
pub(crate) use analytics::tracker;
pub use chat::Chats;
pub use previews::picture_new;
pub use notebooks::Notebooks;
pub(crate) use ai_settings::save_defaults;
pub(crate) use env_vars::variables;

pub fn router(app: Shared) -> Router {
    let mut router = Router::new();
    let mut route = |path: &str, methods: MethodRouter<Shared>| {
        let methods = methods.fallback(http::missing).layer(from_fn_with_state(app.clone(), http::shared));
        router = std::mem::take(&mut router).route(path, methods.clone());
        // A slash at the end makes no difference. `{*rest}` has it in the rest.
        if !path.contains("{*") {
            router = std::mem::take(&mut router).route(&format!("{path}/"), methods);
        }
    };

    route("/__doable/mcp-apps/data/{*name}", get(inspectors::read));

    route("/__doable/connector-proxy/available", get(app_calls::list_services));
    route("/__doable/connector-proxy/mcp/available", get(app_calls::list_tools));
    route("/__doable/connector-proxy/mcp/{tool}", post(app_calls::use_tool));
    route("/__doable/connector-proxy/{service}/{action}", post(app_calls::use_service));
    let is_on = |name: &str| std::env::var(name).map_or(true, |value| value != "0");
    if is_on("DOABLE_APP_AI_ENABLED") {
        route("/__doable/ai/chat", post(app_ai::chat));
        route("/__doable/ai/embed", post(app_ai::embed));
        route("/projects/{project}/embeddings", delete(app_data::erase_embeddings));
        route("/projects/{project}/embeddings/stats", get(app_data::embeddings));
    }
    if is_on("DOABLE_APP_DB_ENABLED") {
        route("/__doable/auth/signup", post(app_accounts::sign_up));
        route("/__doable/auth/login", post(app_accounts::sign_in));
        route("/__doable/auth/me", get(app_accounts::me));
        route("/__doable/auth/logout", post(app_accounts::sign_out));
        route("/__doable/data/query", post(app_data::query));
        route("/__doable/data/exec", post(app_data::exec));
        route("/__doable/data/schema", post(app_data::schema));
        route("/__doable/data/migrate", post(app_data::migrate));
        route("/projects/{project}/data/migrations", get(app_data::migrations));
        route("/projects/{project}/data/drop-table", post(app_data::drop_table));
        route("/projects/{project}/data/reset", post(app_data::reset));
        route("/projects/{project}/data/enable-rls", post(app_data::protect));
    }
    route("/files/integration/{name}", get(app_calls::made));
    route("/projects/{project}/chat", delete(chat::clear).post(turns::send));
    route("/projects/{project}/chat/fix-error", post(turns::fix));
    route("/projects/{project}/chat/abort", post(turns::abort));
    route("/projects/{project}/chat/user-input", post(turns::reply));
    route("/projects/{project}/chat/stream-resume", get(turns::resume));
    route("/projects/{project}/ai-status", get(turns::status));
    route("/projects/{project}/traces/live", get(turns::trace));
    route("/projects/{project}/chat/history", get(chat::history));
    route("/projects/{project}/chat/status", get(chat::status));
    route("/projects/{project}/chat/queue", get(chat::queue).post(chat::wait));
    route("/projects/{project}/chat/queue/{message}", delete(chat::cancel));
    route("/projects/{project}/chat/suggestions", post(chat::suggest));
    route("/chat/modes", get(chat::modes));
    route("/ai/models", get(chat::models));
    route("/ai/auth-status", get(chat::signed_in));
    route("/projects/{project}/chat/mcp-tools", get(app_calls::chat_tools));
    route("/projects/{project}/chat/mcp-call", post(app_calls::chat_call));
    route("/sync-cookies", post(notebooks::sync));
    route("/auth-events", get(notebooks::events));

    let limit = |which: Which| from_fn_with_state((app.clone(), which), crate::auth::limit);
    route("/auth/register", post(auth::register).layer(limit(|limits| &limits.register)));
    route("/auth/login", post(auth::login).layer(limit(|limits| &limits.login)));
    route("/auth/refresh", post(auth::refresh));
    route("/auth/logout", post(auth::logout));
    route("/auth/me", get(auth::me).patch(auth::rename));
    for path in ["/auth/forgot-password", "/auth/password-reset"] {
        route(path, post(auth::forgot).layer(limit(|limits| &limits.forgot)));
    }
    route("/auth/reset-password", post(auth::reset).layer(limit(|limits| &limits.reset)));
    route("/auth/mfa/status", get(mfa::status));
    route("/auth/mfa/enroll/start", post(mfa::start).layer(limit(|limits| &limits.enroll)));
    route("/auth/mfa/enroll/verify", post(mfa::finish).layer(limit(|limits| &limits.login)));
    route("/auth/mfa/verify", post(mfa::verify).layer(limit(|limits| &limits.login)));
    route("/auth/mfa/disable", post(mfa::disable).layer(limit(|limits| &limits.sensitive)));
    route("/auth/mfa/recovery-codes/regenerate", post(mfa::renew_codes).layer(limit(|limits| &limits.sensitive)));

    route("/auth/github", get(social::github));
    route("/auth/google", get(social::google));
    route("/auth/github/copilot", get(social::copilot));
    route("/github/connect", post(social::connect));
    route("/github/connect/finish", post(social::finish));
    // A service sends someone back to the one that is in the settings.
    for path in ["/auth/github/callback", "/oauth/github/login/callback"] {
        route(path, get(social::from_github));
    }
    route("/auth/google/callback", get(social::from_google));
    for path in ["/auth/github/copilot/callback", "/oauth/github/copilot/callback"] {
        route(path, get(social::from_copilot));
    }
    for path in ["/auth/github/repo/callback", "/github/repo/callback", "/oauth/github/repo/callback"] {
        route(path, get(social::from_connecting));
    }

    route("/folders", get(folders::list).post(folders::create));
    route("/folders/{id}", get(folders::read).patch(folders::update).delete(folders::remove));

    route("/notifications", get(notifications::list));
    route("/notifications/unread-count", get(notifications::unread));
    route("/notifications/read-all", post(notifications::read_all));
    route("/notifications/{id}/read", post(notifications::read));

    route("/workspaces/{workspace}/log-filters", get(log_filters::list).post(log_filters::create));
    route("/workspaces/{workspace}/log-filters/{id}", patch(log_filters::update).delete(log_filters::remove));

    route("/team-chat/{project}", get(team_chat::list).post(team_chat::create));
    route("/team-chat/{project}/internal", get(team_chat::list_internal).post(team_chat::create_internal));

    route("/design-comments/{project}", get(design_comments::list).post(design_comments::create));
    route("/design-comments/{project}/internal", post(design_comments::create_internal));
    route("/design-comments/{project}/{comment}", delete(design_comments::remove));
    route("/design-comments/{project}/{comment}/resolve", patch(design_comments::resolve));
    route("/design-comments/{project}/{comment}/unresolve", patch(design_comments::unresolve));

    route("/workspaces/{workspace}/env-vars", get(env_vars::list_workspace).post(env_vars::create_workspace));
    route(
        "/workspaces/{workspace}/env-vars/{id}",
        put(env_vars::update_workspace).delete(env_vars::remove_workspace),
    );
    route("/github/status", get(github::account));
    route("/github/disconnect", delete(github::forget_account));
    route("/github/repos", get(github::repositories));
    route("/github/webhook", post(github::webhook).layer(DefaultBodyLimit::max(MAX_PUSH_EVENT)));
    route("/projects/{project}/github/status", get(github::status));
    route("/projects/{project}/github/commits", get(github::commits));
    route("/projects/{project}/github/connect", post(github::connect).delete(github::disconnect));
    route("/projects/{project}/github/push", post(github::push));
    route("/projects/{project}/github/pull", post(github::pull));
    route("/projects/{project}/github/resolve", post(github::resolve));
    route("/projects/{project}/github/import", post(github::import));
    route("/admin/migrate-to-git", post(github::begin_all));
    route("/admin/audit/conversations", get(audit::conversations));
    route("/admin/audit/conversations/{session}", get(audit::conversation));
    route("/admin/audit/messages", get(audit::messages));
    route("/admin/audit/actions", get(audit::actions));
    route("/admin/audit/stats", get(audit::stats));
    route("/admin/dns-mode/diagnostics", get(dns::diagnostics));
    route("/admin/dns-mode/auto-wildcard", post(dns::set));
    route("/admin/dns-mode/wildcard", delete(dns::remove));
    route("/admin/dns-mode/cf-token", get(dns::read_token).post(dns::set_token).delete(dns::remove_token));
    route("/setup/status", get(setup::status));
    route("/setup/ai-provider", post(setup::ai));
    route("/setup/ai-embedding-provider", post(setup::embedding));
    route("/admin/embedding-provider", get(setup::read_embedding).put(setup::set_embedding));
    route("/setup/oauth/{service}", post(setup::login));
    route("/setup/supabase", post(setup::supabase));
    route("/setup/workspace-name", post(setup::name));
    route("/setup/billing", post(setup::billing));
    route("/setup/signup-policy", post(setup::policy));
    route("/setup/cloudflare/status", get(setup::tunnel));
    route("/setup/cloudflare", post(setup::set_tunnel));
    route("/setup/complete", post(setup::complete));

    route("/projects/{project}/runtime", get(runtime::read));
    route("/projects/{project}/runtime/metrics", get(runtime::metrics));
    route("/projects/{project}/runtime/restart", post(runtime::restart));
    route("/projects/{project}/runtime/egress", post(runtime::egress));
    route("/projects/{project}/runtime/logs", get(runtime::logs));
    route("/workspaces/{workspace}/runtime/instances", get(runtime::instances));
    route("/thumbnails/{name}", get(thumbnails::read));

    route("/projects/{project}/plan", get(plans::read));
    route("/projects/{project}/plan/approve", post(plans::approve));
    route("/projects/{project}/plan/update", post(plans::update));
    route("/projects/{project}/plan/abandon", post(plans::abandon));
    route("/projects/{project}/files", get(project_files::list).post(project_files::create));
    route("/projects/{project}/scaffold", post(previews::scaffold));
    route("/projects/{project}/build/stream", get(previews::events));
    route("/artifacts/{name}", get(artifacts::read));
    route("/projects/{project}/direct-save", post(project_files::adjust));
    let file = get(project_files::read).put(project_files::write).delete(project_files::remove);
    route("/projects/{project}/files/{*path}", file);
    route("/projects/{project}/download", post(project_files::download));
    route("/projects/{project}/env-vars", get(env_vars::list_project).post(env_vars::create_project));
    route("/projects/{project}/env-vars/resolved", get(env_vars::resolved));
    route("/projects/{project}/env-vars/{id}", put(env_vars::update_project).delete(env_vars::remove_project));
    route("/env-vars/{id}/value", get(env_vars::value));

    route("/workspaces/{workspace}/skills", get(skills::list).post(skills::create));
    route("/workspaces/{workspace}/skills/manifest", get(skills::manifest));
    route("/workspaces/{workspace}/skills/{id}", put(skills::update).delete(skills::remove));
    route("/workspaces/{workspace}/skills/{id}/files", get(skills::list_files).post(skills::write_file));
    route("/workspaces/{workspace}/skills/{id}/files/{*path}", get(skills::read_file).delete(skills::remove_file));
    route("/workspaces/{workspace}/rules", get(skills::list_rules).post(skills::create_rule));
    route("/workspaces/{workspace}/rules/{id}", put(skills::update_rule).delete(skills::remove_rule));

    route("/workspaces", get(workspaces::list).post(workspaces::create));
    route("/workspaces/invite/accept", post(workspaces::accept_invite));
    route(
        "/workspaces/{workspace}",
        get(workspaces::read).patch(workspaces::update).delete(workspaces::remove),
    );
    route("/workspaces/{workspace}/transfer", post(workspaces::transfer));
    route("/workspaces/{workspace}/members", get(workspaces::members));
    route(
        "/workspaces/{workspace}/members/{member}",
        patch(workspaces::set_role).delete(workspaces::remove_member),
    );
    route("/workspaces/{workspace}/invites", get(workspaces::invites).post(workspaces::invite));
    route("/workspaces/{workspace}/members/invite", post(workspaces::invite));
    route("/workspaces/{workspace}/invites/{invite}", delete(workspaces::revoke_invite));
    route("/workspaces/{workspace}/invite-link", post(workspaces::invite_link));

    route("/workspaces/{workspace}/connectors", get(connectors::list).post(connectors::create));
    route("/workspaces/{workspace}/connectors-effective", get(connectors::effective));
    route("/workspaces/{workspace}/connectors/discover", post(connectors::discover));
    route("/workspaces/{workspace}/connectors/mcp-oauth/authorize", post(connectors::authorize));
    let connector = get(connectors::read).patch(connectors::update).delete(connectors::remove);
    route("/workspaces/{workspace}/connectors/{id}", connector);
    route("/workspaces/{workspace}/connectors/{id}/test", post(connectors::test));
    route("/workspaces/{workspace}/connectors/{id}/tools", get(connectors::tools));
    route("/connectors/mcp-oauth/callback", get(connectors::returned));
    route("/connectors/mcp-oauth/finish", post(connectors::finish));

    route("/workspaces/environments/templates", get(environments::templates));
    route("/workspaces/{workspace}/environments-default", get(environments::read_default));
    route("/workspaces/{workspace}/environments", get(environments::list).post(environments::create));
    let mut environment =
        |path: &str, methods| route(&format!("/workspaces/{{workspace}}/environments/{{id}}{path}"), methods);
    environment("", get(environments::read).put(environments::update).delete(environments::remove));
    environment("/apply", post(environments::apply).delete(environments::unapply));
    environment("/default", post(environments::set_default));
    environment("/clone", post(environments::clone));
    environment("/skills", post(environments::add_skill));
    environment("/skills/{item}", delete(environments::remove_skill));
    environment("/rules", post(environments::add_rule));
    environment("/rules/{item}", delete(environments::remove_rule));
    environment("/connectors", post(environments::add_connector));
    environment("/connectors/{item}", delete(environments::remove_connector));
    environment("/knowledge", get(environments::list_knowledge).post(environments::add_knowledge));
    environment(
        "/knowledge/{name}",
        put(environments::update_knowledge).delete(environments::remove_knowledge),
    );
    environment("/instructions", post(environments::add_instruction));
    environment(
        "/instructions/{item}",
        put(environments::update_instruction).delete(environments::remove_instruction),
    );

    route("/projects", get(projects::all).post(projects::create));
    route("/projects/starred", get(projects::starred));
    route("/projects/shared", get(projects::shared));
    route("/projects/recently-viewed", get(projects::viewed));
    let mut project = |path: &str, methods| route(&format!("/projects/{{project}}{path}"), methods);
    project("", get(projects::read).patch(projects::update).put(projects::update).delete(projects::delete));
    project("/view", post(projects::view));
    project("/star", post(projects::star));
    project("/move", post(projects::move_to));
    project("/archive", post(projects::archive));
    project("/unarchive", post(projects::unarchive));
    project("/duplicate", post(projects::duplicate));
    project("/share-stats", get(projects::visitors));
    project("/collaborators", get(projects::collaborators).post(projects::add_collaborator));
    project("/collaborators/{user}", delete(projects::remove_collaborator));
    project("/connector-settings", get(projects::connector_settings).put(projects::set_connector_settings));
    project("/connector-proxy-token", post(projects::connector_token));
    project("/data-token", post(projects::data_token));
    project("/ai-settings", get(project_ai::read).put(project_ai::update));
    project("/ai-settings/usage", get(project_ai::window));
    project("/ai-usage", get(project_ai::usage));
    project("/ai-usage.csv", get(project_ai::export));

    route("/projects/{project}/api-keys", get(api_keys::list).post(api_keys::create));
    route("/projects/{project}/api-keys/{key}", patch(api_keys::update).delete(api_keys::revoke));

    let mut workspace = |path: &str, methods| route(&format!("/workspaces/{{workspace}}{path}"), methods);
    // Without AI in projects, Node answers that there is no such route.
    if !std::env::var("DOABLE_APP_AI_ENABLED").is_ok_and(|enabled| enabled == "0") {
        workspace("/ai-extras", get(ai_extras::read).put(ai_extras::update));
        workspace("/personal-ai-extras", get(ai_extras::read_mine).put(ai_extras::update_mine));
        workspace("/ai-usage", get(usage::by_mode));
    }
    workspace("/ai-settings/defaults", get(ai_settings::defaults).put(ai_settings::update_defaults));
    workspace("/ai-settings/user-preferences", get(ai_settings::my_choices).put(ai_settings::update_my_choices));
    workspace("/ai-settings/user-allocations", get(ai_settings::allocations));
    workspace("/ai-settings/user-allocations/copy-my-settings", post(ai_settings::copy_mine));
    workspace(
        "/ai-settings/user-allocations/{member}",
        put(ai_settings::allocate).delete(ai_settings::forget_allocation),
    );
    workspace("/ai-settings/effective", get(ai_settings::effective));
    workspace("/ai-settings/copilot-accounts", get(ai_settings::accounts).post(ai_settings::add_account));
    workspace(
        "/ai-settings/copilot-accounts/{id}",
        patch(ai_settings::update_account).delete(ai_settings::remove_account),
    );
    workspace("/ai-settings/copilot-accounts/{id}/validate", post(ai_settings::check_account));
    workspace("/ai-settings/models", get(ai_providers::available));
    workspace("/ai-settings/providers", get(ai_providers::list).post(ai_providers::add));
    workspace("/ai-settings/providers/{id}", patch(ai_providers::update).delete(ai_providers::remove));
    workspace("/ai-settings/providers/{id}/validate", post(ai_providers::check));
    workspace("/ai-settings/providers/{id}/discover-models", post(ai_providers::discover));
    workspace("/ai-settings/providers/{id}/models", get(ai_providers::models));
    workspace("/sandbox/settings", get(sandbox::settings).put(sandbox::update_settings));
    workspace("/sandbox/rules", get(sandbox::rules).post(sandbox::add_rule));
    workspace("/sandbox/rules/{rule}", patch(sandbox::update_rule).delete(sandbox::remove_rule));
    workspace("/sandbox/audit", get(sandbox::audit));
    workspace("/sandbox/profiles/{key}", get(sandbox::profile));
    workspace("/sandbox/backends", get(sandbox::backends));
    workspace("/usage", get(usage::workspace));
    workspace("/usage/me", get(usage::mine));
    workspace("/usage/me/history", get(usage::history));
    workspace("/usage/me/hourly", get(usage::hourly));
    workspace("/usage/me/tokens", get(usage::token_split));
    workspace("/usage/me/credits", get(usage::credits));
    workspace("/usage/me/breakdown", get(usage::breakdown));
    workspace("/usage/members", get(usage::members));
    workspace("/usage/members/models", get(usage::member_models));
    workspace("/usage/providers", get(usage::providers));
    workspace("/usage/copilot-accounts", get(usage::copilot_accounts));
    workspace("/usage/top-consumers", get(usage::top_consumers));
    route("/workspaces/platform/usage", get(usage::platform));
    route("/workspaces/platform/usage/users", get(usage::platform_users));
    route("/workspaces/platform/usage/models", get(usage::platform_models));
    route("/workspaces/platform/usage/copilot-accounts", get(usage::platform_copilot_accounts));
    route("/workspaces/platform/usage/custom-providers", get(usage::platform_providers));

    route("/admin/status", get(admin_users::status));
    route("/admin/projects", get(admin_projects::list));
    route("/admin/email/config", get(admin_email::read).post(admin_email::write).delete(admin_email::remove));
    route("/admin/email/test", post(admin_email::test));
    route("/admin/email/verify", post(admin_email::verify));
    route("/admin/email/queue-stats", get(admin_email::stats));
    route("/admin/email/queue", get(admin_email::queue).delete(admin_email::purge));
    route("/admin/email/queue/retry-all", post(admin_email::retry_all));
    route("/admin/email/queue/{id}", get(admin_email::letter).delete(admin_email::delete));
    route("/admin/email/queue/{id}/retry", post(admin_email::retry));
    route("/admin/email/google/auth-url", get(admin_email::ask_google));
    route("/admin/email/google/callback", get(admin_email::from_google));
    route("/admin/projects/{id}", get(admin_projects::read));
    route("/admin/chat-sessions", get(admin_projects::chats));
    route("/admin/chat-sessions/{id}/messages", get(admin_projects::messages));
    route("/admin/thumbnail-logs", get(admin_projects::thumbnails));
    route("/admin/runtime/instances", get(admin_projects::instances));
    route("/admin/runtime/{id}/stop", post(admin_projects::stop));
    route("/admin/runtime/{id}/logs", get(admin_projects::logs));
    route("/admin/runtime/{id}/egress", get(admin_projects::egress));
    route("/admin/users", get(admin_users::list_users));
    route("/admin/users/bulk-update", post(admin_users::bulk_update));
    let mut user = |path: &str, methods| route(&format!("/admin/users/{{user}}{path}"), methods);
    user("/admin", patch(admin_users::set_admin));
    user("/role", patch(admin_users::set_role));
    user("/plan", patch(admin_users::set_plan));
    user("/credits", get(admin_users::read_credits).patch(admin_users::set_credits));
    user("/overrides", get(admin_users::overrides));
    user("/project-limit", get(admin_users::read_project_limit).patch(admin_users::set_project_limit));
    user("/ai-allocation", put(admin_ai::set_user).delete(admin_ai::reset_user));
    route("/admin/users/ai-allocations", get(admin_ai::list_users));
    route("/admin/users/ai-allocations/copy-my-settings", post(admin_ai::copy_mine));
    route("/admin/platform-ai-defaults", get(admin_ai::plan_defaults));
    route("/admin/platform-ai-defaults/{plan}", put(admin_ai::set_plan_default));
    route("/admin/platform-ai-defaults/apply-to-existing", post(admin_ai::apply_plan_default));
    route("/admin/abuse-flags", get(admin_ai::abuse));
    route("/ai/provider-catalog", get(ai_providers::catalog));
    route("/ai/providers/test-connection", post(ai_providers::try_out));
    route("/admin/plan-limits", get(admin_plans::list));
    route("/admin/plan-limits/{plan}", put(admin_plans::update));
    route("/admin/plan-limits/{plan}/reset", put(admin_plans::reset));
    route("/admin/tools/modes", get(admin_tools::list_modes));
    route(
        "/admin/tools/modes/{mode}",
        get(admin_tools::read_mode).put(admin_tools::set_mode).delete(admin_tools::remove_mode),
    );

    route("/admin/features", get(features::list).post(features::create));
    route("/admin/features/check/{key}", get(features::check));
    route("/admin/features/{key}", get(features::read).patch(features::update).delete(features::remove));
    route("/admin/features/{key}/overrides", get(features::list_overrides).post(features::set_override));
    route("/admin/features/{key}/overrides/{user}", delete(features::remove_override));
    route("/admin/dns-mode", get(features::dns_mode).put(features::set_dns_mode));
    route("/frameworks", get(frameworks::available));
    route("/admin/frameworks", get(frameworks::list_all).put(frameworks::update));
    route("/admin/mfa/users", get(admin_mfa::list_users));
    route("/admin/mfa/reset/{user}", post(admin_mfa::reset));
    route("/admin/signups", get(signups::list));
    route("/admin/signups/config", get(signups::read_config).put(signups::set_config));
    route("/admin/signups/blocked", get(signups::list_blocked));
    route("/admin/signups/blocked/{email}", delete(signups::unblock));
    route("/admin/signups/{user}/approve", post(signups::approve));
    route("/admin/signups/{user}/deny", post(signups::deny));
    route("/admin/signups/{user}/block", post(signups::block));

    route("/integrations", get(integrations::to_catalog));
    route("/integrations/catalog", get(integrations::catalog));
    route("/integrations/catalog/{id}", get(integrations::read));
    route("/integrations/connections", get(integrations::connections));
    route("/integrations/catalog/{id}/actions", get(integrations::actions));
    route("/integrations/connections/{id}/test", post(integrations::test_connection));
    route("/integrations/connections/{id}", delete(integrations::disconnect));
    route("/integrations/connect", post(integrations::connect));
    route("/integrations/oauth/{id}/authorize", get(integrations::authorize));
    route("/integrations/oauth/callback", get(integrations::returned));
    route("/integrations/oauth/finish", post(integrations::finish));
    route("/integrations/oauth/choose", post(integrations::choose));
    route("/integrations/enhanced-auth/{id}/authorize", get(integrations::authorize_account));
    route("/integrations/enhanced-auth/callback", get(integrations::returned));
    route("/integrations/supabase/orgs", get(integrations::organizations));
    route("/integrations/supabase/projects", get(integrations::supabase_projects));
    route("/integrations/supabase/use-existing", post(integrations::use_existing));
    route("/integrations/supabase/provision", post(integrations::provision));
    let mut manage = |path: &str, methods| route(&format!("/integrations/admin{path}"), methods);
    manage("/oauth-apps", get(integrations::list_apps).post(integrations::save_app));
    manage("/oauth-apps/{id}", delete(integrations::remove_app));
    manage("/enabled", get(integrations::list_enabled).post(integrations::enable_one));
    manage("/enabled/bulk", post(integrations::enable_many));
    manage("/enabled/{id}", delete(integrations::disable));
    manage("/platform-enabled", get(integrations::list_platform).post(integrations::enable_platform));
    manage("/platform-enabled/bulk", post(integrations::enable_platform_many));
    manage("/platform-enabled/{id}", delete(integrations::disable_platform));
    manage("/env-configured", get(integrations::in_environment));
    manage("/credentials", get(integrations::list_credentials).post(integrations::save_credentials));
    manage("/credentials/{id}", delete(integrations::remove_credentials));
    manage("/test", post(integrations::test));

    route("/analytics/script.js", get(analytics::script));
    route("/analytics/track", post(analytics::track));
    let mut report = |path: &str, methods| route(&format!("/analytics/projects/{{project}}{path}"), methods);
    report("/overview", get(analytics::overview));
    report("/timeseries", get(analytics::days));
    report("/pageviews", get(analytics::days));
    report("/events", get(analytics::events));
    report("/pages", get(analytics::pages));
    report("/referrers", get(analytics::referrers));
    report("/devices", get(analytics::devices));
    report("/browsers", get(analytics::browsers));
    report("/os", get(analytics::systems));
    report("/realtime", get(analytics::realtime));
    report("/settings", get(analytics::settings).put(analytics::update_settings));

    route("/projects/{project}/traces", get(traces::list));
    route("/projects/{project}/traces/{trace}", get(traces::read));
    route("/projects/{project}/trace-stats", get(traces::stats));
    route("/admin/traces/search", get(traces::search));
    route("/admin/traces/{trace}", get(traces::bundle));

    let mut version = |path: &str, methods| route(&format!("/projects/{{project}}/versions{path}"), methods);
    version("", get(versions::list).post(versions::create));
    version("/auto", post(versions::create_auto));
    version("/undo", post(versions::undo));
    version("/{id}", get(versions::read));
    version("/{id}/restore", post(versions::restore));
    version("/{id}/bookmark", patch(versions::bookmark));
    version("/{id}/diff/{other}", get(versions::compare));
    route("/projects/{project}/security/scan", post(security::start));
    route("/projects/{project}/security/results", get(security::results));
    route("/projects/{project}/security/dismiss/{id}", post(security::dismiss));

    route("/billing/plans", get(billing::plans));
    route("/billing/webhook", post(billing::webhook).layer(DefaultBodyLimit::max(MAX_BODY)));
    route("/billing/balance", get(billing::balance));
    route("/billing/credits", get(billing::read_credits));
    route("/billing/credits/usage", get(billing::spent));
    route("/billing/usage", get(billing::usage));
    route("/billing/invoices", get(billing::invoices));
    route("/billing/subscription", get(billing::subscription));
    route("/billing/limits", get(billing::read_limits));
    route("/billing/subscribe", post(billing::subscribe));
    route("/billing/portal", post(billing::portal));
    route("/billing/cancel", post(billing::cancel));
    route("/billing/top-up", post(billing::top_up));
    route("/billing/topup", post(billing::buy_package));
    route("/billing/topup/packages", get(billing::packages));
    route("/billing/topup/history", get(billing::purchases));
    route("/billing/grant", post(billing::grant));
    route("/billing/revoke", post(billing::revoke));

    route("/projects/{project}/context", get(context::list));
    route("/projects/{project}/context/initialize", post(context::initialize));
    let file = get(context::read).put(context::update).post(context::create).delete(context::remove);
    route("/projects/{project}/context/{name}", file);
    route("/workspaces/{workspace}/context", get(context::list_workspace));
    let file = get(context::read_workspace).put(context::update_workspace).delete(context::remove_workspace);
    route("/workspaces/{workspace}/context/{name}", file);
    route("/workspaces/{workspace}/context/user/list", get(context::list_mine));
    route("/workspaces/{workspace}/context/user/{name}", put(context::update_mine));

    route("/templates", get(templates::list));
    route("/templates/save-as-template", post(templates::keep));
    route("/templates/{id}", get(templates::read));
    route("/templates/{id}/preview", get(templates::preview));
    route("/templates/{id}/scaffold", post(templates::fill));
    route("/templates/{id}/use", post(templates::start));

    route("/domains/project/{project}", get(domains::list).post(domains::add));
    route("/domains/{id}", delete(domains::remove));
    route("/domains/{id}/verify", post(domains::verify));

    route("/community/discover", get(community::discover));
    route("/community/featured", get(community::featured));
    route("/community/categories", get(community::categories));
    route("/community/my/shared", get(community::shared));
    route("/community/{project}/share", post(community::share).delete(community::unshare));
    // What it was called before.
    route("/community/{project}/publish", post(community::renamed).delete(community::renamed));
    route("/community/{project}/remix", post(community::remix));
    route("/community/{project}/featured", put(community::feature));

    route("/marketplace", get(marketplace::overview));
    route("/marketplace/categories", get(marketplace::categories));
    route("/marketplace/featured", get(marketplace::featured));
    route("/marketplace/feed.json", get(marketplace::feed));
    route("/marketplace/my-listings", get(marketplace::mine));
    route("/marketplace/listings", get(marketplace::list).post(marketplace::create));
    // By its slug to read it, otherwise by its id.
    let listing = get(marketplace::read).put(marketplace::update).delete(marketplace::remove);
    route("/marketplace/listings/{id}", listing);
    route("/marketplace/listings/{id}/reviews", get(marketplace::reviews));
    route("/marketplace/listings/{id}/bundle", get(marketplace::download));
    route("/marketplace/listings/{id}/review", post(marketplace::review).delete(marketplace::remove_review));
    route("/marketplace/listings/{id}/build", post(marketplace::build));
    route("/marketplace/listings/{id}/publish", post(marketplace::publish));
    route("/marketplace/listings/{id}/install", post(marketplace::install).delete(marketplace::uninstall));
    route("/workspaces/{workspace}/marketplace/installs", get(marketplace::installs));
    route("/workspaces/{workspace}/environments/{id}/export", get(marketplace::export));
    // The marketplace's page asks for the second ones.
    for base in ["/workspaces/{workspace}/environments", "/marketplace/{workspace}/environments"] {
        route(&format!("{base}/import"), post(marketplace::import));
        let upload = post(marketplace::import_file).layer(DefaultBodyLimit::max(MAX_BUNDLE));
        route(&format!("{base}/import-bundle"), upload);
        route(&format!("{base}/import-url"), post(marketplace::import_url));
    }
    route(
        "/projects/{project}/environment",
        get(environments::read_of_project).put(environments::set_of_project).delete(environments::clear_of_project),
    );
    route("/workspaces/{workspace}/projects/{project}/effective-environment", get(environments::effective));

    route("/marketplace/listings/{id}/report", post(moderation::report));
    let mut market = |path: &str, methods| route(&format!("/admin/marketplace{path}"), methods);
    market("/moderation/queue", get(moderation::queue));
    market("/moderation/queue/{id}/decision", post(moderation::decide));
    market("/reports", get(moderation::reports));
    market("/reports/{id}/resolve", post(moderation::resolve));
    market("/listings/{id}/unpublish", post(moderation::unpublish));
    market("/listings/{id}/restore", post(moderation::restore));
    market("/listings/{id}/audit", get(moderation::audit));
    market("/publishers/{user}/verify", post(moderation::verify));

    route("/deploy/{project}", post(deploy::deploy));
    route("/deploy/{project}/stream", post(deploy::stream));
    route("/deploy/{project}/publish", post(deploy::publish).delete(deploy::unpublish));
    route("/deploy/{project}/publish/preview", post(deploy::publish_preview));
    route("/deploy/{project}/status", get(deploy::status));
    route("/deploy/{project}/history", get(deploy::history));
    route("/deploy/{project}/deployments", get(deploy::history));
    route("/deploy/{project}/deployments/{id}", get(deploy::one));
    route("/deploy/{project}/rollback/{id}", post(deploy::roll_back));

    route("/projects/{id}/preview-url", get(previews::url));
    route("/projects/{id}/dev-server/stop", post(previews::stop));
    route("/projects/{id}/dev-server/restart", post(previews::restart));
    route("/projects/{id}/speed-audit", get(speed::audit));
    route("/thumbnails/{name}/regenerate", post(previews::new_picture));
    route("/admin/thumbnails/generate-missing", post(previews::missing_pictures));
    route("/admin/dev-servers", get(previews::servers));
    route("/admin/dev-servers/{id}", delete(previews::kill));
    route("/admin/copilot-sessions", get(previews::engines).delete(previews::stop_engines));
    route("/admin/copilot-sessions/{id}", delete(previews::stop_engine));

    route("/admin/tracing/level", get(trace_levels::level_now).post(trace_levels::set_level));
    route("/admin/tracing/overrides", get(trace_levels::overrides).post(trace_levels::add));
    route("/admin/tracing/overrides/{id}", delete(trace_levels::revoke));

    route("/xray/active", get(xray::active));
    route("/xray/stuck", get(xray::stuck));
    route("/xray/stats", get(xray::all_stats));
    route("/xray/stats/{id}", get(xray::stats));
    route("/xray/history/{id}", get(xray::history));
    route("/xray/call/{id}", get(xray::call));
    route("/xray/spans", get(xray::spans));
    route("/xray/spans/stats", get(xray::span_stats));

    route("/health", get(health::whole));
    route("/health/live", get(health::live));
    route("/health/ready", get(health::ready));

    let missing = any(http::missing).layer(from_fn_with_state(app.clone(), http::shared));
    router.merge(crate::preview::routes()).fallback_service(missing.with_state(app.clone())).with_state(app)
}

/// `Number.parseInt(text, 10)`: the number it starts with.
fn whole_number(text: &str) -> Option<i64> {
    let text = zod::trim(text);
    let (sign, digits) = match text.strip_prefix('-') {
        Some(digits) => (-1, digits),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    };
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    if end == 0 {
        return None;
    }
    Some(sign * digits[..end].parse().unwrap_or(i64::MAX))
}

async fn check_member(app: &Shared, workspace: &str, user: Uuid) -> Result<(), Failure> {
    if zod::is_uuid(workspace) && app.db.member(workspace, user).await?.is_some() {
        return Ok(());
    }
    fail(403, "Not a member of this workspace")
}

async fn check_admin(app: &Shared, workspace: &str, user: Uuid) -> Result<(), Failure> {
    check_member(app, workspace, user).await?;
    const QUERY: &str = "
        SELECT role FROM workspace_members
        WHERE workspace_id = $1 AND user_id = $2 AND role IN ('owner', 'admin')";
    if app.db.one(QUERY, params![workspace, user]).await?.is_none() {
        return fail(403, "Requires admin or owner role");
    }
    Ok(())
}

/// The workspace of a project.
async fn find_project(app: &Shared, id: &str) -> Result<String, Failure> {
    const QUERY: &str = "SELECT workspace_id FROM projects WHERE id = $1 AND deleted_at IS NULL";
    let project = app.db.one(QUERY, params![id]).await?;
    match project.as_ref().and_then(|project| project["workspace_id"].as_str()) {
        Some(workspace) => Ok(workspace.to_owned()),
        None => fail(404, "Project not found"),
    }
}

/// Refuses what is not an id, which Postgres would call an error.
fn check_project(id: &str) -> Result<Uuid, Failure> {
    match id.parse::<Uuid>() {
        Ok(project) if zod::is_uuid(id) && !project.is_nil() => Ok(project),
        _ => fail(400, "Invalid project id"),
    }
}

/// Checks that the user may see a project. One they may not see looks like one
/// that does not exist.
async fn open_project(app: &Shared, id: &str, user: Uuid) -> Result<Access, Failure> {
    let project = check_project(id)?;
    match project_access(app.db.pool(), project, user).await? {
        Access::None => fail(404, "Project not found"),
        access => Ok(access),
    }
}

async fn edit_project(app: &Shared, id: &str, user: Uuid) -> Result<(), Failure> {
    match open_project(app, id, user).await? {
        Access::Edit => Ok(()),
        _ => fail(403, "You can only view this project"),
    }
}

/// A name without tags, or nothing.
fn clean_name(name: &Value) -> Option<String> {
    name.as_str().map(zod::without_tags).filter(|name| !name.is_empty())
}

/// A name for addresses.
fn slug(name: &str) -> String {
    slug_or(name, 50, "project")
}

/// The same, of `most` letters, or `usual` when there is nothing to make it of.
pub(crate) fn slug_or(name: &str, most: usize, usual: &str) -> String {
    let name = name.to_lowercase().replace(|c: char| !matches!(c, 'a'..='z' | '0'..='9'), "-");
    let mut name = name.split('-').filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-");
    name.truncate(most);
    if name.is_empty() { usual.into() } else { name }
}

#[cfg(test)]
mod tests {
    use super::{slug, whole_number};

    #[test]
    fn slugs() {
        assert_eq!(slug("Remix of  Toko Ani!"), "remix-of-toko-ani");
        assert_eq!(slug("日本"), "project");
        assert_eq!(slug(&"a".repeat(60)).len(), 50);
    }

    #[test]
    fn numbers_are_read_like_parse_int() {
        for (text, number) in
            [("12", Some(12)), (" -3x", Some(-3)), ("+4.9", Some(4)), ("x", None), ("", None), ("-", None)]
        {
            assert_eq!(whole_number(text), number, "{text}");
        }
        assert_eq!(whole_number("99999999999999999999"), Some(i64::MAX));
    }
}
