use crate::{svn, workflows as w};
use quick_xml::{events::Event, Reader};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

/// Consume only explicit deletion notifications from this update. SVN may
/// retain unversioned build output in the deleted directory.
pub(crate) fn update_residue(workspace: &Path, output: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in output.lines() {
        let Some(path) = line.strip_prefix("D    ") else {
            continue;
        };
        let path = path.replace('\\', "/");
        if let Ok(full) = w::safe_child(workspace, &path) {
            if full.exists() {
                found.push(path);
            }
        }
    }
    found.sort();
    found.dedup();
    let mut outer: Vec<String> = Vec::new();
    for path in found {
        if !outer
            .iter()
            .any(|parent| path.starts_with(&format!("{parent}/")))
        {
            outer.push(path);
        }
        if outer.len() == 50 {
            break;
        }
    }
    outer
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    path: String,
    kind: &'static str,
    bytes: u64,
    hash: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    mode: &'static str,
    revision: u64,
    url: String,
    kind: String,
    moved_to: Option<String>,
    nodes: Vec<Node>,
    incoming_nodes: Vec<crate::conflict_review::Child>,
    keepable: Vec<String>,
    recreated: Option<Recreated>,
    old_only: Vec<String>,
    fingerprint: String,
}

#[derive(Clone, Debug, Serialize)]
struct Recreated {
    deleted: u64,
    added: u64,
}

fn recreated(xml: &str, path: &str) -> w::Result<Option<Recreated>> {
    let mut reader = Reader::from_str(xml);
    let mut revision = 0;
    let mut candidate = None;
    let mut action = None;
    let mut name = String::new();
    loop {
        match reader.read_event().map_err(|error| error.to_string())? {
            Event::Start(tag) if tag.name().as_ref() == b"logentry" => {
                revision = crate::conflict_review::attr(&tag, "revision")?
                    .parse()
                    .unwrap_or(0);
            }
            Event::Start(tag) if tag.name().as_ref() == b"path" => {
                action = Some(crate::conflict_review::attr(&tag, "action")?);
                name.clear();
            }
            Event::Text(value) if action.is_some() => {
                name.push_str(&value.unescape().map_err(|error| error.to_string())?);
            }
            Event::End(tag) if tag.name().as_ref() == b"path" => {
                let op = action.take().unwrap_or_default();
                if name == path && revision > 0 {
                    match op.as_str() {
                        "D" => {
                            return Ok(candidate.map(|added| Recreated {
                                deleted: revision,
                                added,
                            }))
                        }
                        "A" => candidate = Some(revision),
                        "R" => {
                            return Ok(Some(Recreated {
                                deleted: revision,
                                added: revision,
                            }))
                        }
                        _ => {}
                    }
                }
            }
            Event::Eof => return Ok(None),
            _ => {}
        }
    }
}

fn repository_path(url: &str, root: &str) -> w::Result<String> {
    let url = w::valid_url(url)?;
    let root = w::valid_url(root)?;
    let relative = url
        .path()
        .strip_prefix(root.path().trim_end_matches('/'))
        .filter(|path| path.starts_with('/'))
        .ok_or("Target outside repository")?;
    percent_encoding::percent_decode_str(relative)
        .decode_utf8()
        .map(|path| path.into_owned())
        .map_err(|error| error.to_string())
}

async fn inspect_lineage(
    workspace: &str,
    root: &str,
    old_url: &str,
    old_revision: u64,
    preview: &mut Preview,
) -> w::Result<()> {
    if old_revision >= preview.revision {
        return Ok(());
    }
    let path = repository_path(&preview.url, root)?;
    let parent = preview
        .url
        .rsplit_once('/')
        .ok_or("Missing repository parent")?
        .0;
    let history = w::run(
        workspace,
        &[
            "log",
            "--xml",
            "--verbose",
            "--limit",
            "200",
            "-r",
            &format!("{}:{}", preview.revision, old_revision + 1),
            "--",
            &format!("{parent}@{}", preview.revision),
        ],
    )
    .await?;
    preview.recreated = recreated(&history, &path)?;
    if preview.recreated.is_some() {
        let list = w::run(
            workspace,
            &[
                "list",
                "--xml",
                "--recursive",
                "--",
                &format!("{old_url}@{old_revision}"),
            ],
        )
        .await?;
        let old = crate::conflict_review::parse_children(&list, 10_000)?;
        if old.len() <= 10_000 {
            let current = preview
                .incoming_nodes
                .iter()
                .map(|node| &node.name)
                .collect::<std::collections::HashSet<_>>();
            preview.old_only = old
                .into_iter()
                .filter(|node| !current.contains(&node.name))
                .map(|node| node.name)
                .collect();
        }
    }
    Ok(())
}

#[derive(Clone)]
struct Inspection {
    identity: w::Identity,
    workspace_url: String,
    relative: String,
    full: PathBuf,
    orphan: bool,
    local_xml: String,
    conflict_xml: Option<String>,
    properties: Option<String>,
    preview: Preview,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryRecord {
    id: String,
    workspace: String,
    branch: String,
    root: String,
    uuid: String,
    path: String,
    relative: String,
    revision: u64,
    url: String,
    kind: String,
    mode: String,
    phase: String,
    created: i64,
    error: Option<String>,
    retryable: bool,
}

impl RecoveryRecord {
    fn belongs_to(&self, id: &str, info: &w::Identity) -> bool {
        self.id == id && self.root == info.root && (self.uuid == info.uuid || self.phase == "saved")
    }

    fn phase(&mut self, directory: &Path, phase: &str) -> w::Result<()> {
        self.phase = phase.into();
        self.store(directory)
    }

