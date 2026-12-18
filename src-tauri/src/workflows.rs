//! Repository navigation and explicit, reviewable working-copy operations.
use crate::svn::{self, execute_svn};
use quick_xml::{events::Event, Reader};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tauri::Emitter;
use tauri::Manager;

pub type Result<T> = std::result::Result<T, String>;
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
pub fn register_app(app: tauri::AppHandle) {
    let _ = APP.set(app);
}
pub fn command_output(workspace: &str, text: &str) {
    if let Some(app) = APP.get() {
        let _ = app.emit(
            "svn-command-output",
            serde_json::json!({"workspace":workspace,"text":text}),
        );
    }
}
pub fn progress(phase: &str, file: &str, current: usize, total: usize) {
    if let Some(app) = APP.get() {
        let _ = app.emit(
            "workflow-progress",
            serde_json::json!({"phase":phase,"file":file,"current":current,"total":total}),
        );
    }
}

pub async fn run(path: &str, args: &[&str]) -> Result<String> {
    execute_svn(args, Some(path))
        .await
        .map_err(|e| e.to_string())
}
/// Always inspect fresh state without crossing external working-copy boundaries.
pub async fn local_status(path: &str, verbose: bool) -> Result<Vec<crate::SvnStatus>> {
    let mut args = vec!["status", "--xml", "--ignore-externals"];
    if verbose {
        args.push("--verbose");
    }
    args.extend(["--", "."]);
    svn::parse_status_xml(&run(path, &args).await?).map_err(|e| e.to_string())
}

/// For absent/unversioned nodes, inspect the nearest versioned ancestor as well.
pub async fn ensure_owned(root: &str, relative: &str) -> Result<()> {
    let canonical_root = fs::canonicalize(root).map_err(|e| e.to_string())?;
    let full = safe_child(Path::new(root), relative)?;
    let mut next = full.as_path();
    loop {
        let rel = next.strip_prefix(root).map_err(|e| e.to_string())?;
        let rel = rel.to_string_lossy().replace('\\', "/");
        let rel = if rel.is_empty() { "." } else { &rel };
        if let Ok(xml) = run(root, &["info", "--xml", "--", &target(rel)]).await {
            let owner = field(&xml, "wcroot-abspath");
            if owner.is_empty()
                || fs::canonicalize(owner).map_err(|e| e.to_string())? != canonical_root
            {
                return Err(format!("External or nested working copy: {relative}"));
            }
            return Ok(());
        }
        if next == Path::new(root) {
            return Err("Cannot verify working-copy ownership".into());
        }
        next = next.parent().ok_or("Missing working-copy ancestor")?;
    }
}
pub fn field(xml: &str, tag: &str) -> String {
    let mut reader = Reader::from_str(xml);
    let mut active = false;
    let mut result = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.name().as_ref() == tag.as_bytes() => active = true,
            Ok(Event::Text(e)) if active => result.push_str(&e.unescape().unwrap_or_default()),
            Ok(Event::End(e)) if active && e.name().as_ref() == tag.as_bytes() => return result,
            Ok(Event::Eof) | Err(_) => return result,
            _ => {}
        }
    }
}
pub fn id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn target(path: &str) -> String {
    if path == "." {
        ".".into()
    } else {
        format!("{path}@")
    }
}
pub fn valid_url(value: &str) -> Result<url::Url> {
    let url = url::Url::parse(value).map_err(|e| e.to_string())?;
    if !["http", "https", "svn", "svn+ssh", "file"].contains(&url.scheme())
        || url.fragment().is_some()
        || url.query().is_some()
    {
        return Err("Unsupported repository URL".into());
    }
    if url.password().is_some() {
        return Err("Use SVN authentication storage, not passwords in URLs".into());
    }
    Ok(url)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub root: String,
    pub uuid: String,
    pub url: String,
    pub repository_root: String,
    pub revision: u64,
    pub depth: String,
}
pub async fn identity(path: &str) -> Result<Identity> {
    let xml = run(path, &["info", "--xml", "--", "."]).await?;
    let mut root = field(&xml, "wcroot-abspath");
    if root.is_empty() {
        return Err("A working copy is required".into());
    }
    let canonical_root = fs::canonicalize(root).map_err(|e| e.to_string())?;
    let at_root = fs::canonicalize(path).map_err(|e| e.to_string())? == canonical_root;
    root = crate::strip_verbatim_prefix(&canonical_root.to_string_lossy());
    let root_xml = if at_root {
        xml
    } else {
        run(&root, &["info", "--xml", "--", "."]).await?
    };
    let info = svn::parse_info_xml(&root_xml).map_err(|e| e.to_string())?;
    let uuid = field(&root_xml, "uuid");
    if uuid.is_empty() || info.url.is_empty() {
        return Err("Incomplete working-copy identity".into());
    }
    Ok(Identity {
        root,
        uuid,
        url: info.url,
        repository_root: info.repository_root,
        revision: info.revision,
        depth: field(&root_xml, "depth"),
    })
}
pub async fn remote(path: &str, url: &str) -> Result<(crate::SvnInfo, String)> {
    valid_url(url)?;
    let xml = run(path, &["info", "--xml", "--", &target(url)]).await?;
    let info = svn::parse_info_xml(&xml).map_err(|e| e.to_string())?;
    if info.node_kind != "dir" || info.url.is_empty() {
        return Err("Select a repository directory".into());
    }
    Ok((info, field(&xml, "uuid")))
}

