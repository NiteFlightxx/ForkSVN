use super::{execute_svn, executor::SvnError, parse_status_xml};
use crate::{workflows as w, SvnInfo, SvnStatus};
use quick_xml::{events::Event, Reader};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

/// Status of explicit targets and their parents. Validate the filesystem scope
/// first because an explicit target can enter an external even at depth empty.
pub(crate) async fn scoped_status(
    root: &str,
    paths: &[String],
) -> w::Result<BTreeMap<String, SvnStatus>> {
    if paths.is_empty() {
        return Ok(BTreeMap::new());
    }
    let root_path = Path::new(root);
    let mut scope = BTreeSet::from([".".to_string()]);
    for path in paths.iter().filter(|path| *path != ".") {
        let full = w::safe_child(root_path, path)?;
        for parent in full.ancestors().take_while(|parent| *parent != root_path) {
            if parent.join(".svn").exists() || parent.join(".git").exists() {
                return Err(format!("Nested or external working copy: {path}"));
            }
        }
        scope.insert(path.clone());
        scope.extend(
            path.match_indices('/')
                .map(|(end, _)| path[..end].to_owned()),
        );
    }
    let scope: Vec<_> = scope.into_iter().collect();
    let entries = query_status(root, &scope, "empty", &["--verbose", "--no-ignore"])
        .await
        .map_err(|error| error.to_string())?;
    if let Some(external) = entries.iter().find(|entry| entry.status_code == "external") {
        return Err(format!(
            "Nested or external working copy: {}",
            external.path
        ));
    }
    Ok(entries
        .into_iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect())
}

pub(super) fn only_absent_target_errors(output: &str) -> bool {
    let codes: Vec<_> = output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("svn: "))
        .map(|line| {
            // SVN can prefix warnings with "warning:" before the numeric code.
            line.split(':')
                .map(str::trim)
                .find(|part| {
                    part.len() == 7
                        && matches!(part.as_bytes()[0], b'W' | b'E')
                        && part.as_bytes()[1..].iter().all(u8::is_ascii_digit)
                })
                .unwrap_or("")
        })
        .collect();
    codes
        .iter()
        .any(|code| matches!(*code, "W155010" | "E155010"))
        && codes
            .iter()
            .all(|code| matches!(*code, "W155010" | "E155010" | "E200009"))
}
pub(crate) async fn query_status(
    root: &str,
    paths: &[String],
    depth: &str,
    options: &[&str],
) -> Result<Vec<SvnStatus>, SvnError> {
    let mut entries = Vec::new();
    let mut next = 0;
    while next < paths.len() {
        let start = next;
        let mut bytes = 0;
        while next < paths.len()
            && next - start < 64
            && (next == start || bytes + paths[next].len() < 8000)
        {
            bytes += paths[next].len() + 4;
            next += 1;
        }
        let mut args: Vec<String> = ["status", "--xml", "--ignore-externals", "--depth", depth]
            .into_iter()
            .map(str::to_string)
            .collect();
        args.extend(options.iter().map(|option| option.to_string()));
        args.push("--".into());
        args.extend(paths[start..next].iter().map(|p| w::target(p)));
        let refs: Vec<_> = args.iter().map(String::as_str).collect();
        let output = match execute_svn(&refs, Some(root)).await {
            Ok(output) => output,
            Err(SvnError::CommandFailed(output)) if only_absent_target_errors(&output) => {
                // A missing scheduled addition may disappear after svn delete.
                let a = output
                    .find("<status>")
                    .ok_or_else(|| SvnError::CommandFailed(output.clone()))?;
                let b = output[a..]
                    .find("</status>")
                    .ok_or_else(|| SvnError::CommandFailed(output.clone()))?;
                output[a..a + b + 9].into()
            }
            Err(error) => return Err(error),
        };
        // Explicit file-external targets can survive --ignore-externals. They
        // belong to a different repository path.
        let mut reader = quick_xml::Reader::from_str(&output);
        loop {
            match reader.read_event() {
                Ok(quick_xml::events::Event::Start(e) | quick_xml::events::Event::Empty(e))
                    if e.name().as_ref() == b"wc-status" =>
                {
                    if e.attributes()
                        .flatten()
                        .any(|a| a.key.as_ref() == b"file-external" && a.value.as_ref() == b"true")
                    {
                        return Err(SvnError::InvalidArguments(
                            "File externals cannot be included in selected paths".into(),
                        ));
                    }
                }
                Ok(quick_xml::events::Event::Eof) => break,
                Err(error) => return Err(SvnError::ParseError(error.to_string())),
                _ => {}
            }
        }
        entries.extend(parse_status_xml(&output)?);
    }
    Ok(entries)
}

