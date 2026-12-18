//! Durable, byte-preserving stashes. Never remove working data before capture.
use crate::{
    svn,
    workflows::{self as w, Identity, Result},
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use quick_xml::{events::Event, Reader};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub path: String,
    pub status: String,
    pub directory: bool,
    pub size: u64,
    pub revision: u64,
    pub working: Option<String>,
    pub working_hash: Option<String>,
    pub base: Option<String>,
    pub base_hash: Option<String>,
    pub properties: BTreeMap<String, String>,
    pub base_properties: BTreeMap<String, String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub version: u32,
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub identity: Identity,
    pub phase: String,
    pub warning: Option<String>,
    pub nodes: Vec<Node>,
    #[serde(default)]
    complete_deletions: bool,
    #[serde(default)]
    pub legacy: Option<serde_json::Value>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub path: String,
    pub status: String,
    pub directory: bool,
    pub size: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collision {
    pub path: String,
    pub current_hash: Option<String>,
}

fn store(root: &Path) -> PathBuf {
    root.join("stashes").join("v2")
}
fn check_space(root: &Path, needed: u64) -> Result<()> {
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let name: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free = 0u64;
        // Only query capacity. File write errors remain authoritative on every platform.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                name.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        if free < needed {
            return Err(format!(
                "Insufficient stash space: need at least {needed} bytes, available {free}"
            ));
        }
    }
    #[cfg(not(windows))]
    let _ = needed;
    Ok(())
}
fn directory(root: &Path, id: &str) -> Result<PathBuf> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("Invalid stash ID".into());
    }
    Ok(store(root).join(id))
}
fn blob(dir: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("Invalid payload reference".into());
    }
    w::safe_child(dir, &format!("payload/{name}"))
}
pub fn hash_file(path: &Path) -> Result<String> {
    let mut source = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let count = source.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub(crate) fn copy_file(source: &Path, target: &Path) -> Result<String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut input = fs::File::open(source).map_err(|e| format!("{}: {e}", source.display()))?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|e| format!("{}: {e}", target.display()))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let count = input.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        output
            .write_all(&buffer[..count])
            .map_err(|e| e.to_string())?;
        hash.update(&buffer[..count]);
    }
    output.sync_all().map_err(|e| e.to_string())?;
    let digest = format!("{:x}", hash.finalize());
    if hash_file(target)? != digest {
        return Err("Snapshot verification failed".into());
    }
    Ok(digest)
}
pub(crate) fn parse_properties(xml: &str) -> Result<BTreeMap<String, String>> {
    let mut reader = Reader::from_str(xml);
    let mut key = None;
    let mut value = String::new();
    let mut encoded = false;
    let mut values = BTreeMap::new();
    loop {
        match reader.read_event() {
            Ok(Event::Empty(e)) if e.name().as_ref() == b"property" => {
                if let Some(name) = e
                    .try_get_attribute("name")
                    .ok()
                    .flatten()
                    .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
                {
                    values.insert(name, String::new());
                }
            }
            Ok(Event::Start(e)) if e.name().as_ref() == b"property" => {
                let attr = |name| {
                    e.try_get_attribute(name)
                        .ok()
                        .flatten()
                        .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
                };
                key = attr("name");
                encoded = attr("encoding").as_deref() == Some("base64");
                value.clear();
            }
            Ok(Event::Text(e)) if key.is_some() => {
                value.push_str(&e.unescape().map_err(|e| e.to_string())?)
            }
            Ok(Event::CData(e)) if key.is_some() => value.push_str(&String::from_utf8_lossy(&e)),
            Ok(Event::End(e)) if e.name().as_ref() == b"property" => {
                if let Some(name) = key.take() {
                    values.insert(
                        name,
                        if encoded {
                            value.split_whitespace().collect::<String>()
                        } else {
                            BASE64.encode(value.as_bytes())
                        },
                    );
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.to_string()),
            _ => {}
        }
    }
    Ok(values)
}
pub(crate) async fn batch_properties(
    root: &str,
    paths: &[String],
    base: bool,
) -> Result<BTreeMap<String, BTreeMap<String, String>>> {
    let mut result = BTreeMap::new();
    let mut options = vec!["proplist", "--xml", "--verbose"];
    if base {
        options.extend(["-r", "BASE"]);
    }
    for group in svn::target_batches(paths) {
        let xml = svn::run_targets(root, &options, group).await?;
        for (path, entry) in svn::xml_targets(&xml, b"target")? {
            result.insert(path, parse_properties(entry)?);
        }
    }
    Ok(result)
}
async fn restore_properties(
    root: &str,
    dir: &Path,
    manifest: &Manifest,
    states: &BTreeMap<String, TargetState>,
    added: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<()> {
    let mut removed = BTreeMap::<&str, Vec<String>>::new();
    let mut changed = BTreeMap::<(&str, &str), Vec<String>>::new();
    let empty = BTreeMap::new();
    for node in manifest
        .nodes
        .iter()
        .filter(|node| !matches!(node.status.as_str(), "unversioned" | "deleted"))
    {
        let current = added
            .get(&node.path)
            .or(states[&node.path].props.as_ref())
            .unwrap_or(&empty);
        for key in current
            .keys()
            .filter(|key| !node.properties.contains_key(*key))
        {
            removed.entry(key).or_default().push(node.path.clone());
        }
        for (key, value) in node
            .properties
            .iter()
            .filter(|(key, value)| current.get(*key) != Some(*value))
        {
            changed
                .entry((key, value))
                .or_default()
                .push(node.path.clone());
        }
    }
    // Remove obsolete properties first, for example a binary MIME type that
    // would prevent an ensuing svn:eol-style change.
    for (key, paths) in removed {
        for batch in svn::target_batches(&paths) {
            svn::run_targets(root, &["propdel", key], batch).await?;
        }
    }
    for ((key, value), paths) in changed {
        let bytes = BASE64.decode(value).map_err(|error| error.to_string())?;
        let file = dir.join(format!("property-{}", w::id()));
        fs::write(&file, bytes).map_err(|error| error.to_string())?;
        let result = async {
            let value_file = file.to_string_lossy();
            for batch in svn::target_batches(&paths) {
                svn::run_targets(root, &["propset", key, "--file", &value_file], batch).await?;
            }
            Ok::<_, String>(())
        }
        .await;
        let _ = fs::remove_file(file);
        result?;
    }
    Ok(())
}

fn walk(root: &Path, relative: &str, output: &mut BTreeMap<String, Candidate>) -> Result<()> {
    let path = w::safe_child(root, relative)?;
    if path.is_dir() && (path.join(".svn").exists() || path.join(".git").exists()) {
        return Err(format!("Nested repository: {relative}"));
    }
    let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    output.insert(
        relative.to_string(),
        Candidate {
            path: relative.into(),
            status: "unversioned".into(),
            directory: metadata.is_dir(),
            size: if metadata.is_file() {
                metadata.len()
            } else {
                0
            },
        },
    );
    if metadata.is_dir() {
        for child in fs::read_dir(path).map_err(|e| e.to_string())? {
            let child = child.map_err(|e| e.to_string())?;
            let name = child
                .file_name()
                .into_string()
                .map_err(|_| "Non-Unicode file name")?;
            walk(root, &format!("{relative}/{name}"), output)?;
        }
    }
    Ok(())
}
fn selected_paths(info: &Identity, path: &str, files: &[String]) -> Result<Vec<String>> {
    let workspace = fs::canonicalize(path).map_err(|e| e.to_string())?;
    let root = fs::canonicalize(&info.root).map_err(|e| e.to_string())?;
    let prefix = workspace
        .strip_prefix(&root)
        .map_err(|_| "Workspace is outside working copy")?;
    files
        .iter()
        .map(|file| {
            w::safe_child(&workspace, file)?;
            let relative = prefix.join(file).to_string_lossy().replace('\\', "/");
            w::safe_child(&root, &relative)?;
            Ok(relative)
        })
        .collect()
}
struct Selection {
    candidates: Vec<Candidate>,
    metadata: BTreeMap<String, crate::SvnInfo>,
}

fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(end, _)| &path[..end])
}

