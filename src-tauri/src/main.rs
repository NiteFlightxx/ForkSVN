#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_release;
mod app_storage;
mod asset_stash;
mod binary_conflicts;
mod blueprint_compare;
mod conflict_review;
mod conflict_rules;
mod discard;
mod external_tools;
mod file_actions;
mod history_actions;
mod property_resolution;
mod svn;
mod svn_tools;
mod tree_resolution;
mod window_chrome;
#[cfg(test)]
mod workflow_tests;
mod workflows;

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use tauri::Manager;

#[derive(Debug, Serialize, Deserialize)]
pub struct CommandResult {
    pub success: bool,
    pub output: String,
    pub error: Option<String>,
    /// Paths reported as conflicted by `svn update`, if any. Success stays
    /// true because SVN itself exits 0; the UI uses this for a warning.
    #[serde(default)]
    pub conflicts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining_deleted_paths: Vec<String>,
}

fn success_output(output: String) -> CommandResult {
    CommandResult {
        success: true,
        output,
        error: None,
        conflicts: Vec::new(),
        remaining_deleted_paths: Vec::new(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
enum OpenTarget {
    Explorer,
    Vscode,
    Terminal,
}

/// Workspace directory passed on the command line, e.g. `orcasvn <path>`.
#[tauri::command]
fn launch_workspace_path() -> Option<String> {
    launch_workspace_arg(
        env::args_os().skip(1).map(PathBuf::from),
        &env::current_dir().ok()?,
    )
}

fn launch_workspace_arg(args: impl Iterator<Item = PathBuf>, cwd: &Path) -> Option<String> {
    let arg = args
        .into_iter()
        .find(|arg| !arg.to_string_lossy().starts_with('-'))?;
    let path = fs::canonicalize(cwd.join(arg)).ok()?;
    if !path.is_dir() {
        return None;
    }
    Some(strip_verbatim_prefix(&path.to_string_lossy()))
}

/// Windows `canonicalize` returns verbatim paths, which SVN does not accept.
fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
    }
}

#[tauri::command]
async fn configure_svn_executable(executable: Option<String>) -> Result<String, String> {
    svn::configure_svn_executable(executable.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_workspace_target(path: String, target: OpenTarget) -> Result<(), String> {
    match target {
        OpenTarget::Explorer => open_file_manager(&path),
        OpenTarget::Vscode => {
            let mut code_command = Command::new("code");
            code_command.arg(&path);
            if spawn_command(code_command).is_ok() {
                return Ok(());
            }

            for executable in vscode_candidates() {
                let mut command = Command::new(executable);
                command.arg(&path);
                if spawn_command(command).is_ok() {
                    return Ok(());
                }
            }

            #[cfg(target_os = "macos")]
            {
                let mut command = Command::new("open");
                command.args(["-a", "Visual Studio Code", &path]);
                if spawn_command(command).is_ok() {
                    return Ok(());
                }
            }

            Err("failed to open workspace: VS Code executable was not found".to_string())
        }
        OpenTarget::Terminal => open_terminal(&path),
    }
}

fn open_file_manager(path: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let mut command = Command::new("explorer");
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let mut command = Command::new("xdg-open");

    command.arg(path);
    spawn_command(command)
}

#[tauri::command]
async fn reveal_workspace_file(path: String, file: String) -> Result<(), String> {
    let workspace = fs::canonicalize(&path).map_err(|e| format!("invalid workspace path: {e}"))?;
    let target = resolve_workspace_child(&workspace, &file)?;

    #[cfg(target_os = "windows")]
    {
        let reveal_target = if target.exists() {
            target
        } else {
            target.parent().unwrap_or(&workspace).to_path_buf()
        };
        let mut command = Command::new("explorer");
        if reveal_target.is_file() {
            command.arg(format!("/select,{}", reveal_target.display()));
        } else {
            command.arg(reveal_target);
        }
        return spawn_command(command);
    }

    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        if target.exists() {
            command.arg("-R").arg(target);
        } else {
            command.arg(target.parent().unwrap_or(&workspace));
        }
        return spawn_command(command);
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let directory = if target.is_dir() {
            target.as_path()
        } else {
            target.parent().unwrap_or(&workspace)
        };
        let mut command = Command::new("xdg-open");
        command.arg(directory);
        spawn_command(command)
    }
}

fn spawn_command(mut command: Command) -> Result<(), String> {
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("failed to open workspace: {e}"))
}

#[tauri::command]
async fn delete_unversioned(path: String, files: Vec<String>) -> Result<CommandResult, String> {
    let identity = workflows::identity(&path).await?;
    let _writer = workflows::acquire_identity(&identity)?;
    let workspace = fs::canonicalize(&path).map_err(|e| format!("invalid workspace path: {e}"))?;
    let root = fs::canonicalize(&identity.root).map_err(|e| e.to_string())?;
    let prefix = workspace
        .strip_prefix(root)
        .map_err(|_| "Outside working copy")?;
    let paths = files
        .iter()
        .map(|file| {
            workflows::safe_child(&workspace, file)?;
            Ok(prefix.join(file).to_string_lossy().replace('\\', "/"))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let statuses = svn::scoped_status(&identity.root, &paths).await?;
    let mut removed = Vec::new();

    // Validate the entire selection before deleting anything; never trust a stale UI status.
    for (file, relative) in files.iter().zip(&paths) {
        if !statuses
            .get(relative)
            .is_some_and(|status| status.status_code == "unversioned")
        {
            return Err(format!("Path is no longer unversioned: {file}"));
        }
        let mut pending = vec![workflows::safe_child(&workspace, file)?];
        while let Some(next) = pending.pop() {
            let relative = next
                .strip_prefix(&workspace)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            workflows::safe_child(&workspace, &relative)?;
            if next.is_dir() {
                if next.join(".svn").exists() || next.join(".git").exists() {
                    return Err(format!(
                        "Nested repository must be removed separately: {file}"
                    ));
                }
                for child in fs::read_dir(next).map_err(|e| e.to_string())? {
                    pending.push(child.map_err(|e| e.to_string())?.path());
                }
            }
        }
    }

    for file in files {
        let target = resolve_workspace_child(&workspace, &file)?;
        if !target.exists() {
            return Err(format!("file does not exist: {file}"));
        }

        let canonical_target = fs::canonicalize(&target)
            .map_err(|e| format!("failed to resolve file path '{file}': {e}"))?;
        if !canonical_target.starts_with(&workspace) {
            return Err(format!("refusing to delete outside workspace: {file}"));
        }

        if canonical_target.is_dir() {
            fs::remove_dir_all(&canonical_target)
                .map_err(|e| format!("failed to delete directory '{file}': {e}"))?;
        } else {
            fs::remove_file(&canonical_target)
                .map_err(|e| format!("failed to delete file '{file}': {e}"))?;
        }
        removed.push(file);
    }

    Ok(success_output(removed.join("\n")))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StashUnversionedEntry {
    path: String,
    kind: String,
    content_base64: Option<String>,
}

// Entries are persisted in WebView local storage. Keep enough headroom for
// base64 expansion, existing patches, and storage-engine bookkeeping.
const MAX_UNVERSIONED_STASH_BYTES: u64 = 2 * 1024 * 1024;

fn collect_unversioned_entry(
    workspace: &Path,
    target: &Path,
    entries: &mut Vec<StashUnversionedEntry>,
    total_bytes: &mut u64,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(target).map_err(|e| e.to_string())?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "symbolic links are not supported: {}",
            target.display()
        ));
    }
    let relative = target.strip_prefix(workspace).map_err(|e| e.to_string())?;
    let path = relative.to_string_lossy().replace('\\', "/");
    if metadata.is_dir() {
        entries.push(StashUnversionedEntry {
            path,
            kind: "directory".to_string(),
            content_base64: None,
        });
        let mut children = fs::read_dir(target)
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        children.sort_by_key(|entry| entry.file_name());
        for child in children {
            collect_unversioned_entry(workspace, &child.path(), entries, total_bytes)?;
        }
    } else {
        *total_bytes = total_bytes.saturating_add(metadata.len());
        if *total_bytes > MAX_UNVERSIONED_STASH_BYTES {
            return Err("unversioned files exceed the 2 MB stash limit".to_string());
        }
        let content = fs::read(target).map_err(|e| e.to_string())?;
        entries.push(StashUnversionedEntry {
            path,
            kind: "file".to_string(),
            content_base64: Some(BASE64_STANDARD.encode(content)),
        });
    }
    Ok(())
}

#[tauri::command]
async fn read_unversioned_files(
    path: String,
    files: Vec<String>,
) -> Result<Vec<StashUnversionedEntry>, String> {
    let workspace = fs::canonicalize(&path).map_err(|e| format!("invalid workspace path: {e}"))?;
    let statuses = svn::status(&path).await.map_err(|e| e.to_string())?;
    let unversioned: std::collections::HashSet<String> = statuses
        .into_iter()
        .filter(|status| status.status_code == "unversioned")
        .map(|status| status.path.replace('\\', "/"))
        .collect();
    let mut entries = Vec::new();
    let mut total_bytes = 0;
    for file in files {
        let normalized = file.replace('\\', "/");
        if !unversioned.contains(&normalized) {
            return Err(format!("path is not unversioned: {file}"));
        }
        let target = resolve_workspace_child(&workspace, &file)?;
        let canonical = fs::canonicalize(&target).map_err(|e| e.to_string())?;
        if !canonical.starts_with(&workspace) {
            return Err(format!("refusing to read outside workspace: {file}"));
        }
        collect_unversioned_entry(&workspace, &canonical, &mut entries, &mut total_bytes)?;
    }
    Ok(entries)
}

fn validate_restore_target(workspace: &Path, target: &Path) -> Result<(), String> {
    let mut existing_parent = target
        .parent()
        .ok_or_else(|| "invalid restore path".to_string())?;
    while !existing_parent.exists() {
        existing_parent = existing_parent
            .parent()
            .ok_or_else(|| "invalid restore path".to_string())?;
    }
    let canonical_parent = fs::canonicalize(existing_parent).map_err(|e| e.to_string())?;
    if !canonical_parent.starts_with(workspace) {
        return Err(format!(
            "refusing to restore outside workspace: {}",
            target.display()
        ));
    }
    Ok(())
}

#[tauri::command]
async fn restore_unversioned_files(
    path: String,
    files: Vec<StashUnversionedEntry>,
    dry_run: bool,
) -> Result<(), String> {
    if dry_run {
        return restore_unversioned_files_impl(path, files, true).await;
    }
    let _writer = workflows::acquire(&path).await?;
    restore_unversioned_files_impl(path, files, false).await
}
async fn restore_unversioned_files_impl(
    path: String,
    files: Vec<StashUnversionedEntry>,
    dry_run: bool,
) -> Result<(), String> {
    let workspace = fs::canonicalize(&path).map_err(|e| format!("invalid workspace path: {e}"))?;
    if files.is_empty() {
        return Ok(());
    }

    let mut resolved = Vec::with_capacity(files.len());
    for entry in &files {
        if entry.kind != "file" && entry.kind != "directory" {
            return Err(format!("invalid stored entry kind: {}", entry.kind));
        }
        if entry.kind == "file" && entry.content_base64.is_none() {
            return Err(format!("stored file has no content: {}", entry.path));
        }
        let target = resolve_workspace_child(&workspace, &entry.path)?;
        validate_restore_target(&workspace, &target)?;
        if target.exists() {
            return Err(format!(
                "cannot restore because the path already exists: {}",
                entry.path
            ));
        }
        resolved.push((entry, target));
    }
    if dry_run {
        return Ok(());
    }

    resolved.sort_by_key(|(_, target)| target.components().count());
    for (entry, target) in resolved {
        if entry.kind == "directory" {
            fs::create_dir_all(&target)
                .map_err(|e| format!("failed to restore directory '{}': {e}", entry.path))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let encoded = entry.content_base64.as_deref().unwrap_or_default();
            let content = BASE64_STANDARD
                .decode(encoded)
                .map_err(|e| format!("invalid stored content for '{}': {e}", entry.path))?;
            fs::write(&target, content)
                .map_err(|e| format!("failed to restore file '{}': {e}", entry.path))?;
        }
    }
    Ok(())
}

fn resolve_workspace_child(workspace: &Path, file: &str) -> Result<PathBuf, String> {
    let relative = Path::new(file);
    if relative.is_absolute() {
        return Err(format!("absolute paths are not allowed: {file}"));
    }

    let mut target = workspace.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(part) => target.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("invalid path outside workspace: {file}"));
            }
        }
    }

    Ok(target)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GitignoreData {
    pub content: String,
    pub mtime: u64,
}

