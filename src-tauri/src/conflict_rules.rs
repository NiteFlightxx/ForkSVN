//! User-managed workspace-relative patterns for automatic file-content resolution.
use crate::{binary_conflicts::ResolutionSide, workflows as w};
use glob::{MatchOptions, Pattern};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};
use tauri::Manager;

const RULES_NAME: &str = "rules.json";
const LEGACY_NAME: &str = ".forksvn-conflicts";
const MAX_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleLists {
    pub(crate) local: Vec<String>,
    pub(crate) incoming: Vec<String>,
    pub(crate) manual: Vec<String>,
}

#[derive(Debug)]
struct Rule {
    pattern: Pattern,
    source: String,
}

#[derive(Debug)]
pub(crate) struct Rules {
    local: Vec<Rule>,
    incoming: Vec<Rule>,
    manual: Vec<Rule>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Local,
    Incoming,
    Manual,
    Overlap,
    Unmatched,
}

fn compile_pattern(source: &str) -> w::Result<Pattern> {
    let source = source.trim();
    let pattern = source.strip_prefix('/').unwrap_or(source);
    let path = pattern.strip_suffix('/').unwrap_or(pattern);
    if source.starts_with('!')
        || path.contains(['\\', ':', '\r', '\n', '\0'])
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err("Use a workspace-relative pattern with / separators. Put exclusions in the manual list.".into());
    }

    let prefix = if !source.starts_with('/') && !path.contains('/') && path != "**" {
        "**/"
    } else {
        ""
    };
    let suffix = if pattern.ends_with('/') && path != "**" {
        "/**"
    } else {
        ""
    };
    Pattern::new(&format!("{prefix}{path}{suffix}")).map_err(|error| error.to_string())
}

fn compile_list(group: &str, entries: &[String]) -> w::Result<Vec<Rule>> {
    entries
        .iter()
        .enumerate()
        .map(|(index, source)| {
            Ok(Rule {
                pattern: compile_pattern(source)
                    .map_err(|err| format!("{group} #{}: {err}", index + 1))?,
                source: source.clone(),
            })
        })
        .collect()
}

impl Rules {
    fn compile(lists: &RuleLists) -> w::Result<Self> {
        Ok(Self {
            local: compile_list("local", &lists.local)?,
            incoming: compile_list("incoming", &lists.incoming)?,
            manual: compile_list("manual", &lists.manual)?,
        })
    }
}

fn relative_rule_path(workspace: &Path, name: &str) -> String {
    let key = workspace.to_string_lossy().replace('\\', "/");
    let key = if cfg!(windows) {
        key.to_lowercase()
    } else {
        key
    };
    format!("ConflictRules/{}/{name}", w::digest(key.as_bytes()))
}

fn rule_path(profile: &Path, workspace: &Path, name: &str) -> w::Result<PathBuf> {
    w::safe_child(profile, &relative_rule_path(workspace, name))
}

fn read_rule_file(path: &Path) -> w::Result<Option<String>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| err.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("The rule configuration exceeds 64 KiB".into());
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|err| err.to_string())
}

fn read_lists(profile: &Path, workspace: &Path) -> w::Result<RuleLists> {
    let path = rule_path(profile, workspace, RULES_NAME)?;
    match read_rule_file(&path)? {
        Some(content) => {
            serde_json::from_str(&content).map_err(|err| format!("{RULES_NAME}: {err}"))
        }
        None => Ok(RuleLists::default()),
    }
}

pub(crate) fn load(profile: &Path, workspace: &Path) -> w::Result<Rules> {
    Rules::compile(&read_lists(profile, workspace)?)
}

pub(crate) fn write_lists(profile: &Path, workspace: &Path, lists: &RuleLists) -> w::Result<()> {
    Rules::compile(lists)?;
    if serde_json::to_vec_pretty(lists)
        .map_err(|err| err.to_string())?
        .len() as u64
        > MAX_BYTES
    {
        return Err("The rule configuration exceeds 64 KiB".into());
    }
    w::atomic_json(&rule_path(profile, workspace, RULES_NAME)?, lists)
}

fn matching<'a>(rules: &'a [Rule], relative: &'a str) -> impl Iterator<Item = &'a Rule> {
    let options = MatchOptions {
        case_sensitive: !cfg!(windows),
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    rules.iter().filter(move |rule| {
        !relative.eq_ignore_ascii_case(LEGACY_NAME) && rule.pattern.matches_with(relative, options)
    })
}

fn decision(local: bool, incoming: bool, manual: bool) -> Decision {
    match (local, incoming, manual) {
        (_, _, true) => Decision::Manual,
        (true, true, false) => Decision::Overlap,
        (true, false, false) => Decision::Local,
        (false, true, false) => Decision::Incoming,
        (false, false, false) => Decision::Unmatched,
    }
}

pub(crate) fn side(rules: &Rules, relative: &str) -> Option<ResolutionSide> {
    match decision(
        matching(&rules.local, relative).next().is_some(),
        matching(&rules.incoming, relative).next().is_some(),
        matching(&rules.manual, relative).next().is_some(),
    ) {
        Decision::Local => Some(ResolutionSide::Local),
        Decision::Incoming => Some(ResolutionSide::Incoming),
        _ => None,
    }
}

#[derive(Serialize)]
pub(crate) struct RulePreview {
    decision: Decision,
    matches: RuleLists,
}

#[tauri::command]
pub(crate) async fn load_conflict_rule_settings(
    app: tauri::AppHandle,
    path: String,
) -> w::Result<RuleLists> {
    let workspace = path_from(&path)?;
    let profile = app.state::<crate::app_storage::Storage>().profile_dir();
    read_lists(&profile, &workspace)
}

#[tauri::command]
pub(crate) async fn save_conflict_rule_settings(
    app: tauri::AppHandle,
    path: String,
    lists: RuleLists,
) -> w::Result<()> {
    let _writer = w::acquire(&path).await?;
    let workspace = path_from(&path)?;
    let profile = app.state::<crate::app_storage::Storage>().profile_dir();
    write_lists(&profile, &workspace, &lists)
}

#[tauri::command]
pub(crate) fn preview_conflict_rules(lists: RuleLists, file: String) -> w::Result<RulePreview> {
    let file = file.trim().replace('\\', "/");
    if file.contains([':', '\r', '\n', '\0'])
        || file.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err("Enter a file path relative to this workspace".into());
    }
    let rules = Rules::compile(&lists)?;
    let sources = |group: &[Rule]| {
        matching(group, &file)
            .map(|rule| rule.source.clone())
            .collect()
    };
    let matches = RuleLists {
        local: sources(&rules.local),
        incoming: sources(&rules.incoming),
        manual: sources(&rules.manual),
    };
    Ok(RulePreview {
        decision: decision(
            !matches.local.is_empty(),
            !matches.incoming.is_empty(),
            !matches.manual.is_empty(),
        ),
        matches,
    })
}

