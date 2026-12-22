//! Immutable preview versions live outside the workspace and never touch its Git history.
use crate::{ServerState, files};
use async_trait::async_trait;
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::{get, post},
};
use haarness_core::{CoreError, CoreResult, Tool, ToolContext, ToolDefinition, ToolOutput};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};
use utoipa::{IntoParams, OpenApi, ToSchema};

const LIMIT: usize = 5 * 1024 * 1024;
type Failure = (StatusCode, String);
fn bad(error: impl std::fmt::Display) -> Failure {
    (StatusCode::BAD_REQUEST, error.to_string())
}
fn failure(error: Failure) -> CoreError {
    CoreError::Tool(error.1)
}
/// Where a workspace's preview versions live, under the server's data folder.
#[must_use]
pub fn versions_folder(workspace: &Path) -> Option<PathBuf> {
    directory(workspace).ok()
}
fn directory(workspace: &Path) -> Result<PathBuf, Failure> {
    let root = crate::data_folder().ok_or_else(|| bad("Preview storage is unavailable"))?;
    Ok(root.join("preview").join(files::hash(
        dunce::canonicalize(workspace)
            .map_err(bad)?
            .to_string_lossy()
            .as_bytes(),
    )))
}
fn validate(hash: &str) -> Result<(), Failure> {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("Invalid preview version"));
    }
    Ok(())
}
fn record(workspace: &Path, data: &[u8]) -> Result<String, Failure> {
    if data.len() > LIMIT {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "Preview exceeds 5 MiB".into(),
        ));
    }
    let hash = files::hash(data);
    let dir = directory(workspace)?;
    // A page can show what only its owner should see: the folder and its
    // versions are theirs alone, as saved tool output is.
    crate::data_folder::private_folder_blocking(&dir).map_err(bad)?;
    // Write a complete new blob before publishing it. Concurrent previews of identical bytes are safe.
    let temporary = dir.join(format!(".{}", uuid::Uuid::now_v7()));
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temporary).map_err(bad)?;
        file.write_all(data).map_err(bad)?;
        file.sync_all().map_err(bad)?;
        fs::rename(&temporary, dir.join(&hash)).map_err(bad)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result?;
    // Bound storage; re-previewing identical content refreshes its retention age.
    let mut versions = fs::read_dir(&dir)
        .map_err(bad)?
        .filter_map(Result::ok)
        .filter(|e| validate(&e.file_name().to_string_lossy()).is_ok())
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect::<Vec<_>>();
    versions.sort_by_key(|entry| entry.0);
    for (_, path) in versions.iter().take(versions.len().saturating_sub(500)) {
        let _ = fs::remove_file(path);
    }
    Ok(hash)
}
fn load(workspace: &Path, hash: &str) -> Result<Vec<u8>, Failure> {
    validate(hash)?;
    let mut data = Vec::new();
    fs::File::open(directory(workspace)?.join(hash))
        .map_err(|_| {
            (
                StatusCode::NOT_FOUND,
                "This preview version is no longer available".into(),
            )
        })?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut data)
        .map_err(bad)?;
    if data.len() > LIMIT || files::hash(&data) != hash {
        return Err(bad("Preview version failed integrity verification"));
    }
    Ok(data)
}
fn kind(path: &str) -> Option<&'static str> {
    match Path::new(path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => Some("html"),
        "svg" => Some("svg"),
        "md" | "markdown" | "mdx" | "mdown" | "mkd" | "mkdn" => Some("markdown"),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "bmp" | "ico" => Some("image"),
        _ => None,
    }
}
fn content(path: String, data: Vec<u8>) -> files::FileContent {
    use base64::Engine;
    let revision = files::hash(&data);
    let size = data.len() as u64;
    let (value, encoding) = match String::from_utf8(data.clone()) {
        Ok(text) if !text.contains('\0') => (text, "utf8"),
        _ => (
            base64::engine::general_purpose::STANDARD.encode(data),
            "base64",
        ),
    };
    let mime = match Path::new(&path)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => "text/plain",
    };
    files::FileContent {
        path,
        content: value,
        encoding: encoding.into(),
        mime: mime.into(),
        revision,
        size,
        directory: None,
    }
}