async fn candidates(info: &Identity, files: &[String]) -> Result<Selection> {
    let root = Path::new(&info.root);
    let mut statuses: BTreeMap<_, _> = w::local_status(&info.root, false)
        .await?
        .into_iter()
        .map(|s| (s.path.clone(), s))
        .collect();
    if statuses
        .values()
        .any(|s| s.status_code == "conflicted" || s.prop_status == "conflicted" || s.switched)
    {
        return Err("Resolve conflicts and switched subtrees before creating a stash".into());
    }
    // Plain status can report a scheduled directory deletion as one row.
    // Capture the BASE state of its descendants before reverting the deletion.
    let selected: BTreeSet<_> = files.iter().map(String::as_str).collect();
    let deleted: BTreeSet<_> = statuses
        .values()
        .filter(|s| s.status_code == "deleted")
        .map(|s| s.path.as_str())
        .collect();
    let deletion_scope: Vec<_> = deleted
        .iter()
        .filter(|path| !ancestors(path).any(|parent| deleted.contains(parent)))
        .filter(|path| {
            selected.contains(**path)
                || ancestors(path).any(|parent| selected.contains(parent))
                || files
                    .iter()
                    .any(|file| ancestors(file).any(|parent| parent == **path))
        })
        .map(|path| (*path).to_string())
        .collect();
    for status in svn::query_status(
        &info.root,
        &deletion_scope,
        "infinity",
        &["--verbose", "--no-ignore"],
    )
    .await
    .map_err(|error| error.to_string())?
    {
        if status.status_code != "deleted"
            || status.history
            || status.switched
            || status.prop_status == "conflicted"
        {
            return Err(format!(
                "Unsupported item under a stashed deletion: {}",
                status.path
            ));
        }
        statuses.insert(status.path.clone(), status);
    }
    let mut matched = BTreeMap::new();
    let mut ancestor_checks = BTreeSet::new();
    for selected in files {
        w::safe_child(root, selected)?;
        let prefix = format!("{selected}/");
        let children = statuses
            .range(prefix.clone()..)
            .take_while(|(p, _)| p.starts_with(&prefix));
        let exact = statuses.get(selected);
        let mut entries = exact
            .into_iter()
            .chain(children.map(|(_, status)| status))
            .peekable();
        if entries.peek().is_none() {
            return Err(format!("No changes found: {selected}"));
        }
        // The filesystem walk rejects nested repositories in unversioned
        // directories. Check each shared parent only once for WC ownership.
        match exact.map(|s| s.status_code.as_str()) {
            Some("unversioned") => {
                if let Some((parent, _)) = selected.rsplit_once('/') {
                    ancestor_checks.insert(parent);
                }
            }
            // A directory shown in the change tree may have no status of its own.
            None => {
                ancestor_checks.insert(selected.as_str());
            }
            _ => {}
        }
        for status in entries {
            if status.history
                || !matches!(
                    status.status_code.as_str(),
                    "modified" | "added" | "deleted" | "normal" | "none" | "unversioned"
                )
            {
                return Err(format!(
                    "Unsupported stash state {}: {}",
                    status.status_code, status.path
                ));
            }
            matched.insert(status.path.clone(), status);
        }
    }
    let ancestors: Vec<_> = ancestor_checks.into_iter().map(str::to_owned).collect();
    svn::scoped_status(&info.root, &ancestors).await?;
    let versioned: Vec<_> = matched
        .values()
        .filter(|s| s.status_code != "unversioned")
        .map(|s| s.path.clone())
        .collect();
    let metadata = svn::owned_node_infos(&info.root, &versioned).await?;
    let mut result = BTreeMap::new();
    for (path, entry) in matched {
        if entry.status_code == "unversioned" {
            walk(root, &path, &mut result)?;
        } else {
            let full = w::safe_child(root, &path)?;
            result.insert(
                path.clone(),
                Candidate {
                    directory: metadata[&path].node_kind == "dir",
                    size: fs::metadata(full).map(|m| m.len()).unwrap_or(0),
                    status: entry.status_code.clone(),
                    path,
                },
            );
        }
    }
    // A directory deletion/addition is indivisible. Reject partial child selection.
    for entry in statuses.values() {
        if matches!(entry.status_code.as_str(), "added" | "deleted")
            && !result.contains_key(&entry.path)
        {
            let prefix = format!("{}/", entry.path);
            if result
                .range(prefix.clone()..)
                .next()
                .is_some_and(|(path, _)| path.starts_with(&prefix))
            {
                return Err(format!(
                    "Select the parent operation as well: {}",
                    entry.path
                ));
            }
        }
    }
    Ok(Selection {
        candidates: result.into_values().collect(),
        metadata,
    })
}

#[tauri::command]
pub async fn asset_stash_candidates(path: String, files: Vec<String>) -> Result<Vec<Candidate>> {
    let info = w::identity(&path).await?;
    let selection = candidates(&info, &selected_paths(&info, &path, &files)?).await?;
    Ok(selection.candidates)
}