fn path_from(path: &str) -> w::Result<PathBuf> {
    std::fs::canonicalize(path).map_err(|err| err.to_string())
}

#[tauri::command]
pub(crate) fn match_conflict_rules(
    app: tauri::AppHandle,
    path: String,
    files: Vec<String>,
) -> w::Result<Vec<String>> {
    let workspace = path_from(&path)?;
    let profile = app.state::<crate::app_storage::Storage>().profile_dir();
    let rules = load(&profile, &workspace)?;
    Ok(files
        .into_iter()
        .filter(|file| side(&rules, file).is_some())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_reports_matching_groups_and_runtime_uses_the_same_precedence() {
        let lists = RuleLists {
            local: vec![
                "**/Binaries/**".into(),
                "*.modules".into(),
                "/root/*.bin".into(),
            ],
            incoming: vec![
                "Plugins/*/Generated/**/*.bin".into(),
                "Binaries/Shared/**".into(),
            ],
            manual: vec!["**/Binaries/KeepForReview/".into()],
        };
        let runtime = Rules::compile(&lists).unwrap();
        for (path, expected) in [
            ("Binaries/test.dll", Decision::Local),
            ("Plugins/P/Binaries/Win64/test.dll", Decision::Local),
            ("Plugins/P/Generated/deep/test.bin", Decision::Incoming),
            ("Plugins/P/Generated/test.bin", Decision::Incoming),
            (
                "Plugins/P/Binaries/KeepForReview/test.dll",
                Decision::Manual,
            ),
            ("Binaries/Shared/test.dll", Decision::Overlap),
            ("anything/Engine.modules", Decision::Local),
            ("root/test.bin", Decision::Local),
            ("Plugins/P/root/test.bin", Decision::Unmatched),
            ("Source/test.cpp", Decision::Unmatched),
        ] {
            let preview = preview_conflict_rules(lists.clone(), path.into()).unwrap();
            let runtime_side = side(&runtime, path);
            assert_eq!(preview.decision, expected, "{path}");
            match expected {
                Decision::Local => assert!(
                    matches!(runtime_side, Some(ResolutionSide::Local)),
                    "{path}"
                ),
                Decision::Incoming => assert!(
                    matches!(runtime_side, Some(ResolutionSide::Incoming)),
                    "{path}"
                ),
                _ => assert!(runtime_side.is_none(), "{path}"),
            }
        }
    }

    #[test]
    fn rejects_invalid_patterns_and_preview_paths() {
        for pattern in ["../**", "C:/**", "!**/generated/**", "[", ""] {
            let lists = RuleLists {
                local: vec![pattern.into()],
                ..Default::default()
            };
            assert!(
                Rules::compile(&lists).unwrap_err().contains("local #1"),
                "{pattern}"
            );
        }
        assert!(preview_conflict_rules(RuleLists::default(), "../outside.bin".into()).is_err());
    }

    #[test]
    fn only_saved_json_is_active_and_legacy_files_are_preserved() {
        let profile = std::env::temp_dir().join(format!("forksvn-rules-{}", w::id()));
        let workspace = profile.join("working");
        let legacy = rule_path(&profile, &workspace, LEGACY_NAME).unwrap();
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(
            &legacy,
            "# old settings\nlocal **/Binaries/**\nmanual Binaries/Keep/\n",
        )
        .unwrap();
        let file = "Binaries/Win64/game.bin";
        assert!(side(&load(&profile, &workspace).unwrap(), file).is_none());
        let lists = RuleLists {
            local: vec!["**/Binaries/**".into()],
            manual: vec!["Binaries/Keep/".into()],
            ..Default::default()
        };
        write_lists(&profile, &workspace, &lists).unwrap();
        assert!(matches!(
            side(&load(&profile, &workspace).unwrap(), file),
            Some(ResolutionSide::Local)
        ));
        let invalid = RuleLists {
            local: vec!["../**".into()],
            ..Default::default()
        };
        assert!(write_lists(&profile, &workspace, &invalid).is_err());
        assert_eq!(read_lists(&profile, &workspace).unwrap(), lists);
        write_lists(&profile, &workspace, &RuleLists::default()).unwrap();
        assert!(side(&load(&profile, &workspace).unwrap(), file).is_none());
        assert!(legacy.is_file());
        std::fs::remove_dir_all(profile).unwrap();
    }
}