#[tauri::command]
async fn read_gitignore(path: String) -> Result<Option<GitignoreData>, String> {
    let gitignore_path = Path::new(&path).join(".gitignore");
    if !gitignore_path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&gitignore_path).map_err(|e| e.to_string())?;
    let mtime = fs::metadata(&gitignore_path)
        .map_err(|e| e.to_string())?
        .modified()
        .map_err(|e| e.to_string())?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Ok(Some(GitignoreData { content, mtime }))
}

fn vscode_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Ok(local_app_data) = env::var("LOCALAPPDATA") {
        candidates
            .push(PathBuf::from(&local_app_data).join("Programs\\Microsoft VS Code\\Code.exe"));
        candidates.push(
            PathBuf::from(&local_app_data)
                .join("Programs\\Microsoft VS Code Insiders\\Code - Insiders.exe"),
        );
    }

    if let Ok(program_files) = env::var("ProgramFiles") {
        candidates.push(PathBuf::from(&program_files).join("Microsoft VS Code\\Code.exe"));
        candidates.push(
            PathBuf::from(&program_files).join("Microsoft VS Code Insiders\\Code - Insiders.exe"),
        );
    }

    if let Ok(program_files_x86) = env::var("ProgramFiles(x86)") {
        candidates.push(PathBuf::from(&program_files_x86).join("Microsoft VS Code\\Code.exe"));
        candidates.push(
            PathBuf::from(&program_files_x86)
                .join("Microsoft VS Code Insiders\\Code - Insiders.exe"),
        );
    }

    candidates
}

