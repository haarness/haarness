//! Host-level discovery delegates execution to the existing leased workspace daemons.
use super::{Paths, ensure_workspace_server_for_remote, inspect_workspace_server};
use anyhow::{Context, Result, ensure};
use haarness_protocol::{WorkspaceInfo, WorkspaceListResponse};
use haarness_server::remote::{
    BrowseOptions, DirectoryEntry, DirectoryListing, WorkspaceHost, WorkspaceTarget,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Mutex;

/// Chats without a project (the chat home) are this computer's alone.
const CHAT_HOME_STAYS: &str =
    "Chats without a project stay on their computer; open a project folder instead";

pub struct Host {
    pub paths: Paths,
    pub workspace: PathBuf,
    pub url: String,
    pub token: String,
    pub trust: bool,
    pub locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}
#[async_trait::async_trait]
impl WorkspaceHost for Host {
    async fn catalog(&self) -> Result<WorkspaceListResponse> {
        let paths = self.paths.clone();
        tokio::task::spawn_blocking(move || {
            let mut catalog = paths.workspace_manager()?.list(None)?;
            let hidden = hidden_projects(&paths)?;
            catalog
                .workspaces
                .retain(|workspace| !hidden.contains(&workspace.id) && workspace.exists);
            catalog.projects.retain(|project| {
                catalog
                    .workspaces
                    .iter()
                    .any(|workspace| workspace.project_id == project.id)
            });
            Ok(catalog)
        })
        .await?
    }
    async fn browse(
        &self,
        path: Option<String>,
        options: BrowseOptions,
    ) -> Result<DirectoryListing> {
        let paths = self.paths.clone();
        let workspace = self.workspace.clone();
        tokio::task::spawn_blocking(move || {
            // The chat home is a folder of Haarness's own: a computer reached
            // through it is browsed from the home folder.
            let chat_home = paths.workspace_id.as_deref().is_some_and(|id| {
                paths
                    .workspace_manager()
                    .and_then(|manager| Ok(manager.get(id)?))
                    .is_ok_and(|workspace| workspace.chat_home)
            });
            let default = if chat_home {
                directories::BaseDirs::new()
                    .context("Home folder is unavailable")?
                    .home_dir()
                    .to_path_buf()
            } else {
                workspace
            };
            list_directories(path, default, options)
        })
        .await?
    }
    async fn open(&self, path: String) -> Result<WorkspaceInfo> {
        let paths = self.paths.clone();
        let workspace = tokio::task::spawn_blocking(move || {
            let path = PathBuf::from(path);
            ensure!(
                path.is_absolute(),
                "Use an absolute path on the remote server"
            );
            let canonical = check_openable_folder(&path)?;
            Ok::<_, anyhow::Error>(paths.workspace_manager()?.register_local(&canonical)?)
        })
        .await??;
        ensure!(!workspace.chat_home, CHAT_HOME_STAYS);
        set_visible(&self.paths, &workspace.id, true)?;
        self.target(workspace.id.clone()).await?;
        Ok(workspace)
    }
    async fn close(&self, id: String) -> Result<()> {
        self.paths.workspace_manager()?.get(&id)?;
        set_visible(&self.paths, &id, false)
    }
    /// Reads and changes go to the same server: a busy one of another build
    /// takes both when it speaks this build's API (see
    /// [`ensure_workspace_server_for_remote`]).
    async fn target(&self, id: String) -> Result<WorkspaceTarget> {
        self.resolve(id, false).await
    }
    /// A chat without a project, published from the chat home, is reachable
    /// as that one chat; the chat home itself stays this computer's.
    async fn chat_target(&self, id: String, _read: bool) -> Result<WorkspaceTarget> {
        self.resolve(id, true).await
    }
}

impl Host {
    async fn resolve(&self, id: String, chat: bool) -> Result<WorkspaceTarget> {
        ensure!(
            !hidden_projects(&self.paths)?.contains(&id),
            "Project is closed on this remote host; open its folder to reconnect"
        );
        let paths = self.paths.clone();
        let (workspace, inside_chat_home) = tokio::task::spawn_blocking(move || {
            let manager = paths.workspace_manager()?;
            let workspace = manager.get(&id)?;
            let inside = manager.is_inside_chat_home(Path::new(&workspace.path))?;
            Ok::<_, anyhow::Error>((workspace, inside))
        })
        .await??;
        ensure!(!inside_chat_home, CHAT_HOME_STAYS);
        ensure!(chat || !workspace.chat_home, CHAT_HOME_STAYS);
        let lock = self
            .locks
            .lock()
            .await
            .entry(workspace.id.clone())
            .or_default()
            .clone();
        let _guard = lock.lock().await;
        let path = PathBuf::from(workspace.path);
        ensure!(path.is_dir(), "Project folder is unavailable");
        if path == self.workspace {
            return Ok(WorkspaceTarget {
                url: self.url.clone(),
                token: self.token.clone(),
            });
        }
        let paths = self.paths.scoped(&workspace.id, false)?;
        // A server already running for the project (Desktop's, say) is used
        // with the project configuration setting it was started with, so
        // reaching the project from Cloud never restarts it under the person.
        let trust = match inspect_workspace_server(&paths, &path).await {
            Ok(Some(live)) => live.info.project_trusted.unwrap_or(self.trust),
            _ => self.trust,
        };
        let discovery = ensure_workspace_server_for_remote(&paths, &path, trust).await?;
        Ok(WorkspaceTarget {
            url: discovery.url,
            token: discovery.token,
        })
    }
}

/// Verify that `path` exists, is a folder, and can actually be read before
/// registering it for remote access. On macOS, protected folders such as
/// `~/Documents`, `~/Desktop`, or `~/Downloads` can appear in `stat` while
/// rejecting `read_dir` with `PermissionDenied` until granted Files & Folders
/// access in System Settings.
fn check_openable_folder(path: &Path) -> Result<PathBuf> {
    let denied = |error: std::io::Error| -> anyhow::Error {
        match error.kind() {
            std::io::ErrorKind::NotFound => {
                anyhow::anyhow!("No such folder on this computer: {}", path.display())
            }
            std::io::ErrorKind::PermissionDenied => {
                if cfg!(target_os = "macos") {
                    anyhow::anyhow!(
                        "Haarness does not have macOS permission to read {}. Allow access in System Settings -> Privacy & Security -> Files and Folders, then try again.",
                        path.display()
                    )
                } else {
                    anyhow::anyhow!("Permission denied reading {}", path.display())
                }
            }
            _ => anyhow::anyhow!("Cannot open {}: {error}", path.display()),
        }
    };
    let metadata = std::fs::metadata(path).map_err(denied)?;
    ensure!(metadata.is_dir(), "Not a folder: {}", path.display());
    let canonical = dunce::canonicalize(path).map_err(denied)?;
    std::fs::read_dir(&canonical).map_err(denied)?;
    Ok(canonical)
}

fn list_directories(
    path: Option<String>,
    default: PathBuf,
    options: BrowseOptions,
) -> Result<DirectoryListing> {
    use std::collections::BTreeMap;
    let limit = options.limit.unwrap_or(200);
    ensure!(
        (1..=200).contains(&limit),
        "Choose a page size between 1 and 200"
    );
    ensure!(
        options.prefix.len() <= 4096 && options.after.as_ref().is_none_or(|v| v.len() <= 4096),
        "Folder filter is too long"
    );
    let path = match path.as_deref() {
        Some("~") => directories::BaseDirs::new()
            .context("Home folder is unavailable")?
            .home_dir()
            .to_path_buf(),
        Some(value) if value.starts_with("~/") => directories::BaseDirs::new()
            .context("Home folder is unavailable")?
            .home_dir()
            .join(&value[2..]),
        Some(value) => {
            ensure!(value.len() <= 16384, "Folder path is too long");
            PathBuf::from(value)
        }
        None => default,
    };
    ensure!(
        path.is_absolute(),
        "Use an absolute path on the remote server"
    );
    let path = dunce::canonicalize(&path).context("Folder is unavailable")?;
    ensure!(path.is_dir(), "Select a folder");
    let prefix = options.prefix.to_lowercase();
    let after = options.after.map(|name| (name.to_lowercase(), name));
    // Keep at most one page plus a look-ahead entry, even in very large folders.
    let mut entries = BTreeMap::new();
    for entry in std::fs::read_dir(&path).context("This folder cannot be read")? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        let key = (name.to_lowercase(), name.clone());
        if (!options.hidden && name.starts_with('.') && !options.prefix.starts_with('.'))
            || !key.0.starts_with(&prefix)
            || after.as_ref().is_some_and(|after| &key <= after)
            || !entry.path().is_dir()
        {
            continue;
        }
        entries.insert(
            key,
            DirectoryEntry {
                name,
                path: entry.path().display().to_string(),
            },
        );
        if entries.len() > limit + 1 {
            entries.pop_last();
        }
    }
    let more = entries.len() > limit;
    if more {
        entries.pop_last();
    }
    let next_cursor = more.then(|| entries.last_key_value().unwrap().1.name.clone());
    Ok(DirectoryListing {
        parent: path.parent().map(|path| path.display().to_string()),
        path: path.display().to_string(),
        directories: entries.into_values().collect(),
        next_cursor,
    })
}

