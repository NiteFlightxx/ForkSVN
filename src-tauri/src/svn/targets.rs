use crate::{workflows as w, SvnInfo};
use quick_xml::{events::Event, Reader};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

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