pub(crate) fn target_batches(paths: &[String]) -> impl Iterator<Item = &[String]> {
    let mut next = 0;
    std::iter::from_fn(move || {
        if next == paths.len() {
            return None;
        }
        let start = next;
        let mut bytes = 0;
        while next < paths.len() && (next == start || bytes + paths[next].len() < 8000) {
            bytes += paths[next].len() + 4;
            next += 1;
        }
        Some(&paths[start..next])
    })
}

pub(crate) async fn run_targets(
    root: &str,
    options: &[&str],
    paths: &[String],
) -> w::Result<String> {
    let targets: Vec<_> = paths.iter().map(|path| w::target(path)).collect();
    let mut args = options.to_vec();
    args.push("--");
    args.extend(targets.iter().map(String::as_str));
    w::run(root, &args).await
}

// Split multi-target SVN XML while keeping the same per-node parsers and
// preserving encoded property values. Paths are decoded before matching.
pub(crate) fn xml_targets<'a>(xml: &'a str, tag: &[u8]) -> w::Result<BTreeMap<String, &'a str>> {
    let mut reader = Reader::from_str(xml);
    let mut result = BTreeMap::new();
    let mut target = None;
    loop {
        let start = reader.buffer_position() as usize;
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(entry) if entry.name().as_ref() == tag => {
                let path = entry
                    .try_get_attribute("path")
                    .map_err(|e| e.to_string())?
                    .ok_or("Missing SVN XML target path")?
                    .unescape_value()
                    .map_err(|e| e.to_string())?
                    .into_owned();
                #[cfg(windows)]
                let path = path.replace('\\', "/");
                target = Some((path, start));
            }
            Event::End(entry) if entry.name().as_ref() == tag => {
                let (path, start) = target.take().ok_or("Unexpected SVN XML closing tag")?;
                let end = reader.buffer_position() as usize;
                if result.insert(path, &xml[start..end]).is_some() {
                    return Err("Duplicate SVN XML target".into());
                }
            }
            Event::Eof => return Ok(result),
            _ => {}
        }
    }
}

/// Keep successful targets even if a missing or inaccessible item makes SVN
/// reject its batch. Bisect only failed queries to isolate the affected paths.
pub(crate) async fn target_documents(
    root: &str,
    options: &[&str],
    paths: &[String],
    tag: &[u8],
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut pending: Vec<_> = target_batches(paths).collect();
    let mut documents = BTreeMap::new();
    let mut failures = BTreeMap::new();
    while let Some(group) = pending.pop() {
        let result = run_targets(root, options, group).await.and_then(|xml| {
            xml_targets(&xml, tag).map(|entries| {
                entries
                    .into_iter()
                    .map(|(path, text)| (path, text.to_owned()))
                    .collect::<BTreeMap<_, _>>()
            })
        });
        match result {
            Ok(entries) => documents.extend(entries),
            Err(error)
                if group.len() > 1
                    && ["155010", "155007", "200005", "200009"]
                        .iter()
                        .any(|code| error.contains(code)) =>
            {
                let (left, right) = group.split_at(group.len() / 2);
                pending.extend([right, left]);
            }
            Err(error) => {
                failures.extend(group.iter().cloned().map(|path| (path, error.clone())));
            }
        }
    }
    (documents, failures)
}

/// Read node kind and BASE revision, verifying the owning working copy.
pub(crate) async fn owned_node_infos(
    root: &str,
    paths: &[String],
) -> w::Result<BTreeMap<String, SvnInfo>> {
    let mut info = BTreeMap::new();
    let canonical_root = fs::canonicalize(root).map_err(|e| e.to_string())?;
    let mut verified_owners = BTreeSet::new();
    for targets in target_batches(paths) {
        let xml = run_targets(root, &["info", "--xml"], targets).await?;
        let entries = xml_targets(&xml, b"entry")?;
        for path in targets {
            let entry = entries
                .get(path)
                .ok_or_else(|| format!("SVN info missing: {path}"))?;
            let owner = w::field(entry, "wcroot-abspath");
            if verified_owners.insert(owner.clone())
                && (owner.is_empty()
                    || fs::canonicalize(owner).map_err(|e| e.to_string())? != canonical_root)
            {
                return Err(format!("External or nested working copy: {path}"));
            }
            info.insert(
                path.clone(),
                super::parse_info_xml(entry).map_err(|e| e.to_string())?,
            );
        }
    }
    Ok(info)
}