/// A preview's refusal of a file outside the chat's folder. Its words name
/// no path: they are what usage statistics may report (the model knows the
/// path it gave).
const OUTSIDE: &str = "Preview must be inside the workspace: the file is outside the workspace folder. Write the file inside that folder, and preview it with a path relative to it";
/// A preview's refusal of a path in the chat's folder that a link leads out
/// of it.
const LEADS_OUT: &str = "Preview must be inside the workspace: the path leads outside the workspace folder through a link. Preview a file that is inside the folder itself";

/// `path` with `.` and `..` read as written, without looking at the disk.
fn lexical(path: &Path) -> PathBuf {
    let mut read = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                read.pop();
            }
            other => read.push(other),
        }
    }
    read
}

/// Where `path` (absolute) really is: its nearest folder that exists,
/// resolved, with the names after it that do not exist yet.
fn real_path(path: &Path) -> PathBuf {
    let mut existing = path;
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = dunce::canonicalize(existing) {
            return rest.iter().rev().fold(real, |real, name| real.join(name));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

pub struct PreviewTool(pub PathBuf);
#[async_trait]
impl Tool for PreviewTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "preview".into(),
            description: "Show or refresh a workspace HTML, Markdown, SVG or image file beside the conversation. Call after creating or updating a visual file. Saves the exact version for later comparison and restore. Read-only; files must be inside the workspace and at most 5 MiB. HTML runs sandboxed: inline scripts and CSS plus https://unpkg.com libraries are allowed, network requests and navigation are blocked.".into(),
            input_schema: json!({"type":"object","properties":{"filePath":{"type":"string"},"mode":{"type":"string","enum":["preview","code"]},"title":{"type":"string"}},"required":["filePath"],"additionalProperties":false}),
        }
    }
    fn side_effectful(&self) -> bool {
        false
    }
    fn parallel_safe(&self, _: &serde_json::Value) -> bool {
        true
    }
    async fn execute(
        &self,
        arguments: serde_json::Value,
        context: ToolContext,
    ) -> CoreResult<ToolOutput> {
        self.validate_arguments(&arguments)?;
        // The file API and the saved versions are the project folder's; a
        // chat with a folder of its own previews files in that folder, named
        // from the project folder as the file panel opens them.
        let root = dunce::canonicalize(&self.0).map_err(|e| CoreError::Tool(e.to_string()))?;
        let given = context.workspace.clone();
        let folder =
            dunce::canonicalize(&context.workspace).map_err(|e| CoreError::Tool(e.to_string()))?;
        tokio::task::spawn_blocking(move || {
            // `~/site/index.html` is in the home folder, as for the other file tools.
            let requested = haarness_core::expand_home(arguments["filePath"].as_str().unwrap());
            let requested = Path::new(requested.as_ref());
            // An absolute path, or one with `..`, is compared where it really
            // is: `/tmp` is `/private/tmp` on macOS, a link may lead into the
            // folder, and Windows names a folder in any case. A path that is
            // in the folder as written but leads out through a link is
            // refused as that.
            let leaves = requested.is_absolute() || requested.components().any(|part| matches!(part, Component::ParentDir));
            let relative: PathBuf = if leaves {
                let named = folder.join(requested);
                match real_path(&named).strip_prefix(&folder) {
                    Ok(inside) => inside.to_path_buf(),
                    Err(_) if [&folder, &given].iter().any(|folder| lexical(&named).starts_with(folder)) => return Err(bad(LEADS_OUT)),
                    Err(_) => return Err(bad(OUTSIDE)),
                }
            } else {
                let named: PathBuf = requested.components().filter(|part| !matches!(part, Component::CurDir)).collect();
                if !real_path(&folder.join(&named)).starts_with(&folder) { return Err(bad(LEADS_OUT)); }
                named
            };
            let within = folder.strip_prefix(&root).map_err(|_| bad(OUTSIDE))?;
            let path = within.join(relative).to_string_lossy().replace('\\', "/");
            // The model may have named a file that never existed.
            let missing = |error: Failure| if error.0 == StatusCode::NOT_FOUND { bad(format!("File not found: {path}")) } else { error };
            let target = files::resolve_for_read(&root, &path).map_err(missing)?;
            if !target.starts_with(&folder) { return Err(bad(LEADS_OUT)); }
            let kind = kind(&path).ok_or_else(|| bad("Preview supports HTML, Markdown, SVG and images"))?;
            let data = files::bytes(&target).map_err(missing)?;
            if kind != "image" && !std::str::from_utf8(&data).is_ok_and(|text| !text.contains('\0')) { return Err(bad("Preview requires UTF-8 text")); }
            let version = record(&root, &data)?;
            Ok(ToolOutput {
                text: format!("Showing {path} in the file panel. HTML network access is limited to https://unpkg.com; embed data and use inline CSS/JavaScript."),
                metadata: json!({"preview":{"path":path,"kind":kind,"version":version,"size":data.len(),"mode":arguments["mode"].as_str().unwrap_or("preview"),"title":arguments["title"].as_str().unwrap_or(&path)}}),
            })
        }).await.map_err(|e| CoreError::Tool(e.to_string()))?.map_err(failure)
    }
}