fn save(dir: &Path, manifest: &Manifest) -> Result<()> {
    w::atomic_json(&dir.join("manifest.json"), manifest)
}
pub fn read(root: &Path, id: &str) -> Result<Manifest> {
    let manifest: Manifest = serde_json::from_slice(
        &fs::read(directory(root, id)?.join("manifest.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    if manifest.version != 2 || manifest.id != id {
        return Err("Unsupported or inconsistent stash manifest".into());
    }
    Ok(manifest)
}
fn verify(dir: &Path, manifest: &Manifest) -> Result<()> {
    let mut paths = BTreeSet::new();
    for node in &manifest.nodes {
        w::safe_child(dir, &node.path)?;
        if !paths.insert(&node.path) {
            return Err("Duplicate stash path".into());
        }
        for (name, expected) in [
            (&node.working, &node.working_hash),
            (&node.base, &node.base_hash),
        ] {
            if let Some(name) = name {
                if Some(hash_file(&blob(dir, name)?)?) != *expected {
                    return Err(format!("Damaged stash data: {}", node.path));
                }
            }
        }
    }
    Ok(())
}

async fn capture_bases(
    dir: &Path,
    root: &str,
    selected: &[Candidate],
) -> Result<BTreeMap<String, (String, String)>> {
    let base_files: Vec<_> = selected
        .iter()
        .enumerate()
        .filter_map(|(index, node)| {
            (!node.directory && !matches!(node.status.as_str(), "unversioned" | "added"))
                .then(|| (index, node.path.clone()))
        })
        .collect();
    let mut snapshots = BTreeMap::new();
    for batch in base_files.chunks(4) {
        w::progress("stash-base", &batch[0].1, 0, base_files.len());
        // Export applies SVN's BASE translation (including EOL and keywords).
        // Keep the independent local reads bounded on slow drives.
        let mut exports = tokio::task::JoinSet::new();
        for (index, path) in batch {
            let name = format!("{index}-base");
            let output = blob(dir, &name)?;
            let root = root.to_string();
            let path = path.clone();
            exports.spawn(async move {
                w::run(
                    &root,
                    &[
                        "export",
                        "-r",
                        "BASE",
                        "--",
                        &w::target(&path),
                        &output.to_string_lossy(),
                    ],
                )
                .await?;
                fs::OpenOptions::new()
                    .write(true)
                    .open(&output)
                    .and_then(|file| file.sync_all())
                    .map_err(|error| error.to_string())?;
                Ok::<_, String>((path, (name, hash_file(&output)?)))
            });
        }
        while let Some(result) = exports.join_next().await {
            let (path, snapshot) = result.map_err(|error| error.to_string())??;
            snapshots.insert(path, snapshot);
        }
    }
    Ok(snapshots)
}

pub async fn create(
    data: &Path,
    path: &str,
    name: &str,
    files: &[String],
    expected_url: &str,
) -> Result<Manifest> {
    let info = w::identity(path).await?;
    if info.url != expected_url {
        return Err("Working-copy branch changed".into());
    }
    let _guard = w::acquire_identity(&info)?;
    let files = selected_paths(&info, path, files)?;
    let Selection {
        candidates: selected,
        metadata,
    } = candidates(&info, &files).await?;
    if selected.is_empty() {
        return Err("Select files to stash".into());
    }
    let estimate = selected.iter().fold(1024u64 * 1024, |sum, n| {
        sum.saturating_add(n.size.saturating_mul(2))
    });
    check_space(&store(data), estimate)?;
    let working_paths: Vec<_> = selected
        .iter()
        .filter(|n| !matches!(n.status.as_str(), "unversioned" | "deleted"))
        .map(|n| n.path.clone())
        .collect();
    let base_paths: Vec<_> = selected
        .iter()
        .filter(|n| !matches!(n.status.as_str(), "unversioned" | "added"))
        .map(|n| n.path.clone())
        .collect();
    let mut working_properties = batch_properties(&info.root, &working_paths, false).await?;
    let mut base_properties = batch_properties(&info.root, &base_paths, true).await?;
    let mut manifest = Manifest {
        version: 2,
        id: w::id(),
        name: name.trim().to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        identity: info.clone(),
        phase: "capturing".into(),
        warning: None,
        nodes: Vec::new(),
        complete_deletions: true,
        legacy: None,
    };
    let dir = directory(data, &manifest.id)?;
    fs::create_dir_all(dir.join("payload")).map_err(|e| e.to_string())?;
    save(&dir, &manifest)?;
    let mut base_snapshots = capture_bases(&dir, &info.root, &selected).await?;
    let total = selected.len();
    for (index, entry) in selected.into_iter().enumerate() {
        w::progress("capturing", &entry.path, index, total);
        let full = w::safe_child(Path::new(&info.root), &entry.path)?;
        let mut node = Node {
            path: entry.path,
            status: entry.status,
            directory: entry.directory,
            size: entry.size,
            revision: 0,
            working: None,
            working_hash: None,
            base: None,
            base_hash: None,
            properties: BTreeMap::new(),
            base_properties: BTreeMap::new(),
        };
        if let Some(info) = metadata.get(&node.path) {
            node.revision = info.revision;
            node.properties = working_properties.remove(&node.path).unwrap_or_default();
            node.base_properties = base_properties.remove(&node.path).unwrap_or_default();
            if node.properties.get("svn:mergeinfo") != node.base_properties.get("svn:mergeinfo") {
                return Err("Stash does not capture pending mergeinfo changes".into());
            }
        }
        if !node.directory {
            if node.status != "deleted" {
                let name = format!("{index}-working");
                node.working_hash = Some(copy_file(&full, &blob(&dir, &name)?)?);
                node.working = Some(name);
            }
            if let Some((name, hash)) = base_snapshots.remove(&node.path) {
                node.base_hash = Some(hash);
                node.base = Some(name);
            }
        }
        manifest.nodes.push(node);
        save(&dir, &manifest)?;
    }
    verify(&dir, &manifest)?;
    manifest.phase = "saved".into();
    save(&dir, &manifest)?;
    // Never clear a file that changed while its snapshot was being captured.
    let removal = remove_saved(&dir, &mut manifest, &files).await;
    let _ = svn::invalidate_status(Path::new(path));
    if let Err(error) = removal {
        manifest.phase = "partial".into();
        manifest.warning = Some(error);
    } else {
        manifest.phase = "complete".into();
    }
    save(&dir, &manifest)?;
    Ok(manifest)
}
async fn remove_saved(dir: &Path, manifest: &mut Manifest, roots: &[String]) -> Result<()> {
    let info = manifest.identity.clone();
    if w::identity(&info.root).await? != info {
        return Err("Working-copy identity changed; snapshot retained".into());
    }
    let fresh = candidates(&info, roots).await?;
    if fresh.candidates.len() != manifest.nodes.len()
        || fresh.candidates.iter().zip(&manifest.nodes).any(|(c, n)| {
            n.path != c.path
                || n.status != c.status
                || n.directory != c.directory
                || fresh
                    .metadata
                    .get(&n.path)
                    .is_some_and(|meta| meta.revision != n.revision)
        })
    {
        return Err(
            "The selection changed during capture; snapshot retained without clearing new changes"
                .into(),
        );
    }
    let working_paths: Vec<_> = manifest
        .nodes
        .iter()
        .filter(|node| node.status != "unversioned" && node.status != "deleted")
        .map(|node| node.path.clone())
        .collect();
    let mut fresh_properties = batch_properties(&info.root, &working_paths, false).await?;
    for node in &manifest.nodes {
        let full = w::safe_child(Path::new(&info.root), &node.path)?;
        if let Some(hash) = &node.working_hash {
            if hash_file(&full)? != *hash {
                return Err(format!("Changed during capture: {}", node.path));
            }
        }
        if node.status != "unversioned"
            && node.status != "deleted"
            && fresh_properties.remove(&node.path).unwrap_or_default() != node.properties
        {
            return Err(format!("Properties changed during capture: {}", node.path));
        }
    }
    manifest.phase = "removing".into();
    save(dir, manifest)?;
    // Added/deleted directories already represent a validated subtree.
    // Ordinary directory property changes still use depth empty.
    let structural: BTreeSet<_> = manifest
        .nodes
        .iter()
        .filter(|n| n.directory && matches!(n.status.as_str(), "added" | "deleted"))
        .map(|n| n.path.as_str())
        .collect();
    let mut shallow = Vec::new();
    let mut recursive = Vec::new();
    for node in manifest.nodes.iter().filter(|n| n.status != "unversioned") {
        if ancestors(&node.path).any(|parent| structural.contains(parent)) {
            continue;
        }
        if structural.contains(node.path.as_str()) {
            recursive.push(node.path.clone());
        } else {
            shallow.push(node.path.clone());
        }
    }
    for (paths, depth) in [(&recursive, "infinity"), (&shallow, "empty")] {
        for batch in svn::target_batches(paths) {
            w::progress("removing", &batch[0], 0, roots.len());
            svn::run_targets(&info.root, &["revert", "--depth", depth], batch).await?;
        }
    }
    for node in manifest.nodes.iter().rev() {
        if !["added", "unversioned"].contains(&node.status.as_str()) {
            continue;
        }
        let full = w::safe_child(Path::new(&info.root), &node.path)?;
        if !full.exists() {
            continue;
        }
        if node.directory {
            fs::remove_dir(&full)
                .map_err(|e| format!("Directory not empty; retained {}: {e}", node.path))?;
        } else {
            if Some(hash_file(&full)?) != node.working_hash {
                return Err(format!("File changed; retained {}", node.path));
            }
            fs::remove_file(full).map_err(|e| e.to_string())?;
        }
        w::atomic_json(
            &dir.join("journal.json"),
            &serde_json::json!({"phase":"removing","lastPath":node.path}),
        )?;
    }
    Ok(())
}
#[tauri::command]
pub async fn asset_stash_create(
    app: tauri::AppHandle,
    path: String,
    name: String,
    files: Vec<String>,
    expected_url: String,
) -> Result<Manifest> {
    create(&w::data_dir(&app)?, &path, &name, &files, &expected_url).await
}
#[tauri::command]
pub async fn asset_stash_list(app: tauri::AppHandle, path: String) -> Result<Vec<Manifest>> {
    let identity = w::identity(&path).await?;
    let data = w::data_dir(&app)?;
    tokio::task::spawn_blocking(move || list(&data, &identity))
        .await
        .map_err(|error| error.to_string())?
}

fn list(data: &Path, identity: &Identity) -> Result<Vec<Manifest>> {
    let root = store(data);
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.path().join("manifest.json").is_file() {
            let record = read(data, &entry.file_name().to_string_lossy())?;
            let legacy_here = record.legacy.is_some()
                && fs::canonicalize(&record.identity.root).ok()
                    == fs::canonicalize(&identity.root).ok();
            if record.identity.uuid == identity.uuid || legacy_here {
                result.push(record);
            }
        }
    }
    result.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(result)
}
async fn validate_target(manifest: &Manifest, path: &str) -> Result<Identity> {
    let now = w::identity(path).await?;
    if now.uuid != manifest.identity.uuid || now.url != manifest.identity.url {
        return Err("Return to the stash source branch before restoring".into());
    }
    if manifest.phase == "capturing" {
        return Err("Capture is incomplete; original files were not cleared".into());
    }
    Ok(now)
}
#[derive(PartialEq, Eq)]
struct TargetState {
    exists: bool,
    schedule: String,
    revision: Option<u64>,
    hash: Option<String>,
    props: Option<BTreeMap<String, String>>,
}

async fn target_states(
    manifest: &Manifest,
    info: &Identity,
) -> Result<BTreeMap<String, TargetState>> {
    let root = Path::new(&info.root);
    let mut scope = BTreeSet::from([".".to_string()]);
    for node in &manifest.nodes {
        let full = w::safe_child(root, &node.path)?;
        // Explicit status can enter a nested checkout.
        for parent in full.ancestors().take_while(|parent| *parent != root) {
            if parent.join(".svn").exists() || parent.join(".git").exists() {
                return Err(format!("Nested or external working copy: {}", node.path));
            }
        }
        scope.insert(node.path.clone());
        scope.extend(ancestors(&node.path).map(str::to_owned));
    }
    let mut statuses: BTreeMap<_, _> = svn::query_status(
        &info.root,
        &scope.into_iter().collect::<Vec<_>>(),
        "empty",
        &["--verbose"],
    )
    .await
    .map_err(|error| error.to_string())?
    .into_iter()
    .map(|s| (s.path.clone(), s))
    .collect();
    let selected: BTreeSet<_> = manifest
        .nodes
        .iter()
        .map(|node| node.path.as_str())
        .collect();
    let deleted_dirs: BTreeMap<_, _> = manifest
        .nodes
        .iter()
        .filter(|node| node.directory && node.status == "deleted")
        .map(|node| (node.path.as_str(), node.revision))
        .collect();
    let recursive: Vec<_> = deleted_dirs
        .keys()
        .filter(|path| !ancestors(path).any(|parent| deleted_dirs.contains_key(parent)))
        .map(|path| (*path).to_owned())
        .collect();
    let mut implicit = BTreeMap::new();
    // SVN can silently delete ignored files together with their directory.
    // Old manifests could omit descendants. Back them up only if SVN shows
    // a clean node at or before the BASE recorded for that directory.
    for status in svn::query_status(
        &info.root,
        &recursive,
        "infinity",
        &["--verbose", "--no-ignore"],
    )
    .await
    .map_err(|error| error.to_string())?
    {
        if !selected.contains(status.path.as_str()) {
            let revision = ancestors(&status.path)
                .filter_map(|parent| deleted_dirs.get(parent))
                .last();
            let Some(&revision) = revision.filter(|_| {
                !manifest.complete_deletions
                    && matches!(status.status_code.as_str(), "normal" | "deleted")
                    && status.prop_status != "modified"
            }) else {
                return Err(format!(
                    "Uncaptured item under a stashed deletion: {}",
                    status.path
                ));
            };
            implicit.insert(status.path.clone(), revision);
        }
        statuses.insert(status.path.clone(), status);
    }

    let mut tracked = Vec::new();
    for status in statuses.values() {
        if status.history
            || status.switched
            || status.prop_status == "conflicted"
            || matches!(
                status.status_code.as_str(),
                "conflicted" | "external" | "obstructed" | "replaced"
            )
        {
            return Err(format!("Unsupported target state: {}", status.path));
        }
        if matches!(
            status.status_code.as_str(),
            "normal" | "modified" | "added" | "deleted" | "missing"
        ) {
            tracked.push(status.path.clone());
        }
    }
    let metadata = svn::owned_node_infos(&info.root, &tracked).await?;
    if metadata.get(".").is_none_or(|root| root.url != info.url) {
        return Err("Working-copy branch changed during stash inspection".into());
    }

    let mut result = BTreeMap::new();
    let nodes = manifest
        .nodes
        .iter()
        .map(|node| (&node.path, Some(node)))
        .chain(implicit.keys().map(|path| (path, None)));
    for (path, node) in nodes {
        let full = w::safe_child(root, path)?;
        let exists = full.try_exists().map_err(|error| error.to_string())?;
        let meta = metadata.get(path);
        let directory = node
            .map(|n| n.directory)
            .or_else(|| meta.map(|m| m.node_kind == "dir"))
            .ok_or_else(|| format!("SVN info missing: {path}"))?;
        if (exists && full.is_dir() != directory)
            || meta.is_some_and(|meta| (meta.node_kind == "dir") != directory)
        {
            return Err(format!("Node kind changed: {path}"));
        }
        let state = statuses
            .get(path)
            .map(|s| s.status_code.as_str())
            .unwrap_or("none");
        let compatible = if let Some(node) = node {
            match node.status.as_str() {
                "unversioned" => meta.is_none() && (!exists || state == "unversioned"),
                "added" => matches!(state, "unversioned" | "added") || (!exists && meta.is_none()),
                "deleted" => matches!(
                    state,
                    "normal" | "none" | "modified" | "deleted" | "missing"
                ),
                _ => meta.is_some() && matches!(state, "normal" | "modified"),
            }
        } else {
            meta.is_some_and(|m| m.revision > 0 && m.revision <= implicit[path])
                && (state != "deleted" || !exists)
        };
        if !compatible {
            return Err(format!(
                "Target SVN schedule or BASE changed: {path} ({state})"
            ));
        }
        result.insert(
            path.clone(),
            TargetState {
                exists,
                schedule: state.into(),
                revision: meta.map(|meta| meta.revision),
                hash: if exists && !directory {
                    Some(hash_file(&full)?)
                } else {
                    None
                },
                props: None,
            },
        );
    }
    let props_paths: Vec<_> = result
        .iter()
        .filter(|(_, state)| state.exists && state.revision.is_some())
        .map(|(path, _)| path.clone())
        .collect();
    let mut properties = batch_properties(&info.root, &props_paths, false).await?;
    for (path, state) in &mut result {
        if state.exists && state.revision.is_some() {
            state.props = Some(properties.remove(path).unwrap_or_default());
        }
    }
    Ok(result)
}

fn target_collisions(
    manifest: &Manifest,
    states: &BTreeMap<String, TargetState>,
) -> Result<Vec<Collision>> {
    let mut result = Vec::new();
    let empty = BTreeMap::new();
    for node in &manifest.nodes {
        let state = &states[&node.path];
        let current_props = state.props.as_ref().unwrap_or(&empty);
        let current_hash = if node.directory {
            if !state.exists
                || current_props == &node.base_properties
                || current_props == &node.properties
            {
                continue;
            }
            w::digest(&serde_json::to_vec(current_props).map_err(|error| error.to_string())?)
        } else {
            let already = state.hash == node.working_hash
                && (node.status == "unversioned" || current_props == &node.properties);
            let baseline = state.hash == node.base_hash
                && (matches!(node.status.as_str(), "unversioned" | "added")
                    || current_props == &node.base_properties);
            if already || baseline {
                continue;
            }
            w::digest(
                &serde_json::to_vec(&(&state.hash, current_props))
                    .map_err(|error| error.to_string())?,
            )
        };
        result.push(Collision {
            path: node.path.clone(),
            current_hash: Some(current_hash),
        });
    }
    Ok(result)
}

pub async fn collisions(
    dir: &Path,
    manifest: &Manifest,
    info: &Identity,
) -> Result<Vec<Collision>> {
    verify(dir, manifest)?;
    let states = target_states(manifest, info).await?;
    target_collisions(manifest, &states)
}

#[tauri::command]
pub async fn asset_stash_check(
    app: tauri::AppHandle,
    path: String,
    id: String,
) -> Result<Vec<Collision>> {
    let data = w::data_dir(&app)?;
    let manifest = read(&data, &id)?;
    if manifest.legacy.is_some() {
        let info = w::identity(&path).await?;
        w::clean_fingerprint(&info, false).await?;
        let (_, files) = legacy_data(&manifest, &info)?;
        crate::restore_unversioned_files(info.root, files, true).await?;
        return Ok(Vec::new());
    }
    let info = validate_target(&manifest, &path).await?;
    collisions(&directory(&data, &id)?, &manifest, &info).await
}
pub async fn apply(
    data: &Path,
    path: &str,
    id: &str,
    pop: bool,
    overwrite: &[Collision],
) -> Result<Manifest> {
    let dir = directory(data, id)?;
    let _stash_guard = w::acquire_key(format!("stash:{}", dir.display()))?;
    let mut manifest = read(data, id)?;
    if manifest.legacy.is_some() {
        return apply_legacy(&dir, manifest, path, pop).await;
    }
    let info = validate_target(&manifest, path).await?;
    let _guard = w::acquire_identity(&info)?;
    verify(&dir, &manifest)?;
    let states = target_states(&manifest, &info).await?;
    let pending = target_collisions(&manifest, &states)?;
    let approved: BTreeMap<_, _> = overwrite
        .iter()
        .map(|c| (&c.path, &c.current_hash))
        .collect();
    if pending
        .iter()
        .any(|c| approved.get(&c.path) != Some(&&c.current_hash))
    {
        return Err(format!(
            "Review changed targets before overwriting: {}",
            pending
                .iter()
                .map(|c| c.path.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let recovery = dir.join("recovery").join(w::id());
    fs::create_dir_all(&recovery).map_err(|e| e.to_string())?;
    let root = Path::new(&info.root);
    let mut before = Vec::new();
    let selected: BTreeSet<_> = manifest.nodes.iter().map(|node| &node.path).collect();
    let backup_paths = manifest
        .nodes
        .iter()
        .map(|node| &node.path)
        .chain(states.keys().filter(|path| !selected.contains(path)));
    for (index, path) in backup_paths.enumerate() {
        let state = &states[path];
        w::progress("stash-backup", path, index, states.len());
        if let Some(expected) = &state.hash {
            let full = w::safe_child(root, path)?;
            if copy_file(&full, &recovery.join(index.to_string()))? != *expected {
                return Err(format!("Target changed while backing up: {path}"));
            }
        }
        before.push((path, &state.hash, &state.props));
    }
    w::atomic_json(
        &recovery.join("manifest.json"),
        &serde_json::json!({"identity":info,"nodes":manifest.nodes,"before":before,"overwrite":overwrite}),
    )?;
    // Recheck every target under the writer gate, including schedules and
    // properties that may have changed while copying the recovery payloads.
    if target_states(&manifest, &info).await? != states {
        return Err("Target changed during backup; review overwrite decisions again".into());
    }
    manifest.phase = "restoring".into();
    manifest.warning = None;
    save(&dir, &manifest)?;
    let result = restore(&dir, &manifest, &info, &states).await;
    let _ = svn::invalidate_status(Path::new(path));
    match result {
        Ok(()) => manifest.phase = if pop { "popped" } else { "complete" }.into(),
        Err(error) => {
            manifest.phase = "partial".into();
            manifest.warning = Some(error);
        }
    }
    save(&dir, &manifest)?;
    Ok(manifest)
}

async fn restore(
    dir: &Path,
    manifest: &Manifest,
    info: &Identity,
    states: &BTreeMap<String, TargetState>,
) -> Result<()> {
    let root = Path::new(&info.root);
    let mut additions = Vec::new();
    let mut deletions = Vec::new();
    let mut properties_paths = Vec::new();
    for (index, node) in manifest.nodes.iter().enumerate() {
        let state = &states[&node.path];
        w::progress("restoring", &node.path, index, manifest.nodes.len());
        let full = w::safe_child(root, &node.path)?;
        if node.directory && node.status != "deleted" {
            fs::create_dir_all(&full).map_err(|e| e.to_string())?;
        }
        if let Some(name) = node
            .working
            .as_ref()
            .filter(|_| state.hash != node.working_hash)
        {
            // Stage beside the destination so a failed copy cannot truncate it.
            let parent = full.parent().ok_or("Missing file parent")?;
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            let source = blob(dir, name)?;
            let temporary = parent.join(format!(".orcasvn-{}", w::id()));
            let result = (|| {
                let digest = copy_file(&source, &temporary)?;
                if node.working_hash.as_ref() != Some(&digest) {
                    return Err(format!("Damaged stash data: {}", node.path));
                }
                fs::rename(&temporary, &full).map_err(|error| {
                    format!("Cannot replace {} (close its editor): {error}", node.path)
                })
            })();
            if result.is_err() {
                let _ = fs::remove_file(&temporary);
            }
            result?;
        }
        match node.status.as_str() {
            "unversioned" => {}
            "deleted" => {
                if !matches!(state.schedule.as_str(), "none" | "deleted") {
                    deletions.push(node.path.clone());
                }
            }
            _ => {
                if node.status == "added" && state.schedule != "added" {
                    additions.push(node.path.clone());
                }
                properties_paths.push(node.path.clone());
            }
        }
        w::atomic_json(
            &dir.join("journal.json"),
            &serde_json::json!({"phase":"restoring","lastIndex":index,"lastPath":node.path}),
        )?;
    }

    // Schedule parents before children. Do not recurse into any unstashed files.
    additions.sort_unstable();
    for batch in svn::target_batches(&additions) {
        svn::run_targets(&info.root, &["add", "--depth", "empty"], batch).await?;
    }
    let added_props = batch_properties(&info.root, &additions, false).await?;
    restore_properties(&info.root, dir, manifest, states, &added_props).await?;

    deletions.sort_unstable_by(|a, b| b.cmp(a));
    for batch in svn::target_batches(&deletions) {
        svn::run_targets(&info.root, &["delete"], batch).await?;
    }
    let mut verified_props = batch_properties(&info.root, &properties_paths, false).await?;
    let scheduled: Vec<_> = manifest
        .nodes
        .iter()
        .filter(|node| matches!(node.status.as_str(), "added" | "deleted"))
        .map(|node| node.path.clone())
        .collect();
    let status: BTreeMap<_, _> = svn::query_status(&info.root, &scheduled, "empty", &["--verbose"])
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|s| (s.path, s.status_code))
        .collect();
    for node in &manifest.nodes {
        let before = &states[&node.path];
        let full = w::safe_child(root, &node.path)?;
        if let Some(hash) = &node.working_hash {
            if hash_file(&full)? != *hash {
                return Err(format!("Restore verification failed: {}", node.path));
            }
        }
        if node.status == "deleted" && full.try_exists().map_err(|error| error.to_string())? {
            return Err(format!("Deletion verification failed: {}", node.path));
        }
        let already_absent = node.status == "deleted"
            && before.schedule == "none"
            && status.get(&node.path).is_none_or(|state| state == "none");
        if matches!(node.status.as_str(), "added" | "deleted")
            && !already_absent
            && status.get(&node.path) != Some(&node.status)
        {
            return Err(format!("SVN schedule verification failed: {}", node.path));
        }
        if !matches!(node.status.as_str(), "unversioned" | "deleted")
            && verified_props.remove(&node.path).unwrap_or_default() != node.properties
        {
            return Err(format!("Property verification failed: {}", node.path));
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn asset_stash_apply(
    app: tauri::AppHandle,
    path: String,
    id: String,
    pop: bool,
    overwrite: Vec<Collision>,
) -> Result<Manifest> {
    apply(&w::data_dir(&app)?, &path, &id, pop, &overwrite).await
}
#[tauri::command]
pub async fn asset_stash_delete(app: tauri::AppHandle, id: String) -> Result<()> {
    let data = w::data_dir(&app)?;
    tokio::task::spawn_blocking(move || delete_record(&data, &id))
        .await
        .map_err(|error| error.to_string())?
}

fn delete_record(data: &Path, id: &str) -> Result<()> {
    let dir = directory(data, id)?;
    let _guard = w::acquire_key(format!("stash:{}", dir.display()))?;
    let mut manifest = read(data, id)?;
    // Retain recovery materials. Explicit deletion removes the record from the active list.
    manifest.phase = "deleted".into();
    save(&dir, &manifest)
}
#[tauri::command]
pub async fn asset_stash_export(
    app: tauri::AppHandle,
    id: String,
    destination: String,
) -> Result<String> {
    let data = w::data_dir(&app)?;
    tokio::task::spawn_blocking(move || export(&data, &id, Path::new(&destination)))
        .await
        .map_err(|error| error.to_string())?
}

fn export(data: &Path, id: &str, destination: &Path) -> Result<String> {
    let manifest = read(data, id)?;
    let source = directory(data, id)?;
    verify(&source, &manifest)?;
    let target = destination.join(format!("OrcaSVN-{id}"));
    fs::create_dir(&target).map_err(|e| e.to_string())?;
    fs::create_dir(target.join("payload")).map_err(|e| e.to_string())?;
    for node in &manifest.nodes {
        for name in [&node.working, &node.base].into_iter().flatten() {
            if !blob(&target, name)?.exists() {
                copy_file(&blob(&source, name)?, &blob(&target, name)?)?;
            }
        }
    }
    save(&target, &manifest)?;
    Ok(target.to_string_lossy().into_owned())
}
#[tauri::command]
pub async fn asset_stash_import(app: tauri::AppHandle, source: String) -> Result<Manifest> {
    let data = w::data_dir(&app)?;
    tokio::task::spawn_blocking(move || import(&data, Path::new(&source)))
        .await
        .map_err(|error| error.to_string())?
}

fn import(data: &Path, source: &Path) -> Result<Manifest> {
    let source = fs::canonicalize(source).map_err(|e| e.to_string())?;
    let mut manifest: Manifest =
        serde_json::from_slice(&fs::read(source.join("manifest.json")).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    if manifest.version != 2 {
        return Err("Unsupported stash format".into());
    }
    verify(&source, &manifest)?;
    manifest.id = w::id();
    let target = directory(data, &manifest.id)?;
    fs::create_dir_all(target.join("payload")).map_err(|e| e.to_string())?;
    for node in &manifest.nodes {
        for name in [&node.working, &node.base].into_iter().flatten() {
            if !blob(&target, name)?.exists() {
                copy_file(&blob(&source, name)?, &blob(&target, name)?)?;
            }
        }
    }
    verify(&target, &manifest)?;
    save(&target, &manifest)?;
    Ok(manifest)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    path: String,
    base: Option<String>,
    working: Option<String>,
    size: u64,
}
#[tauri::command]
pub async fn asset_stash_preview(
    app: tauri::AppHandle,
    id: String,
    file: String,
) -> Result<Preview> {
    let data = w::data_dir(&app)?;
    tokio::task::spawn_blocking(move || preview(&data, &id, file))
        .await
        .map_err(|error| error.to_string())?
}

fn preview(data: &Path, id: &str, file: String) -> Result<Preview> {
    let manifest = read(data, id)?;
    let dir = directory(data, id)?;
    let node = manifest
        .nodes
        .iter()
        .find(|n| n.path == file)
        .ok_or("File is not in this stash")?;
    let text = |name: &Option<String>| -> Result<Option<String>> {
        let Some(name) = name else {
            return Ok(None);
        };
        let path = blob(&dir, name)?;
        if fs::metadata(&path).map_err(|e| e.to_string())?.len() > 512 * 1024 {
            return Ok(None);
        }
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        Ok(if bytes.contains(&0) {
            None
        } else {
            String::from_utf8(bytes).ok()
        })
    };
    Ok(Preview {
        path: file,
        base: text(&node.base)?,
        working: text(&node.working)?,
        size: node.size,
    })
}

pub fn migrate_legacy(data: &Path, records: Vec<serde_json::Value>) -> Result<Vec<String>> {
    let mut migrated = Vec::new();
    for record in records {
        let original_id = record
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or("Invalid legacy stash ID")?;
        let original_path = record
            .get("workspacePath")
            .and_then(|v| v.as_str())
            .ok_or("Missing legacy workspace")?;
        let id = format!("legacy-{}", w::digest(original_id.as_bytes()));
        let dir = directory(data, &id)?;
        if dir.join("manifest.json").exists() {
            if read(data, &id)?.legacy.as_ref() != Some(&record) {
                return Err("Legacy stash ID collision; original data retained".into());
            }
        } else {
            let manifest = Manifest { version: 2, id, name: record.get("name").and_then(|v| v.as_str()).unwrap_or("Legacy stash").into(), created_at: record.get("createdAt").and_then(|v| v.as_str()).unwrap_or("").into(), identity: Identity { root: original_path.into(), uuid: String::new(), url: String::new(), repository_root: String::new(), revision: 0, depth: String::new() }, phase: "complete".into(), warning: Some("Legacy record: source branch and base revisions were not recorded. Confirm the original branch before restoring.".into()), nodes: Vec::new(), complete_deletions: false, legacy: Some(record.clone()) };
            save(&dir, &manifest)?;
            if read(data, &manifest.id)?.legacy.as_ref() != Some(&record) {
                return Err("Legacy migration verification failed".into());
            }
        }
        migrated.push(original_id.to_string());
    }
    Ok(migrated)
}
#[tauri::command]
pub async fn asset_stash_migrate(
    app: tauri::AppHandle,
    records: Vec<serde_json::Value>,
) -> Result<Vec<String>> {
    let data = w::data_dir(&app)?;
    tokio::task::spawn_blocking(move || migrate_legacy(&data, records))
        .await
        .map_err(|error| error.to_string())?
}

fn legacy_data(
    manifest: &Manifest,
    info: &Identity,
) -> Result<(String, Vec<crate::StashUnversionedEntry>)> {
    let original = fs::canonicalize(&manifest.identity.root).map_err(|e| e.to_string())?;
    if original != fs::canonicalize(&info.root).map_err(|e| e.to_string())? {
        return Err("Legacy stash belongs to a different working-copy path".into());
    }
    let legacy = manifest.legacy.as_ref().ok_or("Missing legacy data")?;
    let patch = legacy
        .get("patch")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    for line in patch.lines() {
        for prefix in ["Index: ", "--- ", "+++ ", "Property changes on: "] {
            if let Some(value) = line.strip_prefix(prefix) {
                let path = value.split('\t').next().unwrap_or("");
                w::safe_child(Path::new(&info.root), path)?;
            }
        }
    }
    let files: Vec<crate::StashUnversionedEntry> = serde_json::from_value(
        legacy
            .get("unversionedFiles")
            .cloned()
            .unwrap_or(serde_json::json!([])),
    )
    .map_err(|e| e.to_string())?;
    for file in &files {
        w::safe_child(Path::new(&info.root), &file.path)?;
    }
    Ok((patch, files))
}
async fn apply_legacy(
    dir: &Path,
    mut manifest: Manifest,
    path: &str,
    pop: bool,
) -> Result<Manifest> {
    let info = w::identity(path).await?;
    let _guard = w::acquire(&info.root).await?;
    w::clean_fingerprint(&info, false).await?;
    let (patch, files) = legacy_data(&manifest, &info)?;
    crate::restore_unversioned_files(info.root.clone(), files.clone(), true).await?;
    // Preserve baseline files before applying a legacy patch whose original base is unknown.
    let recovery = dir.join("recovery").join(w::id());
    fs::create_dir_all(&recovery).map_err(|e| e.to_string())?;
    let mut baseline = Vec::new();
    for line in patch.lines().filter_map(|l| l.strip_prefix("Index: ")) {
        let full = w::safe_child(Path::new(&info.root), line)?;
        if full.is_file() {
            let index = baseline.len();
            let hash = copy_file(&full, &recovery.join(index.to_string()))?;
            baseline.push((line.to_string(), hash));
        }
    }
    w::atomic_json(
        &recovery.join("manifest.json"),
        &serde_json::json!({"identity":info,"files":baseline}),
    )?;
    manifest.phase = "restoring".into();
    save(dir, &manifest)?;
    let result: Result<()> = async {
        if !patch.trim().is_empty() {
            svn::apply_patch(&info.root, &patch, false)
                .await
                .map_err(|e| e.to_string())?;
        }
        crate::restore_unversioned_files_impl(info.root.clone(), files, false).await?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => {
            manifest.phase = if pop { "popped" } else { "complete" }.into();
            manifest.warning = None;
        }
        Err(e) => {
            manifest.phase = "partial".into();
            manifest.warning = Some(e);
        }
    }
    save(dir, &manifest)?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_tests::{runtime, Fixture};

    #[test]
    fn stash_library_round_trip_batches_restoration_and_retains_recovery() {
        let f = Fixture::new();
        let root = f.root();
        let data = f.temp.join("data");
        let files: Vec<_> = (0..24).map(|i| format!("restore @ {i}.txt")).collect();
        for path in &files {
            fs::write(root.join(path), "original\n").unwrap();
        }
        let file_targets: Vec<_> = files.iter().map(|path| w::target(path)).collect();
        let mut args = vec!["add", "--"];
        args.extend(file_targets.iter().map(String::as_str));
        f.svn(Some(&f.dev), &args);
        f.svn(Some(&f.dev), &["commit", "-m", "tracked restore fixture"]);
        for path in &files {
            fs::write(root.join(path), "stashed modification\n").unwrap();
        }
        fs::write(root.join("text.txt"), "preserve elsewhere\n").unwrap();
        let export_dir = f.temp.join("bundle");
        fs::create_dir(&export_dir).unwrap();
        runtime().block_on(async {
            let info = w::identity(&f.dev).await.unwrap();
            let record = create(&data, &f.dev, "source", &files, &info.url)
                .await
                .unwrap();
            assert_eq!(record.phase, "complete", "{record:?}");
            let bundle = export(&data, &record.id, &export_dir).unwrap();
            let imported = import(&data, Path::new(&bundle)).unwrap();
            assert_eq!(list(&data, &info).unwrap().len(), 2);
            let contents = preview(&data, &imported.id, files[0].clone()).unwrap();
            assert_eq!(contents.base.as_deref(), Some("original\n"));
            assert_eq!(contents.working.as_deref(), Some("stashed modification\n"));
            let dir = directory(&data, &imported.id).unwrap();
            svn::capture_commands(&f.dev);
            let approvals = collisions(&dir, &imported, &info).await.unwrap();
            assert!(approvals.is_empty());
            let commands = svn::take_commands(&f.dev);
            assert_eq!(commands.len(), 3, "{commands:?}");
            assert!(commands
                .iter()
                .find(|args| args[0] == "status")
                .unwrap()
                .iter()
                .any(|arg| arg == "empty"));
            svn::capture_commands(&f.dev);
            let result = apply(&data, &f.dev, &imported.id, true, &approvals)
                .await
                .unwrap();
            let commands = svn::take_commands(&f.dev);
            assert_eq!(result.phase, "popped", "{result:?}");
            assert_eq!(commands.len(), 8, "{commands:?}");
            for file in &files {
                assert_eq!(
                    fs::read(root.join(file)).unwrap(),
                    b"stashed modification\n"
                );
            }
            assert_eq!(
                fs::read(root.join("text.txt")).unwrap(),
                b"preserve elsewhere\n"
            );
            let recovery = fs::read_dir(dir.join("recovery"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            assert_eq!(fs::read(recovery.join("0")).unwrap(), b"original\n");
            delete_record(&data, &record.id).unwrap();
            assert_eq!(read(&data, &record.id).unwrap().phase, "deleted");
            assert_eq!(read(&data, &imported.id).unwrap().phase, "popped");
        });
    }
}