static WRITERS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
pub struct Writer(String);
impl Drop for Writer {
    fn drop(&mut self) {
        if let Ok(mut active) = WRITERS.get_or_init(Default::default).lock() {
            active.remove(&self.0);
        }
    }
}
pub async fn acquire(path: &str) -> Result<Writer> {
    let info = identity(path).await?;
    acquire_identity(&info)
}
pub(crate) fn acquire_identity(info: &Identity) -> Result<Writer> {
    #[cfg(windows)]
    let key = info.root.to_lowercase();
    #[cfg(not(windows))]
    let key = info.root.clone();
    acquire_key(key)
}
pub fn acquire_key(key: String) -> Result<Writer> {
    let mut active = WRITERS
        .get_or_init(Default::default)
        .lock()
        .map_err(|e| e.to_string())?;
    if !active.insert(key.clone()) {
        return Err("Another write operation is running in this working copy".into());
    }
    Ok(Writer(key))
}
pub fn data_dir(app: &tauri::AppHandle) -> Result<PathBuf> {
    Ok(app.state::<crate::app_storage::Storage>().data.clone())
}
pub fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    use std::io::Write;
    fs::create_dir_all(path.parent().ok_or("Missing parent")?).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("{}.tmp", id()));
    let mut file = fs::File::create(&tmp).map_err(|e| e.to_string())?;
    file.write_all(&serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    fs::rename(tmp, path).map_err(|e| e.to_string())
}
pub fn safe_child(root: &Path, relative: &str) -> Result<PathBuf> {
    use std::path::Component;
    if relative.is_empty()
        || relative.contains('\\')
        || relative.contains(':')
        || Path::new(relative).is_absolute()
    {
        return Err(format!("Invalid relative path: {relative}"));
    }
    let mut next = root.to_path_buf();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(name)
                if !name.to_string_lossy().eq_ignore_ascii_case(".svn")
                    && !name.to_string_lossy().eq_ignore_ascii_case(".git") =>
            {
                next.push(name)
            }
            _ => return Err(format!("Invalid target: {relative}")),
        }
        if let Ok(meta) = fs::symlink_metadata(&next) {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(format!("Reparse points are not supported: {relative}"));
                }
            }
            if meta.file_type().is_symlink() {
                return Err(format!("Symbolic links are not supported: {relative}"));
            }
        }
    }
    Ok(next)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryEntry {
    pub name: String,
    pub url: String,
    pub kind: String,
}
#[tauri::command]
pub async fn repository_identity(path: String) -> Result<Identity> {
    identity(&path).await
}
#[tauri::command]
pub async fn repository_branch(path: String, url: String) -> Result<RepositoryEntry> {
    let current = identity(&path).await?;
    let (info, uuid) = remote(&current.root, &url).await?;
    if current.uuid != uuid {
        return Err("Different repository UUID".into());
    }
    Ok(RepositoryEntry {
        name: info
            .url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(&info.url)
            .into(),
        url: info.url,
        kind: "dir".into(),
    })
}
#[tauri::command]
pub async fn repository_list(path: String, url: String) -> Result<Vec<RepositoryEntry>> {
    let current = identity(&path).await?;
    let (info, uuid) = remote(&current.root, &url).await?;
    if current.uuid != uuid {
        return Err("Different repository UUID".into());
    }
    let peg = format!("{}@{}", info.url, info.revision);
    let xml = run(
        &current.root,
        &[
            "list",
            "--xml",
            "-r",
            &info.revision.to_string(),
            "--",
            &peg,
        ],
    )
    .await?;
    let mut reader = Reader::from_str(&xml);
    let mut kind = String::new();
    let mut name_active = false;
    let mut name = String::new();
    let mut entries = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.name().as_ref() == b"entry" => {
                kind = e
                    .try_get_attribute("kind")
                    .ok()
                    .flatten()
                    .and_then(|a| a.unescape_value().ok().map(|s| s.into_owned()))
                    .unwrap_or_default();
                name.clear();
            }
            Ok(Event::Start(e)) if e.name().as_ref() == b"name" => name_active = true,
            Ok(Event::Text(e)) if name_active => {
                name.push_str(&e.unescape().map_err(|e| e.to_string())?)
            }
            Ok(Event::End(e)) if e.name().as_ref() == b"name" => name_active = false,
            Ok(Event::End(e)) if e.name().as_ref() == b"entry" => {
                let mut child = valid_url(&info.url)?;
                child
                    .path_segments_mut()
                    .map_err(|_| "Invalid URL")?
                    .pop_if_empty()
                    .push(&name);
                entries.push(RepositoryEntry {
                    name: name.clone(),
                    url: child.to_string(),
                    kind: kind.clone(),
                });
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.to_string()),
            _ => {}
        }
    }
    Ok(entries)
}

pub async fn clean_fingerprint(info: &Identity, uniform: bool) -> Result<String> {
    let status = run(
        &info.root,
        &[
            "status",
            "--xml",
            "--verbose",
            "--ignore-externals",
            "--",
            ".",
        ],
    )
    .await?;
    let mut entries = svn::parse_status_xml(&status).map_err(|e| e.to_string())?;
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let blocked: Vec<_> = entries
        .iter()
        .filter(|s| {
            s.switched
                || s.history
                || s.locked
                || !["normal", "none", "unversioned", "ignored", "external"]
                    .contains(&s.status_code.as_str())
                || ["modified", "conflicted"].contains(&s.prop_status.as_str())
        })
        .map(|s| s.path.as_str())
        .collect();
    if !blocked.is_empty() {
        return Err(format!(
            "Commit, stash or resolve these paths first:\n{}",
            blocked.join("\n")
        ));
    }
    if uniform {
        let xml = run(
            &info.root,
            &["info", "--xml", "--depth", "infinity", "--", "."],
        )
        .await?;
        let revisions = svn::parse_info_revisions_xml(&xml).map_err(|e| e.to_string())?;
        if revisions.iter().any(|(_, r)| *r != info.revision) {
            return Err("Update the working copy first (mixed revisions)".into());
        }
        if !info.depth.is_empty() && info.depth != "infinity" {
            return Err("Cherry-pick requires a full-depth working copy".into());
        }
        if xml.contains("<depth>empty</depth>")
            || xml.contains("<depth>files</depth>")
            || xml.contains("<depth>immediates</depth>")
            || xml.contains("<depth>exclude</depth>")
        {
            return Err("Cherry-pick requires a full-depth working copy".into());
        }
    }
    Ok(digest(
        &serde_json::to_vec(&(info, entries)).map_err(|e| e.to_string())?,
    ))
}