    fn store(&self, directory: &Path) -> w::Result<()> {
        w::atomic_json(&directory.join("operation.json"), self)
    }
}

fn recovery_directory(data: &Path, id: &str) -> w::Result<PathBuf> {
    if id.is_empty() || id.len() > 100 || !id.bytes().all(|c| c.is_ascii_digit() || c == b'-') {
        return Err("Invalid recovery item".into());
    }
    w::safe_child(data, &format!("conflict-recovery/{id}"))
}

fn read_recovery(directory: &Path) -> w::Result<RecoveryRecord> {
    let bytes = fs::read(directory.join("operation.json")).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

#[derive(Deserialize)]
struct SavedManifest {
    workspace: String,
    path: String,
    preview: SavedPreview,
}

#[derive(Deserialize)]
struct SavedPreview {
    nodes: Vec<SavedFile>,
    revision: u64,
    url: String,
    kind: String,
    mode: String,
}

fn read_manifest(directory: &Path) -> w::Result<SavedManifest> {
    let text = fs::read(directory.join("manifest.json")).map_err(|e| e.to_string())?;
    serde_json::from_slice(&text).map_err(|e| e.to_string())
}

fn recovery_details(directory: &Path, id: &str) -> w::Result<RecoveryRecord> {
    if directory
        .join("operation.json")
        .try_exists()
        .map_err(|e| e.to_string())?
    {
        return read_recovery(directory);
    }
    let manifest = read_manifest(directory)?;
    let created = fs::metadata(directory.join("manifest.json"))
        .and_then(|metadata| metadata.modified())
        .map(chrono::DateTime::<chrono::Utc>::from)
        .map_err(|e| e.to_string())?
        .timestamp_millis();
    Ok(RecoveryRecord {
        id: id.into(),
        workspace: manifest.workspace.clone(),
        root: manifest.workspace,
        path: manifest.path.clone(),
        relative: manifest.path,
        revision: manifest.preview.revision,
        url: manifest.preview.url.clone(),
        branch: manifest.preview.url,
        kind: manifest.preview.kind,
        mode: manifest.preview.mode,
        uuid: String::new(),
        phase: "saved".into(),
        created,
        error: None,
        retryable: false,
    })
}

#[tauri::command]
pub async fn tree_recovery_list(
    app: tauri::AppHandle,
    workspace: String,
) -> w::Result<Vec<RecoveryRecord>> {
    let info = w::identity(&workspace).await?;
    let data = w::data_dir(&app)?;
    tokio::task::spawn_blocking(move || {
        let directory = data.join("conflict-recovery");
        if !directory.exists() {
            return Ok(Vec::new());
        }
        let mut records = Vec::new();
        for item in fs::read_dir(directory).map_err(|e| e.to_string())? {
            let item = item.map_err(|e| e.to_string())?;
            let name = item.file_name().to_string_lossy().into_owned();
            let Ok(path) = recovery_directory(&data, &name) else {
                continue;
            };
            if let Ok(record) = recovery_details(&path, &name) {
                if record.belongs_to(&name, &info) {
                    records.push(record);
                }
            }
        }
        records.sort_by(|a, b| (&b.created, &b.id).cmp(&(&a.created, &a.id)));
        Ok(records)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Serialize, Deserialize)]
pub struct SavedFile {
    path: String,
    bytes: u64,
    hash: Option<String>,
}

fn saved_files(directory: &Path) -> w::Result<Vec<SavedFile>> {
    let manifest = read_manifest(directory)?;
    let payload = w::safe_child(directory, "files")?;
    Ok(manifest
        .preview
        .nodes
        .into_iter()
        .filter(|file| {
            file.hash.is_some()
                && w::safe_child(&payload, &file.path).is_ok_and(|path| path.is_file())
        })
        .collect())
}

#[tauri::command]
pub fn tree_recovery_files(app: tauri::AppHandle, id: String) -> w::Result<Vec<SavedFile>> {
    saved_files(&recovery_directory(&w::data_dir(&app)?, &id)?)
}

#[tauri::command]
pub fn tree_recovery_folder(app: tauri::AppHandle, id: String) -> w::Result<String> {
    let directory = recovery_directory(&w::data_dir(&app)?, &id)?;
    recovery_details(&directory, &id)?;
    Ok(directory.to_string_lossy().into_owned())
}

#[derive(Debug, Default, Serialize)]
pub struct RecoveryDeletion {
    deleted: usize,
    failures: Vec<RecoveryDeletionFailure>,
}

#[derive(Debug, Serialize)]
struct RecoveryDeletionFailure {
    id: String,
    error: String,
}

#[tauri::command]
pub async fn tree_recovery_delete(
    app: tauri::AppHandle,
    ids: Vec<String>,
    workspace: String,
) -> w::Result<RecoveryDeletion> {
    delete_recovery(&w::data_dir(&app)?, ids, &workspace).await
}

async fn delete_recovery(
    data: &Path,
    ids: Vec<String>,
    workspace: &str,
) -> w::Result<RecoveryDeletion> {
    if ids.is_empty() {
        return Err("Select recovery records to delete".into());
    }
    let info = w::identity(workspace).await?;
    let workspace_guard = w::acquire_identity(&info)?;
    let data = data.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let _workspace_guard = workspace_guard;
        let root = fs::canonicalize(&info.root).map_err(|error| error.to_string())?;
        let mut targets = Vec::new();
        for id in ids.into_iter().collect::<std::collections::BTreeSet<_>>() {
            let directory = recovery_directory(&data, &id)?;
            let record_guard = w::acquire_key(format!("tree-recovery:{id}"))?;
            let record = recovery_details(&directory, &id)?;
            if !record.belongs_to(&id, &info) {
                return Err("This recovery record belongs to another working copy".into());
            }
            let directory = fs::canonicalize(directory).map_err(|error| error.to_string())?;
            if directory.starts_with(&root) || root.starts_with(&directory) {
                return Err("Recovery data must be separate from the working copy".into());
            }
            let files = w::safe_child(&directory, "files")?;
            targets.push((id, directory, files, record_guard));
        }
        let mut result = RecoveryDeletion::default();
        for (id, directory, files, _record_guard) in targets {
            match remove_recovery_files(&directory, &files) {
                Ok(()) => result.deleted += 1,
                Err(error) => result.failures.push(RecoveryDeletionFailure {
                    id,
                    error: error.to_string(),
                }),
            }
        }
        Ok(result)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn remove_recovery_files(directory: &Path, files: &Path) -> std::io::Result<()> {
    // Keep the record readable if a locked backup file prevents complete deletion.
    if files.try_exists()? {
        fs::remove_dir_all(files)?;
    }
    fs::remove_dir_all(directory)
}

#[tauri::command]
pub async fn tree_recovery_export(
    app: tauri::AppHandle,
    id: String,
    paths: Vec<String>,
    destination: String,
) -> w::Result<usize> {
    let directory = recovery_directory(&w::data_dir(&app)?, &id)?;
    tokio::task::spawn_blocking(move || {
        let _record_guard = w::acquire_key(format!("tree-recovery:{id}"))?;
        let record = recovery_details(&directory, &id)?;
        let folder = fs::canonicalize(destination).map_err(|e| e.to_string())?;
        let source_root = w::safe_child(&directory, "files")?;
        if !folder.is_dir()
            || folder.starts_with(directory.parent().ok_or("Missing recovery root")?)
            || folder.starts_with(fs::canonicalize(record.root).map_err(|e| e.to_string())?)
        {
            return Err(
                "Choose an export folder outside the working copy and recovery data".into(),
            );
        }
        if paths.is_empty() || paths.len() > 10_000 {
            return Err("Select recovery files to export".into());
        }
        let files = saved_files(&directory)?
            .into_iter()
            .map(|file| (file.path.clone(), file))
            .collect::<std::collections::HashMap<_, _>>();
        let mut planned = Vec::new();
        for path in paths.into_iter().collect::<std::collections::BTreeSet<_>>() {
            let item = files
                .get(&path)
                .ok_or("File is not in the recovery manifest")?;
            let source = w::safe_child(&source_root, &path)?;
            let target = w::safe_child(&folder, &path)?;
            if target.try_exists().map_err(|e| e.to_string())? {
                return Err(format!("An exported file already exists: {path}"));
            }
            if crate::asset_stash::hash_file(&source)? != item.hash.as_deref().unwrap_or("") {
                return Err(format!("Recovery file hash changed: {path}"));
            }
            planned.push((source, target));
        }
        for (source, target) in &planned {
            crate::asset_stash::copy_file(source, target)?;
        }
        Ok(planned.len())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn filesystem_nodes(root: &Path, relative: &str) -> w::Result<Vec<Node>> {
    let mut nodes = Vec::new();
    let mut pending = vec![relative.to_owned()];
    while let Some(path) = pending.pop() {
        let full = w::safe_child(root, &path)?;
        let metadata = match fs::symlink_metadata(&full) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && path == relative => continue,
            Err(e) => return Err(e.to_string()),
        };
        if nodes.len() == 10_000 {
            return Err("Too many affected entries for a single resolution preview".into());
        }
        let (kind, bytes, hash) = if metadata.is_dir() {
            for item in fs::read_dir(&full).map_err(|e| e.to_string())? {
                let name = item.map_err(|e| e.to_string())?.file_name();
                let name = name.to_str().ok_or("Unsupported local file name")?;
                pending.push(format!("{path}/{name}"));
            }
            ("dir", 0, None)
        } else if metadata.is_file() {
            (
                "file",
                metadata.len(),
                Some(crate::asset_stash::hash_file(&full)?),
            )
        } else {
            return Err(format!("Unsupported filesystem node: {path}"));
        };
        nodes.push(Node {
            path,
            kind,
            bytes,
            hash,
        });
    }
    nodes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(nodes)
}

async fn scan(root: String, relative: String) -> w::Result<Vec<Node>> {
    tokio::task::spawn_blocking(move || filesystem_nodes(Path::new(&root), &relative))
        .await
        .map_err(|e| e.to_string())?
}

fn child_url(base: &str, relative: &str) -> w::Result<String> {
    let mut url = w::valid_url(base)?;
    let mut segments = url
        .path_segments_mut()
        .map_err(|_| "Invalid repository URL")?;
    segments.pop_if_empty();
    for component in relative.split('/') {
        segments.push(component);
    }
    drop(segments);
    Ok(url.into())
}

async fn status(root: &str, relative: &str) -> w::Result<String> {
    w::run(
        root,
        &[
            "status",
            "--xml",
            "--verbose",
            "--no-ignore",
            "--ignore-externals",
            "--depth",
            "infinity",
            "--",
            &w::target(relative),
        ],
    )
    .await
}

#[derive(Default)]
struct ChangedPath {
    path: String,
    action: String,
    copied_from: String,
}

/// An empty listing can also be caused by authz filtering. Require a visible
/// deletion in history before treating a missing URL as a deletion.
fn deletion(xml: &str, relative_url: &str) -> w::Result<Option<Option<String>>> {
    let mut reader = Reader::from_str(xml);
    let mut paths = Vec::new();
    let mut entry: Option<ChangedPath> = None;
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(tag) if tag.name().as_ref() == b"path" => {
                entry = Some(ChangedPath {
                    action: crate::conflict_review::attr(&tag, "action")?,
                    copied_from: crate::conflict_review::attr(&tag, "copyfrom-path")?,
                    ..Default::default()
                });
            }
            Event::Text(text) if entry.is_some() => {
                if let Some(entry) = &mut entry {
                    entry
                        .path
                        .push_str(&text.unescape().map_err(|e| e.to_string())?);
                }
            }
            Event::End(tag) if tag.name().as_ref() == b"path" => {
                paths.extend(entry.take());
            }
            Event::End(tag) if tag.name().as_ref() == b"logentry" => {
                if let Some(removed) = paths
                    .iter()
                    .find(|p| p.path == relative_url && p.action == "D")
                {
                    let moved = paths
                        .iter()
                        .find(|p| {
                            p.copied_from == removed.path && ["A", "R"].contains(&p.action.as_str())
                        })
                        .map(|p| p.path.clone());
                    return Ok(Some(moved));
                }
                // Do not use older deletions if this path has since reappeared.
                if paths
                    .iter()
                    .any(|p| p.path == relative_url && ["A", "R"].contains(&p.action.as_str()))
                {
                    return Ok(None);
                }
                paths.clear();
            }
            Event::Eof => return Ok(None),
            _ => {}
        }
    }
}

struct InspectionBatch {
    identity: w::Identity,
    workspace_url: String,
    head: Option<Result<u64, String>>,
    history: BTreeMap<String, Result<String, String>>,
}

async fn inspect_many(
    workspace: &str,
    files: &[String],
) -> w::Result<BTreeMap<String, w::Result<Inspection>>> {
    let scoped = fs::canonicalize(workspace).map_err(|e| e.to_string())?;
    let valid: Vec<_> = files
        .iter()
        .filter(|file| {
            file.split('/').all(|part| !matches!(part, "" | "." | ".."))
                && w::safe_child(&scoped, file).is_ok()
        })
        .cloned()
        .collect();
    let details = w::repository_conflict_details(workspace.into(), valid.clone()).await?;
    let root = fs::canonicalize(&details.identity.root).map_err(|e| e.to_string())?;
    let prefix = scoped
        .strip_prefix(&root)
        .map_err(|_| "Outside working copy")?;
    let workspace_url = if prefix.as_os_str().is_empty() {
        details.identity.url.clone()
    } else {
        svn::info(workspace).await.map_err(|e| e.to_string())?.url
    };
    let mut batch = InspectionBatch {
        identity: details.identity,
        workspace_url,
        head: None,
        history: BTreeMap::new(),
    };
    let targets: BTreeMap<_, _> = valid
        .into_iter()
        .map(|file| {
            let relative = prefix.join(&file).to_string_lossy().replace('\\', "/");
            (file, relative)
        })
        .collect();
    let paths: Vec<_> = targets.values().cloned().collect();
    let parents: Vec<_> = paths
        .iter()
        .map(|path| {
            path.rsplit_once('/')
                .map_or(".", |(parent, _)| parent)
                .to_owned()
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let (parents, parent_errors) =
        svn::target_documents(&batch.identity.root, &["info", "--xml"], &parents, b"entry").await;
    let (mut statuses, mut status_errors) = svn::target_documents(
        &batch.identity.root,
        &[
            "status",
            "--xml",
            "--verbose",
            "--no-ignore",
            "--ignore-externals",
            "--depth",
            "infinity",
        ],
        &paths,
        b"target",
    )
    .await;
    let mut conflicts: BTreeMap<_, _> = details
        .conflicts
        .into_iter()
        .map(|c| (c.path.clone(), c))
        .collect();
    let mut failures = details.failures;
    let mut results = BTreeMap::new();
    for file in files {
        let result = async {
            let relative = targets
                .get(file)
                .ok_or("Select an exact file or directory below the workspace")?;
            if let Some(error) = failures
                .remove(file)
                .or_else(|| status_errors.remove(relative))
            {
                return Err(error);
            }
            let parent = relative.rsplit_once('/').map_or(".", |(parent, _)| parent);
            let parent_xml = parents.get(parent).ok_or_else(|| {
                parent_errors
                    .get(parent)
                    .cloned()
                    .unwrap_or_else(|| format!("SVN info missing: {parent}"))
            })?;
            let local_xml = format!(
                "<status>{}</status>",
                statuses.remove(relative).unwrap_or_default()
            );
            let full = w::safe_child(&scoped, file)?;
            inspect_target(
                workspace,
                file,
                relative.clone(),
                full,
                local_xml,
                parent_xml,
                conflicts.remove(relative),
                &mut batch,
            )
            .await
        }
        .await;
        results.insert(file.clone(), result);
    }
    Ok(results)
}

async fn inspect(workspace: &str, file: &str) -> w::Result<Inspection> {
    inspect_many(workspace, &[file.to_owned()])
        .await?
        .remove(file)
        .ok_or("Missing resolution preview")?
}

async fn inspect_target(
    workspace: &str,
    file: &str,
    relative: String,
    full: PathBuf,
    local_xml: String,
    parent_xml: &str,
    detail: Option<w::Conflict>,
    batch: &mut InspectionBatch,
) -> w::Result<Inspection> {
    let info = batch.identity.clone();
    let root = Path::new(&info.root);
    let workspace_url = &batch.workspace_url;
    let rows = svn::parse_status_xml(&local_xml).map_err(|e| e.to_string())?;
    if local_xml.contains("file-external=\"true\"")
        || rows
            .iter()
            .any(|row| row.switched || row.status_code == "external")
    {
        return Err("The selection contains a switched path or a working-copy external".into());
    }
    let orphan = detail.is_none()
        && rows.iter().any(|row| {
            row.path == relative && ["unversioned", "ignored"].contains(&row.status_code.as_str())
        });
    let replacement = detail.is_none()
        && rows
            .iter()
            .any(|row| row.path == relative && row.status_code == "replaced");
    let replacement_info = if replacement {
        // Undoing only one half of a move can change schedules outside this
        // subtree. An ordinary replacement or copy has no coupled endpoint.
        if ["moved-from=", "moved-to=", "<moved-from>", "<moved-to>"]
            .iter()
            .any(|marker| local_xml.contains(marker))
        {
            return Err(
                "Resolve both paths of the SVN move before undoing this replacement".into(),
            );
        }
        if rows
            .iter()
            .any(|row| row.status_code == "conflicted" || row.prop_status == "conflicted")
        {
            return Err(
                "Resolve conflicts below the replaced path before undoing the replacement".into(),
            );
        }
        let xml = w::run(&info.root, &["info", "--xml", "--", &w::target(&relative)]).await?;
        if w::field(&xml, "schedule") != "replace" {
            return Err("The replacement changed; refresh the preview".into());
        }
        Some(xml)
    } else {
        None
    };
    let conflict = detail.as_ref();
    let summary = conflict.and_then(|c| c.summary.as_ref());
    if !orphan && !replacement && !summary.is_some_and(|s| s.tree_conflict) {
        return Err(
            "Select a tree conflict, a local replacement, or an unversioned path left by an update"
                .into(),
        );
    }
    let current_url = child_url(workspace_url, file)?;
    if Some(w::field(parent_xml, "url").as_str())
        != current_url.rsplit_once('/').map(|(parent, _)| parent)
    {
        return Err("The selected parent is switched to a different repository path".into());
    }
    let mut preview = Preview {
        mode: "manual",
        revision: 0,
        url: current_url.clone(),
        kind: String::new(),
        moved_to: None,
        nodes: Vec::new(),
        incoming_nodes: Vec::new(),
        keepable: Vec::new(),
        recreated: None,
        old_only: Vec::new(),
        fingerprint: String::new(),
    };
    if let Some(summary) = summary.filter(|s| s.operation != "update" && s.operation != "switch") {
        if let Some(source) = &summary.incoming {
            preview.revision = source.revision;
            preview.url = source.url.clone();
            preview.kind = source.kind.clone();
            if summary.operation == "merge"
                && summary.action == "delete"
                && summary.schedule == "normal"
                && source.kind == "none"
            {
                preview.mode = "mergeDelete";
            }
        }
    } else {
        if batch.head.is_none() {
            batch.head = Some(
                async {
                    let head = w::run(
                        workspace,
                        &[
                            "info",
                            "--xml",
                            "-r",
                            "HEAD",
                            "--",
                            &format!("{workspace_url}@HEAD"),
                        ],
                    )
                    .await?;
                    if w::field(&head, "uuid") != info.uuid {
                        return Err("The repository identity changed".into());
                    }
                    Ok(svn::parse_info_xml(&head)
                        .map_err(|e| e.to_string())?
                        .revision)
                }
                .await,
            );
        }
        preview.revision = batch.head.as_ref().expect("HEAD inspected").clone()?;
        let pinned = format!("{}@{}", current_url, preview.revision);
        match w::run(workspace, &["info", "--xml", "--", &pinned]).await {
            Ok(xml) => {
                preview.kind = svn::parse_info_xml(&xml)
                    .map_err(|e| e.to_string())?
                    .node_kind;
                if !orphan && ["dir", "file"].contains(&preview.kind.as_str()) {
                    preview.mode = if replacement {
                        "restoreReplacement"
                    } else {
                        "restore"
                    };
                }
            }
            Err(error) if error.contains("W170000") || error.contains("E160013") => {
                let relative_url = w::valid_url(&current_url)?;
                let repository_url = w::valid_url(&info.repository_root)?;
                let repository_path = repository_url.path().trim_end_matches('/');
                let path = relative_url
                    .path()
                    .strip_prefix(repository_path)
                    .filter(|p| p.starts_with('/'))
                    .ok_or("Target outside repository")?;
                // SVN log paths are decoded XML strings, while URL paths are percent encoded.
                let path = percent_encoding::percent_decode_str(path)
                    .decode_utf8()
                    .map_err(|e| e.to_string())?;
                let parent = current_url
                    .rsplit_once('/')
                    .ok_or("Missing repository parent")?
                    .0;
                let history_key = format!("{parent}@{}", preview.revision);
                if !batch.history.contains_key(&history_key) {
                    let history = w::run(
                        workspace,
                        &[
                            "log",
                            "--xml",
                            "--verbose",
                            "--stop-on-copy",
                            "--limit",
                            "200",
                            "-r",
                            &format!("{}:1", preview.revision),
                            "--",
                            &history_key,
                        ],
                    )
                    .await;
                    batch.history.insert(history_key.clone(), history);
                }
                let history = batch.history[&history_key]
                    .as_ref()
                    .map_err(String::clone)?;
                match deletion(history, &path)? {
                    Some(None) => {
                        preview.kind = "none".into();
                        preview.mode = "delete";
                    }
                    Some(Some(destination)) => {
                        preview.kind = "none".into();
                        preview.mode = "moved";
                        preview.moved_to = Some(destination);
                    }
                    None => preview.mode = "unknown",
                }
            }
            Err(error) => return Err(error),
        }
    }
    let mut properties = None;
    if ["restore", "restoreReplacement"].contains(&preview.mode) && preview.kind == "dir" {
        let pinned = format!("{}@{}", preview.url, preview.revision);
        let list = w::run(workspace, &["list", "--xml", "--recursive", "--", &pinned]).await?;
        preview.incoming_nodes = crate::conflict_review::parse_children(&list, 10_000)?;
        if preview.incoming_nodes.len() > 10_000 {
            return Err("Too many repository entries for a single resolution preview".into());
        }
        for node in &preview.incoming_nodes {
            w::safe_child(root, &format!("{relative}/{}", node.name))?;
        }
        let old = replacement_info
            .as_ref()
            .and_then(|xml| {
                w::field(xml, "copy-from-rev")
                    .parse::<u64>()
                    .ok()
                    .map(|rev| (w::field(xml, "copy-from-url"), rev))
            })
            .or_else(|| {
                summary
                    .and_then(|value| value.base.as_ref().filter(|source| source.kind == "dir"))
                    .map(|source| (source.url.clone(), source.revision))
            });
        if let Some((old_url, old_revision)) = old {
            // History or an old directory can be permission restricted. The
            // already-pinned restore remains possible, without claiming lineage.
            let _ = inspect_lineage(
                workspace,
                &info.repository_root,
                &old_url,
                old_revision,
                &mut preview,
            )
            .await;
        }
    }
    if ["delete", "restore", "restoreReplacement", "mergeDelete"].contains(&preview.mode) {
        preview.nodes = scan(info.root.clone(), relative.clone()).await?;
        if preview.mode == "restore" && preview.kind == "dir" {
            let repository_paths = preview
                .incoming_nodes
                .iter()
                .map(|node| {
                    (
                        format!("{relative}/{}", node.name).to_lowercase(),
                        node.kind.as_str(),
                    )
                })
                .collect::<std::collections::HashMap<_, _>>();
            for node in preview
                .nodes
                .iter()
                .filter(|node| node.kind == "file" && node.path != relative)
            {
                let path = node.path.to_lowercase();
                let artifact = conflict.is_some_and(|conflict| {
                    conflict
                        .versions
                        .iter()
                        .any(|v| v.path == node.path && v.side != "working")
                });
                if !artifact
                    && !repository_paths.contains_key(&path)
                    && !path
                        .match_indices('/')
                        .any(|(at, _)| repository_paths.get(&path[..at]) == Some(&"file"))
                {
                    preview.keepable.push(node.path.clone());
                }
            }
        }
        if !orphan {
            let result = w::run(
                &info.root,
                &[
                    "proplist",
                    "--xml",
                    "--verbose",
                    "--depth",
                    "infinity",
                    "--",
                    &w::target(&relative),
                ],
            )
            .await;
            match result {
                Ok(xml) => properties = Some(xml),
                Err(error)
                    if summary.is_some_and(|s| s.schedule == "delete")
                        && error.contains("W200005") => {}
                Err(error) => return Err(error),
            }
        }
        let fingerprint = serde_json::to_vec(&(
            &info,
            workspace_url,
            &relative,
            &preview,
            w::canonical_xml_fingerprint(&local_xml)?,
            &properties,
            conflict
                .map(|c| w::canonical_xml_fingerprint(&c.details))
                .transpose()?,
            replacement_info
                .as_deref()
                .map(w::canonical_xml_fingerprint)
                .transpose()?,
        ))
        .map_err(|e| e.to_string())?;
        preview.fingerprint = w::digest(&fingerprint);
    }
    Ok(Inspection {
        identity: info,
        workspace_url: workspace_url.clone(),
        relative,
        full,
        orphan,
        local_xml,
        conflict_xml: conflict.map(|c| c.details.clone()).or(replacement_info),
        properties,
        preview,
    })
}

#[tauri::command]
pub async fn preview_tree_resolution(workspace: String, file: String) -> w::Result<Preview> {
    Ok(inspect(&workspace, &file).await?.preview)
}

#[derive(Serialize)]
pub struct BatchPreview {
    file: String,
    preview: Option<Preview>,
    error: Option<String>,
}

#[tauri::command]
pub async fn preview_tree_resolutions(
    workspace: String,
    files: Vec<String>,
) -> w::Result<Vec<BatchPreview>> {
    let mut previews = inspect_many(&workspace, &files).await?;
    Ok(files
        .into_iter()
        .filter_map(|file| {
            previews.remove(&file).map(|result| match result {
                Ok(inspection) => BatchPreview {
                    file,
                    preview: Some(inspection.preview),
                    error: None,
                },
                Err(error) => BatchPreview {
                    file,
                    preview: None,
                    error: Some(error),
                },
            })
        })
        .collect())
}

#[cfg(test)]
#[test]
fn batch_audit_tree_previews_share_head_and_parent_history() {
    use crate::workflow_tests::{runtime, Fixture};

    let fixture = Fixture::new();
    let files: Vec<_> = (0..6).map(|index| format!("orphan-{index}.txt")).collect();
    for file in &files {
        fs::write(fixture.root().join(file), "uncaptured local data").unwrap();
    }
    crate::svn::capture_commands(&fixture.dev);
    let started = std::time::Instant::now();
    let rows = runtime()
        .block_on(preview_tree_resolutions(fixture.dev.clone(), files))
        .unwrap();
    let commands = crate::svn::take_commands(&fixture.dev);
    eprintln!(
        "audit tree_previews: {} commands in {:.1} ms",
        commands.len(),
        started.elapsed().as_secs_f64() * 1000.
    );
    assert_eq!(rows.len(), 6);
    assert!(
        rows.iter().all(|row| row
            .preview
            .as_ref()
            .is_some_and(|preview| preview.mode == "unknown")),
        "{:?}",
        rows.iter().map(|row| &row.error).collect::<Vec<_>>()
    );
    assert_eq!(
        commands
            .iter()
            .filter(|args| args[0] == "info" && args.windows(2).any(|pair| pair == ["-r", "HEAD"]))
            .count(),
        1
    );
    assert_eq!(commands.iter().filter(|args| args[0] == "log").count(), 1);
    assert_eq!(
        commands.iter().filter(|args| args[0] == "status").count(),
        2
    );
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    file: String,
    output: String,
    error: Option<String>,
    recovery: Option<String>,
    status: Option<svn::StatusPatch>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_tests::{runtime, Fixture};

    fn checkout(f: &Fixture, name: &str) -> String {
        let path = f.temp.join(name).to_string_lossy().into_owned();
        f.svn(None, &["checkout", &format!("{}/dev", f.url), &path]);
        path
    }

    fn choice(file: &str, inspection: &Inspection) -> Selection {
        Selection {
            file: file.into(),
            fingerprint: inspection.preview.fingerprint.clone(),
            keep: Vec::new(),
        }
    }

    #[test]
    fn tree_resolution_restores_an_incoming_add_and_rejects_a_stale_preview() {
        let f = Fixture::new();
        let dir = "Build @ & Tools";
        let observer = checkout(&f, "observer");
        let target = Path::new(&observer).join(dir);
        fs::create_dir(&target).unwrap();
        fs::write(target.join("local.dll"), b"local").unwrap();
        fs::create_dir(f.root().join(dir)).unwrap();
        fs::write(f.root().join(dir).join("remote.dll"), b"remote").unwrap();
        f.svn(Some(&f.dev), &["add", "--no-ignore", "--", &w::target(dir)]);
        f.svn(Some(&f.dev), &["commit", "-m", "add tools"]);
        assert!(f
            .svn(Some(&observer), &["update", "--accept", "postpone"])
            .contains("Tree conflicts: 1"));
        runtime().block_on(async {
            let restored = inspect(&observer, dir).await.unwrap();
            assert_eq!(restored.preview.mode, "restore", "{:?}", restored.preview);
            fs::write(target.join("local.dll"), b"edited after preview").unwrap();
            let data = f.temp.join("data");
            assert!(execute(&data, &observer, vec![choice(dir, &restored)])
                .await
                .is_err());
            assert!(!data.exists());
            let restored = inspect(&observer, dir).await.unwrap();
            let mut selection = choice(dir, &restored);
            selection.keep.push(format!("{dir}/local.dll"));
            let result = execute(&data, &observer, vec![selection]).await.unwrap();
            assert!(result[0].error.is_none(), "{result:?}");
            assert_eq!(
                result[0].status.as_ref().unwrap().entries[0].status_code,
                "unversioned"
            );
            assert_eq!(fs::read(target.join("remote.dll")).unwrap(), b"remote");
            assert_eq!(
                fs::read(target.join("local.dll")).unwrap(),
                b"edited after preview"
            );
            let recovery = Path::new(result[0].recovery.as_ref().unwrap());
            assert_eq!(
                fs::read(recovery.join("files").join(dir).join("local.dll")).unwrap(),
                b"edited after preview"
            );
            let record = read_recovery(recovery).unwrap();
            assert_eq!(record.phase, "finished");
            let legacy_id = w::id();
            let legacy_record = recovery_directory(&data, &legacy_id).unwrap();
            let legacy_files = legacy_record.join("files").join(dir);
            fs::create_dir_all(&legacy_files).unwrap();
            fs::copy(
                recovery.join("manifest.json"),
                legacy_record.join("manifest.json"),
            )
            .unwrap();
            fs::copy(
                recovery.join("files").join(dir).join("local.dll"),
                legacy_files.join("local.dll"),
            )
            .unwrap();
            let other_record = recovery_directory(&data, &w::id()).unwrap();
            fs::create_dir(&other_record).unwrap();
            fs::copy(
                recovery.join("manifest.json"),
                other_record.join("manifest.json"),
            )
            .unwrap();
            let before =
                w::canonical_xml_fingerprint(&f.svn(Some(&observer), &["status", "--xml"]))
                    .unwrap();
            let selected = vec![record.id.clone(), legacy_id.clone(), legacy_id];
            assert!(delete_recovery(&data, selected.clone(), &f.dev)
                .await
                .is_err());
            let mut invalid = selected.clone();
            invalid.push("invalid".into());
            assert!(delete_recovery(&data, invalid, &observer).await.is_err());
            {
                let _guard = w::acquire(&observer).await.unwrap();
                assert!(delete_recovery(&data, selected.clone(), &observer)
                    .await
                    .is_err());
            }
            assert!(recovery.is_dir());
            assert!(legacy_record.is_dir());
            let deletion = delete_recovery(&data, selected, &observer).await.unwrap();
            assert_eq!(deletion.deleted, 2);
            assert!(deletion.failures.is_empty());
            assert!(!recovery.exists());
            assert!(!legacy_record.exists());
            assert!(other_record.join("manifest.json").is_file());
            assert_eq!(
                w::canonical_xml_fingerprint(&f.svn(Some(&observer), &["status", "--xml"]))
                    .unwrap(),
                before
            );
            assert_eq!(
                fs::read(target.join("local.dll")).unwrap(),
                b"edited after preview"
            );
            assert_eq!(fs::read(target.join("remote.dll")).unwrap(), b"remote");
        });
    }

    #[test]
    fn tree_resolution_applies_remote_deletion_to_conflicted_stale_and_unversioned_nodes() {
        let f = Fixture::new();
        let dir = "Plugin Binaries";
        let stale = checkout(&f, "stale");
        let stale_path = Path::new(&stale).join(dir);
        fs::create_dir(&stale_path).unwrap();
        fs::write(stale_path.join("build.dll"), b"stale local").unwrap();
        fs::create_dir(f.root().join(dir)).unwrap();
        fs::write(f.root().join(dir).join("tracked.dll"), b"remote").unwrap();
        f.svn(Some(&f.dev), &["add", "--no-ignore", dir]);
        f.svn(Some(&f.dev), &["commit", "-m", "add binaries"]);
        f.svn(Some(&stale), &["update", "--accept", "postpone"]);
        let edited = checkout(&f, "edited");
        fs::write(
            Path::new(&edited).join(dir).join("tracked.dll"),
            b"local edits",
        )
        .unwrap();
        fs::write(Path::new(&edited).join("text.txt"), b"leave this alone").unwrap();
        let residue = checkout(&f, "residue");
        fs::write(
            Path::new(&residue).join(dir).join("residue.dll"),
            b"local build",
        )
        .unwrap();
        f.svn(Some(&f.dev), &["delete", dir]);
        f.svn(Some(&f.dev), &["commit", "-m", "remove binaries"]);
        for path in [&edited, &residue] {
            f.svn(Some(path), &["update", "--accept", "postpone"]);
        }
        runtime().block_on(async {
            let original_revision = w::remote(&f.dev, &format!("{}/dev", f.url))
                .await
                .unwrap()
                .0
                .revision;
            for (path, local, bytes, orphan) in [
                (&stale, "build.dll", b"stale local".as_slice(), false),
                (&edited, "tracked.dll", b"local edits".as_slice(), false),
                (&residue, "residue.dll", b"local build".as_slice(), true),
            ] {
                let inspection = inspect(path, dir).await.unwrap();
                assert_eq!(
                    inspection.preview.mode, "delete",
                    "{:?}",
                    inspection.preview
                );
                assert_eq!(inspection.orphan, orphan);
                let result = execute(&f.temp.join("data"), path, vec![choice(dir, &inspection)])
                    .await
                    .unwrap();
                assert!(result[0].error.is_none(), "{result:?}");
                assert!(result[0].status.as_ref().unwrap().entries.is_empty());
                assert!(!Path::new(path).join(dir).exists());
                assert_eq!(
                    fs::read(
                        Path::new(result[0].recovery.as_ref().unwrap())
                            .join("files")
                            .join(dir)
                            .join(local)
                    )
                    .unwrap(),
                    bytes
                );
            }
            assert_eq!(
                fs::read(Path::new(&edited).join("text.txt")).unwrap(),
                b"leave this alone"
            );
            assert_eq!(
                w::remote(&f.dev, &format!("{}/dev", f.url))
                    .await
                    .unwrap()
                    .0
                    .revision,
                original_revision
            );
        });
    }

    #[test]
    fn tree_resolution_never_treats_untracked_paths_or_moves_as_confirmed_deletion() {
        let f = Fixture::new();
        let observer = checkout(&f, "observer");
        fs::write(Path::new(&observer).join("never tracked.txt"), "local").unwrap();
        fs::write(Path::new(&observer).join("text.txt"), "changed").unwrap();
        f.svn(Some(&f.dev), &["move", "text.txt", "new.txt"]);
        f.svn(Some(&f.dev), &["commit", "-m", "move file"]);
        f.svn(Some(&observer), &["update", "--accept", "postpone"]);
        runtime().block_on(async {
            let unknown = inspect(&observer, "never tracked.txt").await.unwrap();
            assert_eq!(unknown.preview.mode, "unknown");
            assert!(unknown.preview.fingerprint.is_empty());
            let moved = inspect(&observer, "text.txt").await.unwrap();
            assert_eq!(moved.preview.mode, "moved");
            assert_eq!(moved.preview.moved_to.as_deref(), Some("/dev/new.txt"));
            assert!(moved.preview.fingerprint.is_empty());
        });
    }

    #[test]
    fn tree_resolution_restores_a_copied_replacement_with_missing_children() {
        let f = Fixture::new();
        let dir = "Plugins/ExampleMover";
        fs::create_dir_all(f.root().join(dir)).unwrap();
        fs::write(f.root().join(dir).join("old.txt"), "old repository content").unwrap();
        f.svn(Some(&f.dev), &["add", "Plugins"]);
        f.svn(Some(&f.dev), &["commit", "-m", "add plugin"]);
        let observer = checkout(&f, "replacement-review");
        let target = Path::new(&observer).join(dir);
        f.svn(Some(&f.dev), &["delete", dir]);
        f.svn(Some(&f.dev), &["commit", "-m", "delete the old plugin"]);
        fs::create_dir(f.root().join(dir)).unwrap();
        fs::write(
            f.root().join(dir).join("new.txt"),
            "latest repository content",
        )
        .unwrap();
        f.svn(Some(&f.dev), &["add", dir]);
        f.svn(
            Some(&f.dev),
            &["commit", "-m", "recreate plugin at the same path"],
        );
        f.svn(Some(&observer), &["delete", dir]);
        f.svn(
            Some(&observer),
            &["copy", &format!("{}/dev/{dir}@4", f.url), dir],
        );
        fs::remove_file(target.join("old.txt")).unwrap();
        fs::write(target.join("local.txt"), "saved local content").unwrap();
        fs::write(Path::new(&observer).join("text.txt"), "unrelated edit").unwrap();
        let before = f.svn(Some(&observer), &["status", "-v", "--xml", dir]);
        assert!(
            before.contains("item=\"replaced\"")
                && before.contains("copied=\"true\"")
                && before.contains("item=\"missing\""),
            "{before}"
        );
        runtime().block_on(async {
            let review = inspect(&observer, dir).await.unwrap();
            assert_eq!(review.preview.mode, "restoreReplacement");
            let lineage = review.preview.recreated.as_ref().unwrap();
            assert!(lineage.added > lineage.deleted);
            assert_eq!(review.preview.old_only, ["old.txt"]);
            assert!(review
                .preview
                .incoming_nodes
                .iter()
                .any(|node| node.name == "new.txt"));
            let data = f.temp.join("data");
            let result = execute(&data, &observer, vec![choice(dir, &review)])
                .await
                .unwrap();
            assert!(result[0].error.is_none(), "{result:?}");
            assert!(result[0].status.as_ref().unwrap().entries.is_empty());
            assert_eq!(
                fs::read_to_string(target.join("new.txt")).unwrap(),
                "latest repository content"
            );
            assert!(!target.join("local.txt").exists());
            assert!(!target.join("old.txt").exists());
            assert_eq!(
                fs::read_to_string(
                    Path::new(result[0].recovery.as_ref().unwrap())
                        .join("files")
                        .join(dir)
                        .join("local.txt")
                )
                .unwrap(),
                "saved local content"
            );
            let recovery = Path::new(result[0].recovery.as_ref().unwrap());
            let mut persisted = read_recovery(recovery).unwrap();
            assert_eq!(persisted.phase, "finished");
            assert_eq!(
                saved_files(recovery).unwrap()[0].path,
                format!("{dir}/local.txt")
            );
            persisted.phase(recovery, "updating").unwrap();
            fs::write(target.join("new.txt"), "local edit after interruption").unwrap();
            assert!(retry_from_record(&data, &persisted.id, &observer)
                .await
                .is_err());
            assert_eq!(
                fs::read_to_string(target.join("new.txt")).unwrap(),
                "local edit after interruption"
            );
            f.svn(Some(&observer), &["revert", &format!("{dir}/new.txt")]);
            assert!(retry_from_record(&data, &persisted.id, &observer)
                .await
                .unwrap()
                .error
                .is_none());
            assert_eq!(read_recovery(recovery).unwrap().phase, "finished");
            fs::remove_file(recovery.join("operation.json")).unwrap();
            let legacy = recovery_details(recovery, &persisted.id).unwrap();
            assert_eq!(legacy.phase, "saved");
            assert!(!legacy.retryable);
            let deletion = delete_recovery(&data, vec![legacy.id], &observer)
                .await
                .unwrap();
            assert_eq!(deletion.deleted, 1);
            assert!(deletion.failures.is_empty());
            assert!(!recovery.exists());
            assert_eq!(
                fs::read_to_string(target.join("new.txt")).unwrap(),
                "latest repository content"
            );
            assert_eq!(
                fs::read_to_string(Path::new(&observer).join("text.txt")).unwrap(),
                "unrelated edit"
            );
            assert_eq!(
                w::remote(&f.dev, &format!("{}/dev", f.url))
                    .await
                    .unwrap()
                    .0
                    .revision,
                review.preview.revision
            );
        });
    }

    #[test]
    fn tree_resolution_rejects_a_replacement_made_by_a_local_move() {
        let f = Fixture::new();
        f.svn(Some(&f.dev), &["delete", "delete.txt"]);
        f.svn(Some(&f.dev), &["move", "text.txt", "delete.txt"]);
        runtime().block_on(async {
            let error = inspect(&f.dev, "delete.txt").await.err().unwrap();
            assert!(error.contains("both paths of the SVN move"), "{error}");
            assert!(f.root().join("delete.txt").is_file());
            assert!(!f.root().join("text.txt").exists());
        });
    }

    #[test]
    fn tree_resolution_applies_merge_deletion_as_a_pending_change_without_using_head() {
        let f = Fixture::new();
        let target = checkout(&f, "merge-target");
        let other = format!("{}/publish", f.url);
        let file = "text.txt";
        let remote = f.temp.join("merge-source").to_string_lossy().into_owned();
        f.svn(None, &["checkout", &other, &remote]);
        f.svn(Some(&remote), &["delete", file]);
        f.svn(Some(&remote), &["commit", "-m", "merge source deletion"]);
        fs::write(Path::new(&target).join(file), "target version").unwrap();
        f.svn(Some(&target), &["commit", "-m", "edit merge target"]);
        f.svn(Some(&target), &["update"]);
        f.svn(
            Some(&target),
            &["merge", "--accept", "postpone", "-c", "4", &other, "."],
        );
        runtime().block_on(async {
            let inspection = inspect(&target, file).await.unwrap();
            assert_eq!(
                inspection.preview.mode, "mergeDelete",
                "{:?}",
                inspection.preview
            );
            assert_eq!(inspection.preview.revision, 4);
            let result = execute(
                &f.temp.join("data"),
                &target,
                vec![choice(file, &inspection)],
            )
            .await
            .unwrap();
            assert!(result[0].error.is_none(), "{result:?}");
            assert!(!Path::new(&target).join(file).exists());
            assert_eq!(
                result[0].status.as_ref().unwrap().entries[0].status_code,
                "deleted"
            );
            assert!(w::repository_conflict_detail(target, file.into())
                .await
                .unwrap()
                .conflict
                .is_none());
        });
    }
}

fn save_and_remove(
    data: &Path,
    inspected: &Inspection,
    record: &mut RecoveryRecord,
) -> w::Result<()> {
    let root = Path::new(&inspected.identity.root);
    let payload = data.join("files");
    fs::create_dir(&payload).map_err(|e| e.to_string())?;
    w::atomic_json(
        &data.join("manifest.json"),
        &serde_json::json!({
            "workspace": inspected.identity.root,
            "path": inspected.relative,
            "preview": inspected.preview,
        }),
    )?;
    for node in &inspected.preview.nodes {
        let file = w::safe_child(root, &node.path)?;
        let backup = w::safe_child(&payload, &node.path)?;
        if let Some(hash) = &node.hash {
            fs::create_dir_all(backup.parent().ok_or("Missing recovery parent")?)
                .map_err(|e| e.to_string())?;
            if crate::asset_stash::copy_file(&file, &backup)? != *hash {
                return Err(format!("Changed since preview: {}", node.path));
            }
        } else {
            fs::create_dir_all(backup).map_err(|e| e.to_string())?;
        }
    }
    if filesystem_nodes(root, &inspected.relative)? != inspected.preview.nodes {
        return Err("Local files changed during recovery copy. Generate a fresh preview.".into());
    }
    record.phase(data, "removing")?;
    for node in inspected.preview.nodes.iter().rev() {
        let file = w::safe_child(root, &node.path)?;
        if node.kind == "dir" {
            fs::remove_dir(file).map_err(|e| format!("{}: {e}", node.path))?;
        } else {
            fs::remove_file(file).map_err(|e| format!("{}: {e}", node.path))?;
        }
    }
    Ok(())
}

async fn update_pinned(root: &str, relative: &str, revision: u64) -> w::Result<String> {
    w::run(
        root,
        &[
            "update",
            "--ignore-externals",
            "--accept",
            "postpone",
            "--depth",
            "infinity",
            "-r",
            &revision.to_string(),
            "--",
            &w::target(relative),
        ],
    )
    .await
}

#[tauri::command]
pub async fn tree_recovery_retry(
    app: tauri::AppHandle,
    id: String,
    workspace: String,
) -> w::Result<Applied> {
    retry_from_record(&w::data_dir(&app)?, &id, &workspace).await
}

async fn retry_from_record(data: &Path, id: &str, workspace: &str) -> w::Result<Applied> {
    let directory = recovery_directory(data, id)?;
    let info = w::identity(workspace).await?;
    let _guard = w::acquire_identity(&info)?;
    let mut record = read_recovery(&directory)?;
    if record.id != id
        || !record.retryable
        || record.phase != "updating"
        || record.root != info.root
        || record.uuid != info.uuid
        || fs::canonicalize(&record.workspace).ok() != fs::canonicalize(workspace).ok()
        || svn::info(workspace).await.map_err(|e| e.to_string())?.url != record.branch
    {
        return Err("This recovery item cannot be continued in the current working copy".into());
    }
    let full = w::safe_child(Path::new(&info.root), &record.relative)?;
    let scoped = w::safe_child(
        &fs::canonicalize(workspace).map_err(|e| e.to_string())?,
        &record.path,
    )?;
    if scoped
        != w::safe_child(
            &fs::canonicalize(&info.root).map_err(|e| e.to_string())?,
            &record.relative,
        )?
    {
        return Err("Recovery path changed".into());
    }
    let expected_url = child_url(&info.url, &record.relative)?;
    if expected_url != record.url
        || !["delete", "restore", "restoreReplacement"].contains(&record.mode.as_str())
    {
        return Err("Recovery target no longer matches this repository path".into());
    }
    w::ensure_owned(&info.root, &record.relative).await?;
    let xml = status(&info.root, &record.relative).await?;
    let mut reader = Reader::from_str(&xml);
    loop {
        match reader.read_event().map_err(|error| error.to_string())? {
            Event::Start(tag) | Event::Empty(tag) if tag.name().as_ref() == b"wc-status" => {
                if crate::conflict_review::attr(&tag, "revision")?
                    .parse::<u64>()
                    .is_ok_and(|rev| rev > record.revision)
                {
                    return Err("The path was updated beyond the recovery revision".into());
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    let entries = svn::parse_status_xml(&xml).map_err(|e| e.to_string())?;
    if xml.contains("file-external=\"true\"")
        || entries.iter().any(|entry| {
            entry.switched
                || entry.history
                || !["normal", "none", "missing", "incomplete"]
                    .contains(&entry.status_code.as_str())
                || ["modified", "conflicted"].contains(&entry.prop_status.as_str())
        })
    {
        return Err("Files or SVN state changed since the failed operation. Review the path before retrying.".into());
    }
    let result = update_pinned(&info.root, &record.relative, record.revision).await;
    let _ = svn::invalidate_status(Path::new(workspace));
    let mut output = String::new();
    let verified = async {
        output = result?;
        if record.mode == "delete" {
            if full.try_exists().map_err(|e| e.to_string())? {
                return Err("The path still exists".into());
            }
        } else {
            let xml = w::run(
                &info.root,
                &["info", "--xml", "--", &w::target(&record.relative)],
            )
            .await?;
            let actual = svn::parse_info_xml(&xml).map_err(|e| e.to_string())?;
            if actual.url != record.url
                || actual.revision != record.revision
                || actual.node_kind != record.kind
                || !full.exists()
            {
                return Err("The restored node does not match the verified target".into());
            }
        }
        let xml = status(&info.root, &record.relative).await?;
        if svn::parse_status_xml(&xml)
            .map_err(|e| e.to_string())?
            .iter()
            .any(|entry| {
                !["normal", "none"].contains(&entry.status_code.as_str())
                    || ["modified", "conflicted"].contains(&entry.prop_status.as_str())
            })
        {
            return Err("The path still has pending SVN changes".into());
        }
        Ok(())
    }
    .await;
    record.error = verified.err();
    if record.error.is_none() {
        record.phase = "finished".into();
    }
    record.store(&directory)?;
    let status = record.error.is_none().then(|| svn::StatusPatch {
        workspace: workspace.into(),
        expected_url: record.branch.clone(),
        paths: Vec::new(),
        subtrees: vec![record.path.clone()],
        entries: Vec::new(),
    });
    Ok(Applied {
        file: record.path,
        output,
        error: record.error,
        recovery: Some(directory.to_string_lossy().into_owned()),
        status,
    })
}

async fn apply_one(
    data: &Path,
    workspace: &str,
    file: String,
    inspected: Inspection,
    keep: Vec<String>,
) -> Applied {
    let root = &inspected.identity.root;
    let id = w::id();
    let recovery = data.join("conflict-recovery").join(&id);
    let target = w::target(&inspected.relative);
    let revision = inspected.preview.revision.to_string();
    let mode = inspected.preview.mode;
    let mut output = String::new();
    let mut record = RecoveryRecord {
        id,
        workspace: workspace.into(),
        branch: inspected.workspace_url.clone(),
        root: root.clone(),
        uuid: inspected.identity.uuid.clone(),
        path: file.clone(),
        relative: inspected.relative.clone(),
        revision: inspected.preview.revision,
        url: inspected.preview.url.clone(),
        kind: inspected.preview.kind.clone(),
        mode: mode.into(),
        phase: "preparing".into(),
        created: chrono::Utc::now().timestamp_millis(),
        error: None,
        retryable: !inspected.orphan && mode != "mergeDelete" && keep.is_empty(),
    };
    let result: w::Result<()> = async {
        fs::create_dir_all(&recovery).map_err(|e| e.to_string())?;
        if w::canonical_xml_fingerprint(&status(root, &inspected.relative).await?)?
            != w::canonical_xml_fingerprint(&inspected.local_xml)?
        {
            return Err("The working-copy status changed since preview".into());
        }
        for (name, content) in [
            ("status.xml", Some(&inspected.local_xml)),
            ("info.xml", inspected.conflict_xml.as_ref()),
            ("properties.xml", inspected.properties.as_ref()),
        ] {
            if let Some(content) = content {
                fs::write(recovery.join(name), content).map_err(|e| e.to_string())?;
            }
        }
        let recovery_dir = fs::canonicalize(&recovery).map_err(|e| e.to_string())?;
        if recovery_dir.starts_with(fs::canonicalize(root).map_err(|e| e.to_string())?) {
            return Err("Recovery must be outside the working copy".into());
        }
        record.store(&recovery)?;
        let disk_recovery = recovery.clone();
        let disk_inspection = inspected.clone();
        let mut disk_record = record.clone();
        tokio::task::spawn_blocking(move || {
            save_and_remove(&disk_recovery, &disk_inspection, &mut disk_record)
        })
        .await
        .map_err(|e| e.to_string())??;
        record.phase(&recovery, "reverting")?;
        if mode == "mergeDelete" {
            output.push_str(&w::run(root, &["delete", "--force", "--", &target]).await?);
            output.push_str(
                &w::run(
                    root,
                    &[
                        "resolve", "--accept", "working", "--depth", "empty", "--", &target,
                    ],
                )
                .await?,
            );
        } else if !inspected.orphan {
            output
                .push_str(&w::run(root, &["revert", "--depth", "infinity", "--", &target]).await?);
            record.phase(&recovery, "updating")?;
            output.push_str(&update_pinned(root, &inspected.relative, record.revision).await?);
        }
        record.phase(&recovery, "verifying")?;
        if ["delete", "mergeDelete"].contains(&mode) {
            if inspected.full.try_exists().map_err(|e| e.to_string())? {
                return Err("The local path still exists".into());
            }
        } else {
            let xml = w::run(root, &["info", "--xml", "--", &target]).await?;
            let current = svn::parse_info_xml(&xml).map_err(|e| e.to_string())?;
            if current.revision.to_string() != revision
                || current.node_kind != inspected.preview.kind
                || current.url != inspected.preview.url
                || !inspected.full.exists()
            {
                return Err("Local node does not match the selected repository version".into());
            }
            for node in &inspected.preview.incoming_nodes {
                let full = w::safe_child(
                    Path::new(root),
                    &format!("{}/{}", inspected.relative, node.name),
                )?;
                if (node.kind == "dir" && !full.is_dir())
                    || (node.kind == "file" && !full.is_file())
                {
                    return Err(format!("Missing restored repository item: {}", node.name));
                }
            }
            for path in &keep {
                let destination = w::safe_child(Path::new(root), path)?;
                if destination.try_exists().map_err(|e| e.to_string())? {
                    return Err(format!(
                        "Cannot restore local-only file over an existing file: {path}"
                    ));
                }
                fs::create_dir_all(destination.parent().ok_or("Missing local destination")?)
                    .map_err(|e| e.to_string())?;
                let source = w::safe_child(&recovery.join("files"), path)?;
                crate::asset_stash::copy_file(&source, &destination)?;
            }
        }
        Ok(())
    }
    .await;
    let mut error = result.err();
    let patch: w::Result<svn::StatusPatch> = async {
        let xml = status(root, &inspected.relative).await?;
        let mut entries = svn::parse_status_xml(&xml).map_err(|e| e.to_string())?;
        entries.retain(|e| {
            e.status_code != "normal"
                || ["modified", "conflicted"].contains(&e.prop_status.as_str())
        });
        let matches = if mode == "mergeDelete" {
            entries
                .iter()
                .any(|entry| entry.path == inspected.relative && entry.status_code == "deleted")
                && entries.iter().all(|entry| {
                    entry.status_code == "deleted" && entry.prop_status != "conflicted"
                })
        } else {
            entries.iter().all(|entry| {
                ["unversioned", "ignored"].contains(&entry.status_code.as_str())
                    && keep.iter().any(|path| {
                        path == &entry.path || path.starts_with(&format!("{}/", entry.path))
                    })
            })
        };
        if !matches && error.is_none() {
            error = Some("Pending changes remain in the resolved path".into());
        }
        for entry in &mut entries {
            entry.path = format!(
                "{file}{}",
                entry
                    .path
                    .strip_prefix(&inspected.relative)
                    .ok_or("Unexpected status path")?
            );
        }
        let _ = svn::invalidate_status(Path::new(workspace));
        Ok(svn::StatusPatch {
            workspace: workspace.into(),
            expected_url: inspected.workspace_url.clone(),
            paths: vec![],
            subtrees: vec![file.clone()],
            entries,
        })
    }
    .await;
    if let Err(problem) = &patch {
        error = Some(match error {
            Some(previous) => format!("{previous}\n{problem}"),
            None => problem.clone(),
        });
    }
    if let Ok(mut saved) = read_recovery(&recovery) {
        saved.error = error.clone();
        if error.is_none() {
            saved.phase = "finished".into();
        }
        if let Err(problem) = saved.store(&recovery) {
            error = Some(match error {
                Some(previous) => format!("{previous}\n{problem}"),
                None => problem,
            });
        }
    }
    Applied {
        file,
        output,
        error,
        recovery: recovery
            .is_dir()
            .then(|| recovery.to_string_lossy().into_owned()),
        status: patch.ok(),
    }
}

#[derive(serde::Deserialize)]
pub struct Selection {
    file: String,
    fingerprint: String,
    #[serde(default)]
    keep: Vec<String>,
}

async fn execute(
    data: &Path,
    workspace: &str,
    selections: Vec<Selection>,
) -> w::Result<Vec<Applied>> {
    if selections.is_empty() || selections.len() > 50 {
        return Err("Select between 1 and 50 paths per operation".into());
    }
    let info = w::identity(workspace).await?;
    let _guard = w::acquire_identity(&info)?;
    let mut checked: Vec<(String, Inspection, Vec<String>)> = Vec::new();
    let paths: Vec<_> = selections
        .iter()
        .map(|selection| selection.file.clone())
        .collect();
    let mut inspections = inspect_many(workspace, &paths).await?;
    for Selection {
        file,
        fingerprint,
        mut keep,
    } in selections
    {
        let current = inspections
            .remove(&file)
            .ok_or("Missing resolution preview")??;
        if current.identity != info
            || fingerprint.is_empty()
            || current.preview.fingerprint != fingerprint
        {
            return Err(format!(
                "Conflict or repository changed since preview: {file}"
            ));
        }
        if checked.iter().any(|(_, other, _)| {
            let path = current.relative.to_lowercase();
            let other = other.relative.to_lowercase();
            path == other
                || path.starts_with(&format!("{other}/"))
                || other.starts_with(&format!("{path}/"))
        }) {
            return Err("Select non-overlapping conflict paths".into());
        }
        keep.sort();
        keep.dedup();
        if keep
            .iter()
            .any(|path| !current.preview.keepable.contains(path))
        {
            return Err(
                "The selected local file overlaps a repository item or is outside the preview"
                    .into(),
            );
        }
        checked.push((file, current, keep));
    }
    let mut results = Vec::new();
    for (file, inspected, keep) in checked {
        let result = apply_one(data, workspace, file, inspected, keep).await;
        let failed = result.error.is_some();
        results.push(result);
        if failed {
            break;
        }
    }
    Ok(results)
}

#[tauri::command]
pub async fn execute_tree_resolution(
    app: tauri::AppHandle,
    workspace: String,
    selections: Vec<Selection>,
) -> w::Result<Vec<Applied>> {
    execute(&w::data_dir(&app)?, &workspace, selections).await
}