/// Where the projects closed for remote access are listed.
pub(crate) fn hidden_projects_file(paths: &Paths) -> std::path::PathBuf {
    paths.config_dir().join("remote-hidden-projects.json")
}
/// Projects closed for remote access: Cloud cannot reach them.
pub(crate) fn hidden_projects(paths: &Paths) -> Result<std::collections::HashSet<String>> {
    match std::fs::read(hidden_projects_file(paths)) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(std::collections::HashSet::default())
        }
        Err(error) => Err(error.into()),
    }
}
pub(crate) fn set_visible(paths: &Paths, id: &str, visible: bool) -> Result<()> {
    std::fs::create_dir_all(paths.config_dir())?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.config_dir().join("remote-hidden-projects.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let mut hidden = hidden_projects(paths)?;
    if visible {
        hidden.remove(id);
    } else {
        hidden.insert(id.to_owned());
    }
    let temporary = paths.config_dir().join("remote-hidden-projects.json.tmp");
    std::fs::write(&temporary, serde_json::to_vec(&hidden)?)?;
    std::fs::rename(
        temporary,
        paths.config_dir().join("remote-hidden-projects.json"),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{BrowseOptions, CHAT_HOME_STAYS, Host};
    use haarness_server::remote::WorkspaceHost as _;

    #[tokio::test]
    async fn the_chat_home_stays_out_of_project_access_but_a_chat_published_from_it_is_reachable() {
        let root = std::env::temp_dir().join(format!(
            "haarness-remote-chat-home-{}",
            uuid::Uuid::now_v7()
        ));
        let home = root.join("Chat folders");
        std::fs::create_dir_all(&home).unwrap();
        let paths = crate::Paths::new(Some(&root.join("data"))).unwrap();
        let workspace = paths
            .workspace_manager()
            .unwrap()
            .register_chat_home(&home)
            .unwrap();
        assert!(workspace.chat_home);
        let host = Host {
            paths,
            workspace: std::path::PathBuf::from(&workspace.path),
            url: "http://127.0.0.1:1".into(),
            token: "home-token".into(),
            trust: false,
            locks: tokio::sync::Mutex::default(),
        };
        for refused in [
            host.target(workspace.id.clone()).await,
            host.read_target(workspace.id.clone()).await,
        ] {
            assert_eq!(refused.err().unwrap().to_string(), CHAT_HOME_STAYS);
        }
        for read in [true, false] {
            let target = host.chat_target(workspace.id.clone(), read).await.unwrap();
            assert_eq!(
                (target.url.as_str(), target.token.as_str()),
                ("http://127.0.0.1:1", "home-token")
            );
        }
        // Reached through the chat home, the computer is browsed from the
        // home folder, not from Haarness's own.
        let host = Host {
            paths: host.paths.scoped(&workspace.id, false).unwrap(),
            ..host
        };
        let listing = host.browse(None, BrowseOptions::default()).await.unwrap();
        let home = dunce::canonicalize(directories::BaseDirs::new().unwrap().home_dir()).unwrap();
        assert_eq!(listing.path, home.display().to_string());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn folders_inside_the_chat_home_are_refused_by_host_open_catalog_and_resolve() {
        let root = std::env::temp_dir().join(format!(
            "haarness-remote-chat-subfolder-{}",
            uuid::Uuid::now_v7()
        ));
        let home = root.join("Chat folders");
        let chat_dir = home.join("2026-12-08/chat-6532");
        std::fs::create_dir_all(&chat_dir).unwrap();
        let paths = crate::Paths::new(Some(&root.join("data"))).unwrap();
        let home_ws = paths
            .workspace_manager()
            .unwrap()
            .register_chat_home(&home)
            .unwrap();
        let host = Host {
            paths: paths.clone(),
            workspace: std::path::PathBuf::from(&home_ws.path),
            url: "http://127.0.0.1:1".into(),
            token: "home-token".into(),
            trust: false,
            locks: tokio::sync::Mutex::default(),
        };

        // `open` refuses a subfolder inside the chat home.
        let opened = host.open(chat_dir.display().to_string()).await;
        assert!(
            opened
                .err()
                .unwrap()
                .to_string()
                .contains("inside the chat home")
        );

        // Even if an older version left a chat subfolder in workspaces.json,
        // `catalog`, `target`, and `chat_target` all leave it out / refuse it.
        let registry_path = paths.workspace_registry();
        let mut raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        let canonical_chat = dunce::canonicalize(&chat_dir).unwrap();
        raw["projects"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": "p-chat",
                "name": "chat-6532",
                "root": canonical_chat.display().to_string(),
                "git": false,
                "createdAt": chrono::Utc::now(),
            }));
        raw["workspaces"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": "w-chat",
                "projectId": "p-chat",
                "name": "chat-6532",
                "path": canonical_chat.display().to_string(),
                "kind": "local",
                "managed": false,
                "createdAt": chrono::Utc::now(),
                "lastOpenedAt": chrono::Utc::now(),
                "exists": true,
                "chatHome": false,
            }));
        std::fs::write(&registry_path, serde_json::to_vec(&raw).unwrap()).unwrap();

        let catalog = host.catalog().await.unwrap();
        assert!(catalog.workspaces.is_empty(), "{catalog:?}");
        for refused in [
            host.target("w-chat".into()).await,
            host.chat_target("w-chat".into(), true).await,
            host.chat_target("w-chat".into(), false).await,
        ] {
            assert_eq!(refused.err().unwrap().to_string(), CHAT_HOME_STAYS);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn host_catalog_omits_deleted_directories_and_open_checks_readability() {
        let root = std::env::temp_dir().join(format!(
            "haarness-remote-missing-open-{}",
            uuid::Uuid::now_v7()
        ));
        let keep = root.join("keep");
        let gone = root.join("gone");
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::create_dir_all(&gone).unwrap();
        let paths = crate::Paths::new(Some(&root.join("data"))).unwrap();
        let manager = paths.workspace_manager().unwrap();
        let keep_ws = manager.register_local(&keep).unwrap();
        let gone_ws = manager.register_local(&gone).unwrap();
        std::fs::remove_dir_all(&gone).unwrap();

        let host = Host {
            paths: paths.clone(),
            workspace: std::path::PathBuf::from(&keep_ws.path),
            url: "http://127.0.0.1:1".into(),
            token: "tok".into(),
            trust: false,
            locks: tokio::sync::Mutex::default(),
        };

        // Deleted folder is omitted from the remote catalog automatically.
        let catalog = host.catalog().await.unwrap();
        assert_eq!(catalog.workspaces.len(), 1);
        assert_eq!(catalog.workspaces[0].id, keep_ws.id);
        assert!(!catalog.workspaces.iter().any(|w| w.id == gone_ws.id));

        // Opening a missing folder fails clearly without registering it.
        let missing = root.join("never-existed");
        let err = host
            .open(missing.display().to_string())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("No such folder"), "{err}");
        assert!(manager.find_by_path(&missing).unwrap().is_none());

        // On Unix (when non-root), opening an unreadable folder fails before registration.
        #[cfg(unix)]
        if std::env::var_os("USER").as_deref() != Some(std::ffi::OsStr::new("root")) {
            use std::os::unix::fs::PermissionsExt as _;
            let locked = root.join("locked");
            std::fs::create_dir_all(&locked).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let result = host.open(locked.display().to_string()).await;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            let err = result.unwrap_err().to_string();
            assert!(
                err.contains("permission") || err.contains("Permission denied"),
                "{err}"
            );
            assert!(manager.find_by_path(&locked).unwrap().is_none());
        }

        let _ = std::fs::remove_dir_all(root);
    }
}