#[cfg(target_os = "windows")]
fn open_terminal(path: &str) -> Result<(), String> {
    let workspace = PathBuf::from(path);
    let mut errors = Vec::new();

    let mut windows_terminal = Command::new("wt");
    windows_terminal.args(["-d", path]);
    match spawn_command(windows_terminal) {
        Ok(()) => return Ok(()),
        Err(error) => errors.push(format!("wt: {error}")),
    }

    let mut pwsh = Command::new("pwsh");
    pwsh.arg("-NoExit").current_dir(&workspace);
    match spawn_command(pwsh) {
        Ok(()) => return Ok(()),
        Err(error) => errors.push(format!("pwsh: {error}")),
    }

    let mut powershell = Command::new("powershell");
    powershell.arg("-NoExit").current_dir(&workspace);
    match spawn_command(powershell) {
        Ok(()) => return Ok(()),
        Err(error) => errors.push(format!("powershell: {error}")),
    }

    let mut cmd = Command::new("cmd");
    cmd.arg("/K").current_dir(&workspace);
    match spawn_command(cmd) {
        Ok(()) => Ok(()),
        Err(error) => {
            errors.push(format!("cmd: {error}"));
            Err(format!("failed to open terminal: {}", errors.join("; ")))
        }
    }
}

#[cfg(target_os = "macos")]
fn open_terminal(path: &str) -> Result<(), String> {
    let mut command = Command::new("open");
    command.args(["-a", "Terminal", path]);
    spawn_command(command)
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn open_terminal(path: &str) -> Result<(), String> {
    let candidates: [(&str, &[&str]); 4] = [
        ("x-terminal-emulator", &["--working-directory", path]),
        ("gnome-terminal", &["--working-directory", path]),
        ("konsole", &["--workdir", path]),
        ("xfce4-terminal", &["--working-directory", path]),
    ];
    let mut errors = Vec::new();
    for (executable, args) in candidates {
        let mut command = Command::new(executable);
        command.args(args);
        match spawn_command(command) {
            Ok(()) => return Ok(()),
            Err(error) => errors.push(format!("{executable}: {error}")),
        }
    }
    Err(format!("failed to open terminal: {}", errors.join("; ")))
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SvnStatus {
    pub path: String,
    pub status: String,
    pub status_code: String,
    pub prop_status: String,
    pub locked: bool,
    pub history: bool,
    pub switched: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SvnLogEntry {
    pub revision: u64,
    pub author: String,
    pub date: String,
    pub message: String,
    pub changed_paths: Vec<SvnLogPath>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SvnLogPath {
    pub path: String,
    pub action: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SvnInfo {
    pub path: String,
    pub url: String,
    pub repository_root: String,
    pub revision: u64,
    pub node_kind: String,
    pub schedule: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SvnAuthUser {
    pub username: String,
    pub realm: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DiffResult {
    pub path: String,
    pub diff: String,
    pub old_revision: u64,
    pub new_revision: u64,
}

#[tauri::command]
async fn svn_checkout(
    url: String,
    path: String,
    revision: Option<u64>,
    depth: Option<String>,
    ignore_externals: Option<bool>,
) -> Result<CommandResult, String> {
    workflows::valid_url(&url)?;
    svn::checkout(
        &url,
        &path,
        revision,
        depth.as_deref(),
        ignore_externals.unwrap_or(false),
    )
    .await
    .map(success_output)
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_update(
    path: String,
    revision: Option<u64>,
    expected_url: Option<String>,
    policy: Option<svn::UpdatePolicy>,
) -> Result<CommandResult, String> {
    run_svn_update(path, revision, expected_url, policy, None).await
}

#[derive(serde::Deserialize)]
struct UpdateScope {
    target: String,
    source: String,
}

#[tauri::command]
async fn svn_update_path(
    path: String,
    revision: u64,
    expected_url: String,
    scope: UpdateScope,
    policy: Option<svn::UpdatePolicy>,
) -> Result<CommandResult, String> {
    run_svn_update(
        path,
        Some(revision),
        Some(expected_url),
        policy,
        Some(scope),
    )
    .await
}

async fn run_svn_update(
    path: String,
    revision: Option<u64>,
    expected_url: Option<String>,
    policy: Option<svn::UpdatePolicy>,
    scope: Option<UpdateScope>,
) -> Result<CommandResult, String> {
    let started = std::time::Instant::now();
    let identity = workflows::identity(&path).await?;
    let _writer = workflows::acquire_identity(&identity)?;
    if let Some(expected) = expected_url {
        if svn::info(&path).await.map_err(|e| e.to_string())?.url != expected {
            return Err("Working-copy source changed; review the revision again".into());
        }
    }
    if let Some(scope) = &scope {
        if scope.target == "." {
            return Err("Select a file or folder inside the working copy".into());
        }
        workflows::safe_child(Path::new(&path), &scope.target)?;
        let xml = workflows::run(
            &path,
            &["info", "--xml", "--", &workflows::target(&scope.target)],
        )
        .await?;
        let owner = workflows::field(&xml, "wcroot-abspath");
        let canonical_root = std::fs::canonicalize(&identity.root).map_err(|e| e.to_string())?;
        if owner.is_empty()
            || std::fs::canonicalize(&owner).map_err(|e| e.to_string())? != canonical_root
        {
            return Err(format!("External or nested working copy: {}", scope.target));
        }
        let info = svn::parse_info_xml(&xml).map_err(|e| e.to_string())?;
        if info.url != scope.source || !matches!(info.node_kind.as_str(), "file" | "dir") {
            return Err("Working-copy path changed; reopen the item history".into());
        }
    }
    let check_ms = started.elapsed().as_secs_f64() * 1000.;
    workflows::progress("update-command", &path, 0, 0);
    let started = std::time::Instant::now();
    let policy = policy.unwrap_or_default();
    let result = if let Some(scope) = &scope {
        svn::update_at(&path, revision, policy, Some(&scope.target)).await
    } else {
        svn::update(&path, revision, policy).await
    };
    let update_ms = started.elapsed().as_secs_f64() * 1000.;
    // A failed update can already have changed files. Never let an older cached
    // inventory satisfy a later poll, and do not wait for its scan mutex here.
    let _ = svn::invalidate_status(Path::new(&path));
    tracing::info!(
        check_ms,
        update_ms,
        success = result.is_ok(),
        "SVN update command finished"
    );
    result
        .map(|output| {
            let conflicts = svn::parse_update_conflicts(&output);
            let remaining_deleted_paths =
                tree_resolution::update_residue(Path::new(&path), &output);
            CommandResult {
                success: true,
                output,
                error: None,
                conflicts,
                remaining_deleted_paths,
            }
        })
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_commit(
    path: String,
    message: String,
    files: Option<Vec<String>>,
    auto_delete_missing: Option<bool>,
    expected_url: Option<String>,
) -> Result<svn::CommitOutcome, String> {
    if let Some(files) = files.as_ref() {
        return svn::commit_selection(
            &path,
            &message,
            files,
            expected_url.as_deref(),
            auto_delete_missing.unwrap_or(false),
        )
        .await;
    }
    let _writer = workflows::acquire(&path).await?;
    svn::commit_with_options(
        &path,
        &message,
        files.as_deref(),
        auto_delete_missing.unwrap_or(false),
    )
    .await
    .map(svn::CommitOutcome::whole)
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_status(
    app: tauri::AppHandle,
    path: String,
    force: Option<bool>,
    include_inventory: Option<bool>,
) -> Result<Vec<SvnStatus>, String> {
    if include_inventory == Some(false) {
        // Post-update verification needs authoritative SVN state, without
        // rebuilding the filesystem inventory used by regular background polls.
        return svn::status(&path).await.map_err(|e| e.to_string());
    }
    svn::cached_status(
        &path,
        force.unwrap_or(false),
        app_storage::cache_dir(&app)
            .ok()
            .map(|path| path.join("workspace-status")),
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn svn_log(
    path: String,
    limit: Option<u32>,
    start_rev: Option<u64>,
    end_rev: Option<u64>,
    keyword: Option<String>,
    author: Option<String>,
    date_from: Option<String>,
    date_to: Option<String>,
) -> Result<Vec<SvnLogEntry>, String> {
    svn::log(
        &path,
        limit,
        start_rev,
        end_rev,
        keyword.as_deref(),
        author.as_deref(),
        date_from.as_deref(),
        date_to.as_deref(),
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn svn_history_base_fingerprint(path: String) -> Option<String> {
    svn::history_base_fingerprint(&path)
}

#[tauri::command]
async fn svn_history_presence(
    path: String,
    expected_url: String,
    source: String,
    entries: Vec<SvnLogEntry>,
) -> Result<svn::HistoryPresence, String> {
    svn::history_presence(&path, &expected_url, &source, &entries).await
}

#[tauri::command]
async fn svn_incoming_log(
    path: String,
    limit: Option<u32>,
    head: u64,
    local: u64,
) -> Result<Vec<SvnLogEntry>, String> {
    svn::incoming_log(&path, limit, head, local)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_current_user(path: String) -> Result<Option<SvnAuthUser>, String> {
    svn::current_user(&path).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_info(path: String) -> Result<SvnInfo, String> {
    svn::info(&path).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_local_revision(path: String) -> Result<u64, String> {
    svn::local_revision(&path).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_remote_info(path: String) -> Result<SvnInfo, String> {
    svn::remote_info(&path).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_diff(
    workspace_path: String,
    file: String,
    old_rev: Option<u64>,
    new_rev: Option<u64>,
) -> Result<DiffResult, String> {
    svn::diff(&workspace_path, &file, old_rev, new_rev)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_apply_patch(
    workspace_path: String,
    patch: String,
    reverse: bool,
) -> Result<CommandResult, String> {
    let _writer = workflows::acquire(&workspace_path).await?;
    svn::apply_patch(&workspace_path, &patch, reverse)
        .await
        .map(success_output)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_blame(workspace_path: String, file: String) -> Result<Vec<svn::BlameLine>, String> {
    svn::blame(&workspace_path, &file)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_add(path: String, files: Vec<String>) -> Result<CommandResult, String> {
    let _writer = workflows::acquire(&path).await?;
    svn::add(&path, &files)
        .await
        .map(success_output)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_delete(path: String, files: Vec<String>) -> Result<CommandResult, String> {
    let _writer = workflows::acquire(&path).await?;
    svn::delete(&path, &files)
        .await
        .map(success_output)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_revert(path: String, files: Vec<String>) -> Result<CommandResult, String> {
    let _writer = workflows::acquire(&path).await?;
    svn::revert(&path, &files)
        .await
        .map(success_output)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_resolve(
    path: String,
    files: Vec<String>,
    strategy: String,
) -> Result<CommandResult, String> {
    let _writer = workflows::acquire(&path).await?;
    svn::resolve(&path, &files, &strategy)
        .await
        .map(success_output)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_cleanup(path: String) -> Result<CommandResult, String> {
    let _writer = workflows::acquire(&path).await?;
    svn::cleanup(&path)
        .await
        .map(success_output)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_cleanup_cache(path: String, expected_url: String) -> Result<CommandResult, String> {
    let _writer = workflows::acquire(&path).await?;
    if svn::info(&path).await.map_err(|e| e.to_string())?.url != expected_url {
        return Err("Working-copy source changed; reopen this action".into());
    }
    workflows::run(&path, &["cleanup", "--vacuum-pristines", "--", "."])
        .await
        .map(success_output)
}

#[tauri::command]
async fn svn_switch(path: String, url: String) -> Result<CommandResult, String> {
    let _writer = workflows::acquire(&path).await?;
    svn::switch_cmd(&path, &url)
        .await
        .map(success_output)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn svn_merge(
    path: String,
    source: String,
    rev_start: u64,
    rev_end: u64,
) -> Result<CommandResult, String> {
    let _writer = workflows::acquire(&path).await?;
    svn::merge(&path, &source, rev_start, rev_end)
        .await
        .map(success_output)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod unversioned_stash_tests {
    use super::{
        collect_unversioned_entry, restore_unversioned_files_impl as restore_unversioned_files,
    };
    use std::fs;

    #[test]
    fn captures_and_restores_binary_files_and_empty_directories() {
        let root = std::env::temp_dir().join(format!(
            "orcasvn-unversioned-stash-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = root.join("new-dir");
        fs::create_dir_all(source.join("empty")).unwrap();
        fs::write(source.join("binary.dat"), [0, 1, 127, 255]).unwrap();

        let workspace = fs::canonicalize(&root).unwrap();
        let canonical_source = fs::canonicalize(&source).unwrap();
        let mut entries = Vec::new();
        let mut total_bytes = 0;
        collect_unversioned_entry(
            &workspace,
            &canonical_source,
            &mut entries,
            &mut total_bytes,
        )
        .unwrap();
        assert_eq!(total_bytes, 4);
        assert!(entries.iter().any(|entry| entry.path == "new-dir/empty"));

        fs::remove_dir_all(&source).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime
            .block_on(restore_unversioned_files(
                root.to_string_lossy().into_owned(),
                entries.clone(),
                true,
            ))
            .unwrap();
        assert!(!source.exists());
        runtime
            .block_on(restore_unversioned_files(
                root.to_string_lossy().into_owned(),
                entries.clone(),
                false,
            ))
            .unwrap();
        assert_eq!(
            fs::read(source.join("binary.dat")).unwrap(),
            [0, 1, 127, 255]
        );
        assert!(source.join("empty").is_dir());
        assert!(runtime
            .block_on(restore_unversioned_files(
                root.to_string_lossy().into_owned(),
                entries,
                true,
            ))
            .is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod launch_arg_tests {
    use super::{launch_workspace_arg, strip_verbatim_prefix};
    use std::path::PathBuf;

    #[test]
    fn strips_verbatim_prefixes_and_keeps_unc_roots() {
        assert_eq!(strip_verbatim_prefix(r"\\?\C:\wc"), r"C:\wc");
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\wc"),
            r"\\server\share\wc"
        );
        assert_eq!(strip_verbatim_prefix("/home/wc"), "/home/wc");
    }

    #[test]
    fn resolves_first_directory_argument_and_skips_flags() {
        let cwd = std::env::temp_dir();
        let expected = std::fs::canonicalize(&cwd).unwrap();
        let args = vec![PathBuf::from("-psn_0_123"), PathBuf::from(".")];
        let resolved = launch_workspace_arg(args.into_iter(), &cwd).unwrap();
        assert!(expected.to_string_lossy().ends_with(&resolved));
        assert!(launch_workspace_arg(std::iter::empty(), &cwd).is_none());
        assert!(
            launch_workspace_arg(vec![PathBuf::from("missing-orcasvn-dir")].into_iter(), &cwd)
                .is_none()
        );
    }
}

fn main() {
    tracing_subscriber::fmt::init();
    let context = tauri::generate_context!();
    #[cfg(windows)]
    if let Err(error) = window_chrome::set_app_user_model_id(&context.config().identifier) {
        tracing::warn!(%error, "Could not set the Windows application identity");
    }

    tauri::Builder::default()
        .setup(|app| {
            let migration_only = std::env::args_os().any(|arg| arg == "--migrate-local-data");
            let storage = app_storage::Storage::select(app.handle(), migration_only);
            if migration_only {
                match storage {
                    Ok(_) => std::process::exit(0),
                    Err(err) => {
                        eprintln!("{err}");
                        std::process::exit(1);
                    }
                }
            }
            let storage = storage?;
            let profile = storage.profile.clone();
            app.manage(storage);
            workflows::register_app(app.handle().clone());
            if app.get_webview_window("main").is_none() {
                if let Some(config) = app
                    .config()
                    .app
                    .windows
                    .iter()
                    .find(|config| config.label == "main")
                {
                    let builder = tauri::WebviewWindowBuilder::from_config(app.handle(), config)?;
                    if let Some(profile) = profile {
                        builder.data_directory(profile).build()?;
                    } else {
                        builder.build()?;
                    }
                }
            }
            #[cfg(windows)]
            if let Some(window) = app.get_webview_window("main") {
                if let Err(error) = window_chrome::set_taskbar_icon(&window) {
                    tracing::warn!(%error, "Could not set the Windows taskbar icon");
                }
            }
            Ok(())
        })
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .invoke_handler(tauri::generate_handler![
            app_release::latest_windows_installer,
            window_chrome::sync_window_chrome,
            svn_tools::svn_workspace_action,
            file_actions::workspace_item_details,
            discard::preview_workspace_discard,
            discard::preview_local_cleanup,
            discard::execute_workspace_discard,
            discard::cancel_workspace_discard,
            file_actions::open_workspace_item,
            external_tools::workspace_external_merge,
            blueprint_compare::workspace_blueprint_compare,
            svn_tools::workspace_properties,
            svn_tools::workspace_compare,
            file_actions::ignore_workspace_item,
            file_actions::export_workspace_patch,
            file_actions::workspace_diff_selection,
            asset_stash::asset_stash_candidates,
            asset_stash::asset_stash_create,
            asset_stash::asset_stash_list,
            asset_stash::asset_stash_check,
            asset_stash::asset_stash_apply,
            asset_stash::asset_stash_delete,
            asset_stash::asset_stash_export,
            asset_stash::asset_stash_import,
            asset_stash::asset_stash_migrate,
            asset_stash::asset_stash_preview,
            workflows::repository_identity,
            workflows::repository_branch,
            workflows::repository_list,
            workflows::repository_preview,
            workflows::repository_branch_merge_preview,
            workflows::repository_execute,
            workflows::repository_undo,
            workflows::repository_conflicts,
            workflows::repository_conflict_detail,
            workflows::repository_conflict_details,
            conflict_review::conflict_children,
            tree_resolution::preview_tree_resolution,
            tree_resolution::preview_tree_resolutions,
            tree_resolution::execute_tree_resolution,
            tree_resolution::tree_recovery_list,
            tree_resolution::tree_recovery_files,
            tree_resolution::tree_recovery_folder,
            tree_resolution::tree_recovery_delete,
            tree_resolution::tree_recovery_export,
            tree_resolution::tree_recovery_retry,
            property_resolution::preview_property_resolution,
            property_resolution::execute_property_resolution,
            workflows::repository_resolve,
            workflows::repository_resolve_selected,
            binary_conflicts::repository_resolve_conflict_rules,
            conflict_rules::match_conflict_rules,
            conflict_rules::load_conflict_rule_settings,
            conflict_rules::save_conflict_rule_settings,
            conflict_rules::preview_conflict_rules,
            workflows::repository_activities,
            configure_svn_executable,
            launch_workspace_path,
            svn_checkout,
            svn_update,
            svn_update_path,
            history_actions::history_copy,
            history_actions::history_directory_head,
            history_actions::history_checkout,
            history_actions::history_edit_message,
            history_actions::history_export_patches,
            workflows::repository_history_merge_preview,
            svn_commit,
            svn_status,
            svn_log,
            svn_incoming_log,
            svn_history_presence,
            svn_history_base_fingerprint,
            svn_current_user,
            svn_info,
            svn_local_revision,
            svn_remote_info,
            svn_diff,
            svn_apply_patch,
            svn_blame,
            svn_add,
            svn_delete,
            svn_revert,
            svn_resolve,
            svn_cleanup,
            svn_cleanup_cache,
            svn_switch,
            svn_merge,
            open_workspace_target,
            reveal_workspace_file,
            delete_unversioned,
            read_unversioned_files,
            restore_unversioned_files,
            read_gitignore,
        ])
        .run(context)
        .expect("error while running tauri application");
}
