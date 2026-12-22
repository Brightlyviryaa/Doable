//! Connections to Postgres, and who may open a project.

use std::time::Duration;

use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod, Runtime, Timeouts};
use tokio_postgres_rustls::MakeRustlsConnect;
use uuid::Uuid;

/// For connecting, waiting for a free connection, and small queries.
pub const DB_TIMEOUT: Duration = Duration::from_secs(5);

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// TLS is used when the server or `sslmode` asks for it, and then the
/// certificate is always checked. `PGSSLROOTCERT` adds a private CA.
fn tls() -> Result<MakeRustlsConnect, Error> {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if let Ok(path) = std::env::var("PGSSLROOTCERT") {
        for cert in CertificateDer::pem_file_iter(path)? {
            roots.add(cert?)?;
        }
    }
    let provider = rustls::crypto::aws_lc_rs::default_provider().into();
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(MakeRustlsConnect::new(config))
}

pub fn pool(url: &str, connections: usize) -> Result<Pool, Error> {
    // The driver has no names for these; checking the certificate covers both.
    let url = url
        .replace("sslmode=verify-full", "sslmode=require")
        .replace("sslmode=verify-ca", "sslmode=require");
    let mut config: tokio_postgres::Config = url.parse()?;
    config.connect_timeout(DB_TIMEOUT);
    let manager = Manager::from_config(
        config,
        tls()?,
        ManagerConfig {
            recycling_method: RecyclingMethod::Fast,
        },
    );
    Ok(Pool::builder(manager)
        .max_size(connections)
        .runtime(Runtime::Tokio1)
        .timeouts(Timeouts {
            wait: Some(DB_TIMEOUT),
            create: Some(DB_TIMEOUT),
            recycle: Some(DB_TIMEOUT),
        })
        .build()?)
}

/// What a user may do in a project's room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    None,
    /// Watch, chat and comment, but not change the project.
    View,
    Edit,
}

/// Follows requireProjectAccess() in the API: the workspace role wins over the
/// role on the project.
fn access(workspace: Option<&str>, project: Option<&str>, public: bool) -> Access {
    match workspace.or(project) {
        Some("owner" | "admin" | "member" | "editor") => Access::Edit,
        // Includes roles added later, until someone decides what they allow.
        Some(_) => Access::View,
        // "Public" means shared by link, and the API makes whoever opens the
        // link an editor. Refusing here would only be a race with that.
        None if public => Access::Edit,
        None => Access::None,
    }
}

/// A missing project and a forbidden one look the same to the caller.
pub async fn project_access(pool: &Pool, project: Uuid, user: Uuid) -> Result<Access, Error> {
    const QUERY: &str = "
        SELECT wm.role::text, pc.role::text, p.visibility = 'public'::project_visibility
        FROM projects p
        LEFT JOIN workspace_members wm
          ON wm.workspace_id = p.workspace_id AND wm.user_id = $2
        LEFT JOIN project_collaborators pc
          ON pc.project_id = p.id AND pc.user_id = $2
        WHERE p.id = $1 AND p.deleted_at IS NULL
        LIMIT 1";
    let query = async {
        let client = pool.get().await?;
        let statement = client.prepare_cached(QUERY).await?;
        let Some(row) = client.query_opt(&statement, &[&project, &user]).await? else {
            return Ok::<_, Error>(Access::None);
        };
        Ok(access(row.try_get(0)?, row.try_get(1)?, row.try_get(2)?))
    };
    tokio::time::timeout(DB_TIMEOUT, query).await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_decide_what_a_user_may_do() {
        for role in ["owner", "admin", "member", "editor"] {
            assert_eq!(access(Some(role), None, false), Access::Edit, "{role}");
            assert_eq!(access(None, Some(role), false), Access::Edit, "{role}");
        }
        assert_eq!(access(None, Some("viewer"), false), Access::View);
        assert_eq!(access(Some("viewer"), Some("editor"), false), Access::View);
        // A public project does not lift someone who was made a viewer.
        assert_eq!(access(None, Some("viewer"), true), Access::View);
        assert_eq!(access(Some("new-role"), None, true), Access::View);
        assert_eq!(access(None, None, true), Access::Edit);
        assert_eq!(access(None, None, false), Access::None);
    }
}