#[derive(Deserialize, IntoParams, ToSchema)]
pub struct PreviewVersionQuery {
    pub path: String,
    pub hash: String,
}
#[derive(Deserialize, ToSchema)]
pub struct PreviewRestoreRequest {
    pub path: String,
    pub hash: String,
    pub revision: String,
}
#[derive(Serialize, ToSchema)]
pub struct PreviewRestoreResult {
    pub file: files::FileContent,
    pub backup: String,
}
#[derive(OpenApi)]
#[openapi(
    paths(preview_version, current_preview, restore_preview),
    components(schemas(
        PreviewVersionQuery,
        PreviewRestoreRequest,
        PreviewRestoreResult,
        PreviewCurrent
    ))
)]
pub struct PreviewApi;
pub fn routes() -> Router<ServerState> {
    Router::new()
        .route("/files/preview", get(preview_version))
        .route("/files/preview/current", get(current_preview))
        .route("/files/preview/restore", post(restore_preview))
}
#[derive(Serialize, ToSchema)]
pub struct PreviewCurrent {
    pub revision: Option<String>,
}
#[utoipa::path(get,path="/v1/files/preview/current",params(files::FileQuery),responses((status=200,body=PreviewCurrent)))]
pub async fn current_preview(
    State(state): State<ServerState>,
    Query(query): Query<files::FileQuery>,
) -> Result<Json<PreviewCurrent>, Failure> {
    tokio::task::spawn_blocking(move || {
        // A file that is gone, or whose folder is gone, has no revision.
        let revision = match files::resolve(&state.workspace, &query.path, true)
            .and_then(|path| files::bytes(&path))
        {
            Ok(data) => Some(files::hash(&data)),
            Err((StatusCode::NOT_FOUND, _)) => None,
            Err(error) => return Err(error),
        };
        Ok(Json(PreviewCurrent { revision }))
    })
    .await
    .map_err(bad)?
}
#[utoipa::path(get,path="/v1/files/preview",params(PreviewVersionQuery),responses((status=200,body=files::FileContent),(status=404,description="This preview version is no longer available (plain text)")))]
pub async fn preview_version(
    State(state): State<ServerState>,
    Query(query): Query<PreviewVersionQuery>,
) -> Result<Json<files::FileContent>, Failure> {
    tokio::task::spawn_blocking(move || {
        // Versions are workspace-scoped; the display path still follows the explorer contract.
        // A version is kept outside the workspace, so it still opens once its folder is gone.
        match files::resolve(&state.workspace, &query.path, true) {
            Ok(_) | Err((StatusCode::NOT_FOUND, _)) => {}
            Err(error) => return Err(error),
        }
        Ok(Json(content(
            query.path,
            load(&state.workspace, &query.hash)?,
        )))
    })
    .await
    .map_err(bad)?
}
#[utoipa::path(post,path="/v1/files/preview/restore",request_body=PreviewRestoreRequest,responses((status=200,body=PreviewRestoreResult)))]
pub async fn restore_preview(
    State(state): State<ServerState>,
    Json(input): Json<PreviewRestoreRequest>,
) -> Result<Json<PreviewRestoreResult>, Failure> {
    let root = state.workspace.clone();
    let path = input.path.clone();
    let hash = input.hash.clone();
    let revision = input.revision.clone();
    let (restored, backup) = tokio::task::spawn_blocking(move || {
        // A version whose folder was removed is put back into a new one,
        // as `current_preview` calls it deleted, not unavailable.
        let target = match files::resolve(&root, &path, true) {
            Ok(target) => Some(target),
            Err((StatusCode::NOT_FOUND, _)) => None,
            Err(error) => return Err(error),
        };
        if target
            .as_ref()
            .is_some_and(|target| fs::symlink_metadata(target).is_ok_and(|m| m.is_symlink()))
        {
            return Err(bad("Restoring symlinks is not supported"));
        }
        let data = match &target {
            Some(target) if target.exists() => files::bytes(target)?,
            _ => Vec::new(),
        };
        if files::hash(&data) != revision {
            return Err((
                StatusCode::CONFLICT,
                "File changed. Compare again before restoring.".into(),
            ));
        }
        let restored = content(path.clone(), load(&root, &hash)?);
        let backup = record(&root, &data)?;
        if target.is_none() {
            files::create_parents(&root, &path)?;
        }
        Ok((restored, backup))
    })
    .await
    .map_err(bad)??;
    // The existing editor's shared lock, revision check, symlink policy and atomic replace
    // recheck the current file after backup. A concurrent edit always aborts the restore.
    let file = files::write_file(
        State(state),
        Query(files::FileScope::default()),
        Json(files::FileWrite {
            path: input.path,
            content: restored.content,
            encoding: Some(restored.encoding),
            revision: input.revision,
        }),
    )
    .await?;
    Ok(Json(PreviewRestoreResult {
        file: file.0,
        backup,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A preview version is its owner's alone, in a folder only they can
    /// open, as saved tool output is.
    #[cfg(unix)]
    #[test]
    fn a_preview_version_is_readable_by_its_owner_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let root =
            std::env::temp_dir().join(format!("haarness-preview-mode-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&root).unwrap();
        let workspace = dunce::canonicalize(&root).unwrap();
        let hash = record(&workspace, b"<h1>private</h1>").unwrap();
        let folder = directory(&workspace).unwrap();
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join(&hash)), 0o600);
        fs::remove_dir_all(root).unwrap();
    }

    /// `~/page.html` is in the home folder, outside the project, never a
    /// project folder named `~` (that one is `./~/page.html`).
    #[tokio::test]
    async fn a_preview_path_from_the_home_folder_is_outside_the_project() {
        let root =
            std::env::temp_dir().join(format!("haarness-preview-home-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(root.join("~")).unwrap();
        fs::write(root.join("~/page.html"), "<h1>in the project</h1>").unwrap();
        let workspace = dunce::canonicalize(&root).unwrap();
        // Versions a test records stay out of the real app-data folder.
        if let Some(project) = directories::ProjectDirs::from("dev", "haarness", "haarness") {
            assert!(
                !directory(&workspace)
                    .unwrap()
                    .starts_with(project.data_local_dir())
            );
        }
        let refused = PreviewTool(workspace.clone())
            .execute(
                json!({"filePath": "~/page.html"}),
                ToolContext {
                    execution: haarness_core::ExecutionSettings::default(),
                    thread_id: haarness_protocol::ThreadId::new(),
                    turn_id: haarness_protocol::TurnId::new(),
                    workspace: workspace.clone(),
                    authorized_external_paths: Vec::new(),
                    cancel: tokio_util::sync::CancellationToken::new(),
                    invoker: None,
                },
            )
            .await
            .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("Preview must be inside the workspace"),
            "{refused}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    /// A file named by an absolute path that leads into the project through
    /// a link (`/tmp` is `/private/tmp` on macOS) is previewed, and a path
    /// with `./` in it is named as the file panel names it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_preview_path_through_a_link_or_with_dots_is_the_file_it_leads_to() {
        let root =
            std::env::temp_dir().join(format!("haarness-preview-link-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(root.join("real/site")).unwrap();
        fs::write(root.join("real/site/index.html"), "<h1>hello</h1>").unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let workspace = dunce::canonicalize(root.join("real")).unwrap();
        let context = || ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: haarness_protocol::ThreadId::new(),
            turn_id: haarness_protocol::TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: tokio_util::sync::CancellationToken::new(),
            invoker: None,
        };
        for named in [
            root.join("link/site/index.html")
                .to_string_lossy()
                .into_owned(),
            "./site/index.html".to_owned(),
        ] {
            let shown = PreviewTool(workspace.clone())
                .execute(json!({"filePath": named}), context())
                .await
                .unwrap_or_else(|error| panic!("{named}: {error}"));
            assert_eq!(
                shown.metadata["preview"]["path"], "site/index.html",
                "{named}"
            );
        }
        let refused = PreviewTool(workspace.clone())
            .execute(
                json!({"filePath": std::env::temp_dir().join("elsewhere.html")}),
                context(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("Preview must be inside the workspace")
                && refused.contains("Write the file inside that folder"),
            "{refused}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    /// A refusal says why in words without paths (which usage statistics
    /// could carry), and says when a link leads out.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_preview_refusal_says_why_without_paths() {
        let root = std::env::temp_dir().join(format!(
            "haarness-preview-out Acme {}",
            uuid::Uuid::now_v7()
        ));
        fs::create_dir_all(root.join("app")).unwrap();
        fs::create_dir_all(root.join("outside")).unwrap();
        fs::write(root.join("outside/page.html"), "<h1>away</h1>").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), root.join("app/out")).unwrap();
        let workspace = dunce::canonicalize(root.join("app")).unwrap();
        let context = || ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: haarness_protocol::ThreadId::new(),
            turn_id: haarness_protocol::TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: tokio_util::sync::CancellationToken::new(),
            invoker: None,
        };
        let elsewhere = root
            .join("outside/page.html")
            .to_string_lossy()
            .into_owned();
        let through_link = workspace
            .join("out/page.html")
            .to_string_lossy()
            .into_owned();
        for (named, why) in [
            (elsewhere, "the file is outside the workspace folder"),
            (
                "../outside/page.html".to_owned(),
                "the file is outside the workspace folder",
            ),
            (
                through_link,
                "the path leads outside the workspace folder through a link",
            ),
            (
                "out/page.html".to_owned(),
                "the path leads outside the workspace folder through a link",
            ),
        ] {
            let refused = PreviewTool(workspace.clone())
                .execute(json!({"filePath": named}), context())
                .await
                .unwrap_err()
                .to_string();
            assert!(
                refused.contains(&format!("Preview must be inside the workspace: {why}")),
                "{named}: {refused}"
            );
            assert!(
                !refused.contains("Acme") && !refused.contains('/'),
                "{named}: {refused}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn versions_are_workspace_scoped_bounded_and_verified() {
        let root = std::env::temp_dir().join(format!("haarness-preview-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(root.join("one")).unwrap();
        fs::create_dir_all(root.join("two")).unwrap();
        let one = root.join("one");
        let two = root.join("two");
        let hash = record(&one, b"<h1>first</h1>").unwrap();
        assert_eq!(load(&one, &hash).unwrap(), b"<h1>first</h1>");
        assert_eq!(record(&one, b"<h1>first</h1>").unwrap(), hash);
        assert!(load(&two, &hash).is_err());
        assert!(load(&one, "../secret").is_err());
        assert!(record(&one, &vec![0; LIMIT + 1]).is_err());
        fs::write(directory(&one).unwrap().join(&hash), "corrupt").unwrap();
        assert!(load(&one, &hash).is_err());
        fs::remove_dir_all(directory(&one).unwrap()).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