// Switch preserves local edits. Its preflight detects subsequent edits rather
// than requiring a clean tree; cherry-pick keeps its existing stricter policy.
pub(crate) fn canonical_xml_fingerprint(xml: &str) -> Result<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut hash = Sha256::new();
    loop {
        let event = reader.read_event().map_err(|e| e.to_string())?;
        let empty = matches!(&event, Event::Empty(_));
        match event {
            Event::Start(e) | Event::Empty(e) => {
                let mut attributes = Vec::new();
                for attribute in e.attributes() {
                    let attribute = attribute.map_err(|e| e.to_string())?;
                    attributes.push((
                        String::from_utf8_lossy(attribute.key.as_ref()).into_owned(),
                        attribute
                            .unescape_value()
                            .map_err(|e| e.to_string())?
                            .into_owned(),
                    ));
                }
                attributes.sort();
                hash.update([if empty { 1 } else { 2 }]);
                hash.update(
                    serde_json::to_vec(&(String::from_utf8_lossy(e.name().as_ref()), attributes))
                        .map_err(|e| e.to_string())?,
                );
            }
            Event::End(e) => {
                hash.update([3]);
                hash.update(e.name().as_ref());
            }
            Event::Text(e) => {
                hash.update([4]);
                hash.update(
                    serde_json::to_vec(&e.unescape().map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?,
                );
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

async fn switch_fingerprint(info: &Identity) -> Result<(String, Vec<String>)> {
    let xml = run(
        &info.root,
        &[
            "status",
            "--xml",
            "--verbose",
            "--ignore-externals",
            "--",
            ".",
        ],
    )
    .await?;
    let mut statuses = svn::parse_status_xml(&xml).map_err(|e| e.to_string())?;
    statuses.sort_by(|a, b| a.path.cmp(&b.path));
    let mut local_changes = Vec::new();
    let mut contents = Vec::new();
    for status in &statuses {
        if ["ignored", "external"].contains(&status.status_code.as_str())
            || (["normal", "none"].contains(&status.status_code.as_str())
                && !["modified", "conflicted"].contains(&status.prop_status.as_str()))
        {
            continue;
        }
        local_changes.push(status.path.clone());
        // Unversioned nodes are not overwritten by this non-forced switch.
        // Do not read nested repositories or traverse their directory contents.
        if status.status_code == "unversioned" {
            continue;
        }
        let full = if status.path == "." {
            PathBuf::from(&info.root)
        } else {
            safe_child(Path::new(&info.root), &status.path)?
        };
        if full.is_file() {
            contents.push((status.path.clone(), crate::asset_stash::hash_file(&full)?));
        }
    }
    let properties = run(&info.root, &["diff", "--properties-only", "--", "."]).await?;
    let mut administration = Vec::new();
    for name in ["wc.db", "wc.db-wal"] {
        match fs::metadata(Path::new(&info.root).join(".svn").join(name)) {
            Ok(meta) => administration.push((
                name,
                meta.len(),
                meta.modified()
                    .map_err(|e| e.to_string())?
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos(),
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok((
        digest(
            &serde_json::to_vec(&(
                info,
                canonical_xml_fingerprint(&xml)?,
                contents,
                properties,
                administration,
            ))
            .map_err(|e| e.to_string())?,
        ),
        local_changes,
    ))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub id: String,
    pub kind: String,
    pub identity: Identity,
    pub source: String,
    pub source_revision: u64,
    pub revision: u64,
    #[serde(default)]
    pub revisions: Vec<u64>,
    pub fingerprint: String,
    pub preview: String,
    pub created: i64,
    #[serde(default)]
    pub local_changes: Vec<String>,
}
static PLANS: OnceLock<Mutex<HashMap<String, Plan>>> = OnceLock::new();
fn save_plan(plan: Plan) -> Result<Plan> {
    let mut plans = PLANS
        .get_or_init(Default::default)
        .lock()
        .map_err(|e| e.to_string())?;
    plans.retain(|_, p| chrono::Utc::now().timestamp() - p.created < 900);
    if plans.len() >= 32 {
        return Err("Too many open operation previews".into());
    }
    plans.insert(plan.id.clone(), plan.clone());
    Ok(plan)
}

#[tauri::command]
pub(crate) async fn repository_branch_merge_preview(
    path: String,
    source: String,
    expected_url: String,
) -> Result<Plan> {
    let info = identity(&path).await?;
    let _guard = acquire_identity(&info)?;
    if info.url != expected_url
        || fs::canonicalize(&path).map_err(|e| e.to_string())?
            != fs::canonicalize(&info.root).map_err(|e| e.to_string())?
    {
        return Err("Open the working-copy root before merging".into());
    }
    let fingerprint = clean_fingerprint(&info, true).await?;
    let (source_info, uuid) = remote(&info.root, &source).await?;
    if uuid != info.uuid || source_info.url.trim_end_matches('/') == info.url.trim_end_matches('/')
    {
        return Err("Select a different branch in the same repository".into());
    }
    let peg = format!("{}@{}", source_info.url, source_info.revision);
    let preview = run(
        &info.root,
        &[
            "merge",
            "--dry-run",
            "--accept",
            "postpone",
            "--",
            &peg,
            ".",
        ],
    )
    .await?;
    save_plan(Plan {
        id: id(),
        kind: "branch-merge".into(),
        identity: info,
        source: source_info.url,
        source_revision: source_info.revision,
        revision: source_info.revision,
        revisions: Vec::new(),
        fingerprint,
        preview,
        created: chrono::Utc::now().timestamp(),
        local_changes: Vec::new(),
    })
}

#[tauri::command]
pub async fn repository_preview(
    path: String,
    source: String,
    revision: Option<u64>,
) -> Result<Plan> {
    let info = identity(&path).await?;
    let _guard = acquire(&info.root).await?;
    let (fingerprint, local_changes) = if revision.is_some() {
        (clean_fingerprint(&info, true).await?, Vec::new())
    } else {
        switch_fingerprint(&info).await?
    };
    let (source_info, uuid) = remote(&info.root, &source).await?;
    if uuid != info.uuid {
        return Err("Different repository UUID".into());
    }
    if source_info.url == info.url {
        return Err("Source and current branch are identical".into());
    }
    let peg = format!("{}@{}", source_info.url, source_info.revision);
    let preview = if let Some(rev) = revision {
        if rev == 0 || rev > source_info.revision {
            return Err("Invalid revision".into());
        }
        let eligible = run(
            &info.root,
            &[
                "mergeinfo",
                "--show-revs",
                "eligible",
                "--depth",
                "infinity",
                "-r",
                &rev.to_string(),
                "--",
                &peg,
                ".",
            ],
        )
        .await?;
        if eligible.contains('*') {
            return Err("Partial subtree merge requires manual review".into());
        }
        if !eligible.lines().any(|l| l.trim() == format!("r{rev}")) {
            return Err("Revision is already merged or is not eligible for this target".into());
        }
        run(
            &info.root,
            &[
                "merge",
                "--dry-run",
                "--accept",
                "postpone",
                "-c",
                &rev.to_string(),
                "--",
                &peg,
                ".",
            ],
        )
        .await?
    } else {
        format!(
            "{}\n→ {} @ r{}",
            info.url, source_info.url, source_info.revision
        )
    };
    save_plan(Plan {
        id: id(),
        kind: if revision.is_some() {
            "cherry-pick"
        } else {
            "switch"
        }
        .into(),
        identity: info,
        source: source_info.url,
        source_revision: source_info.revision,
        revision: revision.unwrap_or(0),
        revisions: revision.into_iter().collect(),
        fingerprint,
        preview,
        created: chrono::Utc::now().timestamp(),
        local_changes,
    })
}

/// History selections are explicit revision sets, never an inferred range.
#[tauri::command]
pub async fn repository_history_merge_preview(
    path: String,
    source: String,
    revisions: Vec<u64>,
    reverse: bool,
    expected_url: String,
) -> Result<Plan> {
    let _guard = acquire(&path).await?;
    let info = identity(&path).await?;
    if info.url != expected_url
        || fs::canonicalize(&path).map_err(|e| e.to_string())?
            != fs::canonicalize(&info.root).map_err(|e| e.to_string())?
    {
        return Err("Working-copy source changed, or open its root before merging".into());
    }
    let mut revisions = revisions;
    revisions.sort_unstable();
    revisions.dedup();
    if revisions.is_empty() || revisions.len() > 128 || revisions[0] == 0 {
        return Err("Select 1 to 128 valid revisions".into());
    }
    let fingerprint = clean_fingerprint(&info, true).await?;
    let (source_info, uuid) = remote(&info.root, &source).await?;
    if uuid != info.uuid {
        return Err("Different repository UUID".into());
    }
    let same = source_info.url.trim_end_matches('/') == info.url.trim_end_matches('/');
    if reverse != same {
        return Err(
            "Reverse merge requires the current branch; cherry-pick requires another source branch"
                .into(),
        );
    }
    if *revisions.last().unwrap() > source_info.revision
        || (reverse && *revisions.last().unwrap() > info.revision)
    {
        return Err("Update and verify the selected revisions first".into());
    }
    let peg = format!("{}@{}", source_info.url, source_info.revision);
    if !reverse {
        for revision in &revisions {
            let eligible = run(
                &info.root,
                &[
                    "mergeinfo",
                    "--show-revs",
                    "eligible",
                    "--depth",
                    "infinity",
                    "-r",
                    &revision.to_string(),
                    "--",
                    &peg,
                    ".",
                ],
            )
            .await?;
            if eligible.contains('*')
                || !eligible.lines().any(|l| l.trim() == format!("r{revision}"))
            {
                return Err(format!(
                    "r{revision} is already merged, ineligible, or partially merged"
                ));
            }
        }
    }
    let changes = merge_changes(&revisions, reverse);
    let preview = run(
        &info.root,
        &[
            "merge",
            "--dry-run",
            "--accept",
            "postpone",
            "-c",
            &changes,
            "--",
            &peg,
            ".",
        ],
    )
    .await?;
    save_plan(Plan {
        id: id(),
        kind: if reverse {
            "reverse-merge"
        } else {
            "cherry-pick"
        }
        .into(),
        identity: info,
        source: source_info.url,
        source_revision: source_info.revision,
        revision: revisions[0],
        revisions,
        fingerprint,
        preview,
        created: chrono::Utc::now().timestamp(),
        local_changes: Vec::new(),
    })
}
fn merge_changes(revisions: &[u64], reverse: bool) -> String {
    let mut revisions = revisions.to_vec();
    revisions.sort_unstable();
    revisions.dedup();
    if reverse {
        revisions.reverse();
    }
    revisions
        .iter()
        .map(|r| {
            if reverse {
                format!("-{r}")
            } else {
                r.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub id: String,
    pub kind: String,
    pub root: String,
    pub output: String,
    pub error: Option<String>,
    pub conflicts: Vec<String>,
    pub identity: Option<Identity>,
    pub created: i64,
    #[serde(default)]
    pub status: Option<svn::StatusPatch>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Change {
    path: String,
    status: String,
    directory: bool,
    hash: Option<String>,
}
async fn changed_snapshot(path: &str) -> Result<(String, Vec<Change>)> {
    let mut statuses = local_status(path, false).await?;
    statuses.sort_by(|a, b| a.path.cmp(&b.path));
    let mut changes = Vec::new();
    for status in &statuses {
        if ["unversioned", "ignored", "external"].contains(&status.status_code.as_str()) {
            continue;
        }
        let full = if status.path == "." {
            PathBuf::from(path)
        } else {
            safe_child(Path::new(path), &status.path)?
        };
        changes.push(Change {
            path: status.path.clone(),
            status: status.status_code.clone(),
            directory: full.is_dir(),
            hash: if full.is_file() {
                Some(crate::asset_stash::hash_file(&full)?)
            } else {
                None
            },
        });
    }
    let props = run(path, &["diff", "--properties-only", "--", "."]).await?;
    let fingerprint =
        digest(&serde_json::to_vec(&(&statuses, &changes, props)).map_err(|e| e.to_string())?);
    Ok((fingerprint, changes))
}
pub async fn outcome(path: &str, kind: &str, result: Result<String>) -> Outcome {
    let (output, error) = match result {
        Ok(v) => (v, None),
        Err(e) => (String::new(), Some(e)),
    };
    let mut errors = error;
    let conflicts = match local_status(path, true).await {
        Ok(v) => {
            let switched: Vec<_> = v
                .iter()
                .filter(|s| s.switched)
                .map(|s| s.path.as_str())
                .collect();
            if !switched.is_empty() {
                errors = Some(format!(
                    "{}\nSwitched subtrees remain; inspect these paths:\n{}",
                    errors.unwrap_or_default(),
                    switched.join("\n")
                ));
            }
            v.into_iter()
                .filter(|s| s.status_code == "conflicted" || s.prop_status == "conflicted")
                .map(|s| s.path)
                .collect()
        }
        Err(e) => {
            errors = Some(format!(
                "{}\nStatus verification failed: {e}",
                errors.unwrap_or_default()
            ));
            Vec::new()
        }
    };
    Outcome {
        id: id(),
        kind: kind.into(),
        root: path.into(),
        output,
        error: errors,
        conflicts,
        identity: identity(path).await.ok(),
        created: chrono::Utc::now().timestamp(),
        status: None,
    }
}
#[tauri::command]
pub async fn repository_execute(app: tauri::AppHandle, plan_id: String) -> Result<Outcome> {
    execute_plan(&data_dir(&app)?, &plan_id).await
}
pub async fn execute_plan(data: &Path, plan_id: &str) -> Result<Outcome> {
    let plan = PLANS
        .get_or_init(Default::default)
        .lock()
        .map_err(|e| e.to_string())?
        .remove(plan_id)
        .ok_or("Preview expired; run preview again")?;
    let _guard = acquire(&plan.identity.root).await?;
    let now = identity(&plan.identity.root).await?;
    if chrono::Utc::now().timestamp() - plan.created > 900
        || now != plan.identity
        || (if plan.kind == "switch" {
            switch_fingerprint(&now).await?.0
        } else {
            clean_fingerprint(&now, true).await?
        }) != plan.fingerprint
    {
        return Err("Working copy changed; run preview again".into());
    }
    let journal = data.join("operations").join(format!("{}.json", plan.id));
    atomic_json(
        &journal,
        &serde_json::json!({"phase":"running", "plan":plan}),
    )?;
    progress(&plan.kind, &plan.source, 0, 0);
    let peg = format!("{}@{}", plan.source, plan.source_revision);
    let revisions = if plan.revisions.is_empty() {
        vec![plan.revision]
    } else {
        plan.revisions.clone()
    };
    let changes = merge_changes(&revisions, plan.kind == "reverse-merge");
    let result = if plan.kind == "switch" {
        run(
            &now.root,
            &[
                "switch",
                "--accept",
                "postpone",
                "--ignore-externals",
                "-r",
                &plan.source_revision.to_string(),
                "--",
                &peg,
                ".",
            ],
        )
        .await
    } else if plan.kind == "branch-merge" {
        run(
            &now.root,
            &["merge", "--accept", "postpone", "--", &peg, "."],
        )
        .await
    } else {
        run(
            &now.root,
            &[
                "merge", "--accept", "postpone", "-c", &changes, "--", &peg, ".",
            ],
        )
        .await
    };
    let mut result = outcome(&now.root, &plan.kind, result).await;
    result.id = plan.id.clone();
    // Only cherry-pick supports automatic undo. A second full content snapshot
    // after switch cannot provide undo and needlessly rereads modified assets.
    let (after, after_error) = if plan.kind == "cherry-pick" {
        match changed_snapshot(&now.root).await {
            Ok(state) => (Some(state), None),
            Err(error) => (None, Some(error)),
        }
    } else {
        (None, None)
    };
    atomic_json(
        &journal,
        &serde_json::json!({"phase":"finished", "plan":plan,"result":result,"after":after,"afterError":after_error}),
    )?;
    Ok(result)
}
pub async fn undo(data: &Path, operation_id: &str) -> Result<Outcome> {
    if operation_id.is_empty()
        || !operation_id
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'-')
    {
        return Err("Invalid operation ID".into());
    }
    let file = data.join("operations").join(format!("{operation_id}.json"));
    let mut journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&file).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let plan: Plan = serde_json::from_value(journal["plan"].clone()).map_err(|e| e.to_string())?;
    if plan.kind != "cherry-pick"
        || journal["phase"] != "finished"
        || !journal["result"]["error"].is_null()
    {
        return Err("This operation cannot be automatically undone".into());
    }
    let _guard = acquire(&plan.identity.root).await?;
    if identity(&plan.identity.root).await? != plan.identity {
        return Err("Working-copy identity changed".into());
    }
    let (expected, changes): (String, Vec<Change>) =
        serde_json::from_value(journal["after"].clone()).map_err(|_| {
            format!(
                "No verified recovery state is available: {}",
                journal["afterError"]
            )
        })?;
    if changed_snapshot(&plan.identity.root).await?.0 != expected {
        return Err(
            "The working copy has additional edits. Keep them and undo manually after review."
                .into(),
        );
    }
    let backup = data.join("recovery").join(id());
    fs::create_dir_all(&backup).map_err(|e| e.to_string())?;
    for (index, change) in changes.iter().enumerate() {
        if change.hash.is_some() {
            let full = safe_child(Path::new(&plan.identity.root), &change.path)?;
            fs::copy(full, backup.join(index.to_string())).map_err(|e| e.to_string())?;
        }
    }
    let conflict_backup = backup_conflicts(
        &plan.identity.root,
        &repository_conflicts(plan.identity.root.clone()).await?,
        &backup,
        None,
    )?;
    atomic_json(
        &backup.join("manifest.json"),
        &serde_json::json!({"operation":journal, "conflicts":conflict_backup}),
    )?;
    if changed_snapshot(&plan.identity.root).await?.0 != expected {
        return Err("Files changed during backup; nothing was reverted".into());
    }
    journal["phase"] = "undoing".into();
    atomic_json(&file, &journal)?;
    let result: Result<String> = async {
        let mut output = String::new();
        let mut shallow = Vec::new();
        let mut recursive: Vec<String> = Vec::new();
        for change in &changes {
            if change.directory && matches!(change.status.as_str(), "added" | "deleted") {
                if !recursive.iter().any(|parent| {
                    change
                        .path
                        .strip_prefix(parent)
                        .is_some_and(|tail| tail.starts_with('/'))
                }) {
                    recursive.push(change.path.clone());
                }
            } else {
                shallow.push(change.path.clone());
            }
        }
        shallow.retain(|path| {
            !recursive.iter().any(|root| {
                path.strip_prefix(root)
                    .is_some_and(|tail| tail.starts_with('/'))
            })
        });
        for (paths, depth) in [(&recursive, "infinity"), (&shallow, "empty")] {
            for batch in svn::target_batches(paths) {
                output.push_str(
                    &svn::run_targets(&plan.identity.root, &["revert", "--depth", depth], batch)
                        .await?,
                );
            }
        }
        for change in changes.iter().rev().filter(|c| c.status == "added") {
            let full = safe_child(Path::new(&plan.identity.root), &change.path)?;
            if !full.exists() {
                continue;
            }
            if change.directory {
                fs::remove_dir(&full).map_err(|e| e.to_string())?;
            } else {
                if Some(crate::asset_stash::hash_file(&full)?) != change.hash {
                    return Err(format!("New file changed; retained {}", change.path));
                }
                fs::remove_file(full).map_err(|e| e.to_string())?;
            }
        }
        Ok(output)
    }
    .await;
    let result = outcome(&plan.identity.root, "undo", result).await;
    journal["phase"] = if result.error.is_none() {
        "undone"
    } else {
        "undo-partial"
    }
    .into();
    journal["undoResult"] = serde_json::to_value(&result).map_err(|e| e.to_string())?;
    atomic_json(&file, &journal)?;
    Ok(result)
}
#[tauri::command]
pub async fn repository_undo(app: tauri::AppHandle, operation_id: String) -> Result<Outcome> {
    undo(&data_dir(&app)?, &operation_id).await
}
#[tauri::command]
pub fn repository_activities(app: tauri::AppHandle) -> Result<Vec<serde_json::Value>> {
    let dir = data_dir(&app)?.join("operations");
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut records: Vec<_> = fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|s| s == "json"))
        .collect();
    records.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
    Ok(records
        .into_iter()
        .take(50)
        .filter_map(|e| {
            fs::read(e.path())
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
        })
        .collect())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub path: String,
    pub kind: String,
    pub details: String,
    pub versions: Vec<ConflictVersion>,
    #[serde(default)]
    pub summary: Option<crate::conflict_review::Summary>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictVersion {
    pub side: String,
    pub path: String,
    pub size: u64,
    pub text: Option<String>,
}
#[tauri::command]
pub async fn repository_conflicts(path: String) -> Result<Vec<Conflict>> {
    let info = identity(&path).await?;
    let entries: Vec<_> = local_status(&info.root, false)
        .await?
        .into_iter()
        .filter(is_conflicted)
        .collect();
    let mut details = inspect_conflicts(&info, &entries, true).await;
    entries
        .iter()
        .map(|entry| {
            details
                .remove(&entry.path)
                .unwrap_or_else(|| Err("Missing conflict details".into()))
        })
        .collect()
}

fn is_conflicted(entry: &crate::SvnStatus) -> bool {
    entry.status_code == "conflicted" || entry.prop_status == "conflicted"
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictDetail {
    pub identity: Identity,
    pub conflict: Option<Conflict>,
}

#[derive(Serialize)]
pub struct ConflictDetails {
    pub identity: Identity,
    pub conflicts: Vec<Conflict>,
    pub missing: Vec<String>,
    pub failures: BTreeMap<String, String>,
}

#[tauri::command]
pub async fn repository_conflict_details(
    path: String,
    files: Vec<String>,
) -> Result<ConflictDetails> {
    let info = identity(&path).await?;
    let workspace = fs::canonicalize(path).map_err(|error| error.to_string())?;
    let root = fs::canonicalize(&info.root).map_err(|error| error.to_string())?;
    let prefix = workspace
        .strip_prefix(root)
        .map_err(|_| "Outside working copy")?;
    let mut requested = BTreeMap::new();
    let mut failures = BTreeMap::new();
    for file in files {
        let relative = if file == "." {
            if prefix.as_os_str().is_empty() {
                ".".into()
            } else {
                prefix.to_string_lossy().replace('\\', "/")
            }
        } else {
            if let Err(error) = safe_child(&workspace, &file) {
                failures.insert(file, error);
                continue;
            }
            prefix.join(&file).to_string_lossy().replace('\\', "/")
        };
        requested.insert(relative, file);
    }
    let paths: Vec<_> = requested.keys().cloned().collect();
    let statuses = svn::scoped_status(&info.root, &paths).await?;
    let entries: Vec<_> = paths
        .iter()
        .filter_map(|file| statuses.get(file))
        .filter(|entry| is_conflicted(entry))
        .cloned()
        .collect();
    let mut missing = Vec::new();
    let mut conflicts = Vec::new();
    let mut details = inspect_conflicts(&info, &entries, true).await;
    for (relative, file) in requested {
        match details.remove(&relative) {
            Some(Ok(conflict)) => conflicts.push(conflict),
            Some(Err(error)) => {
                failures.insert(file, error);
            }
            None => missing.push(file),
        }
    }
    Ok(ConflictDetails {
        identity: info,
        conflicts,
        missing,
        failures,
    })
}

/// Read just the selected node. Navigating the conflict view must not scan the
/// entire working copy or read other conflict artifacts.
#[tauri::command]
pub async fn repository_conflict_detail(path: String, file: String) -> Result<ConflictDetail> {
    let info = identity(&path).await?;
    let workspace = fs::canonicalize(&path).map_err(|e| e.to_string())?;
    let root = fs::canonicalize(&info.root).map_err(|e| e.to_string())?;
    let full = if file == "." {
        workspace.clone()
    } else {
        safe_child(&workspace, &file)?
    };
    let relative = full
        .strip_prefix(&root)
        .map_err(|_| "Outside working copy")?
        .to_string_lossy()
        .replace('\\', "/");
    let relative = if relative.is_empty() { "." } else { &relative };
    if relative != "." {
        ensure_owned(&info.root, relative).await?;
    }
    let xml = run(
        &info.root,
        &[
            "status",
            "--xml",
            "--ignore-externals",
            "--depth",
            "empty",
            "--",
            &target(relative),
        ],
    )
    .await?;
    let entries = svn::parse_status_xml(&xml).map_err(|e| e.to_string())?;
    let entry = entries.into_iter().find(|entry| {
        entry.path == relative
            && (entry.status_code == "conflicted" || entry.prop_status == "conflicted")
    });
    let conflict = match entry {
        Some(entry) => Some(read_conflict(&info, &entry).await?),
        None => None,
    };
    Ok(ConflictDetail {
        identity: info,
        conflict,
    })
}

async fn read_conflict(info: &Identity, entry: &crate::SvnStatus) -> Result<Conflict> {
    inspect_conflict(info, entry, true).await
}

pub(crate) async fn inspect_conflict(
    info: &Identity,
    entry: &crate::SvnStatus,
    preview_text: bool,
) -> Result<Conflict> {
    let xml = run(&info.root, &["info", "--xml", "--", &target(&entry.path)]).await?;
    parse_conflict(info, entry, xml, preview_text)
}

pub(crate) async fn inspect_conflicts(
    info: &Identity,
    entries: &[crate::SvnStatus],
    preview_text: bool,
) -> BTreeMap<String, Result<Conflict>> {
    let paths: Vec<_> = entries.iter().map(|entry| entry.path.clone()).collect();
    let (mut documents, mut failures) =
        svn::target_documents(&info.root, &["info", "--xml"], &paths, b"entry").await;
    entries
        .iter()
        .map(|entry| {
            let path = &entry.path;
            let result = documents
                .remove(path)
                .ok_or_else(|| {
                    failures
                        .remove(path)
                        .unwrap_or_else(|| format!("SVN info missing: {path}"))
                })
                .and_then(|xml| {
                    parse_conflict(
                        info,
                        entry,
                        format!("<?xml version=\"1.0\"?><info>{xml}</info>"),
                        preview_text,
                    )
                });
            (path.clone(), result)
        })
        .collect()
}

pub(crate) async fn conflict_properties(
    root: &str,
    paths: &[String],
) -> BTreeMap<String, Result<String>> {
    let (mut docs, mut failures) =
        svn::target_documents(root, &["proplist", "--xml", "--verbose"], paths, b"target").await;
    paths
        .iter()
        .map(|path| {
            let result = match failures.remove(path) {
                Some(error) => Err(error),
                None => Ok(format!(
                    "<?xml version=\"1.0\"?><properties>{}</properties>",
                    docs.remove(path).unwrap_or_default()
                )),
            };
            (path.clone(), result)
        })
        .collect()
}

fn parse_conflict(
    info: &Identity,
    entry: &crate::SvnStatus,
    xml: String,
    preview_text: bool,
) -> Result<Conflict> {
    let owner = field(&xml, "wcroot-abspath");
    let root = fs::canonicalize(&info.root).map_err(|error| error.to_string())?;
    if owner.is_empty() || fs::canonicalize(owner).map_err(|error| error.to_string())? != root {
        return Err(format!("External or nested working copy: {}", entry.path));
    }
    let working = if entry.path == "." {
        PathBuf::from(&info.root)
    } else {
        safe_child(Path::new(&info.root), &entry.path)?
    };
    let summary = crate::conflict_review::summary(&xml, &working)?;
    let kind = if summary.tree_conflict {
        "tree"
    } else if entry.prop_status == "conflicted" {
        "property"
    } else {
        "content"
    };
    let mut versions = Vec::new();
    for (side, tag) in [
        ("base", "prev-base-file"),
        ("local", "prev-wc-file"),
        ("incoming", "cur-base-file"),
        ("properties", "prop-file"),
    ] {
        let artifact = field(&xml, tag);
        if artifact.is_empty() {
            continue;
        }
        let full = PathBuf::from(&artifact);
        let full = if full.is_absolute() {
            full
        } else {
            Path::new(&info.root).join(full)
        };
        let full = fs::canonicalize(full).map_err(|e| e.to_string())?;
        let relative = full
            .strip_prefix(&root)
            .map_err(|_| "Conflict artifact outside working copy")?
            .to_string_lossy()
            .replace('\\', "/");
        safe_child(&root, &relative)?;
        let size = fs::metadata(&full).map_err(|e| e.to_string())?.len();
        let text = if preview_text && size <= 512 * 1024 {
            fs::read(&full)
                .ok()
                .filter(|b| !b.contains(&0))
                .and_then(|b| String::from_utf8(b).ok())
        } else {
            None
        };
        versions.push(ConflictVersion {
            side: side.into(),
            path: relative,
            size,
            text,
        });
    }
    if working.is_file() {
        let size = fs::metadata(&working).map_err(|e| e.to_string())?.len();
        let text = if preview_text && size <= 512 * 1024 {
            fs::read(&working)
                .ok()
                .filter(|b| !b.contains(&0))
                .and_then(|b| String::from_utf8(b).ok())
        } else {
            None
        };
        versions.push(ConflictVersion {
            side: "working".into(),
            path: entry.path.clone(),
            size,
            text,
        });
    }
    Ok(Conflict {
        path: entry.path.clone(),
        kind: kind.into(),
        summary: Some(summary),
        details: xml,
        versions,
    })
}

fn backup_conflicts(
    root: &str,
    conflicts: &[Conflict],
    recovery: &Path,
    working_backup: Option<(&str, &str)>,
) -> Result<Vec<serde_json::Value>> {
    let mut records = Vec::new();
    for conflict in conflicts {
        let mut paths: Vec<_> = conflict.versions.iter().map(|v| v.path.clone()).collect();
        let prop_artifact = field(&conflict.details, "prop-file");
        if !prop_artifact.is_empty() {
            let full = PathBuf::from(&prop_artifact);
            let full = if full.is_absolute() {
                full
            } else {
                Path::new(root).join(full)
            };
            let full = fs::canonicalize(full).map_err(|e| e.to_string())?;
            let canonical_root = fs::canonicalize(root).map_err(|e| e.to_string())?;
            paths.push(
                full.strip_prefix(canonical_root)
                    .map_err(|_| "Property conflict artifact outside working copy")?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
        paths.sort();
        paths.dedup();
        for path in paths {
            let full = safe_child(Path::new(root), &path)?;
            let (name, hash) =
                if let Some((_, hash)) = working_backup.filter(|(file, _)| *file == path) {
                    ("working-file".into(), hash.to_owned())
                } else {
                    let name = format!("conflict-{}", records.len());
                    let hash = crate::asset_stash::copy_file(&full, &recovery.join(&name))?;
                    (name, hash)
                };
            records.push(serde_json::json!({"path":path,"backup":name,"hash":hash}));
        }
    }
    Ok(records)
}

pub(crate) fn resolution_backup(
    data: &Path,
    info: &Identity,
    current: &Conflict,
    strategy: &str,
    properties: Option<&str>,
) -> Result<PathBuf> {
    let file = current.path.as_str();
    let actual = if file == "." {
        PathBuf::from(&info.root)
    } else {
        safe_child(Path::new(&info.root), file)?
    };
    let recovery = data.join("recovery").join(id());
    fs::create_dir_all(&recovery).map_err(|e| e.to_string())?;
    let working_hash = actual
        .is_file()
        .then(|| crate::asset_stash::copy_file(&actual, &recovery.join("working-file")))
        .transpose()?;
    let artifacts = backup_conflicts(
        &info.root,
        std::slice::from_ref(current),
        &recovery,
        working_hash.as_deref().map(|hash| (file, hash)),
    )?;
    atomic_json(
        &recovery.join("manifest.json"),
        &serde_json::json!({"identity":info,"path":file,"strategy":strategy,"conflict":current,"artifacts":artifacts,"properties":properties}),
    )?;
    Ok(recovery)
}
#[tauri::command]
pub async fn repository_resolve(
    app: tauri::AppHandle,
    path: String,
    file: String,
    strategy: String,
    expected_url: String,
) -> Result<Outcome> {
    resolve(&data_dir(&app)?, &path, &file, &strategy, &expected_url).await
}

#[derive(Serialize)]
pub struct SelectedResolution {
    pub resolved: Vec<String>,
    pub failures: BTreeMap<String, String>,
    pub status: Option<svn::StatusPatch>,
}

#[tauri::command]
pub async fn repository_resolve_selected(
    app: tauri::AppHandle,
    path: String,
    files: Vec<String>,
    strategy: String,
    expected_url: String,
) -> Result<SelectedResolution> {
    resolve_selected(&data_dir(&app)?, &path, &files, &strategy, &expected_url).await
}

pub(crate) async fn resolve_selected(
    data: &Path,
    path: &str,
    files: &[String],
    strategy: &str,
    expected_url: &str,
) -> Result<SelectedResolution> {
    if !matches!(strategy, "working" | "mine-full" | "theirs-full") {
        return Err("Unsupported resolution strategy".into());
    }
    let info = identity(path).await?;
    let _guard = acquire_identity(&info)?;
    if info.url != expected_url {
        return Err("Working-copy branch changed".into());
    }
    let workspace = fs::canonicalize(path).map_err(|error| error.to_string())?;
    let root = fs::canonicalize(&info.root).map_err(|error| error.to_string())?;
    let prefix = workspace
        .strip_prefix(root)
        .map_err(|_| "Outside working copy")?
        .to_string_lossy()
        .replace('\\', "/");
    let workspace_url = if prefix.is_empty() {
        info.url.clone()
    } else {
        svn::info(path)
            .await
            .map_err(|error| error.to_string())?
            .url
    };
    let relative = |target: &str| -> Result<String> {
        if prefix.is_empty() {
            return Ok(target.to_owned());
        }
        if target == prefix {
            return Ok(".".into());
        }
        target
            .strip_prefix(&prefix)
            .and_then(|tail| tail.strip_prefix('/'))
            .map(str::to_owned)
            .ok_or_else(|| "Selected conflict is outside this workspace".into())
    };
    let targets: Vec<_> = files
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    for file in &targets {
        relative(file)?;
    }
    let statuses = svn::scoped_status(&info.root, &targets).await?;
    let entries: Vec<_> = targets
        .iter()
        .filter_map(|file| statuses.get(file))
        .filter(|entry| is_conflicted(entry))
        .cloned()
        .collect();
    let mut details = inspect_conflicts(&info, &entries, false).await;
    let property_targets: Vec<_> = details
        .iter()
        .filter_map(|(path, conflict)| {
            conflict
                .as_ref()
                .ok()
                .filter(|c| c.kind == "content" || (c.kind == "property" && strategy == "working"))
                .map(|_| path.clone())
        })
        .collect();
    let mut properties = conflict_properties(&info.root, &property_targets).await;
    let mut failures = BTreeMap::new();
    let mut prepared = Vec::new();
    for file in targets {
        let result = details
            .remove(&file)
            .ok_or("Conflict no longer exists".to_string())
            .and_then(|result| result);
        let result = result.and_then(|conflict| {
            if conflict.kind == "tree" || (conflict.kind != "content" && strategy != "working") {
                return Err("Resolve this tree or property conflict separately".into());
            }
            let props = properties
                .remove(&file)
                .ok_or("Missing conflict properties".to_string())??;
            resolution_backup(data, &info, &conflict, strategy, Some(&props))?;
            Ok(())
        });
        match result {
            Ok(()) => prepared.push(file),
            Err(error) => {
                failures.insert(file, error);
            }
        }
    }
    if prepared.is_empty() {
        return Ok(SelectedResolution {
            resolved: Vec::new(),
            failures,
            status: None,
        });
    }
    let same_source = || async {
        let now = identity(path).await?;
        let same_workspace = prefix.is_empty()
            || svn::info(path).await.map_err(|e| e.to_string())?.url == workspace_url;
        if !same_workspace || now.root != info.root || now.uuid != info.uuid || now.url != info.url
        {
            return Err("Working-copy branch changed during resolution".to_string());
        }
        Ok(())
    };
    same_source().await?;
    let options = ["resolve", "--accept", strategy, "--depth", "empty"];
    let mut command_errors = BTreeMap::new();
    for (index, batch) in svn::target_batches(&prepared).enumerate() {
        if index != 0 {
            same_source().await?;
        }
        if let Err(error) = svn::run_targets(&info.root, &options, batch).await {
            // SVN may stop mid-batch after resolving some paths. Retry only
            // the unresolved targets so other selected files still get processed.
            let remaining = svn::query_status(&info.root, batch, "empty", &[])
                .await
                .map_err(|e| e.to_string())?;
            for entry in remaining.iter().filter(|entry| is_conflicted(entry)) {
                let error = if batch.len() == 1 {
                    Some(error.clone())
                } else {
                    svn::run_targets(&info.root, &options, std::slice::from_ref(&entry.path))
                        .await
                        .err()
                };
                if let Some(error) = error {
                    command_errors.insert(entry.path.clone(), error);
                }
            }
        }
    }
    let _ = svn::invalidate_status(&workspace);
    let after = svn::query_status(&info.root, &prepared, "empty", &[])
        .await
        .map_err(|e| e.to_string())?;
    same_source().await?;
    let after: BTreeMap<_, _> = after
        .into_iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect();
    let mut patch = svn::StatusPatch {
        workspace: path.into(),
        expected_url: workspace_url,
        paths: Vec::new(),
        subtrees: Vec::new(),
        entries: Vec::new(),
    };
    let mut resolved = Vec::new();
    for file in prepared {
        let local = relative(&file)?;
        patch.paths.push(local.clone());
        if let Some(entry) = after.get(&file) {
            if is_conflicted(entry) {
                failures.insert(
                    file.clone(),
                    command_errors
                        .remove(&file)
                        .unwrap_or_else(|| "Conflict is still present".into()),
                );
            }
            if !matches!(entry.status_code.as_str(), "normal" | "none")
                || matches!(entry.prop_status.as_str(), "modified" | "conflicted")
            {
                let mut entry = entry.clone();
                entry.path = local;
                patch.entries.push(entry);
            }
        }
        if !failures.contains_key(&file) {
            resolved.push(file);
        }
    }
    Ok(SelectedResolution {
        resolved,
        failures,
        status: Some(patch),
    })
}
pub async fn resolve(
    data: &Path,
    path: &str,
    file: &str,
    strategy: &str,
    expected_url: &str,
) -> Result<Outcome> {
    let _guard = acquire(path).await?;
    let info = identity(path).await?;
    if info.url != expected_url {
        return Err("Working-copy branch changed".into());
    }
    let workspace = fs::canonicalize(path).map_err(|e| e.to_string())?;
    let root = fs::canonicalize(&info.root).map_err(|e| e.to_string())?;
    let prefix = workspace
        .strip_prefix(root)
        .map_err(|_| "Outside working copy")?
        .to_string_lossy()
        .replace('\\', "/");
    let relative_file = if prefix.is_empty() {
        file.to_string()
    } else if file == prefix {
        ".".into()
    } else {
        file.strip_prefix(&format!("{prefix}/"))
            .ok_or("Selected conflict is outside this workspace")?
            .into()
    };
    if !["working", "mine-full", "theirs-full"].contains(&strategy) {
        return Err("Unsupported resolution strategy".into());
    }
    let current = repository_conflict_detail(info.root.clone(), file.into())
        .await?
        .conflict
        .ok_or("Conflict no longer exists")?;
    if current.kind != "content" && strategy != "working" {
        return Err(
            "Resolve this tree/property conflict manually, then mark the working result resolved"
                .into(),
        );
    }
    let properties = match run(
        &info.root,
        &["proplist", "--xml", "--verbose", "--", &target(file)],
    )
    .await
    {
        Ok(xml) => Some(xml),
        Err(_) if current.kind == "tree" => None,
        Err(error) => return Err(error),
    };
    resolution_backup(data, &info, &current, strategy, properties.as_deref())?;
    let result = run(
        &info.root,
        &[
            "resolve",
            "--accept",
            strategy,
            "--depth",
            "empty",
            "--",
            &target(file),
        ],
    )
    .await;
    let (output, mut error) = match result {
        Ok(output) => (output, None),
        Err(error) => (String::new(), Some(error)),
    };
    let mut conflicts = Vec::new();
    let verification = async {
        let xml = run(
            &info.root,
            &[
                "status",
                "--xml",
                "--ignore-externals",
                "--depth",
                "empty",
                "--",
                &target(file),
            ],
        )
        .await?;
        let mut entries = svn::parse_status_xml(&xml).map_err(|e| e.to_string())?;
        entries.retain(|entry| entry.path == file);
        conflicts = entries
            .iter()
            .filter(|e| e.status_code == "conflicted" || e.prop_status == "conflicted")
            .map(|e| e.path.clone())
            .collect();
        entries.retain(|entry| {
            !["normal", "none"].contains(&entry.status_code.as_str())
                || ["modified", "conflicted"].contains(&entry.prop_status.as_str())
        });
        for entry in &mut entries {
            entry.path = relative_file.clone();
        }
        let working_info = svn::info(path).await.map_err(|e| e.to_string())?;
        let now = identity(path).await?;
        if now.url != info.url {
            return Err("Working-copy branch changed during resolution".into());
        }
        Ok::<_, String>(svn::StatusPatch {
            workspace: path.into(),
            expected_url: working_info.url,
            paths: vec![relative_file],
            subtrees: Vec::new(),
            entries,
        })
    }
    .await;
    let status = match verification {
        Ok(patch) => Some(patch),
        Err(problem) => {
            error = Some(format!(
                "{}\nStatus verification failed: {problem}",
                error.unwrap_or_default()
            ));
            None
        }
    };
    Ok(Outcome {
        id: id(),
        kind: "resolve".into(),
        root: info.root.clone(),
        output,
        error,
        conflicts,
        identity: Some(info),
        created: chrono::Utc::now().timestamp(),
        status,
    })
}

#[cfg(test)]
mod switch_fingerprint_tests {
    use super::canonical_xml_fingerprint;

    #[test]
    fn switch_status_xml_fingerprint_normalizes_attributes_but_detects_semantic_changes() {
        let first = r#"<status><entry path="a&amp;b"><wc-status item="modified" revision="5" props="none"/></entry></status>"#;
        let reordered = "<status>\n<entry path=\"a&#38;b\"><wc-status props=\"none\" revision=\"5\" item=\"modified\" /></entry>\n</status>";
        assert_eq!(
            canonical_xml_fingerprint(first).unwrap(),
            canonical_xml_fingerprint(reordered).unwrap()
        );
        assert_ne!(
            canonical_xml_fingerprint(first).unwrap(),
            canonical_xml_fingerprint(&first.replace("revision=\"5\"", "revision=\"6\"")).unwrap()
        );
    }
}
